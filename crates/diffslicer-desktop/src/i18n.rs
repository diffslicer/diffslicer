//! Built-in languages. Each locales/<id>.yml describes its own entry in
//! Appearance. Only the id is persisted and sent to the model.

use std::{borrow::Cow, sync::LazyLock};

use gpui_kit::{App, Context, Window, component::input::InputState};
use icu_locale_core::Locale;
use icu_plurals::{PluralCategory, PluralOperands, PluralRules, PluralRulesPreferences};

pub const DEFAULT: &str = "en-US";

pub struct Language {
    pub id: String,
    pub name: String,
    plurals: PluralRulesPreferences,
}

pub static LANGUAGES: LazyLock<Vec<Language>> = LazyLock::new(|| {
    let backend = crate::_rust_i18n_backend();
    backend
        .available_locales()
        .into_iter()
        .filter_map(|locale| language(backend, &locale))
        .collect()
});

/// Catalog metadata must come from this locale. The fallback used by
/// `t!` would otherwise list a nameless language as English.
fn language(backend: &dyn rust_i18n::Backend, locale: &str) -> Option<Language> {
    let id = backend.translate(locale, "id")?;
    let name = backend.translate(locale, "name")?;
    let tag = Locale::try_from_str(&id).ok()?;
    if id != locale || id.contains('_') || name.trim().is_empty() {
        return None;
    }
    Some(Language {
        id: id.into_owned(),
        name: name.into_owned(),
        plurals: tag.into(),
    })
}

pub fn supported(id: &str) -> &'static str {
    LANGUAGES
        .iter()
        .find(|lang| lang.id.eq_ignore_ascii_case(id))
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

/// The input states belong to GPUI, so keep their subscriptions in
/// release callbacks instead of leaving global observers behind.
pub fn observe_language_in<T: 'static>(
    window: &Window,
    cx: &mut Context<T>,
    update: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
) {
    let subscription = cx.observe_global_in::<LanguageChanged>(window, update);
    cx.on_release(move |_, _| drop(subscription)).detach();
}

pub fn search_input(
    key: &'static str,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> InputState {
    observe_language_in(window, cx, move |input, window, cx| {
        input.set_placeholder(text(key), window, cx);
    });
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

/// Look up i18next cardinal forms in one catalog at a time. Using `t!` for
/// the first lookup would let English win over this language's `_other`.
fn plural_in(lang: &Language, key: &str, count: PluralOperands) -> Option<Cow<'static, str>> {
    let lookup =
        |suffix: &str| crate::_rust_i18n_backend().translate(&lang.id, &format!("{key}_{suffix}"));
    if count == 0.into()
        && let Some(zero) = lookup("zero")
    {
        return Some(zero);
    }
    let rules = PluralRules::try_new_cardinal(lang.plurals).ok()?;
    let suffix = match rules.category_for(count) {
        PluralCategory::Zero => "zero",
        PluralCategory::One => "one",
        PluralCategory::Two => "two",
        PluralCategory::Few => "few",
        PluralCategory::Many => "many",
        PluralCategory::Other => return lookup("other"),
    };
    lookup(suffix).or_else(|| lookup("other"))
}

pub fn plural_template(key: &'static str, count: impl Into<PluralOperands>) -> Cow<'static, str> {
    let count = count.into();
    let locale = rust_i18n::locale();
    // Recompute the category in the fallback locale (e.g. 21 is "one"
    // in Russian and "other" in English).
    [&*locale, DEFAULT]
        .into_iter()
        .find_map(|id| {
            let lang = LANGUAGES.iter().find(|lang| lang.id == id)?;
            plural_in(lang, key, count)
        })
        .unwrap_or(Cow::Borrowed(key))
}

// Keep the entire sentence in the catalog, including the number and unit.
macro_rules! tr_count {
    ($key:literal, $value:expr $(, $name:ident = $arg:expr)*) => {{
        let count = $value;
        rust_i18n::replace_patterns(
            &$crate::i18n::plural_template($key, count),
            &["count" $(, stringify!($name))*],
            &[count.to_string() $(, ($arg).to_string())*],
        )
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

/// Use the same localized label for the patch list and its search filter.
pub fn patch_title(chunk: &diffslicer_core::SplitChunk) -> &str {
    use diffslicer_core::ChunkKind;
    match chunk.kind {
        ChunkKind::Model => &chunk.title,
        ChunkKind::NonCode => tr!("review.patch.non_code"),
        ChunkKind::Unassigned => tr!("review.patch.unassigned"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_metadata_matches_the_locale_ids() {
        for locale in rust_i18n::available_locales!() {
            assert!(
                LANGUAGES.iter().any(|lang| lang.id == locale),
                "{locale} must declare a matching BCP 47 tag and a non-empty name"
            );
        }
        assert!(
            LANGUAGES
                .iter()
                .any(|lang| lang.id == DEFAULT && lang.name == "English (US)")
        );
        for lang in LANGUAGES.iter() {
            assert_eq!(supported(&lang.id), lang.id);
            assert_ne!(lang.name, "");
        }
        assert_eq!(supported("unknown"), DEFAULT);
    }

    #[test]
    fn a_catalog_cannot_inherit_its_name() {
        let mut backend = rust_i18n::SimpleBackend::new();
        backend.add_translations("en".into(), [("name".into(), "English".into())].into());
        backend.add_translations("fr".into(), [("id".into(), "fr".into())].into());
        assert!(language(&backend, "fr").is_none());
        backend.add_translations("fr".into(), [("name".into(), "  ".into())].into());
        assert!(language(&backend, "fr").is_none());
    }

    #[test]
    fn catalog_ids_accept_script_and_region_subtags() {
        let mut backend = rust_i18n::SimpleBackend::new();
        for (tag, valid) in [
            ("zh-Hant-TW", true),
            ("es-419", true),
            ("pt-BR", true),
            ("en-gb", true),
            ("pt_BR", false),
            ("en--US", false),
            ("not-a-tag!", false),
        ] {
            backend.add_translations(
                tag.into(),
                [("id".into(), tag.into()), ("name".into(), "Test".into())].into(),
            );
            assert_eq!(language(&backend, tag).is_some(), valid, "{tag}");
        }
    }

    #[test]
    fn counts_use_local_rules_then_local_other_then_english_rules() {
        if !crate::testutil::isolated_locale() {
            return;
        }
        // The shipped Russian catalog stands at its own rules and forms.
        gpui_kit::component::set_locale("ru-RU");
        for (n, expected) in [
            (0, "0 файлов"),
            (1, "1 файл"),
            (2, "2 файла"),
            (5, "5 файлов"),
            (11, "11 файлов"),
            (12, "12 файлов"),
            (21, "21 файл"),
            (22, "22 файла"),
        ] {
            assert_eq!(tr_count!("common.files", n), expected);
        }
        // The fixture's fr-CA stands at `files_other` alone: the category
        // form its catalog lacks falls back to `_other`, and a key it
        // carries no forms of at all falls back to English's rules.
        gpui_kit::component::set_locale("fr-CA");
        assert_eq!(tr_count!("common.files", 1), "1 fichier");
        assert_eq!(tr_count!("common.files", 2), "2 fichier");
        assert_eq!(tr_count!("time.day", 21), "21 days ago");
        assert_eq!(tr_count!("review.submitted", 0), "Review submitted");
        assert_eq!(
            tr_count!("peek.locations", 1, what = "Uses", word = "a"),
            "Uses of `a` — 1 location"
        );

        gpui_kit::component::set_locale("ar-EG");
        for (n, expected) in [
            (0, "zero"),
            (1, "one"),
            (2, "two"),
            (3, "few"),
            (11, "many"),
            (100, "other"),
        ] {
            assert_eq!(tr_count!("common.files", n), expected);
        }
    }

    #[test]
    fn only_synthetic_titles_follow_the_interface_language() {
        use diffslicer_core::{ChunkKind, SplitChunk};
        if !crate::testutil::isolated_locale() {
            return;
        }
        // A pre-kind cache entry can have a model title identical to a label.
        let mut chunk: SplitChunk = serde_json::from_str(
            r#"{"title":"Unassigned changes","diff":"","hunk_ids":[0],"test_hunks":[]}"#,
        )
        .unwrap();
        gpui_kit::component::set_locale("fr-CA");
        assert_eq!(patch_title(&chunk), "Unassigned changes");
        chunk.kind = ChunkKind::Unassigned;
        assert_eq!(patch_title(&chunk), "Sans groupe");
        gpui_kit::component::set_locale(DEFAULT);
        assert_eq!(patch_title(&chunk), "Unassigned changes");
    }

    #[gpui_kit::test]
    fn dropping_an_input_releases_its_language_observer(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use std::rc::Rc;

        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(InputState::new);
        let marker = Rc::new(());
        let input = cx.update(|window, cx| {
            cx.new(|cx| {
                let held = marker.clone();
                observe_language_in(window, cx, move |_, _, _| {
                    let _ = &held;
                });
                InputState::new(window, cx)
            })
        });
        assert_eq!(Rc::strong_count(&marker), 2);
        // GPUI processes entity releases at the end of an app update.
        cx.update(|_, _| drop(input));
        assert_eq!(Rc::strong_count(&marker), 1);
    }

    #[test]
    fn a_missing_label_displays_its_key() {
        assert_eq!(text("missing.label"), "missing.label");
    }

    #[test]
    fn unsupported_locales_fall_back_to_english() {
        assert_eq!(
            rust_i18n::t!("settings.appearance.language", locale = "unknown"),
            "Language"
        );
    }
}
