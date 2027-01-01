//! The review sidebar's View-section controls: the Tests-filter and
//! layout dropdowns and the wrap switch of the diff viewer. The
//! dropdowns ride gpui-component's menu anchored to their button; every
//! choice writes the global UI settings on the root, so all diff views
//! use it — this one included, and every one opened afterwards.
//!
//! Review-local, not a components-library piece: the controls drive both
//! the root and the review screen, so they live with the domain that
//! owns them.

use gpui_kit::{
    InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, WeakEntity,
    component::{
        Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::DiffMode,
        menu::{DropdownMenu as _, PopupMenuItem},
        switch::Switch,
    },
};

use crate::{
    app::DiffslicerApp,
    entity,
    settings::{DiffModePref, TestsFilter},
};

use super::ReviewScreen;

/// The Tests-filter dropdown: **With / Without / Only** over the review
/// stack — which hunks the diff shows. The button carries the current
/// filter as its label; the menu checks it and offers the other two.
pub fn tests_dropdown(
    root: Option<&WeakEntity<DiffslicerApp>>,
    review: Option<&WeakEntity<ReviewScreen>>,
    current: TestsFilter,
) -> impl IntoElement {
    // The menu builder outlives the button on its own — every item gets
    // an owned clone of its own.
    let root = root.cloned();
    let review = review.cloned();
    Button::new("view-tests-dropdown")
        .debug_selector(|| "view-tests-dropdown".to_owned())
        .ghost()
        .small()
        .label(current_label(current))
        .child(Icon::new(IconName::ChevronDown).size_3())
        .tooltip(tr!("diff.tests_hint"))
        .accessibility_label(tr!("diff.tests_filter"))
        .dropdown_menu(move |menu, _window, _cx| {
            menu.item(test_item(
                tr!("diff.with"),
                TestsFilter::With,
                current == TestsFilter::With,
                root.clone(),
                review.clone(),
            ))
            .item(test_item(
                tr!("diff.without"),
                TestsFilter::Without,
                current == TestsFilter::Without,
                root.clone(),
                review.clone(),
            ))
            .item(test_item(
                tr!("diff.only"),
                TestsFilter::Only,
                current == TestsFilter::Only,
                root.clone(),
                review.clone(),
            ))
        })
}

/// The layout dropdown: **Unified / Split / Dynamic** — how the diff
/// viewer lays out a chunk. The button carries the current preference as
/// its label; the menu checks it and offers the other two. Dynamic
/// resolves against the chunk's files as they stand — the style lands on
/// the spot, not on the next chunk.
pub fn layout_dropdown(
    root: Option<&WeakEntity<DiffslicerApp>>,
    review: Option<&WeakEntity<ReviewScreen>>,
    current: DiffModePref,
) -> impl IntoElement {
    let root = root.cloned();
    let review = review.cloned();
    Button::new("view-layout-dropdown")
        .debug_selector(|| "view-layout-dropdown".to_owned())
        .ghost()
        .small()
        .label(mode_label(current))
        .child(Icon::new(IconName::ChevronDown).size_3())
        .tooltip(tr!("diff.layout_hint"))
        .accessibility_label(tr!("diff.layout_label"))
        .dropdown_menu(move |menu, _window, _cx| {
            menu.item(layout_item(
                tr!("diff.unified"),
                DiffModePref::Unified,
                current == DiffModePref::Unified,
                root.clone(),
                review.clone(),
            ))
            .item(layout_item(
                tr!("diff.split"),
                DiffModePref::Split,
                current == DiffModePref::Split,
                root.clone(),
                review.clone(),
            ))
            .item(layout_item(
                tr!("diff.dynamic"),
                DiffModePref::Dynamic,
                current == DiffModePref::Dynamic,
                root.clone(),
                review.clone(),
            ))
        })
}

/// The wrap switch: long diff lines wrap at the pane width instead of
/// scrolling horizontally. Checked while the setting stands; flipping it
/// writes the global setting and repaints the open review — the diff
/// element reads the flag when it renders.
pub fn wrap_switch(
    root: Option<&WeakEntity<DiffslicerApp>>,
    review: Option<&WeakEntity<ReviewScreen>>,
    current: bool,
) -> Switch {
    let root = root.cloned();
    let review = review.cloned();
    Switch::new("view-wrap-switch")
        .small()
        .checked(current)
        .accessibility_label(tr!("diff.wrap_label"))
        .tooltip(tr!("diff.wrap_hint"))
        .on_click(move |checked, _, cx| {
            entity::with_weak(root.as_ref(), cx, |root, cx| {
                root.set_wrap(*checked, cx);
            });
            // The diff element reads the flag when it renders.
            entity::with_weak(review.as_ref(), cx, |_screen, cx| {
                cx.notify();
            });
        })
}

/// The Tests filter as the dropdown's label spells it.
fn current_label(filter: TestsFilter) -> &'static str {
    match filter {
        TestsFilter::With => tr!("diff.with"),
        TestsFilter::Without => tr!("diff.without"),
        TestsFilter::Only => tr!("diff.only"),
    }
}

/// The layout preference as the dropdown's label spells it.
fn mode_label(mode: DiffModePref) -> &'static str {
    match mode {
        DiffModePref::Unified => tr!("diff.unified"),
        DiffModePref::Split => tr!("diff.split"),
        DiffModePref::Dynamic => tr!("diff.dynamic"),
    }
}

/// One Tests-filter row: checked when it is the active filter; clicking
/// persists the choice globally and applies it to this review.
fn test_item(
    label: &'static str,
    filter: TestsFilter,
    checked: bool,
    root: Option<WeakEntity<DiffslicerApp>>,
    review: Option<WeakEntity<ReviewScreen>>,
) -> PopupMenuItem {
    PopupMenuItem::new(label)
        .checked(checked)
        .on_click(move |_, _, cx| {
            entity::with_weak(root.as_ref(), cx, |root, cx| {
                root.set_tests_filter(filter, cx);
            });
            entity::with_weak(review.as_ref(), cx, |screen, cx| {
                // The global setting changed; this review applies it now.
                screen.apply_tests_filter(cx);
            });
        })
}

/// One layout row: checked when it is the active preference; clicking
/// persists the choice globally and applies it to this review. Dynamic
/// resolves against the chunk's files as they stand — the style lands on
/// the spot, not on the next chunk.
fn layout_item(
    label: &'static str,
    mode: DiffModePref,
    checked: bool,
    root: Option<WeakEntity<DiffslicerApp>>,
    review: Option<WeakEntity<ReviewScreen>>,
) -> PopupMenuItem {
    PopupMenuItem::new(label)
        .checked(checked)
        .on_click(move |_, _, cx| {
            entity::with_weak(root.as_ref(), cx, |root, cx| {
                root.set_diff_mode(mode, cx);
            });
            entity::with_weak(review.as_ref(), cx, |screen, cx| {
                let diff_mode = match mode {
                    DiffModePref::Unified => DiffMode::Unified,
                    DiffModePref::Split => DiffMode::Split,
                    DiffModePref::Dynamic => screen.dynamic_diff_mode(cx),
                };
                screen.apply_diff_mode(diff_mode, cx);
            });
        })
}
