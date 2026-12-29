# SPEC: exclusive tiling

Source of truth distilled 2026-09-29 from `.scratch/exclusive-tiling/map.md` + tickets 00–12, `docs/adr/0001-*`,
`CONTEXT.md` (glossary: Exclusive tiling, Tiling allowlist, Tile limit, Else-action, Rule-floated window, Pin).
Two repos: daemon = this repo (Rust). fork = `~/Projects/Opensources/AeroSpace` branch `local-use` (Swift).

## §G goal

On named workspaces, only windows the rule's tiling allowlist admits (within tile limits) tile; every other window
arriving tiled gets else-action (float). Motivating case: kitty only tiled app on `T`.

## §C constraints

- C1 Hybrid (ADR 0001): fork adds `window-moved` + `window-closed` to `subscribe`; daemon owns rule, config (tool
  TOML), rule-floated memory, surfaces. Exclusive tiling never writes `aerospace.toml` (V19). A `[gaps]` block may
  rewrite `gaps.outer.top` only (V23). Permanent fork delta.
- C2 Never poll (README promise). No periodic sweep, no open-ended timer.
- C3 Without events → rule inert + warn. No lazy fallback, no config-load refusal.
- C4 One serial worker (`src/worker.rs`); `aero.rs` only door to AeroSpace (CLI subprocess).
- C5 Rule never fights user: acts on arrival only; manual tile/float respected; only undoes own floats.
- C6 `on-window-detected` always wins: arrival signal emitted after its callbacks.
- C7 v1 else-action set = `float` only.
- C8 Uninstall reverses only what install added; runtime effects stay.
- C9 Repo public; fork events published as own branch on `noomz/AeroSpace` (e.g. `feat/window-events`).
- C10 Out of scope: general per-app layout rules; upstreaming events.

## §I interfaces

- I.cfg — tool TOML:
  ```toml
  [[exclusive-tiling]]
  workspaces = ["T"]
  else-action = "float"        # optional, default; other value = load error listing valid set
  tiling-allowlist = [
    { app = "net.kovidgoyal.kitty", title = "Settings", max-tiled = 0 },
    { app = "net.kovidgoyal.kitty", max-tiled = 1 },
  ]
  ```
  Also `[[profile.exclusive-tiling]]`. kebab-case, `deny_unknown_fields`. Entry = `app` (exact bundle id, required),
  `title?` (regex, case-insensitive, unanchored; `regex` crate), `max-tiled?` (absent = unlimited, 0 = carve-out).
- I.fork.events — `subscribe` gains:
  `window-moved {windowId, workspace, prevWorkspace?, appBundleId, appName}` (`prevWorkspace` absent = first
  appearance, after callbacks); `window-closed {windowId, workspace, appBundleId}`. Both in `subscribe --all`. No title.
- I.aero — new daemon commands: `layout floating --window-id N`, `layout tiling --window-id N`;
  reads `list-windows ... --format` incl. `%{window-layout}` (`floating` when floating), `%{app-bundle-id}`,
  `%{window-title}`. Child process: `aerospace subscribe window-moved window-closed`.
- I.state — `state.json` gains: rule-floated set keyed (window id, bundle id) per workspace; per-workspace
  fingerprint of last converged effective rule. Existing `pins`, `lock` untouched.
- I.cli.explain — new `exclusive-tiling:` section (human + `--json`):
  ```
  exclusive-tiling:
    T   else-action float        [top-level #1]
        tiling-allowlist         [profile desk3 #1]
          1 net.kovidgoyal.kitty  title~"Settings"  max-tiled 0
          2 net.kovidgoyal.kitty                    max-tiled 1  (1/1 tiled)
        converge: up to date
        windows:
          4211 kitty   "noomz: ~"      tiled     entry 2 (1/1)
          4380 kitty   "noomz: htop"   floating  rule-floated: entry 2 full
          5012 Safari  "GitHub"        floating  rule-floated: not allowlisted
          5120 Preview "x.pdf"         floating  yours (rule ignores)
          5230 Finder  "Downloads"     tiled     tiled by you, not allowlisted
  ```
  `converge:` ∈ `up to date` | `pending: first run` | `pending: rule changed: <fields>` |
  `pending: rule removed, re-tiles N`. Verdicts (closed set): `entry N (k/limit)`; `rule-floated: not allowlisted |
  entry N full | entry N carve-out`; `yours (rule ignores)`; `tiled by you, not allowlisted | over entry N limit`.
  Inert → section still renders, header carries inert reason. `explain --config F` compares F's rule vs record.
- I.cli.dryrun — `reconcile --dry-run` adds block between placement table and commands:
  ```
  exclusive-tiling converge:
    T    rule changed: tiling-allowlist (profile desk3 #1)
  commands:
    move-workspace-to-monitor --workspace T -- 2
    layout floating --window-id 5230
    layout tiling --window-id 4380
    layout --root --workspace T horizontal
  ```
- I.cli.status — one line, from memory, omitted when no rule: `exclusive tiling: live|inert|observe; rule-floated T:2`.
  Inert → pending warning (exit 4) with child exit code + stderr + hint "exclusive tiling needs an AeroSpace with
  window-moved/window-closed (restart AeroSpace after installing)".
- I.cli.install — no new step. With rule configured, `reconcile` step confirm detail adds "and floats windows your
  exclusive-tiling rules don't admit"; after pass prints status line (+ hint if inert). Inert warns, never fails.
- I.docs — README Requirements links fork events branch, notes stock = inert + warn, restart AeroSpace after install;
  rollback notes rule-floated windows + `state.json` stay. Example config gains commented kitty-on-T block.

## §V invariants

- V1 Rule acts only on windows arriving **tiled**. Arriving floating (dialog, sticky, `on-window-detected` float, user
  float) → untouched, never rule-floated, even if allowlisted.
- V2 Arrival verdict: first matching entry governs. No match → else-action. Match with limit full (incl. 0) →
  else-action. Match with room → nothing. Both else-action cases → rule-floated.
- V3 Tile limit counts entry's windows tiled on workspace **now**, whoever tiled them, by current title (first entry
  each matches now). Manual tiling over limit respected. No promotion when slot frees.
- V4 Titles read at decision time (arrival, converge); title change alone triggers nothing.
- V5 Leave of rule-floated window: destination decides. Dest not exclusive → re-tile. Dest exclusive + admitted with
  room → re-tile. Dest exclusive + not admitted or limit full → stays floating, becomes rule-floated on dest.
  Non-rule-floated windows untouched on leave.
- V6 User-tiled rule-floated window: noticed lazily; at leave already tiled → entry dropped. Tiled then re-floated by
  user before leave → still rule-floated (accepted).
- V7 Converge only on: first run (no record), rule edit/profile switch changing effective rule, rule removal.
  Never on plain daemon restart; an AeroSpace restart drops every record (V67). Converge = every window on workspace treated as arrival; more candidates than
  limit → lowest window id keeps slot. Edit → rule-floated now admitted re-tile; tiled now disallowed float (incl.
  hand-tiled). Removal → rule-floated re-tile, record dropped.
- V8 Rule record (fingerprint of last converged effective rule per workspace) persisted in `state.json`; updated only
  after that workspace's converge completes. Startup/pass: missing → converge; equal → nothing; differs → converge;
  record w/o rule → re-tile + drop.
- V9 Rule-floated memory persisted keyed (window id, bundle id). Load/reconnect drops entries whose window gone or bundle
  id differs (recycled `CGWindowID`). `window-closed` prunes eagerly.
- V10 Pass order in `run_pass`: placement → converge → flatten + layout → diff. Abort flag checked before each converge
  cmd. Diff never checks rule. Failed converge cmd = pass error (existing one-repass budget).
- V11 Pin ⟂ rule: pin skips layout only; arrivals + converge run on pinned workspaces.
- V12 Window events = own `Msg::Window`, handled at next `recv`: no debounce, never arms/extends `Pending`, never sets
  abort. Mid-pass events queue, run after. Decision resolves effective rule vs last gated display set (stale profile
  healed by V7).
- V13 Display passes never change float state or membership (fork fact: `move-workspace-to-monitor`,
  `layout --root`, `flatten-workspace-tree`, normalization, monitor disconnect) → emit no `window-moved`.
- V14 Subscribe child runs only while ≥1 rule configured; killed when last removed. Child exit = probe → inert +
  warning. Retry 1s/5s/30s via worker `recv_timeout`, then respawn only on `AeroSocket(true)`, config reload, unlock,
  Startup, explicit `reconcile`. Each (re)connect: one `list-windows --all`, reconcile memory only (prune; apply missed
  leave per V5); no arrivals.
- V15 `--observe`: subscribes, runs rule, logs would-be `layout floating|tiling --window-id`; memory + record
  in-process only, never written to `state.json`.
- V16 Config: per workspace per field, last block setting it wins (top-level file order, then active profile);
  `tiling-allowlist` replaced whole. Rule identity = workspace name. No off switch. Load errors: empty `workspaces`;
  bad `else-action`; entry w/o `app`; invalid `title` regex; negative `max-tiled`; workspace whose effective rule lacks
  `tiling-allowlist` (checked top-level alone + under each profile). `tiling-allowlist = []` valid.
- V17 Fork diff: snapshot `[windowId: (workspace, appBundleId, appName)]` diffed at end of `refreshModel_nonCancellable`
  and heavy refresh session (after callbacks + `normalizeLayoutReason`). Within-workspace rebinds invisible. Frozen
  while `isScreenLocked` (no burst after unlock). No `window-moved` while `isSticky` (entry updates silently);
  `window-closed` still fires. First diff after AeroSpace start seeds silently.
- V18 Daemon ignores `window-detected` for the rule; every `window-moved` = arrival on `workspace` + leave from
  `prevWorkspace` when set.
- V19 Uninstall leaves rule-floated windows + `state.json` untouched. `aerospace.toml` is never changed for exclusive
  tiling. Top gap (V23) is the only runtime writer, and it writes `gaps.outer.top` only.
- V20 Removal converge (record w/o rule) needs no events: runs every pass whether rule live or inert, incl. pass right
  after last rule removed + child killed. Live gate (C3) applies only to converge of configured rules.
- V21 Fork diff frozen from lock until end of first heavy refresh session after unlock (windows GC'd behind lock
  re-register only there). No `refreshModel` diff in between emits.
- V22 Arrival order wins: arrival (and leave dest check) counts only tiled windows daemon already knew on that
  workspace (seen at connect resync or via earlier handled event). Burst: later, not-yet-judged arrival never takes
  earlier arrival's slot. Known map in-process, rebuilt each (re)connect.
- V37 Draw waits for the verdict. A refresh that has `window-moved` asks the daemon `pre-layout` (census + moved
  ids) and applies returned `layout floating|tiling` in the tree before it draws, then broadcasts. No daemon, no
  answer in 100ms, or `--observe` → broadcast and draw as before. Handler never calls `aerospace` (caller is inside
  the refresh; that call deadlocks). A float handed out is recorded at once (a late answer still leaves a tiled window, and its
  event floats it as usual); every other memory or known-map change waits for the window's own `window-moved`, which
  sees whether the answer landed (a landed retile leaves a tiled window: the leave drops the record, no command). Census
  windows outside the batch count only when known there (V22). No subscription → no answers (C3). A moved id already known where the
  census puts it was judged by its event first: skipped (stale request). Census `""` app = NULL-APP-BUNDLE-ID. See B7.
- V67 AeroSpace server run (amends V7, as V51 does for templates). AeroSpace keeps no float state: a new server run
  re-tiles every rule float, and its first diff seeds silently (V17). On `AeroSocket(true)` after down (incl. a
  replaced socket, V55) the daemon drops every rule record + all rule-floated memory and saves; the next full pass
  converges each ruled workspace as first run (lowest id keeps slot, every other tiled window floats, incl.
  hand-tiled). Daemon restart alone and subscribe-only reconnect keep both (V7, V14). See B12.

## §T tasks

id|status|task|cites
-|-|-|-
T1|x|fork: snapshot diff as pure fn `(old,new,isLocked,sticky,isFirstDiff)->[ServerEvent]` + unit tests (first appearance, move, close, silent rebind, lock freeze, sticky, startup seed)|V17,I.fork.events
T2|x|fork: wire diff at end of `refreshModel_nonCancellable` + heavy session; `ServerEventType` cases, factories, `subscriptions.swift` arms, docs/grammar; `SubscribeCmdArgsTest` + `ClientServerTest`; `./test.sh` green|V17,I.fork.events
T3|x|fork: push `feat/window-events` to `noomz/AeroSpace`; rebuild + `aerospace-release-install` into local-use; restart AeroSpace|C9
T4|x|daemon config: `[[exclusive-tiling]]` + profile variant, entry parse, `regex` dep, cascade resolve w/ per-field source, load errors|V16,I.cfg
T5|x|daemon state: rule-floated set + rule record in `state.json` (serde default), load pruning|V8,V9,I.state
T6|x|testutil: `FakeAero` windows gain `{app,title,floating}`; `Cmd` float/tile `--window-id` recorded + applied; `CliAero` list-windows fields|I.aero
T7|x|rule core: pure arrival verdict, limit count, leave decision, converge plan (lowest id) + tests for arrival matrix, first match, carve-out, limit/no promotion, leave|V1,V2,V3,V4,V5,V6,V7
T8|x|subscribe child + reader thread → `Msg::Window`; line parser tests; lifecycle (rule-gated spawn/kill, retry deadlines via `tick(later())`, respawn triggers, reconnect resync) + inert warning|V12,V14,V18,C3
T9|x|worker: handle `Msg::Window` immediately (arrival/leave/close prune, memory save) + worker tests|V12,V9,V5
T10|x|pass: converge step between placement and layout; record compare/update; abort check; pinned ws included; tests (first run, edit, profile switch, removal, abort redo, order, startup record cases)|V7,V8,V10,V11
T11|x|observe mode: log would-be cmds, in-process memory/record + test|V15
T12|x|surfaces: explain section + verdicts (one list-windows read), dry-run converge block, status line, `--json` views + render tests|I.cli.explain,I.cli.dryrun,I.cli.status
T13|x|install: reconcile step detail + status line/hint; inert never fails|I.cli.install,V19
T14|x|docs: README requirements/rollback/commands, example config kitty-on-T block|I.docs
T15|x|e2e script (manual run, not CI): scratch ws `X`, TextEdit `max-tiled = 1`, `open -a`, `move-node-to-workspace --window-id`, assert `%{window-layout}` + `subscribe --all` log; covers arrival, limit, leave re-tile, close prune, unfocused move|V1,V3,V5,V9
T16|x|runnable checklist (style `docs/cutover.md`): mouse drag, lock/unlock no burst, AeroSpace restart silent seed, stock client inert warning, kitty-on-T real use; logs under `.scratch/`|V17,C3
T17|x|acceptance gate before live deploy: `cargo test`, fork `./test.sh`, T15 passes, T16 fully ticked|T1-T16,T18,T19,T20
T18|x|daemon: removal converge runs while inert / after child kill; worker test (remove last rule → rule-floated re-tile, record dropped)|V20,V7,V14
T19|x|fork: freeze diff until first heavy session after unlock; pure freeze-state fn + unit tests|V21,V17
T20|x|daemon: known-placement map (resync + events), arrival/leave judged vs known windows; burst worker test; e2e waits for daemon before slot check|V22,V3
T55|x|worker: `AeroSocket(true)` edge drops tiling records + memory; tests: restart re-floats T's non-kitty, kitty keeps slot; subscribe reconnect converges nothing|V67,V7

## §B bugs

id|date|cause|fix
-|-|-|-
B1|2026-09-30|last rule removed → child killed (V14) → pass inert (C3) → removal converge skipped; rule-floated stay floating, record kept forever|V20
B2|2026-09-30|V17 unfroze at unlock; windows GC'd behind lock return only in first heavy session after; light-session diff between = closed+arrival burst|V21
B3|2026-09-30|burst: 2 windows of limited entry land before first event handled; V3 count-now sees unjudged later one → first arrival floats itself, later keeps slot (T9 misfiled as test bug)|V22
B7|2026-11-11|window-moved broadcast, then layout draws the arrival tiled (siblings shrink), then daemon `layout floating`|V37
B12|2026-12-14|AeroSpace restart (2026-12-12 12:59Z): server came back with every window tiled, wezterm on T in accordion beside kitty; fork seeds silently (V17), resync judges no arrivals (V14), record equal → no converge (V7). User decision: re-converge on restart; a state-keeping AeroSpace restart is the lasting fix (follow-up)|V67

# SPEC: top gap

Shipped 2026-10-30 in `8606d4a`, `037e47b` (0.3.0), `e5abd4c`. Ids continue the exclusive-tiling spec (last used V22, T20, B3).

## §G goal

When the tool config has a `[gaps]` block, this tool owns AeroSpace's `gaps.outer.top` and takes the measured notch back off it. The same configured number then means the same clearance on a notched panel and on one whose visible area starts at the physical top. No `[gaps]` block: that key is never touched.

## §C constraints

- C11 AeroSpace lays out inside `visibleFrame` and adds `outer.top` on top of it (`visibleRectPaddedByOuterGaps`). A notched panel already lost that height from `visibleFrame`, so an uncompensated gap sits notch-height lower there.
- C12 Only `gaps.outer.top` is written. `inner.*` and `outer.left` / `right` / `bottom` stay the user's. Install's edit of `aerospace.toml` is unchanged (persistent workspaces, force-assignment, reconcile poke). Uninstall does not revert a gap write.
- C13 The notch is measured from AppKit, never from a name or from `builtin`. A plain menu bar compensates nothing.
- C14 Rewrite is format-preserving. Refuse, and write nothing, when the file does not round-trip, when `gaps` or `gaps.outer` is not a table, or when the edit does not read back as the wanted value.
- C15 A steady state writes nothing and does not run `reload-config`.
- C16 Comments riding on the `outer.top` key survive the rewrite.
- C17 Patterns go out as `monitor.<id>`, AeroSpace's 1-based `%{monitor-id}`. A monitor name may be empty or a positional `" (n)"`.
- C18 Gap problems warn as `Class::World`, not `Class::Pass`. `after_pass` clears `Class::Pass` at the end of a clean pass, which would hide a warning raised mid-pass from `status`.

## §I interfaces

- I.gaps.cfg — tool TOML, top-level only (`[[profile]]` has no gaps field; `deny_unknown_fields` rejects one):
  ```toml
  [gaps]
  top-default = 1                 # required; every monitor no [[gaps.top]] names
  notch-compensation = true       # optional, default true
  add-menu-bar-height-when-single-monitor = false # optional, default false
  [[gaps.top]]
  monitor = { main = true }       # Pred; `nth` is a load error, same as [[layout]]
  value = 42                      # first match wins, file order; else top-default
  ```
- I.gaps.aero — the line written into AeroSpace's config. Bare int when every attached monitor resolves to the same number. Otherwise `[{ monitor.<id> = <n> }, …, <default>]`, the shape `parseDynamicValue` accepts (at least one pattern, plain int last). On change: write, then `aerospace reload-config --no-gui`.
- I.gaps.state — `state.json` `gap_written`: the `TopValue` this tool last recorded as wanted (`None` / absent when no `[gaps]` block). `serde` default, so an older file still loads.
- I.gaps.cli — `monitors` appends `notch Npt` when the measured notch is > 0. `explain` prints the wanted line and the arithmetic, or `gaps: not managed (no [gaps] block): outer.top is left alone`. `reconcile --dry-run` JSON gains `gaps` (the per-monitor decisions). `--observe` logs the would-be line and does not write the file or reload.

## §V invariants

- V23 Ownership. Resolved gaps is one `GapDecision` per attached display when `[gaps]` is present, empty otherwise. Empty → `desired` is `None` → the pass returns before opening AeroSpace's config. No read, no write, no reload, `gap_written` stays unset.
- V24 Per monitor, in `aero_id` order. First matching `[[gaps.top]]`, else `top-default`. Notch subtracted only when `notch-compensation` is on. Add AppKit `NSMenu.menuBarHeight` only when `add-menu-bar-height-when-single-monitor` is on and the joined set has exactly one main display: `(base as f64 - notch + menu_bar_add).round().max(0) as u32`. The daemon checks for height changes every 10 seconds while enabled; a changed height arms a verify pass.
- V25 Notch. `auxiliaryTopLeftArea` and `auxiliaryTopRightArea` are the menu-bar strips beside it. Height is `min(left height, right height)`. Result is `0` when that height is ≤ 0, or when `frame.width - (left width + right width) ≤ 1` (the strips meet: a plain menu bar, or no aux area). Otherwise `min(height, top_inset)`, where `top_inset` is what `visibleFrame` keeps off the top of `frame`. A notch AppKit does not carve out of `visibleFrame` compensates nothing, so a gap is never reduced for height it did not double-count.
- V26 Encoding. Default is the value the most monitors share. A tie goes to the value held by the highest monitor id, so the line is the same every pass. Patterns are the monitors whose result differs, in monitor-id order. No patterns → a bare int.
- V27 Read-back. `current` is `Some` only for a non-negative int, or an array of length ≥ 2 whose last item is a non-negative int and whose earlier items are each a one-key inline table `monitor.<id ≥ 1> = <non-negative int>`. A name or `main` pattern, a negative, a one-element array, or a non-int is `None`: foreign, and the point of a takeover. Invalid TOML is an error and the file is left alone.
- V28 Edit. If the parsed value already equals the wanted value, `changed` is false and the original text is returned, round-trip check skipped. Otherwise `DocumentMut::to_string()` must equal the file bytes; if not, refuse. The wanted expression is rendered in a scratch document first. `gaps` and `gaps.outer` are created as tables when absent. An inline `gaps` or `gaps.outer` refuses (`is not a table`). The `top` key's decor is captured before the insert — leaf decor when its prefix is set, otherwise dotted decor — and put back on the new key. The new text is parsed again and must equal the wanted value; any other result refuses. The caller's file is written only after `plan` returns `changed`.
- V29 Apply, on every gated pass, before any window read (an empty read at wake must not skip the gap). Failures warn `Class::World` / `gaps` and return: cannot locate the config, cannot read it, `plan` refused, cannot write, reload failed after a write that did land. When `gap_written` is `Some` and the on-disk value differs, warn `Class::World` / `gaps-writer` (`outer.top in <path> is <now>, not the <prev> this tool wrote: another writer owns that line`) and still take the line back. `now` is the on-disk TOML, or `a shape this tool does not write`.
- V30 Record. When `gap_written` differs from the wanted value it is set and `save_state` runs before the write. That includes observe, and it includes a write that then fails. See B5.
- V31 Steady state. A later pass whose wanted value parses back as already on disk does not write and does not reload.
- V32 Comments. The decor restore keeps a commented-out alternative on the line above `outer.top`, and leaves neighbouring keys (`inner.horizontal`, `outer.right`, the file header) as they were. A dotted `gaps.outer.top` is rewritten so the file contains one `top` definition, not two.
- V33 Surfaces. `monitors` prints `notch Npt` only when notch > 0. `explain` prints `gaps: outer.top = <toml>` and one row per monitor: id, name, base, source (`gaps.top[i]` or `top-default`), `notch -N` when a notch was subtracted, `menu bar +N` when added, and the value AeroSpace is told. No block prints the not-managed line. Dry-run JSON includes `gaps`.
- V34 Observe. The AeroSpace file is not written and `reload-config` is not run. The would-be line is logged. `save_state` in observe puts exclusive-tiling memory back to what was on disk and writes the rest of `Persisted`, including `gap_written` (B5).
- V35 Load. `[gaps]` requires `top-default`. `notch-compensation` defaults true. `add-menu-bar-height-when-single-monitor` defaults false. Unknown keys (`notch = 32`) are a load error. `nth` on `[[gaps.top]].monitor` is a load error. The commented example block parses when the `# ` prefixes are stripped.
- V36 Deadline. Every one-shot `aerospace` call (reads, commands, `reload-config`) goes through `aero::aerospace`, bounded by `CALL_DEADLINE` (5s). Past it the child is killed and reaped, and the call fails like any other read or command error: the gate retries after the debounce, verify and resync log, a pass records the error, the backstop still fires. `subscribe` is not bounded; its exit already respawns (V14). See B6.
- V86 Parking displays. With `hide-windows-in-virtual-display = true` AeroSpace keeps up to two displays of its own (1x, 2x) that `list-monitors` leaves out and `NSScreen.screens` holds. They have vendor `0xA3A0` ∧ model `1` (AeroSpace's `isParkingDisplay`). A screen with those ids is one iff no monitor names it: AeroSpace leaves out only the displays its own server made and lists any other (`managedScreens`), e.g. its `vdisplay.m` test display. Never by name. `world::join` compares the monitor count with the screens that are not parking displays; ! looks each monitor up in the unfiltered list, because `%{monitor-appkit-nsscreen-screens-id}` counts parking displays too. The menu bar height poll (V24) finds the monitor by `cg_id`, whatever else is attached. See B20.

## §T tasks

id|status|task|cites
-|-|-|-
T21|x|config: `[gaps]` / `[[gaps.top]]`, `notch-compensation` default, `nth` rejected, example block round-trip|V35,I.gaps.cfg
T22|x|notch: AppKit aux strips + `top_inset` clamp; fixture built-in 32pt; plain menu bar and uncarved notch are 0|V25,C13
T23|x|`desired` / `current` / `plan`: bare int, exception array, tie-break, foreign takeover, steady state, dotted key, inline table refused, decor kept|V26,V27,V28,V31,V32,C14,C16
T24|x|worker: compensate once then go quiet; another writer warned and taken back; no block never touches the file; observe does not write the file; `Class::World`|V23,V29,V31,V34,C15,C18
T25|x|`explain` arithmetic + not-managed line; `monitors` prints `notch Npt`|V33,I.gaps.cli
T26|x|`state.json` `gap_written`, serde default|V30,I.gaps.state
T27|x|README "Top gap and the notch"; example config commented block; version 0.3.0|I.gaps.cfg,C11
T28|x|live check recorded in `8606d4a`: built-in 42 → 10 (42 − 32); docked MateView keeps 42; no-bar default 1 clamps to 0. `e5abd4c`: commented alternative survived two forced writes|V25,V32,C16
T29|x|optional single-monitor menu bar height; automatic refresh; explain and tests|V24,V33,V35,I.gaps.cfg
T30|x|`aero::aerospace` deadline + kill; `bounded_output` tests: sleeping child, pipes closed but running, 1 MiB stdout drained|V36
T80|x|`world::join` leaves parking displays out of the count; menu bar poll finds its monitor by `cg_id`; tests: one after, one before a monitor, two, real mismatch, a listed monitor with the same ids, height change with one attached|V86,V24

## §B bugs

id|date|cause|fix
-|-|-|-
B4|2026-10-30|toml_edit hangs comment lines on the key decor; replacing `outer.top` dropped `#outer.top = [{ monitor.main = 50 }, 10]` from the live config|V32
B5|2026-10-30|`gap_written` is saved before a successful write, and observe's `save_state` persists it (only exclusive-tiling memory is substituted back). A later live pass then warns `gaps-writer` even though this tool never wrote the file, or the write failed|open
B6|2026-11-03|AeroSpace restart: resync's `list-windows --all` reached the dying server and was never answered; `Command::output` had no deadline, so the worker blocked and `reconcile` / `status` hung behind it until `launchctl bootout` (issue #1)|V36
B20|2026-12-29|AeroSpace `hide-windows-in-virtual-display`: `list-monitors` 2, AppKit 3 (`AeroSpace Parking`) → `join` count check failed at every gate → no pass, `monitors` and `reconcile --dry-run` error (issue #22). Same cause: the menu bar poll required exactly one screen|V86

# SPEC: workspace template

Drafted 2026-11-12. Not built. Ids continue the specs above (last used C18, V37, T30, B7).
Terms (add to `CONTEXT.md`, T40): **Workspace template** = a per-workspace rule that names the tiling tree to
build. **Slot** = one leaf of that tree; it names an app, optionally narrowed by title. **Rest windows** = tiled
windows on the workspace that no slot matches. **Rebuild** = flatten the workspace, then build the tree again.

## §G goal

A workspace template rebuilds a nested tiling tree from config, so a hand-made layout comes back by itself.
Motivating case: `C` on the built-in display = `h[ LINE, v[ IGCL, Messenger ] ]`. Today a `[[layout]]` rule sets
the root only, and a pin only protects what was arranged by hand.

## §C constraints

- C19 Stock commands only: `flatten-workspace-tree --workspace`, `move --window-id`, `join-with --window-id`,
  `layout --root --workspace`. No new fork delta: T31 passed, so C19 holds. Read from fork source 2026-11-12,
  confirmed live by T31 the same day: `join-with` wraps the window and its neighbour in a new tiles container of the
  opposite orientation; `move` toward a window sibling swaps; `move` toward a container sibling enters it next
  to that container's most recent child; every command resolves `--window-id` / `--workspace` without focus.
- C20 The daemon cannot read a tree. `list-windows` gives each window's parent layout only and sorts by app
  name, then title; flatten keeps depth-first order, but nothing reports it. So a template never
  reads the live order. It rebuilds on triggers (V40) and trusts its record (V41) for order. Amended
  2026-11-15 (B10): the parent layout per window (`%{window-layout}`, already in `DETAIL_FORMAT`) is readable,
  so a pass compares it with the wanted tree (V56). That check finds regrouping, not reordering.
- C21 Template owns the tree (amended 2026-11-15, B10; was "never fights the user"). A hand-made change stays
  until the next pass or verify. A change that regroups windows (V56 drift) is then rebuilt. A pure reorder
  within the same groups is not seen and stays. A trigger rebuilds the whole workspace and overwrites it.
  Pin is the opt-out (V46).
- C22 Nesting alternates. A nested container always has the orientation opposite to its parent, because
  `join-with` builds nothing else. Config cannot ask for `h` inside `h`.
- C23 Tiled windows only. A floating window is never moved, tiled or counted. Exclusive tiling decides float
  state first (V45).
- C24 Never poll (C2). Arrival triggers need the fork's `window-moved` (I.fork.events). Without events, arrival
  triggers are inert and `status` warns; pass triggers and `arrange` still work. The subscribe child runs for
  a template alone (V53).
- C25 Out of scope v1: container sizes and weights (a rebuild resets them); accordion inside the tree; a slot
  that places rest windows; capturing a live tree into config (C20); a per-slot window limit; matching by
  anything but app + title.

## §I interfaces

- I.tpl.cfg — tool TOML:
  ```toml
  [[workspace-template]]
  workspaces = ["C"]
  when = { builtin = true }       # optional monitor Pred; absent = every monitor; `nth` is a load error
  root = "h"                      # required: "h" | "v"
  tree = [                        # required; item = slot table, or array = container (opposite orientation)
    { app = "jp.naver.line.mac" },
    [ { app = "com.igcl.app" },
      { app = "com.google.Chrome.app.bbdeiblfgdokhlblpgeaokenkfknecgl" } ],
  ]
  ```
  Also `[[profile.workspace-template]]`. kebab-case, `deny_unknown_fields`. Slot = `app` (exact bundle id,
  required), `title?` (regex, case-insensitive, unanchored: same as a `tiling-allowlist` entry, no `max-tiled`).
- I.tpl.aero — new daemon commands: `move --window-id N --boundaries workspace --boundaries-action stop <dir>`,
  `join-with --window-id N <dir>`. Reused: `Cmd::Flatten`, `Cmd::Layout`, `Cmd::LayoutKind` (root → tiles).
  Read: one `list-windows --workspace W --format` with id, bundle id, title, `%{window-layout}`.
- I.tpl.state — `state.json` gains per-workspace template record: fingerprint of the effective template + one
  window-id list per slot path (empty slots kept) + the rest list (V41). `serde` default.
- I.tpl.cli.arrange — `aerospace-responsive arrange [ws]` (default: focused workspace). Rebuilds now, even when
  the record is equal. No template for `ws` on its monitor → error, exit non-zero, names why (`no template` |
  `when does not match <monitor>`). Pinned → error `C is pinned; unpin it first`. `--dry-run` prints commands.
- I.tpl.cli.explain — new `workspace-template:` section (human + `--json`):
  ```
  workspace-template:
    C   root h   when builtin        [top-level #1]   on Built-in Retina Display: applies
        record: up to date
        tree:
          1 jp.naver.line.mac                 44 LINE
          2 v
            2.1 com.igcl.app                  10 IGCL
            2.2 com.google.Chrome.app.bbde…   49 Messenger
        rest: none
  ```
  `record:` ∈ `up to date` | `pending: first run` | `pending: template changed` | `pending: windows changed` |
  `pending: tree drifted (<app>: <want> wanted, <have> live)` | `not applied: when does not match <monitor>` |
  `not applied: pinned`. Empty slot prints `(no window)`. Amended 2026-11-15 (V56, T44): `record:` is what a pass
  would do, one owner (`template::judge`) for pass and explain, so a stuck record (V56 no loop) reads `up to date`;
  the stuck warning is its signal. Drift names the first drifted window, depth-first (`IGCL: v_tiles wanted,
  h_tiles live`; id when the app name is empty). `--json` view gains `drift` (`{id, app, want, have}` | null).
- I.tpl.cli.dryrun — `reconcile --dry-run` adds a `workspace-template rebuild:` block (workspace + reason) after
  the exclusive-tiling block; its commands sit where layout commands sit. Reason text = explain's after `pending: `
  (`tree drifted (IGCL: v_tiles wanted, h_tiles live)`), same in `--json` `rebuild[].reason`.
- I.tpl.cli.status — one line, omitted when no template: `workspace template: live|inert; C applied`, then
  `; C pending: tree drifted (IGCL: v_tiles wanted, h_tiles live)` per applying template whose tree drifted (V56);
  `--json` gains `drifted` (workspace → reason). Not from memory, unlike I.cli.status: one window read, only
  while some template holds a record; a failed read drops the clause, status still answers. Other pending
  reasons are not shown here (explain).
- I.tpl.docs — README config reference + example block (commented, parses when uncommented, V35 style).

## §V invariants

Reviewed by codex 2026-11-12 (R1–R10 below name its findings). V51–V54 and the R-marked text came from it.

- V38 Assignment. Input = the workspace's tiled windows, one read. Each window goes to the first slot (depth-first
  tree order) whose `app` equals its bundle id and whose `title`, if set, matches now. A slot holds every window
  it matches, lowest window id first, side by side in the slot's container. No match → rest window. Rest windows
  go to the end of the root, lowest id first.
- V39 Canonical shape (R1). After assignment, repeat until nothing changes: (1) drop a container with no window;
  (2) replace a one-child container by its child; (3) when a container's child is a container of the same axis,
  merge the child's children into it in place; (4) when the root's only child is a container, the root takes
  that container's axis and children. So the built tree has no one-child container and no same-axis nesting, and
  both AeroSpace normalization settings leave it alone. Root kind = tiles. Root axis = `root`, except after (4).
  A root with one window is valid.
- V40 Triggers (closed set): (a) a pass where there is no record, or the record differs from the wanted record
  (V41); (b) `window-moved` whose `workspace` has an applying template and whose window is tiled once every
  queued window event is judged (V45); (c) `arrange`; (d) a pass or verify where the record is equal but the live
  tree has drifted (V56, B10). Not immediate triggers: `window-closed`, a title change, a
  daemon restart, a hand-made move, float or tile (a regrouping move is caught by (d) at the next pass). A hand-made float or tile, or a title change that moves a
  window to another slot, changes the wanted record, so the next pass rebuilds (R8).
- V41 Record (R2, R5). Wanted record = template fingerprint + one window-id list per slot path (empty slots
  included) + the rest list. Before the first command of a rebuild the workspace's record is removed and
  `state.json` saved; the new record is saved only after the last command succeeds. So a rebuild that fails or is
  aborted halfway leaves no record, the partial tree stays, and the next pass rebuilds. Pass: no record →
  rebuild; equal → nothing; differs → rebuild. `window-closed` removes the id from the record, no commands; the
  tree may then hold a one-child container until the next rebuild (same picture, sizes may differ: accepted).
  Stale record: a full pass removes a workspace's record (save, no commands, V50) when no effective template
  exists for it, or when it is non-empty, not pinned, and `when` fails on its monitor after placement. Else the
  `[[layout]]` rule flattens it there and the old record still compares equal on return (dock → undock → dock).
  Pinned keeps its record (V46: `unpin` removes it). Empty workspace keeps its record.
- V42 Applies = effective template exists for the workspace AND (`when` absent OR `when` matches the monitor the
  workspace is on after placement) AND not pinned. While it applies, `plan_layout` and the layout checks in
  `diff` skip that workspace, in a verify-only pass too (R4): `orientation`, `flatten` and `kind` of the matching
  `[[layout]]` rule do nothing there. Placement checks in `diff` stay. The V56 drift check replaces the layout
  check there: in a verify-only pass, drift is a mismatch (one re-pass, existing budget), and the re-pass
  rebuilds.
- V43 Rebuild = one command list from a pure fn `(template, tiled windows) -> Vec<Cmd>`: flatten, root kind
  tiles, root axis, order the root, then join and move windows into containers, outermost first. The plan must
  not depend on the order windows have after flatten (the daemon cannot read it, C20) or on which window is
  most recent. Empty workspace → no commands, no record. Running it twice gives the same tree. Recipe (fixed by
  T31; leaves L1..Ln depth-first; pos = right|down, neg = left|up of an axis):
  (1) `flatten-workspace-tree`, `layout --root` tiles, `layout --root` root axis.
  (2) Order: for each of L2..Ln in order, `move --window-id Li --boundaries workspace --boundaries-action stop
  pos(root)` n-1 times. A flat root has only window siblings, so a move swaps; at the edge it is a no-op success.
  L1 ends first.
  (3) Nest top-down: per container K (parent axis p) whose leaves are contiguous flat siblings,
  `join-with --window-id <K's 2nd leaf> neg(p)`. The joiner is bound last, so it is K's most-recent child.
  Then each further leaf: `move --window-id <leaf> neg(p)`. It enters K after its most-recent child, which is
  the previous leaf (`bind` marks most-recent). Recurse into K's sub-containers.
  Join direction matters (from source): joining toward pos leaves the first leaf most-recent, so the next move
  lands in the wrong slot. Not isolated live: the negative control reversed joins and moves together.
  No intermediate step has a one-child container or same-axis nesting, so neither normalization setting changes
  anything between commands. Commands = 3 + (n-1)² + Σ containers (leaves − 1); 6 windows = 33.
  Evidence: 96/96 live builds. devbox: all four normalization settings, workspace focused and hidden. Desk
  (off/off): 12 focused + 12 hidden (a first desk hidden batch ran visible by mistake; rerun). Focus same before
  and after every build. Desk: ~36 ms/cmd, 0.26 s (3 windows) to 1.2 s (6 windows). A focused workspace redraws
  once per command; flicker not yet judged by eye (T41). Record `.scratch/workspace-template/RESULT.md`, script
  `scripts/spike-workspace-template.py`.
- V44 Pass order in `run_pass`: placement → converge (V10) → template rebuild → flatten + layout (non-template
  workspaces) → diff. Abort flag checked before each rebuild command. A failed command = pass error (existing
  one-repass budget); V41 makes the repass rebuild.
- V45 Exclusive tiling first (R3). Converge in a pass runs before the rebuild. On window events the worker first
  judges every queued `Msg::Window` (V12), then reads the workspace once and rebuilds. A rule-floated arrival
  triggers nothing by itself.
- V46 Pin ⟂ template: pin skips the rebuild like it skips layout (V11). `unpin` removes that workspace's record
  and arms a pass, so the template rebuilds (R7).
- V47 One rebuild per workspace per drained queue: window events that arrive during a rebuild wait, are judged
  together, and cause at most one more rebuild. Window events never debounced, never arm `Pending`. Exception
  (B8, amended 2026-11-13): a drain rebuild that fails or is aborted halfway arms one `Repass` (full pass, the
  existing one-repass budget), so the partial tree does not wait for an unrelated trigger.
- V48 Config: rule identity = workspace name. Per workspace the last block wins whole (top-level file order, then
  active profile); no per-field merge. Load errors: empty `workspaces`; missing or bad `root`; missing or empty
  `tree`; empty nested array; slot w/o `app`; invalid `title` regex; `nth` in `when`; unknown key in a block or a
  slot. A nested array with one item is valid (V39 collapses it). `tree` item parses as untagged
  `Slot | Vec<Node>`.
- V49 `--observe`: logs the would-be commands; records kept in-process only. `save_state` in observe puts the
  on-disk template records back, like exclusive-tiling memory (V34), also when a pin or gap save runs (R10).
- V50 Uninstall and template removal send no template commands. After removal the `[[layout]]` rule owns the
  workspace again and may flatten it on the next pass (R8).
- V51 Server lifetime (R6). Fork window ids are a counter that restarts with AeroSpace, so a record is valid for
  one AeroSpace server run only. When the daemon sees the server come back (`AeroSocket(true)`, V14) it removes
  every template record; the next pass rebuilds. A daemon restart alone keeps records. "Come back" includes a
  replaced socket (V55).
- V52 A float or tile the daemon itself sends for a window on an applying-template workspace (arrival verdict,
  late pre-layout answer, converge) removes that workspace's record, so the queue drain or the next pass
  rebuilds (R3).
- V53 Subscription (R9, amends V14 for this feature). The subscribe child runs while ≥ 1 exclusive-tiling rule
  OR ≥ 1 workspace template is configured. Retry, respawn and inert warning are shared. Each (re)connect resync
  also compares template records with the windows listed, and removes a record that differs.
- V54 Rebuild targets work by id: every command carries `--window-id` or `--workspace`, so a workspace that is
  not focused or not visible is rebuilt the same way, and focus does not move.
- V55 Restart detection (amends D24 P5). The watcher tracks the AeroSpace socket's identity (dev, inode), not
  only its existence. A socket replaced between two kqueue wakeups (unlink + bind coalesced, so it exists at
  both reads) sends `AeroSocket(false)` then `AeroSocket(true)`, so V51 fires. An id set compare cannot catch it
  (V53): the new server hands the same apps the same ids. See B9.
- V56 Drift (B10, amends C20/C21). For an applying template whose record equals the wanted record (V41), each
  tiled window on the workspace has a wanted parent layout: the `<axis>_tiles` of its container in the canonical
  tree (V39), with rest windows under the root. Pure fn `drift(template, tiled windows) -> Vec<(id, want, have)>`
  over the read the pass already makes; no new AeroSpace command. Non-empty → `Pending::TreeDrifted`, so the pass
  rebuilds (V40 (d)), and explain / status / dry-run show `pending: tree drifted` naming the first window
  (`IGCL: v_tiles wanted, h_tiles live`). Floating windows are not compared (C23). An accordion root under a
  template counts as drift (template roots are tiles). Limits, by design: a reorder inside one container, or a
  swap between two containers of the same layout, is not seen. No loop: when the read after a drift rebuild
  still drifts, the pass warns (`template C: tree still differs after rebuild`) and marks the record, and drift
  then triggers nothing until the record changes (new window set, template edit, `arrange`, V51 drop).
- V57 Lone window (B11, amends V56). A tiled window that is the only one in a template container below the root
  (V39 collapses that container) passes the drift check under its V56 parent layout OR that container's own
  `<axis>_tiles` from the template, before collapse; every such container on its path counts (one that collapsed
  at build time can be the one a later close leaves). So the one-child container a `window-closed` leaves with
  normalization off (V41) is not drift, and a close sends no commands (V40). Limit, by design: a lone window
  wrapped by hand in a one-child container of that axis is not seen.

## §T tasks

T31 gates T34. T33 needs nothing live and may run beside T31.

id|status|task|cites
-|-|-|-
T31|x|spike, live, scratch ws `X` (TextEdit windows, style T15): prove a recipe builds `h[A, v[B, C]]`, `v[A, h[B, C, D]]`, a 3-level tree and a 6-window tree, from any start order and any most-recent window, with `X` focused and with `X` hidden, under both normalization settings; ordering by push-to-edge moves (`--boundaries-action stop`); focus unchanged; count commands, wall time, visible flicker; record in `.scratch/workspace-template/`. Fails → amend C19 (fork command)|C19,C20,V43,V54
T32|x|config: `[[workspace-template]]` + profile variant, untagged `tree` parse, last-block-wins resolve w/ source, load errors incl. unknown key in slot|V48,I.tpl.cfg
T33|x|core: pure assignment + canonical shape fns + tests (first slot wins, title, many windows in a slot, rest, empty container, one-child collapse, same-axis merge, root promotion, single window)|V38,V39
T34|x|core: pure rebuild plan `-> Vec<Cmd>` per T31 recipe; `Cmd::MoveWindow`, `Cmd::JoinWith`; `FakeAero` gains a tree model that applies them with fork semantics (swap, enter container at most-recent child, join = opposite axis) + tests: canonical tree reached from every start order and most-recent choice, twice = same|V43,V54,I.tpl.aero
T35|x|state: per-slot-path record in `state.json`, serde default; wanted-record compare; remove-before-rebuild, save-after-success|V41,I.tpl.state
T36|x|pass: rebuild step, `plan_layout` + `diff` skip, verify-only skip, `when` vs landed monitor, pin skip, abort, tests (first run, template edit, dock → undock → dock for `C`, daemon restart = no commands, pinned, command fails halfway → repass rebuilds, no mismatch warning for an applied template)|V40,V41,V42,V44
T37|x|worker: judge all queued window events then rebuild once; close prunes record; daemon float/tile drops record; worker tests (burst of arrivals, arrival then rule-float, event during rebuild)|V40,V45,V47,V52
T38|x|worker lifecycle: subscribe child gated on rule OR template; template-only config test; resync record check; `AeroSocket(true)` drops records; `unpin` drops record + arms pass; inert warning|V46,V51,V53,C24
T39|x|surfaces: `arrange` command + ipc, explain section, dry-run block, status line, `--json`; observe keeps disk records through pin / gap saves; render tests|I.tpl.cli.arrange,I.tpl.cli.explain,I.tpl.cli.dryrun,I.tpl.cli.status,V49
T40|x|docs: README section + commented example block guarded by parse test; `CONTEXT.md` terms|I.tpl.docs,V50
T41|x|acceptance at the desk: `C` template on built-in; LINE / IGCL / Messenger quit + reopen; dock to DELL (flatten rule wins) and back; AeroSpace restart rebuilds; pin keeps a hand-made tree, unpin rebuilds; `cargo test` + clippy green; then live deploy|T31-T40
T42|x|core: pure `drift(template, tiled windows)` in `template.rs` + tests named for V56: motivating B10 tree (IGCL `h_tiles`, want `v_tiles`) drifts; canonical tree from every T34 start does not; rest windows at root; floating ignored; accordion root drifts; reorder in one container does not (documented limit)|V56,V39
T43|x|pass + verify: `Pending::TreeDrifted` when record equal and drift non-empty; verify-only reports drift as a mismatch → one re-pass rebuilds; post-rebuild re-read still drifting → warn + mark record, no further drift rebuild until record changes; pinned and `when`-fails skip; tests (drift → rebuild, verify → repass → rebuild, stuck drift rebuilds once, pin keeps hand tree)|V56,V40,V42,V46
T44|x|surfaces + docs: explain `record:` / status / dry-run reason `tree drifted` with first window; `--json`; README template section: a regrouping hand change is undone at the next pass, pin to keep it; render tests|V56,I.tpl.cli.explain,I.tpl.cli.status,I.tpl.cli.dryrun,I.tpl.docs
T45|x|acceptance at the desk: close Messenger on C → next pass sends nothing (V57); break C by hand (move IGCL out of the v-stack), poke → rebuilt; unlock (verify) → rebuilt; pin keeps the hand tree; dock to herdr T6 / DELL and back; check live daemon + other agents' sessions before install; `cargo test` + clippy green; then live deploy|T42-T44,T46
T46|x|core + pass, before T45: `drift` accepts a lone window under its template container's own layout (V57) + tests: close Messenger on built C → next pass sends no template command; lone window under the collapsed parent still passes; a regrouped two-window container still drifts; B10 tree still drifts|V57,V56,V41,V40

## §B bugs

id|date|cause|fix
-|-|-|-
B8|2026-11-13|drain rebuild (window arrival) that failed or aborted halfway was only logged; record gone, but no pass armed, so the half-built tree stayed until an unrelated trigger|V47
B9|2026-11-14|AeroSpace restart: old socket unlinked and new one bound inside one kqueue wakeup; watcher compared existence only (true → true), sent no edge, V51 never dropped records; new server reused ids 3/5/20, so `C` showed `up to date` while flat|V55
B10|2026-11-15|`C` showed `up to date` while live tree was h[IGCL, LINE, v[Messenger]] (IGCL out of its v-stack): the pass compares record vs wanted record only (V41) and never the live tree, though each window's parent layout is in the read. What regrouped it is unknown: after the last rebuild (2026-11-14T16:36Z) came a move of `C` herdr T6 → Built-in (16:37) or a hand move; `reload-config` ruled out by a live probe. User decision: drift is rebuilt, pin is the opt-out|V56
B11|2026-11-15|normalization off (desk config): `window-closed` leaves a one-child container (C = v[LINE, h[IGCL]] after Messenger closes), accepted by V41; V56 compared against the collapsed canonical tree (V39), so IGCL read `h_tiles` vs wanted `v_tiles` and the next pass rebuilt C (flatten, sizes reset) though a close is not a trigger (V40). Found by a probe test in T43, before deploy. User decision: tolerate the lone window|V57

# SPEC: native workspace templates

Drafted 2026-11-30 for issue #15 (payload and push rules: #14; fixes the first-draw flash of #10). Ids continue the
specs above (last used C25, V57, T46, B11).
Terms (add to `CONTEXT.md`, T53): **Native template** = a workspace template held by AeroSpace itself (fork
`trial/native-templates`), projected before every layout. **Owned workspace** = one whose native template is the one
the daemon wants, on the running AeroSpace server; while its template applies (V42), AeroSpace is its only tree writer.

## §G goal

With a fork AeroSpace that holds workspace templates, the daemon pushes its templates there and stops writing the
tree of every owned workspace: the third window arriving on `C` takes 1 layout pass and 0 daemon commands. With any
other AeroSpace build nothing changes.

## §C constraints

- C26 Fork delta, scoped. C19 (stock commands only) still holds for the legacy path. The native path uses the fork's
  `list-workspace-templates --json` and `set-workspace-template --workspace W --stdin | --apply`, and only after the
  probe (V58) found them.
- C27 One writer per workspace. An owned workspace (V60) whose template applies (V42) gets no flatten, layout, move
  or join from the daemon, from any trigger. Where its `when` fails, AeroSpace's template is inactive and the
  `[[layout]]` rule writes it as before (V63). A workspace that is not owned keeps every legacy writer (V40-V57)
  unchanged. Amended 2026-11-30 (T50): the draft said "from any trigger" for every owned workspace, which V61 and V63
  contradicted for a docked one.
- C28 Drift repair off for owned workspaces (amends C21, V56 for them only). AeroSpace keeps a hand-made rearrangement
  of the same windows until the next arrival, departure, template change or `--apply`. This reverses the B10 ruling
  for owned workspaces, as #15 asks. Pin stays the opt-out.
- C29 Export is partial. AeroSpace slots match by app bundle id only, and its monitor condition is `any`,
  `built-in` or `portrait`. A template with a `title` slot, or a `when` other than absent, `{ builtin = true }` or
  `{ portrait = true }`, stays on the legacy path, and explain says why. Weights, focus, accordion inside the tree:
  out of scope (C25). Amended 2026-11-30 (review): a slot with `app = "NULL-APP-BUNDLE-ID"` stays on the legacy path
  too (`bundle-less slot`), because AeroSpace's projector matches the raw optional bundle id and would put those
  windows in the rest group (V64). So does a template deeper than 32 levels, the root split counted as level 1
  (`deeper than 32 levels`): this daemon is the only pusher, and the probe must decode every listing it leaves.
- C30 Never poll (C2). Sync runs inside triggers that already exist; no timer retries a failed push or `--apply`.
- C31 Rest-window order differs, by design. AeroSpace keeps rest windows in tree order; the daemon cannot read tree
  order (C20) and sorts them by id. The shared fixture (V64) lists windows by ascending id, so the two agree there.

## §I interfaces

- I.nat.probe — `aerospace list-workspace-templates --json` →
  `{"server-instance": S, "workspaces": [{"workspace", "generation", "monitor", "root" | null, "last-result"}]}`.
  Stderr exactly `Unrecognized subcommand 'list-workspace-templates'` = no support (the CLI exits 2 with it; the exit
  code is not checked, amended 2026-11-30).
- I.nat.push — `aerospace set-workspace-template --workspace W --stdin`, one JSON line on stdin:
  `{"version":1,"server-instance":S,"generation":G,"monitor":"any"|"built-in"|"portrait","root":SPLIT|null}`;
  `SPLIT = {"type":"split","orientation":"h"|"v","layout":"tiles","children":[SPLIT | {"type":"slot","app-bundle-id":A}]}`.
  Nested splits alternate orientation (C22). Rejection (stale generation, other instance, different template at the
  same generation) exits non-zero, changes nothing, says which on stderr. `Cmd::PushTemplate { ws, payload }`
  prints as `set-workspace-template --workspace C --stdin (generation G)`; `Aero::run` pipes the payload under the
  same call deadline.
- I.nat.apply — `aerospace set-workspace-template --workspace W --apply` (`Cmd::ApplyTemplate { ws }`). Changes the
  tree only when it differs; fails while the template is inactive (monitor unmet, invisible window, rules pending).
- I.nat.cli.status — the I.tpl.cli.status line gains `; native C D` (owned workspaces) or `; native none` (supported,
  nothing owned) | `; native absent` | `; native unknown`, and `; tripwire N` when N > 0. `--json` gains `native` (`absent` | `unknown` |
  `{instance, owned: [..]}`) and `tripwire` (count).
- I.nat.cli.explain — per template a `native:` line: `owned (generation G)` | `not exported: title slot` |
  `not exported: bundle-less slot` | `not exported: deeper than 32 levels` |
  `not exported: when <pred>` | `not owned: <push error>` | `not owned: generation exhausted` | `not owned: pinned` | `not owned: not synced yet` (no sync
  since the template appeared) | `absent` | `unknown`. `--json` gains `native`.
- I.nat.cli.dryrun — pushes a pass would send appear in its command list; an owned rebuild shows as one
  `set-workspace-template --workspace C --apply` with the usual reason.
- I.nat.fixture — `tests/fixtures/template-projection.json`:
  `{"version":1,"cases":[{"name", "template": SPLIT, "windows": [{"id", "app"}], "expected": TREE}]}`, with
  `TREE = {"type":"split","orientation","layout":"tiles","children":[TREE | {"type":"window","window-id":N}]}`.
  Windows in ascending id. Its sha256 is pinned in both test suites.

## §V invariants

- V58 Support per server run. `Native` = `Unknown` | `Absent` | `Present { instance }`. Start and every
  `AeroSocket` edge (V51, V55) set `Unknown` and clear the owned set. A probe (I.nat.probe) sets `Absent` only on
  the exact unrecognized-subcommand stderr; any other failure (timeout, socket down, bad JSON) leaves `Unknown`, and
  the next pass probes again. `Absent` sends no template command until the next edge.
- V59 Sync = converge (desired vs stored, like placement). In each full pass, after placement and converge, before
  the template step (V44), or right after an empty snapshot, which still syncs so AeroSpace holds the templates
  before the first window lands (amended 2026-11-30, review): one probe read, then a pure `plan_sync(wanted, stored) -> Plan { pushes, exhausted }`. Wanted = every
  effective template that exports (C29) and is not pinned, with `root` + `monitor`; plus a `null` root for each
  workspace AeroSpace stores a non-null root for that is not wanted (template removed, pinned, not exported). Equal
  stored template → no push. Otherwise generation = stored + 1 (0 when none). A stored generation of `u64::MAX` has
  no next one: that workspace gets no push, stays not owned, and warns `template C: AeroSpace's template generation is
  exhausted; legacy path`; the other workspaces sync as usual (amended 2026-11-30, review). The pass's triggers already cover
  startup, profile change and lock, dock, config reload, unpin and server restart (#14). The pass's abort flag (V44)
  is checked before each push and before the retry, as the rebuild step checks it: a push can reproject at once
  (amended 2026-11-30, review). `pin` syncs at once, and so does a pass that clears a pin
  because its workspace is empty (that pass synced with the old pins; amended 2026-11-30, review). That expiry sync
  honours the pass's abort flag; only `pin` ignores it, since the clear is the user's (amended 2026-11-30, review). The local pin
  stands either way; when AeroSpace refused the clear, its generation is exhausted, or its store did not answer, the
  reply adds `AeroSpace still holds C's template: <why>` (or `may still hold`) and exits 4 (amended 2026-11-30,
  review).
- V60 Owned = wanted non-null and AeroSpace's stored root and monitor equal it after sync, on the current instance.
  Kept in memory only. Amended 2026-11-30 (review): the owned entry carries the template AeroSpace holds. The arrival
  drain and `arrange` compare it with the template's export now. A different one (a reload or a profile lock before
  the next sync) drops the entry, so that workspace takes the legacy path, and the tripwire lets it, until the
  sync. Explain says `not owned: not synced yet` then. A rejected push re-reads the probe once and retries with the fresh instance and generation. That retry plans
  ownership and every push again from the fresh listing, not only the refused ones: a new server instance holds
  nothing the old one did (amended 2026-11-30, review). A retry probe that does not answer leaves support `Unknown`
  and nothing owned, not the ownership the first listing gave (amended 2026-11-30, review); a
  second rejection leaves the workspace not owned (legacy path) and warns `template C: AeroSpace refused it: <stderr>`.
- V61 Owned writers. For an owned workspace whose template applies (V42): (a) an arrival the queue drain (V40 b)
  finds there, judged from what the guard already knows, gets no read, no record refresh and no command. Its record
  goes stale, so the next full pass sends its one idempotent `--apply` (b). That also projects an arrival that
  landed while `when` was false. A hand rearrangement made after an arrival is redone at that pass, per the B10
  ruling; pin is the opt-out (amended 2026-11-30, review); (b) a pass whose record is pending (V41) sends one
  `--apply` instead of the rebuild recipe (V43), and saves the record after it succeeds. This covers the return to a
  matching monitor, which AeroSpace does not re-project by itself; (c) drift (V56, V57) is not judged, and the sync that owns it ends a legacy V56 stuck mark, so its warning goes
  (amended 2026-11-30, review); (d) `arrange`
  sends `--apply`; (e) a verify-only pass counts an owned, applying workspace with no record as a mismatch
  (`workspace C template not applied`), so the one re-pass sends `--apply`; only when it has a tiled window, since
  otherwise the re-pass sends nothing and saves no record (amended 2026-11-30, review). V52 and close pruning stay as they are.
- V62 A failed `--apply` is not a pass error. It leaves no record, logs `template C: AeroSpace did not apply: <stderr>`,
  spends no re-pass, and the next trigger tries again (C30). Usual cause: an invisible window right after unlock.
- V63 Tripwire, at the one place commands are sent. Before any `Flatten`, `Layout`, `LayoutKind`, `MoveWindow` or
  `JoinWith` runs, it resolves the target workspace (`--workspace`, or the window id through the latest window
  read). A target that is owned and applying (V61) means the command is skipped, logged
  `tripwire: <cmd> on owned C`, and counted for `status`. A target that is owned but not applying (for example docked:
  the `[[layout]]` rule flattens it, AeroSpace's template is inactive there) passes.
- V64 One placement spec. The fixture (I.nat.fixture) runs in this crate's tests (V38 assignment + V39 shape, and
  `export` round-trip) and in the fork's Swift tests (`project()` + `canonical`), each against the same pinned
  sha256. Editing one copy fails the other suite until both move together.
- V65 Observe and dry-run send no push and no `--apply`; observe treats nothing as owned and logs the pushes it
  would make (V49).
- V66 No support = no change. With `Absent` or `Unknown` every path is the legacy one, byte for byte. While
  `Unknown`, an arrival drain still rebuilds as today (V40 b).

## §T tasks

T47 is the blocking step; T48-T52 build on it; T52 is in the fork repo. T54 needs the fork build installed.

id|status|task|cites
-|-|-|-
T47|x|fixture: `tests/fixtures/template-projection.json` (cases ported from `ProjectTemplateTest.swift` that fit C22 and tiles) + sha256 pin; Rust test parses `template` to a `Template`, checks `export` round-trip, runs assignment + canonical shape, compares `expected`|V64,I.nat.fixture
T48|x|aero: `Cmd::PushTemplate` (stdin, bounded), `Cmd::ApplyTemplate`, `Aero::templates()` probe read + classification (exact stderr); `FakeAero` models AeroSpace's store: instance, generation rules, null clear, rejections with stderr, listing|V58,I.nat.probe,I.nat.push,I.nat.apply
T49|x|core: `native::export` (C29 reasons) + pure `plan_sync` + tests (equal → none, changed → stored + 1, removed / pinned → null, not exported → null if stored, new instance)|V59,C29
T50|x|pass: sync step, owned set, owned `--apply` in place of the recipe, drift skip, verify-only no-record mismatch, `--apply` failure non-fatal; tests incl. dock → undock → dock = one `--apply` per return, 0 tree commands|V59,V60,V61,V62,V44
T51|x|worker: drain refreshes owned records with no command; `arrange` → `--apply`; pin syncs; edges reset support; retry once on reject; tripwire at the send sink with id → workspace map; observe; status / explain / dry-run / json; test: third arrival on owned `C` sends 0 commands, tripwire 0; test: `Absent` behaves byte for byte as before|V58,V60,V61,V63,V65,V66,I.nat.cli.status,I.nat.cli.explain,I.nat.cli.dryrun
T52|x|fork: Swift test runs the same fixture through `project` + `canonical`, sha pin; commit on `trial/native-templates`|V64
T53|x|docs: README native-template section (needs the fork build; what moves to AeroSpace; drift off when owned; title / `when` limits); `CONTEXT.md` terms|C28,C29
T54|x|acceptance: fork build in VM devbox: third arrival on `C` = 1 layout pass, 0 daemon commands, tripwire 0; AeroSpace restart re-pushes; pin clears, unpin re-pushes + `--apply`; desk on 4e598fa4: `status` says `native absent`, dry-run unchanged, `cargo test` + clippy green|T47-T53

# SPEC: restart persistence and placement memory

Drafted 2026-12-14 for `noomz/aerospace-responsive#19` (Layer 1: same-session AeroSpace restart persistence) and `noomz/AeroSpace#10` (Layer 2: cross-reboot and app-relaunch placement memory). Reviewed by codex (`gpt-6.3-astra`) 2026-12-14 (R1–R29 incorporated below). Ids continue the specs above (last used C31, V67, T55, B12).
Two repos: fork = `~/Projects/Opensources/AeroSpace` target branch `local-use` (Swift; decoupled from experimental `bench/signpost-instrumentation` / `d64b45a3`). daemon = this repo (Rust). Live AeroSpace config = `~/.config/aerospace/aerospace.toml`.
Deferred open rows: `T52` (targets fork branch `trial/native-templates`), `T54` (devbox VM gate) (R27), and Layer 2 rows `T66–T70, T74` (deferred to `noomz/AeroSpace#10` after `T65` missed the ≥80% gate, B15) stay outside this `Order` line.

## §G goal

Keep every window's workspace, monitor, float state, geometry, and tiling tree intact across an AeroSpace restart (Layer 1, exact same-session identity with daemon provenance), and recall per-app window workspaces and float states across reboots and app relaunches (Layer 2, opt-in batch frame + registration-order memory).

## §C constraints

- C32 Repo split & branch base (R26). Fork (`local-use`, independent of `bench/signpost-instrumentation`) owns Layer 1 (`SessionSnapshot`, non-destructive quit, startup readiness barrier, `session` provenance on template probe) and Layer 2 (`PlacementMemory`, `remember-window-placements`). Daemon owns `RestartGate`, provenance validation, and unmatched startup arrival judging (amending V51, V66, V67). Live `~/.config/aerospace/aerospace.toml` drops legacy `aerospace-top-gap.sh`.
- C33 Layered precedence (R22, R24, R25). Layer 1 wins on same-session restart and skips `on-window-detected` + Layer 2 for matched windows (reserving their Layer 2 slots). For unmatched windows, `on-window-detected` runs first with explicit callback intent tracked (incl. no-op moves/layout commands); explicit `on-window-detected` workspace moves win over Layer 2, and Layer 2 wins over focused workspace. Layer 2 does not attempt to transfer `aerospace-responsive` rule-float ownership across relaunches (a recalled float arriving on `T` is treated by V1 as floating; retile-on-leave applies only to daemon-floated tiled arrivals, R25).
- C34 Non-destructive quit (R7, R8, R9). `TerminationCoordinator` distinguishes `.cleanMenuQuit`, `.willTerminate`, `.signal`, and `.crash`. Never resizes or re-centers visible, `PrivateSpace`-restored, sticky, or macOS-native-state windows. Only windows genuinely parked in a corner (`isParkedInCorner && layoutReason == .standard`) get a position-only (`size: nil`) restore onto their own monitor (`monitorVisibleRect.topLeftCorner` preserved), under a bounded total shutdown budget (500 ms). Crash path (`dieT`) skips synchronous AX waits to prevent AX-thread deadlock.
- C35 Storage boundaries. Layer 1 snapshot lives in `darwinUserTempDir()` (`<aeroSpaceAppId>.session-state.json`) stamped with `bootAndLoginSessionId()` (exact `PrivateSpaceJournal` boundary; invalid across reboot/logout). Layer 2 memory lives in `~/Library/Application Support/AeroSpace/window-placements.json` (survives reboot). Both write atomically via serialized writer.
- C36 Reuse fork primitives (R26). Layer 1 reuses `FrozenContainer` / `bindFrozenContainer` (orientations, layouts, weights, MRU). `setFrame` gets a small standalone `isFrameSatisfied` check directly on `local-use` ahead of `disableAnimations` so satisfied frames perform zero AX writes (neither frame nor `AXEnhancedUserInterface`), with no dependency on the AeroSpork perf branch. No second tree restorer.
- C37 Lock, recovery, and timeout safety (R11, R12, R13). Neither Layer 1 checkpointing nor Layer 2 settled-recording mutates persisted state while `screenIsLocked` (incl. cold start checked via `CGSessionCopyCurrentDictionary()["CGSSessionScreenIsLocked"]`), any workspace has `isWaitingForWindowsToReturn`, `startupPhase != .ready`, `PrivateSpace` recovery has stranded windows, `windowsWithPendingRules` is non-empty, or any app timed out in `refresh()`.
- C38 Layer 2 bounds (`noomz/AeroSpace#10`, R21, R23). Stores `{workspace, isFloating, frame}` per `appBundleId`; ⊥ window titles; caps at 32 windows/app and 128 apps (LRU by `updatedAt`). Out of scope for Layer 2: restoring tile split nesting, weights, or accordion across reboot/relaunch.
- C39 Backwards compatibility (R4, R17, R18). Daemon keeps V51 + V67 fallback unchanged for stock AeroSpace (`Probe::Absent`), older fork builds lacking `"session"`, reboots, missing/invalid snapshots, mismatched `source-instance`, or `window-ids-stable == false` (either source or current latched `experimentalNativeTabs == true`).
- C40 Verification commands. Fork: `./build-debug.sh -Xswiftc -warnings-as-errors && ./swift-test.sh` (targeted `swift test --filter <Suite>` per task). Daemon: `cargo test && cargo clippy --all-targets`.

## §I interfaces

- I.rst.snapshot — `darwinUserTempDir()/<aeroSpaceAppId>.session-state.json` (R10, R14, R15, R17, R6):
  ```json
  {
    "version": 1,
    "session": "<kern.bootsessionuuid>/<CGSSessionUniqueSessionUUID>",
    "serverInstance": "<uuid>",
    "checkpointGeneration": 42,
    "sourceExperimentalNativeTabs": false,
    "savedAt": 1797240000.0,
    "focusedWorkspace": "T",
    "focusedWindow": { "nativeWindowId": 272991, "pid": 1234, "appBundleId": "space.noomz.kitty" },
    "monitors": [{
      "displayId": 1,
      "topLeftCorner": { "x": 0, "y": 0 },
      "name": "MateView",
      "isMain": true,
      "isBuiltIn": false,
      "visibleWorkspace": "T",
      "workspaces": [{
        "name": "T",
        "rootTilingNode": {
          "type": "container",
          "orientation": "h",
          "layout": "tiles",
          "weight": 1,
          "childIndicesInMruOrder": [0],
          "children": [{
            "type": "window",
            "window": {
              "key": { "nativeWindowId": 272991, "pid": 1234, "appBundleId": "space.noomz.kitty" },
              "weight": 1,
              "lastFloatingSize": { "width": 1200, "height": 800 },
              "lastUnhiddenFrame": null,
              "sourceMonitorRect": null,
              "isSticky": false,
              "isFullscreen": false,
              "noOuterGapsInFullscreen": false,
              "layoutReason": "standard"
            }
          }]
        },
        "floatingWindows": [/* same SavedWindow shape */],
        "macosUnconventionalWindows": [/* SavedWindow with layoutReason: "macos_tiling"|"macos_floating" */],
        "mostRecentWindow": { "nativeWindowId": 272991, "pid": 1234, "appBundleId": "space.noomz.kitty" },
        "templateAdoption": { "monitor": "built-in", "root": { "...": "..." }, "memberKeys": [/* SavedWindowKey */] }
      }]
    }],
    "minimizedWindows": [/* { "workspace": "4", "window": SavedWindow } */]
  }
  ```
- I.rst.probe — `aerospace list-workspace-templates --json` adds top-level `"session"` object (immutable once `startupPhase == .ready`, R1, R3, R4, R17):
  ```json
  "session": {
    "restored": true,
    "source-instance": "<uuid or null>",
    "checkpoint-generation": 42,
    "window-ids-stable": true,
    "restored-window-ids": [272991, 267945],
    "unmatched-window-ids": [275001]
  }
  ```
  Daemon `native::Listing` parses `#[serde(default)] pub session: Option<SessionInfo>`. `state.json` persists `#[serde(default)] pub server_provenance: Option<ServerProvenance>` (`server_instance`, `checkpoint_generation`, R4).
- I.mem.cfg — `aerospace.toml` top-level boolean `remember-window-placements = false` (default `false`), parsed in `Sources/AppBundle/config/parseConfig.swift`, documented in `docs/guide.adoc`.
- I.mem.store — `~/Library/Application Support/AeroSpace/window-placements.json` (injectable URL in tests):
  ```json
  {
    "version": 1,
    "apps": {
      "com.google.Chrome": {
        "updatedAt": 1797240000.0,
        "windows": [
          { "workspace": "4", "isFloating": false, "frame": { "x": 10, "y": 42, "width": 1400, "height": 900 } }
        ]
      }
    }
  }
  ```
- I.mem.proto — `script/prototype-placement-recall.py` in fork (R29): captures labeled ground-truth multi-window + single-window layouts across daily apps, runs relaunch trials in `aero-probe` VM (or local scratch apps), reports exact numerator/denominator recall rate for batch 8 px frame + registration-order matching (blocking pass bar ≥ 80%; recorded in `.scratch/placement-recall/RESULT.md`, ⊥ editing `SPEC.md` during `/build`, R28).

## §V invariants

- V68 Non-destructive bounded quit (R7, R9, C34). `MacWindow` tracks explicit `isParkedInCorner: Bool` separately from `prevUnhiddenProportionalPositionInsideWorkspaceRect`. On termination: `PrivateSpace.current?.restoreWindowsAndDestroy()` runs first; visible, PrivateSpace-restored, sticky, and non-`.standard` (`macosFullscreen`/`macosMinimized`/`macosHiddenApp`) windows get zero AX frame writes; only `isParkedInCorner && layoutReason == .standard` windows get a position-only (`size: nil`) restore onto their own monitor (`monitorVisibleRect.topLeftCorner` preserved). Every termination AX call completes via `defer` on all paths (incl. missing windows/dead AX threads) within a 500 ms total shutdown budget. Crash (`dieT`) skips synchronous AX waits and keeps the private-space journal intact if restore cannot finish.
- V69 Termination coordinator & serialized checkpoints (R8, R12, R13). `@MainActor TerminationCoordinator` handles `.cleanMenuQuit`, `.willTerminate` (`NSApplication.willTerminateNotification`), `.signal` (`SIGTERM` retained `DispatchSource` with `SIG_IGN` disposition + `exit(0)`; drop bogus `SIGKILL` intercept), and `.crash` (`dieT`). Entry flag is set synchronously before cleanup so overlapping MenuBar + `willTerminate` or repeated `SIGTERM` never double-run. Clean/signal quit flushes `SessionSnapshot` synchronously, cancelling/superseding any queued async write. Crash skips snapshot save so broken state never overwrites the last good checkpoint. `SnapshotCheckpointer` runs at committed session boundaries (end of heavy/light session) with monotonic `checkpointGeneration`, serialized writes, 1 s trailing debounce, and 5 s max-wait ceiling. ⊥ writes when any C37 gate holds.
- V70 Exact same-session identity & strict validation (R14, R17). Layer 1 matches live `MacWindow` to `SavedWindow` iff `nativeWindowId`, `pid`, and `appBundleId` all match. Before suppressing callbacks or mutating any tree, `SessionSnapshot.validate()` checks: `version == 1`, `session == bootAndLoginSessionId()`, container depth ≤ 64, finite weights > 0, unique `SavedWindowKey`s, unique workspace names, valid MRU index permutations, valid focus refs. Invalid/stale snapshot is deleted and startup falls back cleanly to normal registration with callbacks. `window-ids-stable` = `!sourceExperimentalNativeTabs && !experimentalNativeTabs` (both latched at startup, immutable for server lifetime).
- V71 Process-wide startup readiness barrier & single-use restore (R1, R2, R10, R11, R15). `@MainActor StartupPhase` transitions `loading → restoring → ready` once per process (independent of task-local `isStartup`). Startup order: (1) check initial lock state (`CGSSessionScreenIsLocked`), (2) `PrivateSpace.recoverFromJournal()` returning `{restoredIds, strandedIds}` (preserving stranded journal entries before `getOrCreate()` can ever overwrite them), (3) load & validate `SessionSnapshot` into index, (4) initialize observers + run non-cancellable startup registration (blocking `GlobalObserver` refreshes and premature `layoutWorkspaces()` while `startupPhase != .ready`; matched windows skip `runOnWindowDetected` and Layer 2), (5) synchronously resolve all matched keys to live `OpaqueWindowId`s and restore via `bindFrozenContainer` (restoring `lastFloatingSize`, `lastUnhiddenFrame` remapped/clamped if window sat parked after SIGKILL, `isSticky`, `isFullscreen` with MRU so tiled fullscreen survives layout, `noOuterGapsInFullscreen`, `layoutReason` for native states, and `minimizedWindows` workspace affinity), resetting stale `closedWindowsCache`, (6) `normalizeLayoutReason()`, `checkWindowEvents(endOfHeavySession: true)` (silent seed, V17), (7) first `layoutWorkspaces()` (skipping `smartLayoutAtStartup()` when restored), (8) latch immutable `SessionInfo` and set `startupPhase = .ready`, (9) `startUnixSocketServer()` (so no daemon probe can observe pre-restore state or trigger premature draw, R1), (10) `afterStartupCommand`.
- V72 Deterministic 1-to-1 monitor matching & orphans (R16). Saved monitors map to live `globalUnsortedMonitorInfos` globally 1-to-1: (1) `isBuiltIn == true` matches live `isBuiltIn == true` first (prohibiting `(0,0)` swap from stealing built-in identity), (2) exact `displayId` or `topLeftCorner` among non-contradicting pairs, (3) unique `name` among remaining, (4) fallback `mainMonitorInfo`. When multiple saved monitors fall back to main, visible-workspace winner is deterministic: saved focused monitor, else saved main monitor, else lowest index. `Workspace.forceAssignWorkspaces()` runs before final visibility, focus, and sticky binding. Closed windows are skipped; unmatched new live windows keep their `on-window-detected` / default placement alongside restored trees and are reported in `session.unmatched-window-ids`.
- V73 Native template adoption across restart (R6). `SessionSnapshot` saves each templated workspace's `{monitor, root, memberKeys}` (`templateAdoption`). On the first `set-workspace-template` push after a restored startup whose `(monitor, root)` equals the saved adoption, AeroSpace adopts `membership = resolved(memberKeys)` before projection so manual rearrangements of the same windows survive restart + daemon sync. Any changed template, changed membership, or explicit `arrange`/`--apply` projects normally.
- V74 Daemon `RestartGate` & provenance validation (amends V51, V66, V67; R3, R4, R5, R18, R19, R20). Worker owns `server_gen: u64` and `RestartGate` (`Idle` | `Pending { gen, buffered_events, retries, retry_at }`).
  - On `AeroSocket(true)` (`came_back`) OR on initial daemon startup when persisted `server_provenance` exists: advance `server_gen`, kill/retire prior `sub`, clear transient `known`/`arrivals`/`restore`, tag every `Msg::Window` with `child_gen` (discarding stale-gen events), and enter `RestartGate::Pending` (except initial startup only probes once; if `server-instance == last_server_instance`, daemon-only restart keeps all records per V7/V14).
  - While `Pending`: `pre-layout` returns empty immediately (zero synchronous probe, preserves V37); current-gen `window-moved`/`window-closed` buffer in order; `queue_drained()`, `resync()` leaves, and legacy template/tiling writes (amending V66) wait; `reconcile --dry-run` peeks without consuming `Pending`; `observe` resolves in memory only without modifying disk `state.json` (V15, V49, V65).
  - Resolution probes `aero.templates()` (bounded retries `[1s, 2s, 5s]` on `Probe::Unknown`, then later triggers retry; also re-entered if `pass::sync` retries onto a different `server-instance`):
    - `Probe::Present(l)` with `l.server_instance == saved.server_instance` → daemon-only restart: clear gate, keep all records, run V14 resync + replay buffered events.
    - `Probe::Present(l)` with `l.session == Some(s)` where `s.restored && s.window_ids_stable && s.source_instance == saved.server_instance` → clear gate, persist new `server_provenance`, keep `exclusive_tiling.records` & `template_records`, prune `rule_floated` to `id ∈ s.restored_window_ids`, seed `known` from `s.restored_window_ids`, judge `s.unmatched_window_ids` once in ascending ID order as arrivals against restored incumbents (preserving hand-tiles among restored windows, R3), run V14 resync, then replay buffered events without double-counting `known`.
    - `Probe::Present(l)` otherwise (missing `session`, `!restored`, `!window_ids_stable`, or provenance mismatch) OR `Probe::Absent` → clear gate, persist new `server_provenance` (if present), drop `template_records`, `exclusive_tiling.records`, `exclusive_tiling.rule_floated`, save (unless `--observe`), run V51 + V67 fallback.
- V75 Single `outer.top` writer on startup (R29). `~/.config/aerospace/aerospace.toml` `after-startup-command` does not invoke `aerospace-top-gap.sh`; clean baseline restart produces zero `gaps-writer` warnings and zero redundant `reload-config` calls.
- V76 Opt-in Layer 2 gate (R28). `remember-window-placements` defaults `false`. When `false`, `PlacementMemory` performs zero disk reads/writes, zero timers, and zero recall mutations; reloading config `true → false` cancels pending settled timers.
- V77 Layer 2 store invariants (R25, C38). Keyed by non-empty `appBundleId`; stores `{workspace, isFloating, frame}` only (⊥ titles); caps at ≤ 32 windows/app and ≤ 128 apps (LRU by `updatedAt`); excludes popups, sticky windows, macOS-native-state windows, and `closedWindowsCache`-restored windows; atomic serialized write.
- V78 Layer 2 settled-arrangement state machine (R21). Per-app state machine (`Idle` | `Settling { candidate, since, anchorFrames }` | `Committed`) with injectable monotonic clock (`ContinuousClock`). Replaces persisted entry only after `{windowId, workspace, isFloating, frame within 2 px of anchorFrames}` holds unchanged for ≥ 10 s while C37 gates are clear and app is outside active recall. Never replaces with an empty (0-window) or AX-timed-out census. Shrink guard: when live window count drops below committed count, retain `lastCommitted` in memory until confirmed; if `didTerminateApplicationNotification` fires before shrink commits (or if shrink happened during slow quit), preserve `lastCommitted` so slow multi-window quit never erases remembered state.
- V79 Layer 2 recall eligibility & process incarnation (R22). Decided before registration: active for `(appBundleId, pid)` iff (a) within 60 s of AeroSpace startup AND `!sessionRestoredAtStartup` (reboot / fresh start), OR (b) `pid` launched after a recorded `didTerminateApplicationNotification` for `appBundleId` with `terminatedPid != pid` and elapsed time in `[0, 30 s]`. Already-running sibling PIDs never consume relaunch slots. Layer 1 restored windows reserve matching Layer 2 slots so unmatched windows of the same app cannot steal them.
- V80 Batch frame-then-registration-order matching (R23). Captures initial AX frame before callbacks/layout mutate it; orders each app's new-window batch deterministically by ascending `nativeWindowId`. Pass 1 matches all batch windows against unconsumed saved entries within 8 px on all 4 components (`|dx|,|dy|,|dw|,|dh| ≤ 8`), breaking ties by smallest Manhattan distance then lowest saved index. Pass 2 assigns remaining batch windows to remaining unconsumed entries in saved array order. Missing AX frames skip Pass 1 and use Pass 2.
- V81 Callback intent tracking & focus-preserving recall (R24, R25). Shared helper `applyPlacementMemoryIfEligible` runs inside `withRulesPending(window)` right after `runOnWindowDetected(ifConventional: window)` on both `MacWindow.getOrRegister` and `validateStillPopups` (skipped for Layer 1 matches). `onWindowDetected` records explicit `CallbackIntent { movedWorkspace: Bool, explicitLayout: LayoutIntent? }` including successful no-op `move-node-to-workspace` or `layout` commands. Explicit `movedWorkspace` wins over recalled workspace; explicit `explicitLayout` wins over recalled `isFloating`; otherwise recall moves window to `entry.workspace` and (if `entry.isFloating`) floats with `initialFloatingLayout = .placed` without stealing focus (`focusBeforeRecall` preserved across `updateFocusCache` and next light-session focus sync).
- V82 Provenance bootstrap (B14, amends V74). While `RestartGate::Idle`, any `Probe::Present(l)` (daemon startup probe when no `server_provenance` saved; every `pass::sync` probe) with no `server_provenance` saved (startup probe only while a rule or template exists: records exist only then) persists `server_provenance = {l.server_instance, l.session.checkpoint_generation}` (unless `--observe`) and touches ⊥ records; a pass-sync `l.server_instance ≠ saved.server_instance` re-enters the gate (V74). ! first AeroSpace restart after daemon install finds provenance → V74 restored path keeps `rule_floated`.
- V83 Stranded gate re-evaluated, never latched (B16, amends C37, V71). At each committed session boundary and in `flushSync`, a recovered id stays stranded iff its window still exists ∧ ⊥ bound in live tree ∧ ⊥ held by current `PrivateSpace` journal ∧ ⊥ in a user-visible Space; ! once no id stranded → `preservedStrandedEntries` clears, journal drops `strandedEntries`, checkpointing resumes within same server lifetime. Test w/ fake `PrivateSpaceEnvironment` (`swift test --filter PrivateSpaceRecoveryTest`).
- V84 Restored visibility before registration (B18, amends V71, V72). When a valid `SessionSnapshot` is loaded (step 3), startup applies the `matchSavedMonitors` result to each live monitor's visible workspace before registration (step 4), so an unmatched window's default startup placement (`monitorApproximation.visibleWorkspace` of its frame center) lands on the workspace the snapshot shows on that monitor; explicit `on-window-detected` moves still win. ! window opened on `T`'s monitor while AeroSpace was down → arrives on `T` → daemon judges it (V74). Test: `swift test --filter SessionRestoreTest`.
- V85 Fallback carries rule floats by app (B19, amends V67, V74, V1). On the V74 fallback branch when the probe's `session.restored == true` (AeroSpace restored floats, ids not trusted), the cleared `rule_floated` becomes `carried_floats: {workspace → {app → count}}`, merged into any carry not yet used. That workspace's first converge after the fallback adopts floating windows (ascending id) whose (workspace, app) still has count left: no command, no allowlist slot, `Floated {id, app}` into `rule_floated`, count decremented; then the workspace's carry is dropped. Tiled windows converge as V67. ⊥ adopt a float with no carried count (user floats stay yours, V1/C5); ⊥ adopt on rule-edit/profile converge or `--dry-run` peek; `--observe` keeps the carry in memory only. `Probe::Absent`, no session, or `!restored` → plain V67. ! T73 cell H ends at `rule_floated` T: 274943 only. Test: `cargo test` (verdict flag, plan adoption, worker fallback with floating 105 + uncarried floating Preview + tiled kitty → 0 commands).

## §T tasks

Order (restart-persistence-and-placement-memory): T56, T57, T58, T59, T60, T61, T62, T63, T64, T65, T71, T72, T76, T77, T78, T73, T79, T75

id|status|task|cites
-|-|-|-
T56|x|fork: add standalone `isFrameSatisfied` guard directly on `local-use` ahead of `disableAnimations` in `MacApp.swift:setFrame` (no dependency on `d64b45a3`) so satisfied frames perform zero AX writes + instrumented AX boundary test (`swift test --filter SetFrameGuardTest`)|C32,C36
T57|x|fork: `SessionSnapshot` tagged `Codable` schema (`SavedWindowKey`, `SavedWindow` incl. `lastUnhiddenFrame`/`layoutReason`/`templateAdoption`, `minimizedWindows`, `sourceExperimentalNativeTabs`), strict `validate()`, atomic temp-dir read/write, and 1-to-1 monitor matching pure fn + unit tests (`swift test --filter SessionSnapshotTest`)|I.rst.snapshot,V70,V72,V73,C35
T58|x|fork: non-destructive bounded quit (`isParkedInCorner`, position-only corner unhide with `topLeftCorner` offset, bounded 500 ms AX completion via `defer`) + `@MainActor TerminationCoordinator` (`.cleanMenuQuit`, `.willTerminate`, `SIGTERM` `DispatchSource`, `.crash` skips sync AX & snapshot save, remove `SIGKILL` intercept) + tests (`swift test --filter TerminationCoordinatorTest`)|V68,V69,C34
T59|x|fork: structured `PrivateSpace.recoverFromJournal()` returning `{restoredIds, strandedIds}` and preserving stranded journal entries ahead of `getOrCreate()` + unit tests (`swift test --filter PrivateSpaceRecoveryTest`)|V71,C37
T60|x|fork: `StartupPhase` readiness barrier (`loading → restoring → ready`), cold-start lock check, `initAppBundle` restore wiring (`bindFrozenContainer`, skip callbacks for matched windows, skip `smartLayoutAtStartup`, reset stale `closedWindowsCache`, socket start after restore) + unit tests incl. focused-window-first & concurrent activation (`swift test --filter SessionRestoreTest`)|V70,V71,V72,C36,C37
T61|x|fork: `SnapshotCheckpointer` (commit-point trigger, monotonic `checkpointGeneration`, serialized writer, 1 s debounce + 5 s ceiling, synchronous quit flush, full C37 gates) + native `templateAdoption` on first matching `set-workspace-template` push + tests (`swift test --filter SnapshotCheckpointerTest`)|V69,V73,C37
T62|x|fork: immutable `session` provenance object on `list-workspace-templates --json` (`restored`, `source-instance`, `checkpoint-generation`, `window-ids-stable`, `restored-window-ids`, `unmatched-window-ids`) using startup-latched `experimentalNativeTabs` + tests (`swift test --filter WorkspaceTemplateCommandTest`)|I.rst.probe,V70,V74,C39
T63|x|daemon: `native::Listing.session` (`serde(default)`), `state.json` `server_provenance`, `RestartGate` state machine (server-gen tagging, event buffering, `pre-layout` empty while pending, bounded `Unknown` retry, observe/dry-run safety, provenance check, unmatched startup arrival judging, V51/V67 fallback) + worker/pass tests (`cargo test`)|I.rst.probe,V74,V82,C39
T64|x|config: remove legacy `aerospace-top-gap.sh` from `~/.config/aerospace/aerospace.toml` `after-startup-command` and verify clean `outer.top` baseline on restart|V75,C32
T65|x|fork: Layer 2 prototype (`script/prototype-placement-recall.py`) measuring labeled multi-window + single-window recall rate for batch 8 px frame + order matching (blocking gate ≥ 80%; record in `.scratch/placement-recall/RESULT.md`)|I.mem.proto,V80
T66|.|fork: `remember-window-placements = false` config option in `Config.swift` + `parseConfig.swift` + `docs/guide.adoc` (+ `./generate.sh` if generated) + config parse & reload tests (`swift test --filter PlacementConfigTest`)|I.mem.cfg,V76
T67|.|fork: `PlacementMemory` `Codable` store (`~/Library/Application Support/AeroSpace/window-placements.json`, 32-window/128-app LRU, atomic write) + injectable-clock 10 s settled state machine with shrink/empty/timeout/lock guards + tests (`swift test --filter PlacementMemoryStoreTest`)|I.mem.store,V77,V78,C35,C37,C38
T68|.|fork: Layer 2 recorder wiring (`refresh` / session hooks, `didTerminateApplicationNotification` per-PID tracking, config reload `true → false` timer cancellation) + tests (`swift test --filter PlacementRecorderTest`)|V76,V78,V79,C37
T69|.|fork: Layer 2 batch frame-then-order matcher (`PlacementRecallEngine`, 8 px pass 1 + Manhattan tie-break + order pass 2, Layer 1 slot reservation, 60 s startup / 30 s relaunch PID gates) + tests (`swift test --filter PlacementRecallTest`)|V79,V80,C33
T70|.|fork: `CallbackIntent` tracking in `onWindowDetected` + shared `applyPlacementMemoryIfEligible` hook inside `withRulesPending` (both `MacWindow.getOrRegister` and `validateStillPopups`) with focus preservation + tests (`swift test --filter PlacementIntentTest`)|V81,C33
T71|x|fork: full debug test suite (`./build-debug.sh -Xswiftc -warnings-as-errors && ./swift-test.sh`) + release build & install (`aerospace-release-install`)|C40,T56-T62
T72|x|daemon: full test & clippy gate (`cargo test && cargo clippy --all-targets`) + install updated daemon binary|C40,T63
T73|x|acceptance: Layer 1 live matrix against installed revisions (rerun both full suites; MenuBar quit, `osascript quit`, `SIGTERM`, `SIGKILL` after checkpoint, lock/unlock, partial restore + window opened while down on `T`, changed monitor topology, stock/older fork fallback, `experimental-native-tabs` toggle; verify zero fullscreen blowup, `Chrome 267858` & unruled `T` apps & `C`/`S` manual splits survive, `rule_floated` intact, 0 `gaps-writer` warnings) (simulated `dieT` moved to T79, user ruling 2026-12-15)|V68-V75,V83,V84,V85,C40,T56-T64,T71,T72,T76,T77,T78,B16,B17,B18,B19
T74|.|acceptance: Layer 2 live check in `aero-probe` VM (multi-window + single-window apps across 3 workspaces, quit+relaunch within 30 s, slow quit > 10 s shrink guard, foreground relaunch targeting hidden workspace without focus jump, reboot with 60 s startup recall)|V76-V81,T65-T71
T76|x|fork: V83 stranded-gate re-evaluation (`PrivateSpace` + `SnapshotCheckpointGates`) + failing-first test (`swift test --filter PrivateSpaceRecoveryTest`) + full fork suite + release install (`aerospace-release-install`) w/ stale snapshot moved aside before restart|V83,C37,C40,B16
T77|x|fork: V84 apply snapshot monitor→visible-workspace match before startup registration + failing-first test (unmatched window on a monitor whose fresh visible ws ≠ saved one lands on the saved one; `on-window-detected` move still wins) (`swift test --filter SessionRestoreTest`) + full fork suite + release install|V84,V71,V72,C40,B18
T78|x|daemon: V85 carry rule floats by (workspace, app) across a restored-session fallback (`Verdict::Fallback.restored`, `TilingMemory.carried_floats`, adoption in `plan_converge` first-run only) + failing-first tests + `cargo test && cargo clippy --all-targets` + install (fresh inode + `codesign -s -`)|V85,V74,V67,V1,C5,C40,B19
T79|x|acceptance: simulated `dieT` crash live check (user ruling 2026-12-15: unit tests not enough): debug or trigger build that calls `dieT` on the desk or the devbox VM; verify the crash skips the snapshot save and synchronous AX waits, the next start restores the last good checkpoint, and the private-space journal stays intact|V68,V69,V71,C34
T75|x|docs & cleanup: record acceptance evidence in `.scratch/restart-persistence/RESULT.md`, close/comment on `noomz/aerospace-responsive#19` and `noomz/AeroSpace#10`, verify clean git status in both repos|C32,T73,B15

## §B bugs

id|date|cause|fix
-|-|-|-
B13|2026-12-14|AeroSpace restart scrambled windows (some fullscreen, some messy tiling): `beforeTermination` ran legacy fullscreen-resize loop omitting `monitorVisibleRect.topLeftCorner`, release builds ignored `SIGTERM`/`osascript quit`, startup drew un-reconciled tree before daemon ran (4–7 s), `aerospace-top-gap.sh` clashed with `[gaps]`|V68,V69,V71,V74,V75
B14|2026-12-15|V74 saved `server_provenance` only at gate resolution or when one already existed: daemon installed w/o provenance → first AeroSpace restart compares `source-instance` vs none → fallback drops `rule_floated` (would fail T73)|V82
B15|2026-12-15|T65 prototype missed ≥80% bar (18/36 = 50.0%; multi-window 9/27 = 33.3%): AppKit `NSPersistentUIManager` (TextEdit/Preview/Terminal) ignores `AXUIElement` frame writes (Pass 1 = 0/21) and restores newly created windows in reversed `CGWindowID` order (Pass 2 = 3/21); Safari + single-window autosave apps hit 15/15 (Pass 1 14/14 at 0 px); baseline `refresh()` does 0 frame/title reads and lacks true per-app registration batching|Layer 2 (T66-T70, T74) deferred to #10; future V80 prototype must test daily drivers (Chrome/kitty/VS Code) at 0 ms creation + evaluate Pass 0 salted `AXDocument`/unique-title hash
B16|2026-12-15|After SIGKILL restart `PrivateSpace.restore` tagged 12 hidden-workspace windows stranded (post-move `spaceIds` disjoint from user Spaces) though new PrivateSpace held them (journal space 4699 `windowIds`) and they unhid fine; `hasStrandedRecoveryWindows` latches for server lifetime (`PrivateSpace.swift:51`, ⊥ re-check) → C37 gate blocks every checkpoint incl. quit `flushSync` → snapshot stays at dead instance gen 10 → next restart restores stale tree + daemon sees `source-instance` ≠ saved provenance → V74 fallback drops `rule_floated`|V83
B17|2026-12-15|T73 cell C: snapshot gen 10 recorded focus `1`/277760 ~2 s after live focus read `T`/276904 (after 2× `workspace-back-and-forth`); daemon ran 0 commands meanwhile; restore reproduced gen 10 faithfully. Cause unknown (suspect late macOS activation of Firefox from first back-and-forth)|closed 2026-12-15: not reproduced in C3, E, F or A3–C4; later focus diffs were user clicks (user ruling)
B18|2026-12-15|T73 cell D: TextEdit window opened while AeroSpace was down at frame (400,300,1000×600) on Studio (center on Studio, T visible there) arrived tiled on ws `1` on built-in, beside Firefox: startup registration (`MacWindow.getOrRegister`, `isStartup` → `monitorApproximation.visibleWorkspace`) runs before `applyPendingRestoreIfNeeded` sets saved visibility, so Studio most likely still showed its fresh-start ws `1` (inferred from code order + landing ws, not observed); restore then moved ws `1` (with the orphan) back to built-in → T exclusive tiling never saw the arrival|V84
B19|2026-12-15|T73 cell H (`experimental-native-tabs` toggle): V74 fallback cleared `rule_floated`, but Layer 1 AeroSpace restored the float on T (274943 stayed floating), so `plan_converge` (only tiled or already-rule-floated candidates) saw a user float, issued no command, and recorded nothing → `rule_floated` = {} for good; retile-on-leave lost. Same loss on any fallback after a restored session (e.g. provenance mismatch, B16)|V85
