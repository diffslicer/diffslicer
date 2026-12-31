//! The status pieces every screen stands its waits and gaps on: the
//! centered column the loading and failure states ride in, the animated
//! logo pane and the spinner line that stand a fetch's wait, the quiet
//! line where a list has nothing to show, and the empty state that
//! explains a gap.

use gpui_kit::{
    AnyElement, App,
    component::{
        ActiveTheme as _, Sizable as _, Size,
        empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
        h_flex,
        spinner::Spinner,
        v_flex,
    },
    div, img,
    prelude::*,
};

/// The centered column the loading and failure states ride in: the
/// pane's whole area, its content centered, the pieces spaced apart.
pub fn centered() -> gpui_kit::Div {
    v_flex().size_full().items_center().justify_center().gap_3()
}

/// The animated loading logo, centred in place of a spinner: the
/// `difflogouncut` animation — the slice eases to the cut position,
/// holds 100 ms, and eases back on a 1.5 s loop — rendered as a GIF
/// in the active theme's palette (`theme::logo_animated_for`), since
/// GPUI's `img` animates GIF frames where `svg()` would paint only a
/// monochrome mask and ignore the SMIL. `w_40`/`h(126.4)` keep the
/// mark's 59.78:47.22 aspect.
///
/// The `.id` is load-bearing: GPUI keeps an image's frame state under
/// its element ID and only requests animation frames for identified
/// images, so without it every layout restarts at frame 0 and the
/// logo stands still.
pub fn animated_logo(cx: &App) -> impl IntoElement {
    img(crate::theme::logo_animated_for(cx.theme().theme_name()))
        .id("animated-loading-logo")
        .w_40()
        .h(gpui_kit::px(126.4))
        .flex_shrink_0()
}

/// A loading pane: the animated logo over a muted line, centered in
/// the area that stands it — the pane's whole wait, nothing else.
pub fn loading_pane(text: impl Into<String>, cx: &App) -> AnyElement {
    let text = text.into();
    centered()
        .child(animated_logo(cx))
        .child(div().text_color(cx.theme().muted_foreground).child(text))
        .into_any_element()
}

/// A loading line: the fetch's spinner over its words, standing in a
/// list's place while no answer stands up.
pub fn loading_line(text: impl Into<String>, cx: &App) -> gpui_kit::Div {
    let text = text.into();
    h_flex()
        .gap_2()
        .items_center()
        .px_3()
        .py_2()
        .child(Spinner::new().with_size(Size::Small))
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text),
        )
}

/// The quiet line: where a list has nothing to show, a muted line
/// stands in its place — no checks yet, no reviews yet, no comments
/// yet. The line fills the list's room so the list below never jumps.
pub fn quiet_line(text: impl Into<String>, cx: &App) -> gpui_kit::Div {
    let text = text.into();
    div().flex_1().min_h_0().px_3().py_2().child(
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(text),
    )
}

/// A centered empty state: a title over a description — the gap the
/// screen carries, spelled out.
pub fn empty_state(
    title: impl Into<gpui_kit::SharedString>,
    description: impl Into<gpui_kit::SharedString>,
) -> Empty {
    let title = title.into();
    let description = description.into();
    Empty::new().header(
        EmptyHeader::new()
            .title(EmptyTitle::new().child(title))
            .description(EmptyDescription::new().child(description)),
    )
}
