# Exclusive tiling: the daemon owns the rule, an AeroSpace fork supplies move events

Exclusive tiling must act when a window moves into a workspace or leaves it, but AeroSpace's `subscribe`
stream has no event for either: moving an unfocused window, or `move-node-to-workspace` without
`--focus-follows-window`, emits nothing. We keep the rule, its config, its memory of which windows it
floated, and its `explain`/`reconcile`/`status` surfaces in this daemon, and add `window-moved` and
`window-closed` events to a fork of AeroSpace to feed it. Against AeroSpace without those events the rule
is inert and `status`/`explain` warn; there is no fallback mode.

## Considered Options

- **Rule inside AeroSpace (Swift, per-refresh pass).** Complete coverage with no events, but invisible to
  this tool's surfaces, and its memory dies with each AeroSpace restart.
- **Daemon only, re-scan on the events that do exist.** Works on stock AeroSpace, but a window moved to a
  visible workspace on another monitor stays wrong until that workspace is focused.
- **Daemon only, plus a periodic sweep.** Closes the gaps but breaks the README's "never poll" promise.

## Consequences

- The fork delta is permanent: upstream closed PRs adding `window-moved` (#2162) and `window-closed`
  (#2181, #2199) unmerged, and the maintainer objected to `window-closed`.
- Stock-AeroSpace users of this tool cannot use exclusive tiling until upstream ships equivalent events.
