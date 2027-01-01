//! Built-in languages. Each locales/<id>.yml describes its own entry in
//! Appearance. Only the id is persisted and sent to the model.

use std::{borrow::Cow, sync::LazyLock};

use gpui_kit::{App, Context, Window, component::input::InputState};

pub const DEFAULT: &str = "en";

pub struct Language {
    pub id: String,
    pub name: String,
}

pub static LANGUAGES: LazyLock<Vec<Language>> = LazyLock::new(|| {
    rust_i18n::available_locales!()
        .into_iter()
        .filter_map(|locale| {
            let id = rust_i18n::t!("id", locale = &locale);
            let name = rust_i18n::t!("name", locale = &locale);
            (id == locale && id.len() == 2 && id.bytes().all(|b| b.is_ascii_lowercase())).then(
                || Language {
                    id: id.into_owned(),
                    name: name.into_owned(),
                },
            )
        })
        .collect()
});

pub fn supported(id: &str) -> &'static str {
    LANGUAGES
        .iter()
        .find(|lang| lang.id == id)
        .map_or(DEFAULT, |lang| lang.id.as_str())
}

/// Both GPUI components and the desktop use rust-i18n's process-wide locale.
/// Long-lived input states observe the change to update just their placeholders.
pub struct LanguageChanged;
impl gpui_kit::Global for LanguageChanged {}

pub fn apply(id: &str, cx: &mut App) {
    gpui_kit::component::set_locale(supported(id));
    cx.set_global(LanguageChanged);
    cx.refresh_windows();
}

pub fn search_input(
    key: &'static str,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> InputState {
    cx.observe_global_in::<LanguageChanged>(window, move |input, window, cx| {
        input.set_placeholder(text(key), window, cx);
    })
    .detach();
    InputState::new(window, cx).placeholder(text(key))
}

/// Literal labels are borrowed directly from the embedded catalog. This
/// keeps menu and button labels allocation-free even on repeated renders.
pub fn text(key: &'static str) -> &'static str {
    match rust_i18n::t!(key) {
        Cow::Borrowed(value) => value,
        // rust-i18n formats a diagnostic when even the English key is missing.
        Cow::Owned(_) => key,
    }
}

macro_rules! tr {
    ($key:expr) => { $crate::i18n::text($key) };
    ($key:expr, $($args:tt)+) => {
        rust_i18n::t!($key, $($args)+).into_owned()
    };
}

// Keep the entire sentence in the catalog, including the number and unit.
macro_rules! tr_count {
    ($key:literal, $value:expr $(, $name:ident = $arg:expr)*) => {{
        let count = $value;
        let key = if count == 1 { concat!($key, ".one") } else { concat!($key, ".other") };
        tr!(key, count = count $(, $name = $arg)*)
    }};
}

/// Translate the desktop error context, keeping the tool or service's
/// diagnostic verbatim. CLI error formatting stays in the core.
pub fn core_error(error: diffslicer_core::DiffslicerError) -> String {
    use diffslicer_core::DiffslicerError as Error;

    match error {
        Error::IncorrectLSPCommand(detail) => tr!("errors.core.lsp_command", detail = detail),
        Error::LSPError(detail) => tr!("errors.core.lsp", detail = detail),
        Error::LSPContentModified(detail) => tr!("errors.core.settling", detail = detail),
        Error::RigError(detail) => tr!("errors.core.llm", detail = detail),
        Error::Codex(detail) => tr!("errors.core.codex", detail = detail),
        Error::ClaudeCode(detail) => tr!("errors.core.claude", detail = detail),
        Error::IOError(detail) => tr!("errors.core.io", detail = detail),
        Error::Git(detail) => tr!("errors.core.git", detail = detail),
        Error::GitHub(detail) => tr!("errors.core.github", detail = detail),
        Error::Provider(detail) => tr!("errors.core.provider", detail = detail),
        Error::DiffParse(detail) => tr!("errors.core.diff", detail = detail),
        Error::Rearrange(detail) => tr!("errors.core.grouping", detail = detail),
    }
}

pub fn patch_titles() -> diffslicer_core::PatchTitles {
    let lang = rust_i18n::locale();
    diffslicer_core::PatchTitles {
        language: Some(lang.to_string()),
        non_code: rust_i18n::t!("review.patch.non_code", locale = &lang).into_owned(),
        unassigned: rust_i18n::t!("review.patch.unassigned", locale = &lang).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_metadata_matches_the_locale_ids() {
        assert_eq!(LANGUAGES.len(), rust_i18n::available_locales!().len());
        assert!(
            LANGUAGES
                .iter()
                .any(|lang| lang.id == DEFAULT && lang.name == "English")
        );
        for lang in LANGUAGES.iter() {
            assert_eq!(supported(&lang.id), lang.id);
            assert_ne!(lang.name, "");
        }
        assert_eq!(supported("unknown"), DEFAULT);
    }

    #[test]
    fn a_missing_label_displays_its_key() {
        assert_eq!(text("missing.label"), "missing.label");
    }

    #[test]
    fn desktop_requests_the_language_code_and_translates_fallback_titles() {
        let titles = patch_titles();
        assert_eq!(titles.language.as_deref(), Some("en"));
        assert_eq!(titles.non_code, "Non-code changes");
        assert_eq!(titles.unassigned, "Unassigned changes");
        assert_eq!(
            rust_i18n::t!("settings.appearance.language", locale = "unknown"),
            "Language"
        );
    }
}
