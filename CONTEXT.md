# aerospace-responsive

## Language

**Pin**:
A workspace marked so its layout is never changed by a pass; placement and **exclusive tiling** still apply.
_Avoid_: lock

**Exclusive tiling**:
A workspace rule where only windows its **tiling allowlist** admits, within each entry's **tile limit**, tile; every other window arriving on that workspace gets the rule's **else-action**.
_Avoid_: pin layout, pinned app

**Tiling allowlist**:
The ordered entries naming which windows may tile on a workspace under **exclusive tiling**: each names an app, optionally narrowed by window title. The first entry a window matches governs it.

**Tile limit**:
The most windows of one **tiling allowlist** entry that may tile on the workspace at once; windows beyond it get the **else-action**. A limit of 0 carves windows out: they match, but never tile.
_Avoid_: max windows, slot count

**Else-action**:
What **exclusive tiling** does to a window the **tiling allowlist** does not admit, or that would exceed its **tile limit** (e.g. float it).

**Rule-floated window**:
A window an **else-action** floated that has not since been tiled, by you or by moving somewhere it may tile. The rule only ever undoes its own floats, never yours.
_Avoid_: auto-floated

**Workspace template**:
A per-workspace rule that names the tiling tree to build there: a root orientation and nested containers of **slots**. On its triggers the workspace gets a **rebuild**; between them, hand-made changes stay.
_Avoid_: saved layout, snapshot

**Slot**:
One leaf of a **workspace template**'s tree; it names an app, optionally narrowed by window title. A slot holds every tiled window it matches, and a window goes to the first slot it matches.
_Avoid_: cell, pane

**Rest windows**:
The tiled windows on a **workspace template**'s workspace that no **slot** matches; a rebuild puts them at the end of the root.

**Rebuild**:
Flatten a workspace, then build its **workspace template**'s tree again from its tiled windows.
_Avoid_: re-layout, restore

**Native template**:
A **workspace template** held by AeroSpace itself (fork branch `trial/native-templates`), which places each arriving window in its **slot** before the first layout that draws it.
_Avoid_: server template, AeroSpace template

**Owned workspace**:
A workspace whose **native template** is the one the daemon wants, on the running AeroSpace server. While its template applies, AeroSpace is its only tree writer and the daemon sends it no **rebuild**.
_Avoid_: managed workspace, native workspace
