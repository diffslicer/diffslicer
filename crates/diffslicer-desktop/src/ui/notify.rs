//! Unified notifications: every failure surfaces as a dismissible,
//! copyable, sticky toast; hints and confirmations as plain auto-dismissing
//! ones — no modals, and the app never navigates away because of an error.
//!
//! The message text itself is not selectable — gpui-component renders it
//! as a plain `div` — so the Copy action is the only way to carry a
//! message out of a toast. Errors always get one; info and success
//! messages get one too once they are large (long or multi-line), since
//! a short hint fades in five seconds and loses nothing, while a long
//! one clipped by the toast stack cannot be read whole, let alone
//! pasted into a bug report. Every builder also logs its message, so
//! what the user saw survives in the log output after the toast fades.

use gpui_kit::{
    ClipboardItem, Context, Window,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        notification::Notification,
    },
};

/// A message at or above this many characters — or any multi-line
/// message — is large enough that the toast may clip it and the user
/// needs the Copy action to carry it whole.
const COPY_THRESHOLD_CHARS: usize = 120;

/// Whether `message` is large enough to need a Copy action: long, or
/// carrying more than one line (a git stderr, an API complaint).
#[must_use]
pub fn is_large(message: &str) -> bool {
    message.contains('\n') || message.chars().count() > COPY_THRESHOLD_CHARS
}

/// The Copy action every large notification carries: the full text goes
/// to the clipboard, and the toast stays until dismissed (setting an
/// action turns autohide off — a long git stderr must not evaporate
/// mid-read). The action builder runs per render, so the click handler
/// gets its own copy of the text.
fn copy_action(
    text: String,
) -> impl Fn(&mut Notification, &mut Window, &mut Context<Notification>) -> Button + 'static {
    move |_notification, _window, cx| {
        let weak = cx.entity().downgrade();
        let clipboard = text.clone();
        Button::new("copy-message")
            .small()
            .ghost()
            .label("Copy")
            .on_click(move |_, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(clipboard.clone()));
                if let Some(notification) = weak.upgrade() {
                    notification.update(cx, |notification, cx| notification.dismiss(window, cx));
                }
            })
    }
}

/// A plain info toast: no actions, so it auto-dismisses — the right
/// shape for a hint. Large messages get the Copy action instead and
/// stay until dismissed. The error builder below stays sticky on
/// purpose; hints should not pile up.
pub fn info(message: impl Into<String>) -> Notification {
    let text = message.into();
    tracing::info!("notification: {text}");
    if is_large(&text) {
        Notification::info(text.clone()).action(copy_action(text))
    } else {
        Notification::info(text)
    }
}

/// A plain success toast: the same auto-dismissing shape as `info`,
/// for confirmations like "N comments copied". Large messages get
/// the Copy action instead.
pub fn success(message: impl Into<String>) -> Notification {
    let text = message.into();
    tracing::info!("notification: {text}");
    if is_large(&text) {
        Notification::success(text.clone()).action(copy_action(text))
    } else {
        Notification::success(text)
    }
}

/// An update-available notification: the news stands until dismissed
/// (the action turns autohide off — an available update must not
/// evaporate mid-read), with the release page one click away. The
/// install itself lives on the About page; the toast's job is to be
/// seen, not to act.
pub fn update_available(latest: &str, release_url: &str) -> Notification {
    let message = format!(
        "diffslicer {latest} is available — you are running {}. \
         Install it from Settings → About.",
        crate::update::current_version()
    );
    tracing::info!("notification: {message}");
    let url = release_url.to_owned();
    Notification::info(message).action(move |_notification, _window, _cx| {
        // The action builder runs per render — the click handler gets
        // its own copy of the URL to open.
        let url = url.clone();
        Button::new("view-release")
            .small()
            .ghost()
            .label("View release")
            .on_click(move |_, _, _| {
                diffslicer_git_providers::github_auth::open_browser(&url);
            })
    })
}

/// An error notification carrying a **Copy** action: the full text goes to
/// the clipboard, and the toast stays until dismissed (setting an action
/// turns autohide off — a long git stderr must not evaporate mid-read).
pub fn error(message: impl Into<String>) -> Notification {
    let text = message.into();
    tracing::error!("notification: {text}");
    Notification::error(text.clone()).action(copy_action(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Short single-line hints stay auto-dismissing: no Copy action.
    #[test]
    fn short_messages_are_not_large() {
        assert!(!is_large("N comments copied"));
        assert!(!is_large(&"x".repeat(COPY_THRESHOLD_CHARS)));
    }

    /// Past the threshold, or carrying a second line, a message is
    /// large: the toast may clip it and only Copy carries it whole.
    #[test]
    fn long_or_multiline_messages_are_large() {
        assert!(is_large(&"x".repeat(COPY_THRESHOLD_CHARS + 1)));
        assert!(is_large("first line\nsecond line"));
    }

    /// Every builder stands a notification for a large message
    /// without panicking — the Copy action's shape rides the render,
    /// which the builders only assemble.
    #[test]
    fn builders_stand_for_large_messages() {
        let large = "boom".repeat(40);
        let _ = error(large.clone());
        let _ = info(large.clone());
        let _ = success(large);
    }
}
