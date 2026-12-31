---
name: Create a Theme
description: How to add a new color theme (palette) to diffslicer-desktop — use when asked to add, port, or recolor a theme (Gruvbox, Catppuccin, …), or when changing a theme's palette in crates/diffslicer-desktop/themes/. Covers the theme JSON, registration, the per-theme logo assets, and tests.
---

# Creating a theme

A theme is three things, all generated from one palette source:

1. A theme-set JSON in `crates/diffslicer-desktop/themes/` — every UI
   color and syntax-highlight token remapped onto the palette.
2. Registration in `theme.rs` (`install_*`) plus a call from `main`.
3. Two logo assets per theme — `icons/logos/logo-{slug}.png` (topbar) and
   `icons/logos/logo-{slug}.gif` (loading animation) — recolored from the
   same geometry. The OS app-icon pack (`icons/app/`: `diffslicer-*.png`, `.ico`,
   `hicolor/`) is **not** theme-aware: never generate per-theme
   copies of it.

## 1. Pick the palette

Take official values from the palette's source (e.g.
catppuccin.com/palette, the gruvbox repo) — never approximate from
memory. Each flavor needs, at minimum:

- A **background scale**: `base` (window), `mantle` (sidebars,
  popovers, muted surfaces), `surface0/1/2` (hover, active rows,
  borders, thumbs).
- A **text scale**: `text`, `subtext1/0`, `overlay0/1/2` for
  foreground, muted text, and line numbers.
- **Accents**: one per role — primary, danger, success, warning,
  info, plus the syntax accents (keyword, string, number, comment,
  function, type).

Dark flavors use bright accents on dark backgrounds; light flavors
use deep accents on light backgrounds. The same hue in both
registers (aqua `#8ec07c` / `#427b58`) keeps the two versions
recognizable as one family.

## 2. Generate the theme JSON

Start from the stock `default-theme.json` in gpui-component
(`gpui-component-1.1.0/src/theme/default-theme.json` in the cargo
registry) and remap **every** `colors` key by role onto the palette
scales — do not remap by hex value, since one stock hex serves
several roles (e.g. `#171717` is foreground in one mode and a
surface in the other). The generators used so far live in
`/tmp/opencode/gen_gruvbox_themes.py` and
`gen_catppuccin_themes.py`: they take the stock themes, replace
`name`/`mode`, set `is_default: false`, and fill `colors` from a
per-mode mapping table. Any key left unmapped falls back to the
stock grays/blue, so assert the mapping covers all keys except
`overlay` (the scrim, kept as-is).

Also remap the `highlight` section: `editor.*` onto the scales,
syntax tokens onto accents (keyword → mauve/purple, function →
blue/aqua, string → green, number/constant → orange/peach,
comment → overlay0, type → yellow). Keep style-only entries
(`emphasis`, `emphasis.strong`) untouched.

Write the result as a `ThemeSet` (`name`, `author`, `themes: [...]`)
to `crates/diffslicer-desktop/themes/<family>.json`. One JSON may
hold several flavors (Latte + Frappe + Macchiato + Mocha).

## 3. Register it

In `theme.rs`, embed the JSON and add an installer next to
`install_gruvbox` / `install_catppuccin`:

```rust
const MY_THEMES: &str = include_str!("../themes/my.json");

pub fn install_my(cx: &mut gpui_kit::App) {
    if let Err(err) = ThemeRegistry::global_mut(cx).load_themes_from_str(MY_THEMES) {
        tracing::error!("failed to load the My themes: {err}");
    }
}
```

Call it from `main`, right after `gpui_kit::init(cx)` and next to
the other installers. Only swap the `light_theme`/`dark_theme`
slots (as `install_gruvbox` does) when the new family should become
the System default; otherwise it is pins-only in Settings and the
dropdown picks it up automatically (options come from the registry,
sorted alphabetically by `sorted_theme_options`).

The link accent in `apply_link_accent` is a global override that
runs on every theme swap — keep it a blue that reads on both the
existing families and the new one, or it reintroduces a foreign
color over the new palette.

## 4. Recolor the displayed logos only

The logo is a cake of diff, so every theme's logo uses the same
semantic bands — **top = green (addition), middle = red (deletion),
bottom = neutral grey** — in that theme's own green/red/grey. Never
blue or teal as a band color: it reads as a third semantic color the
logo does not have, and it is how the first per-theme pass went
wrong. The five roles map from the current `~/difflogocut.svg` /
`~/difflogouncut.svg` hexes (Gruvbox Light today):

| Role | Current hex | Theme choice |
|---|---|---|
| Top band | `#427b58` | The theme's **green** accent |
| Middle band | `#9d0006` | The theme's **red** accent |
| Bottom band | `#076678` | Neutral grey (surface/gray scale) |
| Pale highlight | `#ebdbb2` | Lightest scale color (base/fg0) |
| Outline | `#282828` | Darkest scale color (text/crust) |

Generate **only** the two displayed resources (see
`/tmp/opencode/gen_theme_logos.py`, which holds the full table):

```sh
rsvg-convert -w 472 recolored.svg -o icons/logos/logo-{slug}.png
# animated: render 30 frames at 50 ms with the slice statically
# offset along the SMIL keyframes (out 525 ms, hold 100 ms,
# back 525 ms, rest), then encode with one global palette:
ffmpeg -framerate 20 -i frame-%02d.png \
  -vf "palettegen=max_colors=256:stats_mode=single" -frames:v 1 palette.png
ffmpeg -framerate 20 -i frame-%02d.png -i palette.png \
  -filter_complex "[0:v][1:v]paletteuse" -loop 0 icons/logos/logo-{slug}.gif
```

Slug = theme name lowercased with spaces as hyphens
(`Catppuccin Mocha` → `catppuccin-mocha`). Never regenerate
`diffslicer-*.png`, `.ico`, or `hicolor/` per theme.

Wire it up:

- `theme::logo_png_for` / `theme::logo_animated_for` — match the
  theme name to its asset; unknown names fall back to the base
  `logo.png` / `logo-animated.gif`.
- `AppAssets::load` / `list` in `main.rs` — add the two
  `include_bytes!` arms and the names to `LOGO_ASSETS`.
- The topbar (`ui/topbar.rs`) and `ui::status::animated_logo`
  already resolve through those helpers from `cx.theme().theme_name()`.

## 5. Tests

- Registration + apply: a `#[gpui_kit::test]` calling the installer
  and asserting every flavor is in the registry, then
  `apply_named` into a light and a dark flavor asserting their
  `colors.background` (as in `catppuccin_flavors_register_and_apply`).
- Logo mapping: extend `logo_assets_follow_the_theme_name` with the
  new names.
- Assets: `the_asset_source_carries_every_theme_logo` covers every
  name in `LOGO_ASSETS` automatically once added there.

Then run the standard checks:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo nextest run --workspace
```

Drive the picker with the stdin driver (`debug-ui-driver` skill) to
confirm a selection applies at once, and restore
`~/.cache/diffslicer-desktop/settings.json` afterwards.
