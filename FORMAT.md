# Spec format

Reference for `SPEC.md` used by `/spec`, `/build`, `/check`, and `/backprop`.

## Layout

Single-file layout at repo root (`SPEC.md`), organized into dated feature sections (`# SPEC: <feature>`). All ids (`C<n>`, `V<n>`, `T<n>`, `B<n>`, `I.<name>`) are globally unique and allocated monotonically above the repository-wide maximum, independent of physical section position (amendments to earlier sections may carry higher ids than later sections). Switch to split layout (`spec/C.<area>.md`, `spec/T.done.md`, `spec/B.md`) only when explicitly migrated.

## Sections

Each `# SPEC: <feature>` block contains these sections in order:

- `§G`. Goal. One terse line stating what the feature achieves.
- `§C`. Constraints. Stack, repo ownership, branch base, module boundaries, compatibility limits, verification commands, and non-goals (`C<n>`).
- `§I`. Interfaces. External and cross-repo contracts keyed as `I.<area>.<name>`, with exact paths, JSON/TOML schemas, types, flags, and commands.
- `§V`. Invariants. Monotonic numbered rules (`V<n>`) that unit tests, integration tests, or static checks assert. Never reuse an id.
- `§T`. Tasks. Optional `Order (<name>): T<a1>, T<a2>, ...` line followed by a Markdown pipe table `id|status|task|cites`. Status values are `.` (pending), `~` (in progress), and `x` (done). Each `cites` cell lists the `V<n>`, `C<n>`, and `I.<name>` ids that task owns or touches.
- `§B`. Bugs (backprop log). Pipe table `id|date|cause|fix` with monotonic `B<n>` ids. Appended by `/backprop` when verification fails or a bug is reported.

## Multi-section task selection

When `SPEC.md` holds multiple `# SPEC:` sections with open `.` rows:

1. `/build §T.<n>` runs only `T<n>`.
2. `/build --next` picks the first open (`.` or `~`) id from the latest `Order (...):` line; open rows outside that line stay deferred until explicitly targeted by `§T.<n>` or until every ordered row is `x`.
3. `/build --all` executes the latest `Order (...):` line in order and does not implicitly pull in deferred rows from earlier feature sections unless named.

## Caveman notation

Use terse clauses in `SPEC.md` and preserve file paths, identifiers, flags, schemas, and commands verbatim in backticks.

| Symbol | Meaning |
|---|---|
| `∀` | for all |
| `∃` | exists |
| `→` | implies or transitions to |
| `!` | must hold |
| `⊥` | forbid or never |
| `∈` / `∉` | in / not in |
| `⊆` | subset of |
| `≤` / `≥` / `≠` | comparison |

## Build contract

1. `/build` reads `SPEC.md` and `FORMAT.md`, selects tasks per the rule above, and flips only the `status` cell in `§T` (`.` to `~`, then `~` to `x` after verification passes). Non-status artifacts (prototype measurements, acceptance logs) live outside `SPEC.md` (e.g., `.scratch/` or `docs/`).
2. Each task flips to `x` only when its build/typecheck and targeted verification command exit 0, and new or updated tests cover its cited `§V` invariants.
3. On verification failure caused by a spec gap or wrong assumption, invoke `/backprop` to append `§B` and `§V` before retrying.
4. The final acceptance task reruns the full test suites in every touched repo against the installed revisions (`cargo test && cargo clippy --all-targets` in `aerospace-responsive`, `./build-debug.sh -Xswiftc -warnings-as-errors && ./swift-test.sh` in `../AeroSpace`) and verifies live behavior end-to-end.
