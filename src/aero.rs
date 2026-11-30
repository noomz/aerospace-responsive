//! The only door to AeroSpace: its CLI with `--json`. `Aero` is a trait so the pass can be
//! tested against a fake.

use crate::config::{Axis, Kind};
use crate::display::Display;
use crate::world::{AeroMonitor, DETAIL_FORMAT, MONITOR_FORMAT, Snapshot, WINDOW_FORMAT, WORKSPACE_FORMAT, WinInfo, WorkspaceRow};
use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// How long a one-shot `aerospace` call may take. A call the server never answers (seen while
/// AeroSpace restarts) would otherwise block the worker, and every client behind it, for good.
pub const CALL_DEADLINE: Duration = Duration::from_secs(5);

/// A call at least this slow is logged when it returns, with its own timestamp. Pass logs print
/// commands only after the pass, so they cannot show when AeroSpace stalled.
const SLOW_CALL: Duration = Duration::from_secs(1);

/// `aerospace <args>`, killed if it has not exited within `CALL_DEADLINE`.
pub fn aerospace<S: AsRef<str>>(args: &[S]) -> Result<Output> {
    aerospace_stdin(args, None)
}

/// `aerospace <args>` with `stdin` piped to it, under the same deadline.
fn aerospace_stdin<S: AsRef<str>>(args: &[S], stdin: Option<Vec<u8>>) -> Result<Output> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let started = Instant::now();
    let out = bounded_output(Command::new("aerospace").args(&args), CALL_DEADLINE, stdin);
    let took = started.elapsed();
    if took >= SLOW_CALL {
        crate::log!("slow call: aerospace {} took {} ms", args.join(" "), took.as_millis());
    }
    out.map_err(|e| match e.kind() {
        ErrorKind::TimedOut => anyhow!("aerospace {}: {e}", args.join(" ")),
        _ => anyhow!(e).context("cannot spawn `aerospace` (is it on PATH?)"),
    })
}

/// `Command::output` with a deadline: past it the child is killed and reaped, and the error
/// is `ErrorKind::TimedOut`. `stdin` is written on its own thread, so a child that never reads
/// it cannot stall the caller past the deadline.
fn bounded_output(cmd: &mut Command, deadline: Duration, stdin: Option<Vec<u8>>) -> io::Result<Output> {
    let end = Instant::now() + deadline;
    let input = if stdin.is_some() { Stdio::piped() } else { Stdio::null() };
    let mut child = cmd.stdin(input).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // The child may exit before it reads; its answer says why, not this write.
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }
    // Both pipes drain on their own threads, so a large listing can never fill one and stall
    // the child.
    let (tx, rx) = mpsc::channel();
    let pipes: [Box<dyn Read + Send>; 2] = [Box::new(child.stdout.take().expect("piped")), Box::new(child.stderr.take().expect("piped"))];
    for (i, mut pipe) in pipes.into_iter().enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send((i, buf));
        });
    }
    let timed_out = |mut child: std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
        Err(io::Error::new(ErrorKind::TimedOut, format!("no answer within {}s; killed it", deadline.as_secs_f64())))
    };
    let mut bufs = [Vec::new(), Vec::new()];
    for _ in 0..2 {
        match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok((i, buf)) => bufs[i] = buf,
            Err(_) => return timed_out(child),
        }
    }
    // Both pipes closed; the child exits right after, unless it keeps running without them.
    loop {
        if let Some(status) = child.try_wait()? {
            let [stdout, stderr] = bufs;
            return Ok(Output { status, stdout, stderr });
        }
        if Instant::now() >= end {
            return timed_out(child);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Cmd {
    /// `monitor` is the resolved id for bookkeeping; `target` is what AeroSpace receives (P-6).
    Move { ws: String, monitor: u32, target: String },
    Flatten { ws: String },
    /// Root layout kind, not axis. `flatten-workspace-tree` only hoists windows; it keeps an accordion.
    LayoutKind { ws: String, layout: Kind },
    Layout { ws: String, axis: Axis },
    Focus { ws: String },
    /// Exclusive tiling's else-action, and its undo (I.aero).
    Float { id: u32 },
    Tile { id: u32 },
    /// Workspace-template rebuild (I.tpl.aero). `stop` makes a push past the workspace edge a
    /// no-op success, which is what the ordering step relies on (V43).
    MoveWindow { id: u32, dir: Dir },
    JoinWith { id: u32, dir: Dir },
    /// I.nat.push: `payload` goes to stdin as one JSON line.
    PushTemplate { ws: String, payload: crate::native::Payload },
    /// I.nat.apply: project the stored template onto `ws` now.
    ApplyTemplate { ws: String },
    /// The only way AeroSpace picks up a changed `outer.top`: it reads its config on reload,
    /// and `--no-gui` keeps that silent (the daemon has no GUI to answer one).
    ReloadConfig,
}

impl Cmd {
    pub fn args(&self) -> Vec<String> {
        let s = |x: &str| x.to_string();
        match self {
            Cmd::Move { ws, target, .. } => vec![s("move-workspace-to-monitor"), s("--workspace"), ws.clone(), s("--"), target.clone()],
            Cmd::Flatten { ws } => vec![s("flatten-workspace-tree"), s("--workspace"), ws.clone()],
            Cmd::LayoutKind { ws, layout } => vec![s("layout"), s("--root"), s("--workspace"), ws.clone(), s(layout.as_str())],
            // horizontal|vertical only, so an accordion root keeps being an accordion (D18).
            Cmd::Layout { ws, axis } => {
                let l = if *axis == Axis::H { "horizontal" } else { "vertical" };
                vec![s("layout"), s("--root"), s("--workspace"), ws.clone(), s(l)]
            }
            // `workspace` is the only non-moving way to show a workspace; it always focuses (13).
            Cmd::Focus { ws } => vec![s("workspace"), s("--"), ws.clone()],
            Cmd::Float { id } => vec![s("layout"), s("floating"), s("--window-id"), id.to_string()],
            Cmd::Tile { id } => vec![s("layout"), s("tiling"), s("--window-id"), id.to_string()],
            Cmd::MoveWindow { id, dir } => {
                vec![s("move"), s("--window-id"), id.to_string(), s("--boundaries"), s("workspace"), s("--boundaries-action"), s("stop"), s(dir.as_str())]
            }
            Cmd::JoinWith { id, dir } => vec![s("join-with"), s("--window-id"), id.to_string(), s(dir.as_str())],
            Cmd::PushTemplate { ws, .. } => vec![s("set-workspace-template"), s("--workspace"), ws.clone(), s("--stdin")],
            Cmd::ApplyTemplate { ws } => vec![s("set-workspace-template"), s("--workspace"), ws.clone(), s("--apply")],
            Cmd::ReloadConfig => vec![s("reload-config"), s("--no-gui")],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    /// Toward the end of an `axis` container: right or down.
    pub fn pos(axis: Axis) -> Dir {
        if axis == Axis::H { Dir::Right } else { Dir::Down }
    }

    /// Toward the start of an `axis` container: left or up.
    pub fn neg(axis: Axis) -> Dir {
        if axis == Axis::H { Dir::Left } else { Dir::Up }
    }

    pub fn axis(self) -> Axis {
        if matches!(self, Dir::Left | Dir::Right) { Axis::H } else { Axis::V }
    }

    pub fn is_pos(self) -> bool {
        matches!(self, Dir::Right | Dir::Down)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Dir::Left => "left",
            Dir::Right => "right",
            Dir::Up => "up",
            Dir::Down => "down",
        }
    }
}

impl fmt::Display for Cmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "aerospace")?;
        for a in self.args() {
            if a.chars().any(|c| c.is_whitespace() || "'\"\\$()[]|*?".contains(c)) {
                write!(f, " '{}'", a.replace('\'', r"'\''"))?;
            } else {
                write!(f, " {a}")?;
            }
        }
        if let Cmd::PushTemplate { payload, .. } = self {
            write!(f, " (generation {})", payload.generation)?;
        }
        Ok(())
    }
}

/// `move-workspace-to-monitor` target (plan P-6): an anchored name regex when the name is
/// unique and not a positional " (n)" disambiguation, else the monitor-id of this pass.
pub fn monitor_target(ds: &[Display], id: u32) -> String {
    let Some(d) = ds.iter().find(|d| d.aero_id == id) else { return id.to_string() };
    // Some displays report no name at all (seen on a real HDMI panel), and `^$` is not a
    // monitor pattern worth betting a move on.
    if d.aero_name.trim().is_empty() {
        return id.to_string();
    }
    let unique = ds.iter().filter(|o| o.aero_name == d.aero_name).count() == 1;
    let suffixed = d
        .aero_name
        .strip_suffix(')')
        .and_then(|n| n.rsplit_once(" ("))
        .is_some_and(|(_, n)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    if unique && !suffixed { format!("^{}$", regex_escape(&d.aero_name)) } else { id.to_string() }
}

fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The fork's window events (I.fork.events). Every `window-moved` is an arrival on
/// `workspace` and, with `prev` set, a leave from it (V18). `window-detected` carries nothing
/// the worker reads: it only means AeroSpace registered a window, e.g. again after a wake.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "_event", rename_all = "kebab-case")]
pub enum WindowEvent {
    #[serde(rename_all = "camelCase")]
    WindowMoved {
        #[serde(rename = "windowId")]
        id: u32,
        workspace: String,
        #[serde(default)]
        prev_workspace: Option<String>,
        #[serde(rename = "appBundleId", default = "null_app")]
        app: String,
    },
    #[serde(rename_all = "camelCase")]
    WindowClosed {
        #[serde(rename = "windowId")]
        id: u32,
        workspace: String,
        #[serde(rename = "appBundleId", default = "null_app")]
        app: String,
    },
    WindowDetected {},
}

/// What `%{app-bundle-id}` prints for an app without one, so events and reads agree.
pub(crate) const NULL_APP: &str = "NULL-APP-BUNDLE-ID";

pub(crate) fn null_app() -> String {
    NULL_APP.into()
}

/// The window events in one line of `aerospace subscribe` output. The CLI prints each socket
/// read as it comes, so a line may hold several JSON objects; anything else is skipped.
pub fn parse_events(line: &str) -> Vec<WindowEvent> {
    serde_json::Deserializer::from_str(line)
        .into_iter::<serde_json::Value>()
        .map_while(Result::ok)
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect()
}

/// Output of a subscribe child: a line, or its end with exit code and stderr (the probe, V14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubLine {
    Line(String),
    Exit { code: Option<i32>, stderr: String },
}

/// A running subscribe child; dropping it kills the child without reporting an exit.
pub struct Subscription(Option<Box<dyn FnOnce() + Send>>);

impl Subscription {
    pub fn new(on_drop: impl FnOnce() + Send + 'static) -> Self {
        Subscription(Some(Box::new(on_drop)))
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

pub type Sink = Box<dyn FnMut(SubLine) + Send>;

pub trait Aero {
    fn monitors(&mut self) -> Result<Vec<AeroMonitor>>;
    fn windows(&mut self) -> Result<Snapshot>;
    fn workspaces(&mut self) -> Result<Vec<WorkspaceRow>>;
    /// Every window with app, title and layout: exclusive tiling's read, kept out of the
    /// pass snapshot so display passes never pay for titles.
    fn window_details(&mut self) -> Result<Vec<WinInfo>>;
    /// I.nat.probe: the fork's template store, or why there is none.
    fn templates(&mut self) -> crate::native::Probe;
    /// `Err` carries AeroSpace's stderr, e.g. a force-assignment refusal.
    fn run(&mut self, cmd: &Cmd) -> Result<(), String>;
    /// `aerospace subscribe window-moved window-closed window-detected`, its output fed to `sink` from a
    /// reader thread until the child ends.
    fn subscribe(&mut self, sink: Sink) -> Result<Subscription>;
    /// The template store's guard, when this `Aero` carries one (`native::Guarded`).
    fn guard(&mut self) -> Option<&mut crate::native::Guard> {
        None
    }
}

/// Spawns `aerospace` from PATH (the LaunchAgent sets PATH; see install.rs).
pub struct CliAero;

impl CliAero {
    fn json<T: DeserializeOwned>(&self, args: &[&str]) -> Result<T> {
        let out = aerospace(args)?;
        if !out.status.success() {
            bail!("aerospace {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        serde_json::from_slice(&out.stdout).with_context(|| format!("aerospace {}: unexpected output", args.join(" ")))
    }
}

impl Aero for CliAero {
    fn monitors(&mut self) -> Result<Vec<AeroMonitor>> {
        self.json(&["list-monitors", "--json", "--format", MONITOR_FORMAT])
    }
    fn windows(&mut self) -> Result<Snapshot> {
        Ok(Snapshot { windows: self.json(&["list-windows", "--all", "--json", "--format", WINDOW_FORMAT])? })
    }
    fn workspaces(&mut self) -> Result<Vec<WorkspaceRow>> {
        self.json(&["list-workspaces", "--all", "--json", "--format", WORKSPACE_FORMAT])
    }
    fn window_details(&mut self) -> Result<Vec<WinInfo>> {
        self.json(&["list-windows", "--all", "--json", "--format", DETAIL_FORMAT])
    }
    fn templates(&mut self) -> crate::native::Probe {
        match aerospace(&["list-workspace-templates", "--json"]) {
            Ok(out) => crate::native::classify(out.status.success(), &out.stdout, &String::from_utf8_lossy(&out.stderr)),
            Err(e) => crate::native::Probe::Unknown(format!("{e:#}")),
        }
    }
    fn run(&mut self, cmd: &Cmd) -> Result<(), String> {
        let stdin = match cmd {
            Cmd::PushTemplate { payload, .. } => Some(serde_json::to_vec(payload).map_err(|e| e.to_string())?),
            _ => None,
        };
        let out = aerospace_stdin(&cmd.args(), stdin).map_err(|e| format!("{e:#}"))?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { format!("exit {}", out.status) } else { err })
    }
    fn subscribe(&mut self, mut sink: Sink) -> Result<Subscription> {
        let mut child = Command::new("aerospace")
            .args(["subscribe", "window-moved", "window-closed", "window-detected"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("cannot spawn `aerospace subscribe` (is it on PATH?)")?;
        let stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");
        // Drained alongside stdout, so a chatty stderr can never stall the child.
        let errors = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let shared = Arc::new(Mutex::new(Some(child)));
        let reader = shared.clone();
        std::thread::spawn(move || {
            let (mut out, mut buf) = (BufReader::new(stdout), Vec::new());
            // Lossy: one bad byte must not end the reader while the child keeps running.
            while matches!(out.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
                sink(SubLine::Line(String::from_utf8_lossy(&buf).trim_end().to_string()));
                buf.clear();
            }
            // Taken by the Subscription's drop = killed on purpose: report nothing.
            let Some(mut c) = reader.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
            let _ = c.kill(); // no-op once it exited; after a read error it must not outlive us
            let code = c.wait().ok().and_then(|s| s.code());
            let stderr = errors.join().unwrap_or_default();
            sink(SubLine::Exit { code, stderr: stderr.trim().to_string() });
        });
        Ok(Subscription::new(move || {
            if let Some(mut c) = shared.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{FakeAero, builtin, desk3, len_landscape};

    #[test]
    fn bounded_output_kills_a_child_past_its_deadline() {
        let t = Instant::now();
        let e = bounded_output(Command::new("sleep").arg("10"), Duration::from_millis(200), None).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::TimedOut);
        assert!(t.elapsed() < Duration::from_secs(2), "returned at the deadline, not when the child ended");
        // A child that closes its pipes but keeps running is still bounded.
        let e = bounded_output(Command::new("sh").args(["-c", "exec >&- 2>&-; sleep 10"]), Duration::from_millis(200), None).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::TimedOut);
        assert!(t.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn bounded_output_returns_what_a_prompt_child_printed() {
        // 1 MiB on stdout: more than a pipe buffer, so an undrained pipe would stall the child.
        let script = "head -c 1048576 /dev/zero; echo oops >&2; exit 3";
        let out = bounded_output(Command::new("sh").args(["-c", script]), Duration::from_secs(5), None).unwrap();
        assert_eq!(out.stdout.len(), 1 << 20);
        assert_eq!(out.stderr, b"oops\n");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn bounded_output_pipes_stdin_to_the_child() {
        let out = bounded_output(&mut Command::new("cat"), Duration::from_secs(5), Some(b"{\"version\":1}".to_vec())).unwrap();
        assert_eq!(out.stdout, b"{\"version\":1}");
        // A child that never reads its stdin still answers.
        let out = bounded_output(Command::new("sh").args(["-c", "echo refused >&2; exit 1"]), Duration::from_secs(5), Some(vec![b'x'; 1 << 20])).unwrap();
        assert_eq!((out.status.code(), out.stderr.as_slice()), (Some(1), b"refused\n".as_slice()));
    }

    #[test]
    fn commands_render_as_copy_pasteable_lines() {
        let m = Cmd::Move { ws: "1".into(), monitor: 2, target: "^Built-in Retina Display$".into() };
        assert_eq!(m.to_string(), "aerospace move-workspace-to-monitor --workspace 1 -- '^Built-in Retina Display$'");
        assert_eq!(Cmd::Layout { ws: "1".into(), axis: Axis::V }.to_string(), "aerospace layout --root --workspace 1 vertical");
        assert_eq!(Cmd::Flatten { ws: "C".into() }.to_string(), "aerospace flatten-workspace-tree --workspace C");
        assert_eq!(Cmd::LayoutKind { ws: "2".into(), layout: Kind::Tiles }.to_string(), "aerospace layout --root --workspace 2 tiles");
        assert_eq!(Cmd::LayoutKind { ws: "2".into(), layout: Kind::Accordion }.to_string(), "aerospace layout --root --workspace 2 accordion");
        assert_eq!(Cmd::Focus { ws: "T".into() }.to_string(), "aerospace workspace -- T");
        assert_eq!(Cmd::Float { id: 5230 }.to_string(), "aerospace layout floating --window-id 5230");
        assert_eq!(Cmd::Tile { id: 4380 }.to_string(), "aerospace layout tiling --window-id 4380");
        assert_eq!(Cmd::ReloadConfig.to_string(), "aerospace reload-config --no-gui");
        // The argv T31 proved live (scripts/spike-workspace-template.py).
        assert_eq!(
            Cmd::MoveWindow { id: 44, dir: Dir::Right }.to_string(),
            "aerospace move --window-id 44 --boundaries workspace --boundaries-action stop right"
        );
        assert_eq!(Cmd::JoinWith { id: 49, dir: Dir::Up }.to_string(), "aerospace join-with --window-id 49 up");
        // I.nat.push, I.nat.apply: the payload goes to stdin; the line names its generation.
        let payload = crate::native::Payload { version: 1, server_instance: "S".into(), generation: 4, monitor: crate::native::Monitor::Any, root: None };
        assert_eq!(Cmd::PushTemplate { ws: "C".into(), payload }.to_string(), "aerospace set-workspace-template --workspace C --stdin (generation 4)");
        assert_eq!(Cmd::ApplyTemplate { ws: "C".into() }.to_string(), "aerospace set-workspace-template --workspace C --apply");
    }

    #[test]
    fn fake_float_and_tile_apply_by_window_id() {
        let mut f = FakeAero::new(&desk3(), &[("T", 2, true, 1, Axis::H)], "T");
        f.add_window("T", 7, "com.apple.Safari", "GitHub", false);
        f.run(&Cmd::Float { id: 7 }).unwrap();
        let d = f.window_details().unwrap();
        let w = d.iter().find(|w| w.id == 7).unwrap();
        assert!(w.floating() && !w.tiled());
        f.run(&Cmd::Tile { id: 7 }).unwrap();
        assert!(f.window_details().unwrap().iter().find(|w| w.id == 7).unwrap().tiled());
        assert!(f.run(&Cmd::Tile { id: 999 }).is_err());
    }

    #[test]
    fn subscribe_lines_parse_to_window_events() {
        let moved = r#"{"_event":"window-moved","appBundleId":"net.kovidgoyal.kitty","appName":"kitty","prevWorkspace":"1","windowId":4211,"workspace":"T"}"#;
        let first = r#"{"_event":"window-moved","appName":"kitty","appBundleId":"net.kovidgoyal.kitty","windowId":4380,"workspace":"T"}"#;
        let closed = r#"{"_event":"window-closed","appBundleId":"com.apple.Safari","windowId":5012,"workspace":"T"}"#;
        assert_eq!(
            parse_events(moved),
            [WindowEvent::WindowMoved { id: 4211, workspace: "T".into(), prev_workspace: Some("1".into()), app: "net.kovidgoyal.kitty".into() }]
        );
        assert_eq!(parse_events(first)[0], WindowEvent::WindowMoved { id: 4380, workspace: "T".into(), prev_workspace: None, app: "net.kovidgoyal.kitty".into() });
        assert_eq!(parse_events(closed), [WindowEvent::WindowClosed { id: 5012, workspace: "T".into(), app: "com.apple.Safari".into() }]);
        // Two reads coalesced on one line; other events and junk are skipped.
        assert_eq!(parse_events(&format!("{moved}{closed}")).len(), 2);
        assert_eq!(parse_events(r#"{"_event":"window-detected","windowId":1,"workspace":"T"}"#), [WindowEvent::WindowDetected {}]);
        assert!(parse_events(r#"{"_event":"focus-changed","windowId":1,"workspace":"T"}"#).is_empty());
        assert!(parse_events("ERROR: Unknown event 'window-moved'").is_empty());
        assert!(parse_events("").is_empty());
        // An app without a bundle id reads as list-windows prints it.
        let bare = r#"{"_event":"window-closed","windowId":9,"workspace":"T"}"#;
        assert_eq!(parse_events(bare), [WindowEvent::WindowClosed { id: 9, workspace: "T".into(), app: "NULL-APP-BUNDLE-ID".into() }]);
    }

    #[test]
    fn monitor_target_prefers_a_unique_unsuffixed_name() {
        let ds = desk3();
        assert_eq!(monitor_target(&ds, 2), "^Built-in Retina Display$");
        assert_eq!(monitor_target(&ds, 1), "1"); // "LEN T23i-10 (2)" is positional
        let mut lone = len_landscape(2);
        lone.aero_name = "LEN T23i-10".into();
        assert_eq!(monitor_target(&[builtin(1), lone], 2), "^LEN T23i-10$");
        // A nameless display (real: an HDMI panel with no EDID name) must go by id.
        let mut nameless = len_landscape(3);
        nameless.aero_name = String::new();
        assert_eq!(monitor_target(&[builtin(1), nameless], 3), "3");
    }

    #[test]
    fn fake_move_changes_visibility_on_both_monitors() {
        let ds = desk3();
        let mut f = FakeAero::new(&ds, &[("1", 2, true, 1, Axis::H), ("T", 2, false, 1, Axis::H), ("2", 3, true, 1, Axis::H)], "1");
        f.run(&Cmd::Move { ws: "1".into(), monitor: 3, target: "3".into() }).unwrap();
        assert_eq!(f.ws("1").monitor, 3);
        assert!(f.ws("1").visible && !f.ws("2").visible);
        assert!(f.ws("T").visible, "source monitor gets a stub");
        f.refuse.insert("T".into());
        assert!(f.run(&Cmd::Move { ws: "T".into(), monitor: 1, target: "1".into() }).is_err());
    }
}
