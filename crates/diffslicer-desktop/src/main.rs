#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // hide console window on Windows in release
//! `diffslicer-desktop` — the GPUI desktop front-end for diffslicer.
//!
//! argv is parsed here, before GPUI takes over (GPUI never touches it):
//! an optional single folder argument opens that project directly.
//! Without one, the app opens into its Recent view — unless the LLM
//! config is incomplete, in which case the startup gate holds it in
//! Settings until it validates.

#[cfg(not(test))]
rust_i18n::i18n!("locales", fallback = "en-US");
#[cfg(test)]
rust_i18n::i18n!(
    "locales",
    fallback = "en-US",
    backend = testutil::locale_fixture()
);

#[macro_use]
mod i18n;
mod activity;
mod app;
mod autodownload;
mod cache;
#[cfg(test)]
mod chunk_display;
mod comments;
mod config;
mod dispatch;
mod entity;
mod git_providers;
mod gitea_auth;
mod github_auth;
mod gitlab_auth;
mod highlight;
mod hover_card;
mod http_client;
mod recent;
mod root_guard;
mod screens;
mod settings;
#[cfg(test)]
mod testutil;
mod theme;
mod ui;
mod update;
mod watcher;
mod worker;

use std::{borrow::Cow, path::PathBuf};

use gpui_kit::{
    AppContext as _, AssetSource, SharedString, TaskExt as _, TitlebarOptions, WindowBounds,
    WindowOptions,
    component::input::{Enter, MoveDown, MoveUp},
    px, size,
};

// The default component bundle carries every icon the components reach
// for; the app reaches beyond it: the sidebar's projects-list item
// wants the catalog's List, the command palette the PackagePlus,
// FolderPlus, and Git's trio, the pull-request section's merge and
// close buttons the GitMerge and GitPullRequestClosed, the review
// section's Comment button the MessageSquareText, the review sheet's
// jump arrow the ArrowUpRight, the checks sheet's download button the
// Download, and the sidebar's Checks section the status icons — Clock,
// X, Circle, CircleDot, and CircleMinus — none of them in the bundle,
// and each left out of this list drawing blank. `with_assets` takes a
// single source, so the two compose here: the bundle answers first, the
// extra second.
gpui_kit::assets::icon_assets!(
    CatalogIcons,
    [
        List,
        PackagePlus,
        ArrowUpRight,
        FolderPlus,
        GitPullRequest,
        GitBranch,
        GitFork,
        GitMerge,
        GitPullRequestClosed,
        MessageSquareText,
        Clock,
        X,
        Circle,
        CircleDot,
        CircleMinus,
        Download
    ]
);

/// The app's asset source: the default icon bundle plus the catalog icons
/// the app reaches for beyond it, and the topbar's logo.
///
/// The logos are rasters of `images/logo.svg` rendered at 16× display
/// size (`rsvg-convert -w 472 images/logo.svg -o
/// icons/logos/logo.png`);
/// re-render them whenever the SVG changes. GPUI's `svg()` element
/// paints only a monochrome alpha mask, so the coloured mark rides as
/// a PNG through `img` instead. One static and one animated variant
/// per registered theme (`logo-{slug}.png` / `.gif`, recolored from
/// the same geometry) — only the topbar and loading surfaces display
/// them, so only they get per-theme variants. The loading logo is the
/// same mark with its slice animating to the cut position and back,
/// rendered frame by frame — `img` animates GIF frames, where `svg()`
/// would ignore the SMIL.
struct AppAssets;

/// Every logo asset the app can serve: the base `logo.png` /
/// `logo-animated.gif` (the Gruvbox Light painting of `images/logo.svg`,
/// used as the fallback) plus one static and one animated variant per
/// registered theme, recolored from the same geometry. Only these two
/// resources are displayed in-app, so only they get per-theme
/// variants — the OS app-icon pack stays single-palette.
const LOGO_ASSETS: &[&str] = &[
    "logo.png",
    "logo-animated.gif",
    "logo-default-light.png",
    "logo-default-light.gif",
    "logo-default-dark.png",
    "logo-default-dark.gif",
    "logo-gruvbox-light.png",
    "logo-gruvbox-light.gif",
    "logo-gruvbox-dark.png",
    "logo-gruvbox-dark.gif",
    "logo-catppuccin-latte.png",
    "logo-catppuccin-latte.gif",
    "logo-catppuccin-frappe.png",
    "logo-catppuccin-frappe.gif",
    "logo-catppuccin-macchiato.png",
    "logo-catppuccin-macchiato.gif",
    "logo-catppuccin-mocha.png",
    "logo-catppuccin-mocha.gif",
];

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        let bytes: &[u8] = match path {
            "logo.png" => include_bytes!("../icons/logos/logo.png"),
            "logo-animated.gif" => include_bytes!("../icons/logos/logo-animated.gif"),
            "logo-default-light.png" => include_bytes!("../icons/logos/logo-default-light.png"),
            "logo-default-light.gif" => include_bytes!("../icons/logos/logo-default-light.gif"),
            "logo-default-dark.png" => include_bytes!("../icons/logos/logo-default-dark.png"),
            "logo-default-dark.gif" => include_bytes!("../icons/logos/logo-default-dark.gif"),
            "logo-gruvbox-light.png" => include_bytes!("../icons/logos/logo-gruvbox-light.png"),
            "logo-gruvbox-light.gif" => include_bytes!("../icons/logos/logo-gruvbox-light.gif"),
            "logo-gruvbox-dark.png" => include_bytes!("../icons/logos/logo-gruvbox-dark.png"),
            "logo-gruvbox-dark.gif" => include_bytes!("../icons/logos/logo-gruvbox-dark.gif"),
            "logo-catppuccin-latte.png" => {
                include_bytes!("../icons/logos/logo-catppuccin-latte.png")
            }
            "logo-catppuccin-latte.gif" => {
                include_bytes!("../icons/logos/logo-catppuccin-latte.gif")
            }
            "logo-catppuccin-frappe.png" => {
                include_bytes!("../icons/logos/logo-catppuccin-frappe.png")
            }
            "logo-catppuccin-frappe.gif" => {
                include_bytes!("../icons/logos/logo-catppuccin-frappe.gif")
            }
            "logo-catppuccin-macchiato.png" => {
                include_bytes!("../icons/logos/logo-catppuccin-macchiato.png")
            }
            "logo-catppuccin-macchiato.gif" => {
                include_bytes!("../icons/logos/logo-catppuccin-macchiato.gif")
            }
            "logo-catppuccin-mocha.png" => {
                include_bytes!("../icons/logos/logo-catppuccin-mocha.png")
            }
            "logo-catppuccin-mocha.gif" => {
                include_bytes!("../icons/logos/logo-catppuccin-mocha.gif")
            }
            _ => {
                return match gpui_kit::assets::Assets::get(path) {
                    Some(file) => Ok(Some(file.data)),
                    None => CatalogIcons.load(path),
                };
            }
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = AssetSource::list(&gpui_kit::assets::Assets, path)?;
        paths.extend(CatalogIcons.list(path)?);
        for logo in LOGO_ASSETS {
            if logo.starts_with(path) {
                paths.push((*logo).into());
            }
        }
        Ok(paths)
    }
}

fn main() {
    init_logging();

    // The caches are per-repository now: the old single files — every
    // project's splits in one, every repository's pull requests in one
    // — would stand beside the new layout forever. Remove them.
    cache::splits::remove_legacy();
    cache::pr::remove_legacy();

    // The GitHub answer cache persists across restarts: the store
    // directory's own file carries the last session's ETags and
    // bodies, so a restart's first reads ride conditional asks instead
    // of fetching every URL whole. Best-effort throughout — the file
    // is a cache, never a requirement.
    diffslicer_git_providers::github::set_answer_cache_file(
        recent::store_dir().map(|dir| dir.join("etag_answers.json")),
    );

    // An in-place update parks its predecessor beside the running app
    // — the Windows exe's `.old`, the macOS bundle's `.old` sibling —
    // until the next start, when nothing holds them any more.
    update::cleanup_stale_replacements();

    // The optional folder argument. Everything past the first is ignored:
    // one window, one project at a time.
    let folder_arg = std::env::args_os().nth(1).map(PathBuf::from);

    gpui_kit::application()
        // Assets are mandatory: without them the component icons render
        // blank.
        .with_assets(AppAssets)
        // GPUI stands a null HTTP client by default — every remote
        // asset load fails against it, the comment avatars first — so
        // the app replaces it with the reqwest-backed one.
        .with_http_client(std::sync::Arc::new(http_client::ReqwestHttpClient::new()))
        .run(move |cx| {
            gpui_kit::init(cx);

            // Gruvbox becomes the default for both appearances, before
            // any window (and its theme policy) exists; Catppuccin
            // registers alongside it as selectable pins.
            theme::install_gruvbox(cx);
            theme::install_catppuccin(cx);

            // The grammars the component library does not carry — Vue
            // and Terraform's HCL — register before any window exists,
            // so every highlighter built from here on resolves them.
            highlight::register();

            // The basic keyboard set. `/` focuses the topbar search of
            // whichever screen is on top (Settings has none), Ctrl/Cmd+P
            // raises the command palette, and Ctrl/Cmd+Q quits.
            // Arrows/Enter are bound globally so they
            // reach the root's list navigation with no input focused —
            // inside an input or a list, the component's own context
            // binding (caret, row selection) takes over instead. The
            // diff viewer adds its own on top: Ctrl/Cmd+F opens its find
            // bar, `n`/`p` jump between its changes — all handled
            // at the root, which knows which page is on top. Bare
            // characters (`/`, `n`, `p`) stay text inside an input: the
            // root's handlers let them propagate while a caret is in one.
            // The review page adds vim's step on top — `j`/`k` walk the
            // diff's chunks; the bare characters keep the same
            // stay-text discipline. ESC cancels a running split — bound
            // globally like the rest, but the root hands the stroke to
            // any focused input first. The comment composer's save key
            // is bound by the review page.
            cx.bind_keys([
                gpui_kit::KeyBinding::new("ctrl-q", app::Quit, None),
                gpui_kit::KeyBinding::new("cmd-q", app::Quit, None),
                gpui_kit::KeyBinding::new("/", app::FocusSearch, None),
                gpui_kit::KeyBinding::new("ctrl-p", app::OpenCommandPalette, None),
                gpui_kit::KeyBinding::new("cmd-p", app::OpenCommandPalette, None),
                gpui_kit::KeyBinding::new("down", MoveDown, None),
                gpui_kit::KeyBinding::new("up", MoveUp, None),
                gpui_kit::KeyBinding::new("j", screens::review::VimDown, None),
                gpui_kit::KeyBinding::new("k", screens::review::VimUp, None),
                gpui_kit::KeyBinding::new(
                    "enter",
                    Enter {
                        secondary: false,
                        shift: false,
                    },
                    None,
                ),
                gpui_kit::KeyBinding::new("ctrl-f", screens::review::FindInDiff, None),
                gpui_kit::KeyBinding::new("cmd-f", screens::review::FindInDiff, None),
                gpui_kit::KeyBinding::new("n", screens::review::NextChange, None),
                gpui_kit::KeyBinding::new("p", screens::review::PreviousChange, None),
                gpui_kit::KeyBinding::new("escape", screens::review::CancelSplit, None),
                // Ctrl/Cmd+C carries the window's text selection — the
                // check sheet's log lines stand as selectable text over
                // the window's selection layer. The root's handler does
                // the carrying; an empty selection propagates, the same
                // stay-out-of-the-way discipline as the bare characters.
                gpui_kit::KeyBinding::new("ctrl-c", gpui_kit::base::input::Copy, None),
                gpui_kit::KeyBinding::new("cmd-c", gpui_kit::base::input::Copy, None),
            ]);

            gpui_kit::open_window(
                // 1280×720, 16:9.
                WindowOptions {
                    window_bounds: Some(WindowBounds::centered(
                        None,
                        size(px(1280.), px(720.)),
                        cx,
                    )),
                    titlebar: Some(TitlebarOptions {
                        // `Diffslicer {repo folder name}` once a project is
                        // open; the view updates it.
                        title: Some("Diffslicer".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    let root = cx.new(|cx| app::DiffslicerApp::new(folder_arg.clone(), window, cx));
                    // One call finishes the bootstrap: the weak handles
                    // propagate to the pages, the theme policy applies,
                    // and the startup gate runs — all after the handles
                    // are in place.
                    let weak = root.downgrade();
                    root.update(cx, |app, cx| app.initialize(weak, window, cx));
                    root
                },
            )
            .detach_and_log_err(cx);
        });
}

/// Install the log subscriber: logs go to stderr. `RUST_LOG` selects the
/// filter; otherwise diffslicer's own diagnostics run at `info` while
/// third-party crates stay quiet at `warn` — the same shape the CLI
/// installs. Run the app from a terminal to collect them.
fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("warn,diffslicer_desktop=info,diffslicer_core=info")
    });
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every icon the app draws beyond the component bundle stands in
    /// the asset source: a catalog icon left out of the list draws
    /// blank — the review sheet's jump arrow once did exactly that,
    /// the button clickable and the arrow invisible.
    #[test]
    fn the_asset_source_carries_every_icon_beyond_the_bundle() {
        for path in [
            "icons/list.svg",
            "icons/package-plus.svg",
            "icons/arrow-up-right.svg",
            "icons/folder-plus.svg",
            "icons/git-pull-request.svg",
            "icons/git-branch.svg",
            "icons/git-fork.svg",
            "icons/git-merge.svg",
            "icons/git-pull-request-closed.svg",
            "icons/message-square-text.svg",
            "icons/clock.svg",
            "icons/x.svg",
            "icons/circle.svg",
            "icons/circle-dot.svg",
            "icons/circle-minus.svg",
            "icons/download.svg",
        ] {
            let loaded = AppAssets.load(path).expect("the asset source answers");
            assert!(loaded.is_some(), "{path} stands in the asset source");
        }
    }

    /// The topbar's logo loads from the asset source too: an `img`
    /// whose source the source cannot answer draws blank.
    #[test]
    fn the_asset_source_carries_the_topbar_logo() {
        let loaded = AppAssets
            .load("logo.png")
            .expect("the asset source answers");
        assert!(loaded.is_some(), "logo.png stands in the asset source");
        assert!(
            AssetSource::list(&AppAssets, "")
                .expect("the asset source lists")
                .contains(&SharedString::from("logo.png")),
            "logo.png is listed"
        );
    }

    /// The animated loading logo loads from the asset source too: an
    /// `img` whose source the source cannot answer draws blank.
    #[test]
    fn the_asset_source_carries_the_animated_loading_logo() {
        let loaded = AppAssets
            .load("logo-animated.gif")
            .expect("the asset source answers");
        assert!(
            loaded.is_some(),
            "logo-animated.gif stands in the asset source"
        );
        assert!(
            AssetSource::list(&AppAssets, "")
                .expect("the asset source lists")
                .contains(&SharedString::from("logo-animated.gif")),
            "logo-animated.gif is listed"
        );
    }

    /// Every per-theme logo variant stands in the asset source: a
    /// theme whose raster was left out draws a blank topbar or
    /// loading pane the moment it is selected.
    #[test]
    fn the_asset_source_carries_every_theme_logo() {
        let listed = AssetSource::list(&AppAssets, "").expect("the asset source lists");
        for logo in LOGO_ASSETS {
            assert!(
                AppAssets
                    .load(logo)
                    .expect("the asset source answers")
                    .is_some(),
                "{logo} stands in the asset source"
            );
            assert!(
                listed.contains(&SharedString::from(*logo)),
                "{logo} is listed"
            );
        }
    }
}
