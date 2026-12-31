---
name: Debug UI with the Stdin Driver
description: Drive the running diffslicer-desktop app headlessly over stdin to reproduce and debug UI interactions that don't apply or don't paint (dropdowns, theme picks, settings writes) — use when a click or selection looks wired but has no visible effect, or when a visible surface needs checking in the real app rather than in a unit test.
---

# Debugging the desktop UI with the stdin driver

gpui-kit's driver (`gpui_kit::driver`) runs the real app and answers
one JSON reply per stdin line — clicks, finds, appearance flips. It
sees the app exactly as the user does, including state a unit test
cannot reach (window dispatch, popup menus, persisted settings). Use
it to reproduce a no-op interaction, then bisect where the call chain
stops. Prefer a UI integration test for behavior that must stay
correct; the driver is for seeing and isolating.

## Setup

The `driver` feature is already declared in
`crates/diffslicer-desktop/Cargo.toml`:

```toml
[features]
driver = ["gpui-kit/driver"]
```

It starts only in debug builds with `GPUI_KIT_DRIVER` set. The first
run compiles the driver dependencies (~25 s); later runs are fast.

## Running a script

Keep scripts in `/tmp` (never in the repo), one command per line:

```sh
cat > /tmp/check-theme.txt <<'EOF'
click label:Settings
wait 400
click label:"UI settings"
wait 400
click label:"Theme: Gruvbox Dark"
wait 400
click role:menuitem label:"Gruvbox Light"
wait 500
find role:button label:"Theme: Gruvbox Light"
EOF

GPUI_KIT_DRIVER=stdin GPUI_KIT_DRIVER_SIZE=1200x800 \
  cargo run --bin diffslicer-desktop --features driver < /tmp/check-theme.txt
```

- One JSON reply per line on stdout; exit status is 1 if any command
  failed, but later commands still run. Filter with `python3`/`jq`
  when the `find` dumps are large.
- `GPUI_KIT_DRIVER_SIZE=WxH` fixes the window size so results are
  comparable between runs.

## Commands used in practice

| Command | Effect |
|---|---|
| `click label:X` / `click role:menuitem label:"Gruvbox Light"` | Click the element's center. Values with spaces go in quotes. |
| `find role:button` / `find role:menuitem` | List matching elements with `role`, `label`, `bounds`, `visible`, `checked`. Discover labels first — don't guess them. |
| `wait <ms>` | Let frames pass (after opening a menu or a page). |
| `appearance light\|dark` | Flip the theme mode. |
| `screenshot <file.png>` | Saves the current frame — **not implemented on headless Linux** (`render_to_image not implemented for this platform`). Fall back to `find` + logs. |

Selectors: `label:` (exact accessible label), `role:` (case/separator
insensitive), `id:`, `nth=N`, `within=<id>`. Clicks within 500 ms and
4 px of the previous one count as double/triple clicks.

## Discovering labels — the trap that costs a round trip

Setting fields do not label their button with the bare value. The
theme dropdown reports as **`Theme: <selected>`** (accessibility
label is `title + selected option`), and menu items are
`role:menuitem` with the plain name. `find label:System` therefore
fails even when the field is on screen — run `find role:button`
first, read the real labels, then click by them.

## Bisecting a no-op interaction

When a selection persists but nothing visibly changes, work outward
from the observable:

1. **Did the handler run at all?** Check persisted state first
   (`~/.cache/diffslicer-desktop/settings.json` — `set_theme` saves
   *before* applying). If it persisted, the field's write path ran;
   the break is downstream of the save.
2. **Does the field re-label?** `find role:button label:"Theme: X"`
   after the click proves the read path sees the new value.
3. **Does the effect fire?** Add a temporary `tracing::info!` at the
   entry of the suspected function (e.g. `apply_named` in
   `theme.rs`), rebuild, drive the interaction, grep the log. If it
   never prints, the call is dropped between the handler and the
   effect — look for a swallowed `Result`, an early return, or a
   re-entrant update (below). If it prints but nothing changes, the
   bug is in the effect itself.
4. Remove the debug log before finishing. `apply_named` should end
   up with no `tracing::info!` in it.

### The re-entrant `window_handle.update` trap

A `window_handle.update(cx, …)` called from inside a click handler
silently fails: while the window's own events dispatch, the window is
already taken out of the update map, so the nested update reports
“window not found” and drops the closure — especially treacherous
when the caller does `let _ = …` and discards the error. The theme
picker did exactly this in `apply_theme_pref`, so picks persisted
but never painted.

Fix pattern: don't route through `window_handle.update` from an
event handler. If the callee only needs appearance, read it from the
platform directly (`cx.window_appearance()`); if it only needs the
global state, call it with `cx` directly. `theme::apply` /
`theme::follow_system` take no `Window` for this reason.

## Pitfalls

- **The driver uses the real cache.** Runs read and write
  `~/.cache/diffslicer-desktop/settings.json` (and recent projects).
  A previous run's pin changes the next run's starting state — back
  the file up before driving and restore it afterwards.
- **Screenshots on Linux** may fail in a headless environment; use
  `find` results and logs as evidence instead of assuming a missing
  screenshot means a missing effect.
- **Enabling the feature touches `Cargo.lock`** (pulls
  `env_logger`/`env_filter`). That diff is expected and harmless.
- The driver does not move the system pointer and, on macOS only,
  keeps the app in the background; on Linux it activates normally.
