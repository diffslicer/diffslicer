//! The theme policy: an explicit Settings choice wins; with none, the app
//! follows the system appearance. The Linux wayland backend reads the
//! color scheme via xdg-desktop-portal and fires the window's appearance
//! observers whenever it flips — the root registers one (see
//! [`DiffslicerApp::watch_system_appearance`](crate::app::DiffslicerApp::watch_system_appearance))
//! and routes flips back through [`apply`].

use gpui_kit::{component::Theme, component::ThemeMode, component::theme::ThemeRegistry};

/// The Gruvbox theme set (light + dark), embedded from `themes/gruvbox.json`
/// — generated from the stock themes with every color remapped onto the
/// Gruvbox scales, syntax highlighting included.
const GRUVBOX_THEMES: &str = include_str!("../themes/gruvbox.json");

/// The Catppuccin theme set (Latte, Frappe, Macchiato, Mocha), embedded
/// from `themes/catppuccin.json` — same remapping onto the official
/// Catppuccin flavors. Registered alongside Gruvbox but never made the
/// System default; they are selectable pins in Settings.
const CATPPUCCIN_THEMES: &str = include_str!("../themes/catppuccin.json");

/// Install the Gruvbox themes as the defaults: register them, then point
/// the light/dark slots at them so a `None` (System) policy resolves to
/// Gruvbox instead of the stock grayscale. Pinned themes — Gruvbox or
/// stock — still swap their mode's slot through [`apply_named`]. Called
/// once from `main`, after `gpui_kit::init` and before any window opens.
pub fn install_gruvbox(cx: &mut gpui_kit::App) {
    let registry = ThemeRegistry::global_mut(cx);
    if let Err(err) = registry.load_themes_from_str(GRUVBOX_THEMES) {
        tracing::error!("failed to load the Gruvbox themes: {err}");
        return;
    }
    let (light, dark) = (
        registry.themes().get("Gruvbox Light").cloned(),
        registry.themes().get("Gruvbox Dark").cloned(),
    );
    if let (Some(light), Some(dark)) = (light, dark) {
        let theme = Theme::global_mut(cx);
        theme.light_theme = light;
        theme.dark_theme = dark;
    } else {
        tracing::error!("the Gruvbox themes did not register");
    }
}

/// The topbar logo asset for a theme: one raster per registered
/// theme, recolored from the same geometry (see
/// `logo-{slug}.png` in `icons/logos/`). Unknown themes fall back to the
/// base `logo.png` (the Gruvbox Light painting of `images/logo.svg`).
pub fn logo_png_for(theme_name: &str) -> &'static str {
    match theme_name {
        "Default Light" => "logo-default-light.png",
        "Default Dark" => "logo-default-dark.png",
        "Gruvbox Light" => "logo-gruvbox-light.png",
        "Gruvbox Dark" => "logo-gruvbox-dark.png",
        "Catppuccin Latte" => "logo-catppuccin-latte.png",
        "Catppuccin Frappe" => "logo-catppuccin-frappe.png",
        "Catppuccin Macchiato" => "logo-catppuccin-macchiato.png",
        "Catppuccin Mocha" => "logo-catppuccin-mocha.png",
        _ => "logo.png",
    }
}

/// The animated loading-logo asset for a theme: the same per-theme
/// recoloring as [`logo_png_for`], as a frame-by-frame GIF. Unknown
/// themes fall back to the base `logo-animated.gif`.
pub fn logo_animated_for(theme_name: &str) -> &'static str {
    match theme_name {
        "Default Light" => "logo-default-light.gif",
        "Default Dark" => "logo-default-dark.gif",
        "Gruvbox Light" => "logo-gruvbox-light.gif",
        "Gruvbox Dark" => "logo-gruvbox-dark.gif",
        "Catppuccin Latte" => "logo-catppuccin-latte.gif",
        "Catppuccin Frappe" => "logo-catppuccin-frappe.gif",
        "Catppuccin Macchiato" => "logo-catppuccin-macchiato.gif",
        "Catppuccin Mocha" => "logo-catppuccin-mocha.gif",
        _ => "logo-animated.gif",
    }
}

/// Register the Catppuccin flavors alongside Gruvbox. They are pins
/// only — the System default stays Gruvbox, so the light/dark slots
/// are left alone. Called from `main`, right after
/// [`install_gruvbox`].
pub fn install_catppuccin(cx: &mut gpui_kit::App) {
    if let Err(err) = ThemeRegistry::global_mut(cx).load_themes_from_str(CATPPUCCIN_THEMES) {
        tracing::error!("failed to load the Catppuccin themes: {err}");
    }
}

/// Apply the policy: a pinned theme is swapped into its mode's slot and
/// the mode switched; `None` follows the system appearance. Both paths
/// end with the row-contrast boost and the link accent.
///
/// Takes no `Window`: the appearance fallback in
/// `Theme::sync_system_appearance` reads the platform directly, and
/// routing this through `window_handle.update` silently dropped the
/// call whenever it arrived from inside a click — the window is
/// already taken out of the update map while its own events dispatch,
/// so the nested update reported “window not found”.
pub fn apply(pinned: Option<&str>, cx: &mut gpui_kit::App) {
    match pinned {
        Some(name) => apply_named(name, cx),
        None => follow_system(cx),
    }
}

/// Follow the system appearance: sync the theme to it, boost the
/// active-row contrast, and lay the link accent over the result.
pub fn follow_system(cx: &mut gpui_kit::App) {
    Theme::sync_system_appearance(None, cx);
    boost_active_row_contrast(cx);
    apply_link_accent(cx);
}

/// Apply a registered theme by name: swap it into its mode's slot and
/// switch mode — the registry lookup and the swap are the whole
/// mechanism. An unknown name is ignored: the current theme stands.
pub fn apply_named(name: &str, cx: &mut gpui_kit::App) {
    let Some(theme) = ThemeRegistry::global(cx).themes().get(name).cloned() else {
        tracing::warn!("the theme `{name}` is not in the registry — ignoring it");
        return;
    };
    {
        let current = Theme::global_mut(cx);
        if theme.mode.is_dark() {
            current.dark_theme = theme.clone();
        } else {
            current.light_theme = theme.clone();
        }
    }
    let mode = if theme.mode.is_dark() {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);
    boost_active_row_contrast(cx);
    apply_link_accent(cx);
}

/// Whether `name` is a theme the registry actually carries — a saved
/// name that no longer exists is stale, and the policy falls back to the
/// system rather than rendering an unknown theme.
pub fn is_registered(name: &str, cx: &gpui_kit::App) -> bool {
    ThemeRegistry::global(cx).themes().contains_key(name)
}

/// The stock theme tints the selected list row so faintly (~20% opaque)
/// it barely reads against the background; raise the opacity so the
/// chunk under review is obviously the active one. `Theme::update` keeps
/// colors, tokens, and the Base projection in step and refreshes every
/// window.
pub fn boost_active_row_contrast(cx: &mut gpui_kit::App) {
    Theme::update(cx, |theme| {
        theme.list_active.a = 0.6;
    });
}

/// The link color sits at the text color in the stock themes, so a
/// link in the conversation paints in the body text and reads as plain
/// prose — only the pointer betrays it. A username escapes this
/// because the button's link variant carries a solid underline of its
/// own. Give links a color of their own — a blue that reads on every
/// installed palette, Gruvbox and Catppuccin alike (their blues sit
/// in the same hue family, so the hover and active lifts ride the
/// same scale) — and they read as links everywhere: comments, the
/// description, anywhere the conversation renders Markdown. Runs
/// beside the row boost on every theme swap and appearance flip, so
/// the accent survives both.
#[allow(clippy::unreadable_literal)] // the literals are hex color codes
pub fn apply_link_accent(cx: &mut gpui_kit::App) {
    Theme::update(cx, |theme| {
        let (link, hover, active) = if theme.is_dark() {
            (0x89B4FA, 0x74C7EC, 0xF38BA8)
        } else {
            (0x1E66F5, 0x209FB5, 0xD20F39)
        };
        theme.link = accent(link);
        theme.link_hover = accent(hover);
        theme.link_active = accent(active);
    });
}

/// A hex triple as the theme's link color, opaque.
fn accent(hex: u32) -> gpui_kit::Hsla {
    gpui_kit::Hsla::from(gpui_kit::rgb(hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gruvbox installs as the System default: both variants register,
    /// and the light/dark slots the appearance policy reads point at
    /// them, not at the stock themes.
    #[gpui_kit::test]
    #[allow(clippy::needless_pass_by_ref_mut)]
    fn install_gruvbox_registers_and_defaults_to_it(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(super::install_gruvbox);
        let (registered, light_name, dark_name) = cx.update(|cx| {
            let registry = ThemeRegistry::global(cx);
            let registered = ["Gruvbox Light", "Gruvbox Dark"]
                .iter()
                .map(|name| registry.themes().contains_key(*name))
                .collect::<Vec<_>>();
            let theme = Theme::global(cx);
            (
                registered,
                theme.light_theme.name.to_string(),
                theme.dark_theme.name.to_string(),
            )
        });
        assert!(
            registered.iter().all(|found| *found),
            "both Gruvbox themes register"
        );
        assert_eq!(light_name, "Gruvbox Light");
        assert_eq!(dark_name, "Gruvbox Dark");
    }

    /// The Catppuccin flavors register alongside Gruvbox without
    /// becoming the System default, and Latte / Mocha apply their
    /// backgrounds when picked.
    #[gpui_kit::test]
    #[allow(clippy::needless_pass_by_ref_mut)]
    fn catppuccin_flavors_register_and_apply(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(super::install_gruvbox);
        cx.update(super::install_catppuccin);
        let registered = cx.update(|cx| {
            let registry = ThemeRegistry::global(cx);
            [
                "Catppuccin Latte",
                "Catppuccin Frappe",
                "Catppuccin Macchiato",
                "Catppuccin Mocha",
            ]
            .iter()
            .map(|name| registry.themes().contains_key(*name))
            .collect::<Vec<_>>()
        });
        assert!(
            registered.iter().all(|found| *found),
            "all four Catppuccin flavors register"
        );
        assert_eq!(
            cx.update(|cx| Theme::global(cx).light_theme.name.to_string()),
            "Gruvbox Light",
            "Catppuccin does not take the System default"
        );
        cx.update(|cx| super::apply_named("Catppuccin Latte", cx));
        assert_eq!(
            cx.update(|cx| Theme::global(cx).colors.background),
            accent(0xEF_F1_F5)
        );
        cx.update(|cx| super::apply_named("Catppuccin Mocha", cx));
        assert_eq!(
            cx.update(|cx| Theme::global(cx).colors.background),
            accent(0x1E_1E_2E)
        );
    }

    /// Every registered theme maps to its own logo assets, and an
    /// unknown name falls back to the base painting.
    #[test]
    fn logo_assets_follow_the_theme_name() {
        for (name, png, gif) in [
            (
                "Default Light",
                "logo-default-light.png",
                "logo-default-light.gif",
            ),
            (
                "Default Dark",
                "logo-default-dark.png",
                "logo-default-dark.gif",
            ),
            (
                "Gruvbox Light",
                "logo-gruvbox-light.png",
                "logo-gruvbox-light.gif",
            ),
            (
                "Gruvbox Dark",
                "logo-gruvbox-dark.png",
                "logo-gruvbox-dark.gif",
            ),
            (
                "Catppuccin Latte",
                "logo-catppuccin-latte.png",
                "logo-catppuccin-latte.gif",
            ),
            (
                "Catppuccin Frappe",
                "logo-catppuccin-frappe.png",
                "logo-catppuccin-frappe.gif",
            ),
            (
                "Catppuccin Macchiato",
                "logo-catppuccin-macchiato.png",
                "logo-catppuccin-macchiato.gif",
            ),
            (
                "Catppuccin Mocha",
                "logo-catppuccin-mocha.png",
                "logo-catppuccin-mocha.gif",
            ),
        ] {
            assert_eq!(super::logo_png_for(name), png, "{name}");
            assert_eq!(super::logo_animated_for(name), gif, "{name}");
        }
        assert_eq!(super::logo_png_for("Some Future Theme"), "logo.png");
        assert_eq!(
            super::logo_animated_for("Some Future Theme"),
            "logo-animated.gif"
        );
    }

    /// Changing into either Gruvbox mode applies its palette — the
    /// embedded JSON parses and every color resolves, rather than
    /// falling back to the stock grays.
    #[gpui_kit::test]
    #[allow(clippy::needless_pass_by_ref_mut)]
    fn gruvbox_themes_apply_their_backgrounds(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(super::install_gruvbox);
        cx.update(|cx| Theme::change(ThemeMode::Dark, None, cx));
        let dark = cx.update(|cx| {
            let theme = Theme::global(cx);
            (
                theme.is_dark(),
                theme.theme_name().to_string(),
                theme.colors.background,
            )
        });
        assert!(dark.0);
        assert_eq!(dark.1, "Gruvbox Dark");
        assert_eq!(dark.2, accent(0x28_28_28));
        cx.update(|cx| Theme::change(ThemeMode::Light, None, cx));
        let light = cx.update(|cx| {
            let theme = Theme::global(cx);
            (
                !theme.is_dark(),
                theme.theme_name().to_string(),
                theme.colors.background,
            )
        });
        assert!(light.0);
        assert_eq!(light.1, "Gruvbox Light");
        assert_eq!(light.2, accent(0xFB_F1_C7));
    }

    /// Selecting a theme of the other mode applies it at once: the
    /// background follows the picked theme in both directions, not
    /// just when the mode already matches.
    #[gpui_kit::test]
    #[allow(clippy::needless_pass_by_ref_mut)]
    fn apply_named_switches_across_modes(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(super::install_gruvbox);
        let background =
            |cx: &mut gpui_kit::TestAppContext| cx.update(|cx| Theme::global(cx).colors.background);
        cx.update(|cx| Theme::change(ThemeMode::Dark, None, cx));
        assert_eq!(
            background(cx),
            accent(0x28_28_28),
            "starts on the dark background"
        );
        cx.update(|cx| super::apply_named("Gruvbox Light", cx));
        assert_eq!(
            background(cx),
            accent(0xFB_F1_C7),
            "picking a light theme applies its background at once"
        );
        cx.update(|cx| super::apply_named("Gruvbox Dark", cx));
        assert_eq!(
            background(cx),
            accent(0x28_28_28),
            "picking a dark theme applies its background at once"
        );
    }

    /// The stock theme is grayscale — its link color sits at the text
    /// color, so a link paints as plain prose. The accent must pull links
    /// off that: after the policy runs, a link carries a color of its own
    /// (a saturated blue, not the achromatic gray of the text around it).
    // The test macro hands the context over as `&mut`; this test only
    // reads from it, hence the allow on the nursery's ref-mut lint.
    #[allow(clippy::needless_pass_by_ref_mut)]
    #[gpui_kit::test]
    fn the_link_accent_gives_links_a_color_of_their_own(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(super::apply_link_accent);
        let link = cx.update(|cx| {
            use gpui_kit::component::ActiveTheme as _;
            cx.theme().link
        });
        assert!(
            link.s > 0.3,
            "a link must carry an accent of its own, not the grayscale of the text — got {link:?}"
        );
    }
}
