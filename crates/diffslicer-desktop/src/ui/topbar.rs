//! The topbar: the window's header row, rendered by the root above the
//! sidebar and the content on every screen. Its search bar takes 45% of
//! the bar's width and is the current screen's own search input — the
//! same `InputState` the screen filters with, so typing here filters
//! there and `/` focuses it; the `/` hint rides inside the input, on its
//! right. A screen without a search of its own (Settings) gets the bar
//! without the search: brand alone, no input and no hint.

use gpui_kit::{
    App, Entity, IntoElement,
    component::{ActiveTheme as _, IconName, h_flex, input::Input},
    div, img,
    prelude::*,
    relative,
};

/// The bar: brand on the left, the search bar centered, the `/` focus
/// hint inside the search on its right. The search carries 45% of the
/// bar's width — `flex_basis` against the bar, growing never, shrinking
/// only when the bar is too narrow for its neighbours — and equal flex
/// zones on either side split the rest, which is what keeps it centered.
/// A screen with no search (`None`) keeps the brand alone — no input, no
/// hint — so the chrome is present on every screen.
// `use<>`: the element clones the input state into itself, so it
// captures neither parameter's lifetime (Rust 2024's impl-Trait
// capture rules would otherwise keep the borrow alive).
pub fn render(
    search: Option<&Entity<gpui_kit::component::input::InputState>>,
    cx: &App,
) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .debug_selector(|| "topbar".to_owned())
        .flex_none()
        .h_12()
        .items_center()
        .gap_4()
        // `px_5`, a step past the usual `px_4`, keeps the logo off the
        // window's left edge; the padding is symmetric, so the search
        // stays centred between the two `flex_1` zones.
        .px_5()
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .child(
            // The brand is the logo itself rather than a text wordmark:
            // a raster of `images/logo.svg` in the active theme's
            // palette, served by the app's asset source
            // (`theme::logo_png_for`). GPUI's `svg()` element paints a
            // monochrome alpha mask tinted with one colour, which would
            // flatten the mark's fills — the `img` keeps the colour.
            // `w_8`/`h(25.3)` (32×25.3) keep its 59.78:47.22 aspect
            // and leave the `h_12` bar's top and bottom clear.
            //
            // `ml_3` puts the logo on the sidebar rail's axis: the rail
            // is `w_24` (96px) with its items centred, so its centre is
            // 48px from the window's left edge — bar padding (20px)
            // plus this 12px margin leaves the 32px-wide logo centred
            // at exactly 48px, above the rail items below it.
            h_flex().flex_1().min_w_0().child(
                img(crate::theme::logo_png_for(cx.theme().theme_name()))
                    .w_8()
                    .h(gpui_kit::px(25.3))
                    .ml_3()
                    .flex_shrink_0(),
            ),
        )
        .when_some(search, |this, search| {
            this.child(
                div()
                    .flex_basis(relative(0.45))
                    .flex_grow_0()
                    .flex_shrink_1()
                    .min_w_0()
                    .child(
                        Input::new(search)
                            .cleanable(true)
                            .prefix(IconName::Search)
                            // The focus hint rides inside the input, on
                            // its right — the clear button joins it there
                            // while text is present.
                            .suffix(div().flex_none().text_sm().text_color(muted).child("/")),
                    ),
            )
            // The right half of the centering: the hint moved inside the
            // input, so this zone is empty space only.
            .child(div().flex_1().min_w_0())
        })
}
