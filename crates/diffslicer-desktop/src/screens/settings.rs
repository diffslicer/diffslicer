//! The Settings screen: the LLM configuration form, the git
//! providers (the preconfigured GitHub/GitLab/Gitea sign-ins and the
//! custom instances — GitHub Enterprise, self-hosted GitLab/Gitea —
//! added with a token), and the global UI settings. The screen owns
//! the form's pending values — what the fields hold until Save
//! writes them to the config file — and performs the saves. The
//! persisted UI settings live on the root (every screen reads them);
//! this screen is the surface that edits them. Only genuinely
//! cross-screen effects travel to the root: the theme swap, the
//! config reload + gate re-check, and the toasts.

use std::{cell::Cell, collections::HashMap, rc::Rc};

use diffslicer_core::config::{
    APIConfig, BackendConfig, ClaudeCodeConfig, CodexConfig, ContextMode, DiffslicerConfig,
    LLMApiType, LLMConfig, LSPConfig,
};
use futures::{StreamExt as _, channel::oneshot};
use gpui_kit::{
    Anchor, AppContext as _, Context, Entity, Focusable as _, IntoElement, Render, SharedString,
    WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogButtonProps, DialogFooter, DialogId},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        setting::{
            NumberFieldOptions, SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage,
            Settings, SettingsState,
        },
        theme::{ThemeConfig, ThemeRegistry},
        v_flex,
    },
    div,
    prelude::*,
    px, rems,
};
use rig::completion::Effort as Reasoning;
use secrecy::{ExposeSecret as _, SecretString};

use crate::{git_providers, github_auth, gitlab_auth};
use diffslicer_git_providers::provider::{ProviderInstance, ProviderKind};

use crate::{
    app::{DiffslicerApp, Toast},
    config::{self, LspServerDraft},
    entity,
    settings::{DiffModePref, TestsFilter},
    ui,
    update::{self, CheckOutcome, InstallTarget, UpdateView},
};

/// The LLM form's pending values: what the fields hold until Save writes
/// them to the config file. The screen outlives its place on the stack,
/// so unsaved edits survive navigation.
pub struct LlmForm {
    /// The backend being edited: each variant carries exactly the
    /// fields its transport has, so the page shows only those.
    pub backend: BackendConfig,
    pub context_mode: ContextMode,
}

impl LlmForm {
    fn from_config(config: &DiffslicerConfig) -> Self {
        Self {
            backend: config.llm.backend.clone(),
            context_mode: config.llm.context_mode,
        }
    }

    fn to_llm_config(&self) -> LLMConfig {
        LLMConfig {
            backend: self.backend.clone(),
            context_mode: self.context_mode,
        }
    }
}

/// The provider and reasoning options the dropdowns offer, in menu
/// order: (variant, label). The dropdown round-trips the variant's
/// config spelling ([`api_type_str`] / [`reasoning_str`]).
fn api_type_options() -> [(LLMApiType, &'static str); 4] {
    [
        (LLMApiType::OpenAI, "OpenAI"),
        // The core's spelling is `Anthropic` (sic) — the serde name is
        // `"anthropic"`, the same one `config.default.toml` ships.
        (LLMApiType::Anthropic, "Anthropic"),
        // The Muse, signed in with a ChatGPT subscription: no API
        // key or credits.
        (LLMApiType::Codex, tr!("settings.llm.codex")),
        // Claude Code, signed in with a Claude subscription.
        (LLMApiType::ClaudeCode, tr!("settings.llm.claude")),
    ]
}
fn reasoning_options() -> [(Reasoning, &'static str); 6] {
    [
        (Reasoning::Minimal, tr!("settings.llm.minimal")),
        (Reasoning::Low, tr!("settings.llm.low")),
        (Reasoning::Medium, tr!("settings.llm.medium")),
        (Reasoning::High, tr!("settings.llm.high")),
        (Reasoning::XHigh, tr!("settings.llm.xhigh")),
        (Reasoning::Max, tr!("settings.llm.max")),
    ]
}
fn context_mode_options() -> [(ContextMode, &'static str); 2] {
    [
        (ContextMode::Minimal, tr!("diff.minimal")),
        (ContextMode::Full, tr!("diff.full")),
    ]
}

/// The provider as its config spelling — the serde rename the TOML uses.
/// `api_type_spelling_matches_serde` pins it to the derive.
const fn api_type_str(api_type: LLMApiType) -> &'static str {
    match api_type {
        LLMApiType::OpenAI => "openai",
        LLMApiType::Anthropic => "anthropic",
        LLMApiType::Codex => "codex",
        LLMApiType::ClaudeCode => "claude-code",
    }
}

fn api_type_from(spelling: &str) -> LLMApiType {
    match spelling {
        "anthropic" => LLMApiType::Anthropic,
        "codex" => LLMApiType::Codex,
        "claude-code" => LLMApiType::ClaudeCode,
        _ => LLMApiType::OpenAI,
    }
}

/// Pick a backend family: swap in a fresh variant of that family,
/// carrying the reasoning level over. The previous variant's fields
/// are dropped — the page only ever shows the current one's.
/// `form_dropdown`'s write signature takes the spelling by value.
#[allow(clippy::needless_pass_by_value)]
fn set_form_api_type(form: &mut LlmForm, spelling: String) {
    let reasoning = form.backend.reasoning();
    let api_config = |variant: LLMApiType| {
        let config = APIConfig {
            base_url: String::new(),
            api_key: SecretString::from(""),
            model: String::new(),
            reasoning,
            temperature: None,
            max_tokens: None,
        };
        match variant {
            LLMApiType::OpenAI => BackendConfig::OpenAI(config),
            _ => BackendConfig::Anthropic(config),
        }
    };
    form.backend = match api_type_from(&spelling) {
        LLMApiType::OpenAI | LLMApiType::Anthropic => api_config(api_type_from(&spelling)),
        LLMApiType::Codex => BackendConfig::Codex(CodexConfig {
            cmd: Vec::new(),
            model: String::new(),
            reasoning,
            profile: None,
        }),
        LLMApiType::ClaudeCode => BackendConfig::ClaudeCode(ClaudeCodeConfig {
            cmd: Vec::new(),
            model: String::new(),
            reasoning,
            settings: None,
        }),
    };
}

fn form_model(form: &LlmForm) -> String {
    form.backend.model().to_owned()
}

fn set_form_model(form: &mut LlmForm, val: String) {
    form.backend.set_model(val);
}

fn form_base_url(form: &LlmForm) -> String {
    form.backend
        .api_config()
        .map_or_else(String::new, |api| api.base_url.clone())
}

fn set_form_base_url(form: &mut LlmForm, val: String) {
    if let Some(api) = form.backend.api_config_mut() {
        api.base_url = val;
    }
}

/// The HTTP backends' output-token cap as the number input's f64 — 0 for
/// "unset", the provider default.
fn form_max_tokens(form: &LlmForm) -> f64 {
    max_tokens_as_f64(form.backend.api_config().and_then(|api| api.max_tokens))
}

fn set_form_max_tokens(form: &mut LlmForm, val: f64) {
    if let Some(api) = form.backend.api_config_mut() {
        api.max_tokens = max_tokens_from_f64(val);
    }
}

/// The CLI backends' session setting — codex's `profile`, Claude
/// Code's `settings` file — as plain text, empty for "unset".
fn form_cli_session(form: &LlmForm) -> String {
    match &form.backend {
        BackendConfig::Codex(codex) => codex.profile.clone().unwrap_or_default(),
        BackendConfig::ClaudeCode(claude) => claude.settings.clone().unwrap_or_default(),
        _ => String::new(),
    }
}

fn set_form_cli_session(form: &mut LlmForm, val: String) {
    let val = (!val.is_empty()).then_some(val);
    match &mut form.backend {
        BackendConfig::Codex(codex) => codex.profile = val,
        BackendConfig::ClaudeCode(claude) => claude.settings = val,
        _ => {}
    }
}

/// The reasoning level as its config spelling — the serde rename the
/// TOML uses. `reasoning_spelling_matches_serde` pins it to the derive.
fn reasoning_str(reasoning: Reasoning) -> &'static str {
    reasoning.as_str()
}

fn reasoning_from(spelling: &str) -> Reasoning {
    match spelling {
        "minimal" => Reasoning::Minimal,
        "medium" => Reasoning::Medium,
        "high" => Reasoning::High,
        "xhigh" => Reasoning::XHigh,
        "max" => Reasoning::Max,
        _ => Reasoning::Low,
    }
}

/// The context mode as its config spelling — the serde rename the TOML
/// uses. `context_mode_spelling_matches_serde` pins it to the derive.
const fn context_mode_str(context_mode: ContextMode) -> &'static str {
    match context_mode {
        ContextMode::Minimal => "minimal",
        ContextMode::Full => "full",
    }
}

fn context_mode_from(spelling: &str) -> ContextMode {
    match spelling {
        "full" => ContextMode::Full,
        _ => ContextMode::Minimal,
    }
}

/// The LSP timeouts form's pending values: what the fields hold until
/// Save writes them to the config file. Same lifecycle as [`LlmForm`].
pub struct LspTimeoutsForm {
    pub startup_secs: f64,
    pub request_secs: f64,
}

impl LspTimeoutsForm {
    const fn from_config(config: &DiffslicerConfig) -> Self {
        Self {
            startup_secs: config.lsp_timeouts.startup_secs,
            request_secs: config.lsp_timeouts.request_secs,
        }
    }
}

/// The readiness-warmup form's pending values: the probe timings the
/// Language servers page edits, held until Save writes the
/// `[lsp_warmup]` section. Same lifecycle as [`LlmForm`].
pub struct LspWarmupForm {
    pub timeout_secs: f64,
    pub probe_timeout_secs: f64,
    pub probe_delay_secs: f64,
    pub symbolless_rounds: usize,
}

impl LspWarmupForm {
    const fn from_config(config: &DiffslicerConfig) -> Self {
        Self {
            timeout_secs: config.lsp_warmup.timeout_secs,
            probe_timeout_secs: config.lsp_warmup.probe_timeout_secs,
            probe_delay_secs: config.lsp_warmup.probe_delay_secs,
            symbolless_rounds: config.lsp_warmup.symbolless_rounds,
        }
    }
}

/// One language server's editable fields as plain strings — the
/// source of truth the Servers editor saves from. Each field's text is
/// a flat spelling of its list or map: `cmd` space-separated, the
/// extension and marker lists comma-separated, `language_ids` a comma
/// separated list of `extension=language` pairs.
struct ServerDraft {
    name: String,
    cmd: String,
    file_extensions: String,
    root_markers: String,
    language_ids: String,
    /// Whether this server's section is open in the editor.
    expanded: bool,
    /// The five input widgets, materialized the first time the section
    /// opens and dropped (after flushing back into the strings) when it
    /// closes — a collapsed server holds no entities.
    inputs: Option<ServerInputs>,
}

/// The five input widgets of one [`ServerDraft`], materialized on
/// expand. The entities outlive the section's collapse only until the
/// next flush; the draft's strings stay the source of truth.
#[derive(Clone)]
struct ServerInputs {
    name: Entity<InputState>,
    cmd: Entity<InputState>,
    file_extensions: Entity<InputState>,
    root_markers: Entity<InputState>,
    language_ids: Entity<InputState>,
}

impl ServerInputs {
    /// Build the five widgets seeded from a draft's flat strings.
    fn materialize(
        name: &str,
        cmd: &str,
        file_extensions: &str,
        root_markers: &str,
        language_ids: &str,
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) -> Self {
        Self {
            name: new_input(window, cx, name),
            cmd: new_input(window, cx, cmd),
            file_extensions: new_input(window, cx, file_extensions),
            root_markers: new_input(window, cx, root_markers),
            language_ids: new_input(window, cx, language_ids),
        }
    }
}

/// A plain input entity seeded with `value` — the server editor's
/// building block.
fn new_input(window: &mut Window, cx: &mut gpui_kit::App, value: &str) -> Entity<InputState> {
    cx.new(|cx| {
        let mut input = InputState::new(window, cx);
        input.set_value(value.to_owned(), window, cx);
        input
    })
}

impl ServerDraft {
    /// A draft seeded from a config entry, its fields spelled flat.
    fn from_config(name: &str, config: &LSPConfig) -> Self {
        Self {
            name: name.to_owned(),
            cmd: config.cmd.join(" "),
            file_extensions: config.file_extensions.join(", "),
            root_markers: config.root_markers.join(", "),
            language_ids: {
                let mut pairs: Vec<String> = config
                    .language_ids
                    .iter()
                    .map(|(ext, lang)| format!("{ext}={lang}"))
                    .collect();
                pairs.sort();
                pairs.join(", ")
            },
            expanded: false,
            inputs: None,
        }
    }

    /// A blank draft for the Add-server row.
    const fn blank() -> Self {
        Self {
            name: String::new(),
            cmd: String::new(),
            file_extensions: String::new(),
            root_markers: String::new(),
            language_ids: String::new(),
            expanded: true,
            inputs: None,
        }
    }

    /// Read the materialized widgets back into the strings — a draft's
    /// text always mirrors what its inputs hold while they exist.
    fn flush_inputs(&mut self, cx: &gpui_kit::App) {
        if let Some(inputs) = &self.inputs {
            self.name = inputs.name.read(cx).value().to_string();
            self.cmd = inputs.cmd.read(cx).value().to_string();
            self.file_extensions = inputs.file_extensions.read(cx).value().to_string();
            self.root_markers = inputs.root_markers.read(cx).value().to_string();
            self.language_ids = inputs.language_ids.read(cx).value().to_string();
        }
    }
}

/// The device-flow forges the sign-in pages drive: GitHub and GitLab
/// both sign in by device code; Gitea takes a pasted token instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forge {
    Github,
    Gitlab,
}

impl Forge {
    const fn name(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Gitlab => "GitLab",
        }
    }
}

/// One device-flow attempt's answer, in the shape both forges share:
/// the codes to type, then the ending — the login when it stands, or
/// the reason there is none.
enum SignInEvent {
    Prompt {
        user_code: String,
        verification_uri: String,
    },
    Finished(Result<Option<String>, String>),
}

/// The device-flow sign-in state a page shows: signed out, a device
/// flow mid-flight (the codes waiting to be typed), or signed in —
/// carrying the login the account goes by. No credential is typed
/// anywhere: the flow issues it and the store keeps it. The page
/// snapshots the state per frame, so it clones.
#[derive(Clone)]
enum DeviceAuthView {
    /// No stored sign-in: the page offers the sign-in.
    SignedOut,
    /// The device-code request is on its way; the page waits for the
    /// codes to land.
    Starting,
    /// GitHub issued the codes; the reviewer is typing them at the
    /// verification URI while the poll runs.
    Waiting {
        user_code: String,
        verification_uri: String,
    },
    /// A stored sign-in stands — the pull-request list reads with it.
    SignedIn { login: Option<String> },
}

/// One custom instance row on the Git providers page: the instance,
/// and the signed-in account's login when a credential stands for
/// it.
#[derive(Clone)]
struct CustomRow {
    instance: ProviderInstance,
    login: Option<String>,
}

/// The Add/Update-instance dialog's draft: the forge kind and the
/// three inputs, created fresh for each opening so a cancelled or
/// failed attempt leaves nothing behind. The dialog builder reads it
/// through its handle on every rebuild; Submit snapshots its values
/// into the screen's submit. `editing` names the instance being
/// updated, when this opening is an edit rather than an add.
struct AddInstanceForm {
    editing: Option<ProviderInstance>,
    kind: ProviderKind,
    name: Entity<InputState>,
    url: Entity<InputState>,
    token: Entity<InputState>,
    /// Wakes the form on every URL keystroke, so the token link
    /// under the field appears and follows the URL as it is typed.
    _url_subscription: Option<gpui::Subscription>,
}

pub struct SettingsScreen {
    /// Set by the root right after construction; the config save and the
    /// toasts travel through it.
    weak: Option<WeakEntity<DiffslicerApp>>,
    /// The screen's own handle, set right after construction — the view's
    /// field closures reach the form through it.
    weak_self: Option<WeakEntity<Self>>,
    /// The LLM form's pending values: Save persists them.
    llm_form: LlmForm,
    /// The LSP timeouts form's pending values: Save persists them.
    timeouts_form: LspTimeoutsForm,
    /// The readiness-warmup form's pending values: Save persists them.
    warmup_form: LspWarmupForm,
    /// The server editor's drafts: the effective server list (the
    /// built-in defaults merged with the user's config), sorted by name.
    /// Each draft materializes its input widgets when its section opens.
    servers: Vec<ServerDraft>,
    /// The API-key input — its own entity because the settings component's
    /// built-in input field cannot mask; Save reads it.
    api_key: Entity<InputState>,
    /// The GitHub sign-in state the page shows: seeded from the store
    /// at construction, driven by the sign-in's events after.
    github_auth: DeviceAuthView,
    /// The GitLab sign-in state, the same shape as GitHub's.
    gitlab_auth: DeviceAuthView,
    /// The custom instances the user added, with each one's
    /// signed-in login when a credential stands — the list the
    /// Git providers page shows.
    custom_rows: Vec<CustomRow>,
    /// A custom-instance validation is on its thread; another
    /// add stands down until it lands.
    custom_signing_in: bool,
    /// The default Gitea instance's token input, masked.
    gitea_default_token: Entity<InputState>,
    /// A default-Gitea validation is on its thread; the form
    /// stands down.
    gitea_default_signing_in: bool,
    /// The update check's state the About page shows: idle until the
    /// page's button (or a failed install) drives it.
    update: UpdateView,
    /// The settings component's interaction state, owned here so the
    /// root can stand the component up at a page from outside — the
    /// command palette's sub-menu entries select one through it.
    settings_state: Entity<SettingsState>,
}

impl SettingsScreen {
    /// The custom instances and their signed-in logins, as the
    /// Git providers page shows them.
    fn snapshot_custom_rows() -> Vec<CustomRow> {
        git_providers::load_custom()
            .into_iter()
            .map(|instance| {
                let login = git_providers::credential_login(&instance);
                CustomRow { instance, login }
            })
            .collect()
    }

    pub fn new(
        config: &DiffslicerConfig,
        weak: Option<WeakEntity<DiffslicerApp>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let llm_form = LlmForm::from_config(config);
        let timeouts_form = LspTimeoutsForm::from_config(config);
        let warmup_form = LspWarmupForm::from_config(config);
        let api_key = cx.new(|cx| {
            let mut input = InputState::new(window, cx).masked(true);
            let seeded = config
                .llm
                .backend
                .api_config()
                .map_or_else(String::new, |api| api.api_key.expose_secret().to_owned());
            input.set_value(seeded, window, cx);
            input
        });
        // The GitHub sign-in stands (or does not) in its own store —
        // the config file holds no credential.
        let github_auth = github_auth::load().map_or(DeviceAuthView::SignedOut, |auth| {
            DeviceAuthView::SignedIn { login: auth.login }
        });
        let gitlab_auth = gitlab_auth::load().map_or(DeviceAuthView::SignedOut, |auth| {
            DeviceAuthView::SignedIn { login: auth.login }
        });
        let custom_rows = Self::snapshot_custom_rows();
        let gitea_default_token = cx.new(|cx| InputState::new(window, cx).masked(true));
        // The effective list: the merge already folded the defaults in —
        // the editor shows exactly what the app would run with. Sorted by
        // name so the rows do not shuffle between opens (the map's
        // iteration order is random).
        let mut servers: Vec<ServerDraft> = config
            .lsp
            .iter()
            .map(|(name, server)| ServerDraft::from_config(name, server))
            .collect();
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        // The component's interaction state: owned here so the root can
        // select a page from outside — the command palette's entries.
        let settings_state = cx.new(|cx| SettingsState::new(window, cx));
        Self {
            weak,
            weak_self: None,
            llm_form,
            timeouts_form,
            warmup_form,
            servers,
            api_key,
            github_auth,
            gitlab_auth,
            custom_rows,
            custom_signing_in: false,
            gitea_default_token,
            gitea_default_signing_in: false,
            update: UpdateView::Idle,
            settings_state,
        }
    }

    /// Stand the settings up at the page `page_ix` — the command
    /// palette's sub-menu entries reach it through the root. The
    /// component reads the state whenever it renders next, so this
    /// works whether or not the page stands on top already.
    pub fn select_page(&self, page_ix: usize, cx: &mut Context<Self>) {
        let state = self.settings_state.clone();
        state.update(cx, |state, cx| {
            state.set_selected_index(
                SelectIndex {
                    page_ix,
                    group_ix: None,
                },
                cx,
            );
        });
    }

    /// Test-only: the page the component stands on, for tests asserting
    /// a page selection.
    #[cfg(test)]
    pub(crate) fn selected_page_ix(&self, cx: &gpui_kit::App) -> usize {
        self.settings_state.read(cx).selected_index().page_ix
    }

    /// The root's handle, propagated when the root sets its own.
    pub fn set_weak(&mut self, weak: WeakEntity<DiffslicerApp>) {
        self.weak = Some(weak);
    }

    /// The screen's own handle, set right after construction.
    pub fn set_weak_self(&mut self, weak: WeakEntity<Self>) {
        self.weak_self = Some(weak);
    }

    /// Save the LLM form: validate (the same list the startup gate
    /// checks), write the `[llm]` section, then let the root reload the
    /// config and re-check the gate.
    pub fn save_llm(&self, cx: &mut Context<Self>) {
        let mut llm = self.llm_form.to_llm_config();
        if let Some(api) = llm.backend.api_config_mut() {
            api.api_key = SecretString::from(self.api_key.read(cx).value().to_string());
        }

        let missing = config::missing_llm_fields(&llm);
        if !missing.is_empty() {
            crate::app::toast(
                self.weak.as_ref(),
                Toast::Error,
                tr!("settings.llm.missing", fields = missing.join(", ")),
                cx,
            );
            cx.notify();
            return;
        }

        entity::with_weak(self.weak.as_ref(), cx, |root, cx| {
            if let Err(err) = config::save_llm(&root.config_path, &llm) {
                root.notify(Toast::Error, tr!("config.save_failed", err = err), cx);
                return;
            }
            root.config_saved(cx);
        });
        cx.notify();
    }

    /// Save the LSP timeouts form: validate (positive, finite), write the
    /// `[lsp_timeouts]` section, then let the root reload the config —
    /// the open sessions' splitters rebuild with the new timeouts on the
    /// next split.
    pub fn save_lsp_timeouts(&self, cx: &mut Context<Self>) {
        let startup = self.timeouts_form.startup_secs;
        let request = self.timeouts_form.request_secs;
        let valid = startup.is_finite() && startup > 0.0 && request.is_finite() && request > 0.0;
        if !valid {
            crate::app::toast(
                self.weak.as_ref(),
                Toast::Error,
                tr!("settings.lsp.invalid_timeouts"),
                cx,
            );
            cx.notify();
            return;
        }

        entity::with_weak(self.weak.as_ref(), cx, |root, cx| {
            if let Err(err) = config::save_lsp_timeouts(&root.config_path, startup, request) {
                root.notify(Toast::Error, tr!("config.save_failed", err = err), cx);
                return;
            }
            root.config_saved(cx);
        });
        cx.notify();
    }

    /// The sign-in button for `forge`: start its device flow — the
    /// thread runs the poll, its events drain into the page's state,
    /// and the root re-fetches the open project's pull requests once
    /// the sign-in stands. A sign-in already running speaks for itself.
    pub fn start_forge_sign_in(&mut self, forge: Forge, cx: &mut Context<Self>) {
        let view = match forge {
            Forge::Github => &self.github_auth,
            Forge::Gitlab => &self.gitlab_auth,
        };
        if !matches!(view, DeviceAuthView::SignedOut) {
            return;
        }
        match forge {
            Forge::Github => self.github_auth = DeviceAuthView::Starting,
            Forge::Gitlab => self.gitlab_auth = DeviceAuthView::Starting,
        }
        match forge {
            Forge::Github => {
                let events = github_auth::start_sign_in().map(|event| match event {
                    github_auth::SignInEvent::Prompt {
                        user_code,
                        verification_uri,
                    } => SignInEvent::Prompt {
                        user_code,
                        verification_uri,
                    },
                    github_auth::SignInEvent::Finished(result) => {
                        SignInEvent::Finished(result.map(|auth| auth.login))
                    }
                });
                Self::drain_sign_in(forge, events, cx);
            }
            Forge::Gitlab => {
                let events = gitlab_auth::start_sign_in().map(|event| match event {
                    gitlab_auth::SignInEvent::Prompt {
                        user_code,
                        verification_uri,
                    } => SignInEvent::Prompt {
                        user_code,
                        verification_uri,
                    },
                    gitlab_auth::SignInEvent::Finished(result) => {
                        SignInEvent::Finished(result.map(|auth| auth.login))
                    }
                });
                Self::drain_sign_in(forge, events, cx);
            }
        }
        cx.notify();
    }

    /// The sign-out button for `forge`: forget the stored sign-in —
    /// the pull-request list reads with no credential until the next
    /// sign-in.
    pub fn sign_out_forge(&mut self, forge: Forge, cx: &mut Context<Self>) {
        match forge {
            Forge::Github => {
                github_auth::clear();
                self.github_auth = DeviceAuthView::SignedOut;
            }
            Forge::Gitlab => {
                gitlab_auth::clear();
                self.gitlab_auth = DeviceAuthView::SignedOut;
            }
        }
        crate::app::toast(
            self.weak.as_ref(),
            Toast::Info,
            tr!("settings.git.forgotten", forge = forge.name()),
            cx,
        );
        entity::with_weak(self.weak.as_ref(), cx, |root, cx| {
            root.refresh_project_pull_requests(cx);
        });
        cx.notify();
    }

    /// Drain a sign-in attempt's events into the page's state: the
    /// prompt lands the user code on the screen, the ending carries the
    /// stored sign-in (or the reason there is none), and a sign-in
    /// that stands lets the root refresh whatever it unlocks. GitHub
    /// and GitLab spell their events alike, so one drain serves both.
    fn drain_sign_in(
        forge: Forge,
        mut events: impl futures::stream::Stream<Item = SignInEvent> + Unpin + 'static,
        cx: &Context<Self>,
    ) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Some(event) = events.next().await {
                let Some(screen) = this.upgrade() else {
                    break;
                };
                let live = screen.update(cx, |screen, cx| {
                    let set_view = |screen: &mut Self, view: DeviceAuthView| match forge {
                        Forge::Github => screen.github_auth = view,
                        Forge::Gitlab => screen.gitlab_auth = view,
                    };
                    match event {
                        SignInEvent::Prompt {
                            user_code,
                            verification_uri,
                        } => {
                            set_view(
                                screen,
                                DeviceAuthView::Waiting {
                                    user_code,
                                    verification_uri,
                                },
                            );
                            cx.notify();
                        }
                        SignInEvent::Finished(result) => match result {
                            Ok(login) => {
                                let login_for_toast = login.clone();
                                set_view(screen, DeviceAuthView::SignedIn { login });
                                crate::app::toast(
                                    screen.weak.as_ref(),
                                    Toast::Success,
                                    login_for_toast.map_or_else(
                                        || tr!("settings.git.signed_into", forge = forge.name()),
                                        |login| {
                                            tr!(
                                                "settings.git.signed_into_as",
                                                forge = forge.name(),
                                                login = login
                                            )
                                        },
                                    ),
                                    cx,
                                );
                                // The sign-in unlocks the pull-request
                                // list: the open project re-fetches it
                                // now.
                                entity::with_weak(screen.weak.as_ref(), cx, |root, cx| {
                                    root.refresh_project_pull_requests(cx);
                                });
                            }
                            Err(message) => {
                                set_view(screen, DeviceAuthView::SignedOut);
                                crate::app::toast(screen.weak.as_ref(), Toast::Error, message, cx);
                            }
                        },
                    }
                    true
                });
                if !live {
                    break;
                }
            }
        })
        .detach();
    }

    /// The default Gitea instance's sign-in button: validate the
    /// pasted token against `gitea.com` on its own thread.
    pub fn start_gitea_default_sign_in(&mut self, cx: &mut Context<Self>) {
        if self.gitea_default_signing_in {
            return;
        }
        let token = self.gitea_default_token.read(cx).value().to_string();
        if token.trim().is_empty() {
            crate::app::toast(
                self.weak.as_ref(),
                Toast::Error,
                tr!("settings.git.no_token"),
                cx,
            );
            return;
        }
        let Some(instance) = ProviderInstance::default_for(ProviderKind::Gitea) else {
            return;
        };
        self.gitea_default_signing_in = true;
        let events = git_providers::start_token_sign_in(instance, SecretString::from(token));
        Self::drain_token_sign_in(events, false, None, cx);
        cx.notify();
    }

    /// The Add/Update-instance dialog's submit. Adds name the
    /// instance from the kind, display name, and URL and validate
    /// the pasted token against it; updates prefill from the
    /// instance being edited — a blank token keeps the current
    /// sign-in, but only while the kind and host stand unchanged,
    /// and a token-bearing update re-validates against the new
    /// target. A host another instance already knows stays one
    /// instance — the submit refuses a duplicate rather than
    /// shadowing it. Returns whether the submit was accepted, so
    /// the dialog closes only on acceptance; a refusal toasts and
    /// it stays.
    pub fn submit_custom_instance(
        &mut self,
        editing: Option<ProviderInstance>,
        kind: ProviderKind,
        name: &str,
        url: &str,
        token: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.custom_signing_in {
            return false;
        }
        let has_token = !token.trim().is_empty();
        if url.trim().is_empty() || (editing.is_none() && !has_token) {
            crate::app::toast(
                self.weak.as_ref(),
                Toast::Error,
                tr!("settings.git.required"),
                cx,
            );
            return false;
        }
        let Ok(mut instance) = ProviderInstance::from_web_url(kind, name, url) else {
            crate::app::toast(
                self.weak.as_ref(),
                Toast::Error,
                tr!("settings.git.bad_url", url = url.trim()),
                cx,
            );
            return false;
        };
        // An update keeps the instance's id, so per-repository
        // selections naming it keep resolving to the new target.
        if let Some(old) = &editing {
            instance.id.clone_from(&old.id);
        }
        // The instance being edited is not a duplicate of itself;
        // every other known instance sharing the host is.
        let editing_id = editing.as_ref().map(|old| old.id.as_str());
        if git_providers::all_instances().iter().any(|known| {
            editing_id != Some(known.id.as_str()) && known.matches_host(&instance.host)
        }) {
            crate::app::toast(
                self.weak.as_ref(),
                Toast::Error,
                tr!("settings.git.duplicate", host = instance.host),
                cx,
            );
            return false;
        }
        if let Some(old) = &editing
            && !has_token
        {
            // No new token: the target must stand unchanged — the
            // stored credential names that kind and host alone. What
            // is left is a rename, written straight to the registry.
            if old.kind != kind || !old.host.eq_ignore_ascii_case(&instance.host) {
                crate::app::toast(
                    self.weak.as_ref(),
                    Toast::Error,
                    tr!("settings.git.token_required"),
                    cx,
                );
                return false;
            }
            let instances: Vec<ProviderInstance> = git_providers::load_custom()
                .into_iter()
                .map(|known| {
                    if known.id == old.id {
                        instance.clone()
                    } else {
                        known
                    }
                })
                .collect();
            git_providers::save_custom(&instances);
            self.custom_rows = Self::snapshot_custom_rows();
            crate::app::toast(
                self.weak.as_ref(),
                Toast::Success,
                tr!("settings.git.updated", instance = instance.name),
                cx,
            );
            entity::with_weak(self.weak.as_ref(), cx, |root, cx| {
                root.refresh_project_pull_requests(cx);
            });
            cx.notify();
            return true;
        }
        self.custom_signing_in = true;
        let events = git_providers::start_token_sign_in(instance, SecretString::from(token));
        Self::drain_token_sign_in(events, true, editing, cx);
        cx.notify();
        true
    }

    /// Drain a token validation: a token that names its account
    /// stands (a custom instance joins the registry) and unlocks
    /// the pull-request list; a refusal toasts and the form stands
    /// back up. `custom` marks the instance as one the user added,
    /// not a preconfigured default; `editing` names the instance an
    /// update replaces, when the sign-in edits one.
    fn drain_token_sign_in(
        mut events: futures::channel::mpsc::UnboundedReceiver<
            Result<git_providers::TokenSignIn, String>,
        >,
        custom: bool,
        editing: Option<ProviderInstance>,
        cx: &Context<Self>,
    ) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Some(result) = events.next().await {
                let Some(screen) = this.upgrade() else {
                    return;
                };
                screen.update(cx, |screen, cx| {
                    if custom {
                        screen.custom_signing_in = false;
                    } else {
                        screen.gitea_default_signing_in = false;
                    }
                    match result {
                        Ok(sign_in) => {
                            if custom {
                                // The validation already stored the new
                                // credential; an edit whose target moved
                                // leaves the old kind/host's credential
                                // behind, so forget it now.
                                if let Some(old) = &editing
                                    && (old.kind != sign_in.instance.kind
                                        || !old.host.eq_ignore_ascii_case(&sign_in.instance.host))
                                {
                                    git_providers::clear_credential(old);
                                }
                                let mut instances = git_providers::load_custom();
                                if let Some(old) = &editing
                                    && let Some(slot) =
                                        instances.iter_mut().find(|known| known.id == old.id)
                                {
                                    *slot = sign_in.instance.clone();
                                } else if !instances
                                    .iter()
                                    .any(|known| known.id == sign_in.instance.id)
                                {
                                    instances.push(sign_in.instance.clone());
                                }
                                git_providers::save_custom(&instances);
                                screen.custom_rows = Self::snapshot_custom_rows();
                            }
                            crate::app::toast(
                                screen.weak.as_ref(),
                                Toast::Success,
                                sign_in.login.map_or_else(
                                    || {
                                        tr!(
                                            "settings.git.signed_into",
                                            forge = sign_in.instance.name
                                        )
                                    },
                                    |login| {
                                        tr!(
                                            "settings.git.signed_into_as",
                                            forge = sign_in.instance.name,
                                            login = login
                                        )
                                    },
                                ),
                                cx,
                            );
                            entity::with_weak(screen.weak.as_ref(), cx, |root, cx| {
                                root.refresh_project_pull_requests(cx);
                            });
                        }
                        Err(message) => {
                            crate::app::toast(screen.weak.as_ref(), Toast::Error, message, cx);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Forget `instance`'s credential — the instance definition
    /// stands; only the sign-in goes.
    pub fn sign_out_instance(&mut self, instance: &ProviderInstance, cx: &mut Context<Self>) {
        git_providers::clear_credential(instance);
        self.custom_rows = Self::snapshot_custom_rows();
        crate::app::toast(
            self.weak.as_ref(),
            Toast::Info,
            tr!("settings.git.forgotten", forge = instance.name),
            cx,
        );
        entity::with_weak(self.weak.as_ref(), cx, |root, cx| {
            root.refresh_project_pull_requests(cx);
        });
        cx.notify();
    }

    /// Remove a custom instance entirely: its credential goes with
    /// it, and per-repo selections naming it resolve to nothing
    /// until a new instance stands.
    pub fn remove_custom_instance(&mut self, instance: &ProviderInstance, cx: &mut Context<Self>) {
        git_providers::clear_credential(instance);
        let instances: Vec<ProviderInstance> = git_providers::load_custom()
            .into_iter()
            .filter(|known| known.id != instance.id)
            .collect();
        git_providers::save_custom(&instances);
        self.custom_rows = Self::snapshot_custom_rows();
        crate::app::toast(
            self.weak.as_ref(),
            Toast::Info,
            tr!("settings.git.removed", instance = instance.name),
            cx,
        );
        entity::with_weak(self.weak.as_ref(), cx, |root, cx| {
            root.refresh_project_pull_requests(cx);
        });
        cx.notify();
    }

    /// The About page's check button: ask GitHub now — the cache does
    /// not stand in the way of an on-the-spot check. A check already
    /// running (or an install under way) speaks for itself.
    pub fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.update,
            UpdateView::Checking | UpdateView::Installing { .. }
        ) {
            return;
        }
        self.update = UpdateView::Checking;
        let rx = update::start_check(false);
        Self::drain_check(rx, cx);
        cx.notify();
    }

    /// Drain one check's answer into the page's state: the verdict
    /// lands on the Updates row, and the toast carries it beyond the
    /// page. An available update reads the install target once, here —
    /// the render itself never touches the disk.
    fn drain_check(rx: oneshot::Receiver<Result<CheckOutcome, String>>, cx: &Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = rx
                .await
                .unwrap_or_else(|_| Err(tr!("updates.check_lost").to_owned()));
            let Some(screen) = this.upgrade() else {
                return;
            };
            screen.update(cx, |screen, cx| match outcome {
                Ok(CheckOutcome::UpToDate) => {
                    screen.update = UpdateView::UpToDate;
                    crate::app::toast(
                        screen.weak.as_ref(),
                        Toast::Success,
                        tr!("updates.current", version = update::current_version()),
                        cx,
                    );
                }
                Ok(CheckOutcome::Available {
                    latest,
                    release_url,
                }) => {
                    let target = update::install_target();
                    screen.update = UpdateView::Available {
                        latest: latest.clone(),
                        release_url,
                        target,
                    };
                    crate::app::toast(
                        screen.weak.as_ref(),
                        Toast::Info,
                        tr!("updates.available", latest = latest),
                        cx,
                    );
                }
                Err(message) => {
                    screen.update = UpdateView::Failed(message.clone());
                    crate::app::toast(screen.weak.as_ref(), Toast::Error, message, cx);
                }
            });
        })
        .detach();
    }

    /// The About page's install button: replace the app in place where
    /// the install site is the app's own to write. The running version
    /// stands until the restart — every replacement lands beside it.
    pub fn install_update(&mut self, cx: &mut Context<Self>) {
        let UpdateView::Available { latest, .. } = self.update.clone() else {
            return;
        };
        self.update = UpdateView::Installing {
            latest: latest.clone(),
        };
        let rx = update::start_install(latest);
        Self::drain_install(rx, cx);
        cx.notify();
    }

    /// Drain one install's answer: the landed version stands on the
    /// Updates row — the restart picks it up — and the failure names
    /// itself in the toast.
    fn drain_install(rx: oneshot::Receiver<Result<String, String>>, cx: &Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = rx
                .await
                .unwrap_or_else(|_| Err(tr!("updates.install_lost").to_owned()));
            let Some(screen) = this.upgrade() else {
                return;
            };
            screen.update(cx, |screen, cx| match outcome {
                Ok(version) => {
                    screen.update = UpdateView::Installed {
                        version: version.clone(),
                    };
                    crate::app::toast(
                        screen.weak.as_ref(),
                        Toast::Success,
                        tr!("updates.installed_toast", version = version),
                        cx,
                    );
                }
                Err(message) => {
                    screen.update = UpdateView::Failed(message.clone());
                    crate::app::toast(screen.weak.as_ref(), Toast::Error, message, cx);
                }
            });
        })
        .detach();
    }

    /// Save the warmup form: validate (the timings finite and not
    /// negative, the rounds at least one), write the `[lsp_warmup]`
    /// section, then let the root reload the config — the open sessions'
    /// probes pick up the new timings on the next query.
    pub fn save_lsp_warmup(&self, cx: &mut Context<Self>) {
        let warmup = &self.warmup_form;
        let valid = warmup.timeout_secs.is_finite()
            && warmup.timeout_secs >= 0.0
            && warmup.probe_timeout_secs.is_finite()
            && warmup.probe_timeout_secs >= 0.0
            && warmup.probe_delay_secs.is_finite()
            && warmup.probe_delay_secs >= 0.0
            && warmup.symbolless_rounds >= 1;
        if !valid {
            self.toast_error(tr!("settings.lsp.invalid_warmup"), cx);
            cx.notify();
            return;
        }

        entity::with_weak(self.weak.as_ref(), cx, |root, cx| {
            if let Err(err) = config::save_lsp_warmup(
                &root.config_path,
                warmup.timeout_secs,
                warmup.probe_timeout_secs,
                warmup.probe_delay_secs,
                warmup.symbolless_rounds,
            ) {
                root.notify(Toast::Error, tr!("config.save_failed", err = err), cx);
                return;
            }
            root.config_saved(cx);
        });
        cx.notify();
    }

    /// Save the server editor: flush every open section's widgets back
    /// into its draft, parse and validate all drafts, write the whole
    /// `[lsp]` table (marked `lsp_managed`, so the built-in defaults do
    /// not merge back into it), then let the root reload the config —
    /// the open sessions rebuild their servers on the next review.
    pub fn save_servers(&mut self, cx: &mut Context<Self>) {
        // The inputs are the live source while a section is open: flush
        // them back into the drafts' strings first.
        for draft in &mut self.servers {
            draft.flush_inputs(cx);
        }

        let mut drafts = Vec::with_capacity(self.servers.len());
        for draft in &self.servers {
            match server_draft(draft) {
                Ok(parsed) => {
                    if drafts
                        .iter()
                        .any(|other: &LspServerDraft| other.name == parsed.name)
                    {
                        self.toast_error(tr!("settings.lsp.duplicate", server = parsed.name), cx);
                        return;
                    }
                    drafts.push(parsed);
                }
                Err(message) => {
                    self.toast_error(message, cx);
                    return;
                }
            }
        }

        entity::with_weak(self.weak.as_ref(), cx, |root, cx| {
            if let Err(err) = config::save_lsp_servers(&root.config_path, &drafts) {
                root.notify(Toast::Error, tr!("config.save_failed", err = err), cx);
                return;
            }
            root.config_saved(cx);
        });
        cx.notify();
    }

    /// A toast through the root's handle — the screens' shared complaint
    /// channel.
    fn toast_error(&self, message: impl Into<String>, cx: &mut Context<Self>) {
        crate::app::toast(self.weak.as_ref(), Toast::Error, message, cx);
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The config path and the gate status live with the root;
        // snapshot the pieces this view needs as owned values. The root
        // handle is always set before the first render; the fallback
        // stands in rather than panic.
        let (config_path, gate_status) = entity::read_weak(self.weak.as_ref(), cx, |root| {
            let gate_status = if root.gate_missing.is_empty() {
                tr!("settings.llm.ready").to_owned()
            } else {
                tr!(
                    "settings.llm.incomplete",
                    fields = root.gate_missing.join(", ")
                )
            };
            (root.config_path.to_string_lossy().to_string(), gate_status)
        })
        .unwrap_or_else(|| (String::new(), String::new()));

        v_flex()
            .size_full()
            .p_4()
            .gap_4()
            .child(
                h_flex().flex_none().items_center().child(
                    div()
                        .text_lg()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(tr!("settings.title")),
                ),
            )
            // Five pages: the search box would match a handful of
            // settings — leave it out (the component's own guidance for
            // small sets).
            .child(
                div().flex_1().min_h_0().child(
                    Settings::new("diffslicer-settings")
                        .searchable(false)
                        .state(&self.settings_state)
                        .pages(vec![
                            llm_page(
                                self.weak_self.as_ref(),
                                self.llm_form.backend.api_type(),
                                &self.api_key,
                                config_path,
                                gate_status,
                                cx,
                            ),
                            git_providers_page(self.weak_self.as_ref(), cx),
                            language_servers_page(self.weak_self.as_ref(), cx),
                            ui_page(self.weak.as_ref(), cx),
                            about_page(self.weak_self.as_ref(), cx),
                        ]),
                ),
            )
    }
}

/// The LLM configuration page: the provider, reasoning level, and
/// context mode, then the fields the chosen backend actually has —
/// base URL and API key only for the HTTP providers, the model (and
/// nothing else) for the subscription CLIs — with the config file
/// and gate status below them, and the Save row. The form's values
/// stay pending until Save writes them to the config file.
fn llm_page(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    api_type: LLMApiType,
    api_key: &Entity<InputState>,
    config_path: String,
    gate_status: String,
    cx: &Context<SettingsScreen>,
) -> SettingPage {
    SettingPage::new(tr!("settings.llm.title"))
        .icon(IconName::Bot)
        .default_open(true)
        .groups(vec![
            SettingGroup::new()
                .title(tr!("settings.llm.provider"))
                .items(vec![
                    SettingItem::new(
                        tr!("settings.llm.provider"),
                        form_dropdown(
                            weak_self,
                            option_pairs(&api_type_options(), api_type_str),
                            |form| api_type_str(form.backend.api_type()).into(),
                            set_form_api_type,
                        ),
                    )
                    .description(tr!("settings.llm.provider_hint")),
                    SettingItem::new(
                        tr!("settings.llm.reasoning"),
                        form_dropdown(
                            weak_self,
                            option_pairs(&reasoning_options(), reasoning_str),
                            |form| reasoning_str(form.backend.reasoning()).into(),
                            |form, val| form.backend.set_reasoning(reasoning_from(&val)),
                        ),
                    )
                    .description(tr!("settings.llm.reasoning_hint")),
                    SettingItem::new(
                        tr!("settings.llm.context"),
                        form_dropdown(
                            weak_self,
                            option_pairs(&context_mode_options(), context_mode_str),
                            |form| context_mode_str(form.context_mode).into(),
                            |form, val| form.context_mode = context_mode_from(&val),
                        ),
                    )
                    .description(tr!("settings.llm.context_hint")),
                ]),
            backend_group(weak_self, api_type, api_key, config_path, gate_status, cx),
            SettingGroup::new().item(save_item(weak_self)),
        ])
}

fn backend_group(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    api_type: LLMApiType,
    api_key: &Entity<InputState>,
    config_path: String,
    gate_status: String,
    cx: &Context<SettingsScreen>,
) -> SettingGroup {
    let muted = cx.theme().muted_foreground;
    let cli = matches!(api_type, LLMApiType::Codex | LLMApiType::ClaudeCode);
    let mut items = vec![
        SettingItem::new(
            tr!("settings.llm.model"),
            form_text_field(weak_self, "llm-model", form_model, set_form_model),
        )
        .description(if cli {
            tr!("settings.llm.model_default")
        } else {
            tr!("settings.llm.model_hint")
        }),
    ];
    match api_type {
        LLMApiType::OpenAI | LLMApiType::Anthropic => {
            items.insert(
                0,
                SettingItem::new(
                    tr!("settings.llm.base_url"),
                    form_text_field(weak_self, "llm-base-url", form_base_url, set_form_base_url),
                )
                .description(tr!("settings.llm.base_url_hint")),
            );
            items.push(
                SettingItem::new(
                    tr!("settings.llm.max_tokens"),
                    llm_number_field(
                        weak_self,
                        NumberFieldOptions {
                            min: 0.0,
                            max: 1_000_000.0,
                            step: 1.0,
                        },
                        form_max_tokens,
                        set_form_max_tokens,
                    ),
                )
                .description(tr!("settings.llm.max_tokens_hint")),
            );
            items.push(
                SettingItem::new(tr!("settings.llm.key"), masked_field(api_key))
                    .description(tr!("settings.llm.key_hint")),
            );
        }
        LLMApiType::Codex => items.push(
            SettingItem::new(
                tr!("settings.llm.profile"),
                form_text_field(
                    weak_self,
                    "llm-profile",
                    form_cli_session,
                    set_form_cli_session,
                ),
            )
            .description(tr!("settings.llm.profile_hint")),
        ),
        LLMApiType::ClaudeCode => items.push(
            SettingItem::new(
                tr!("settings.llm.file"),
                form_text_field(
                    weak_self,
                    "llm-settings",
                    form_cli_session,
                    set_form_cli_session,
                ),
            )
            .description(tr!("settings.llm.file_hint")),
        ),
    }
    SettingGroup::new()
        .title(if cli {
            tr!("settings.llm.model")
        } else {
            tr!("settings.llm.connection")
        })
        .items(items)
        .footer(move |_window, _cx| {
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(tr!("settings.llm.config_path", config_path = config_path)),
                )
                .child(div().text_sm().text_color(muted).child(gate_status.clone()))
        })
}

/// The language-servers page: the timeouts, the readiness-warmup knobs,
/// the server editor, and each section's Save row. The values stay
/// pending until Save writes them to the config file.
fn language_servers_page(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    cx: &Context<SettingsScreen>,
) -> SettingPage {
    let muted = cx.theme().muted_foreground;
    SettingPage::new(tr!("settings.lsp.title"))
        .icon(IconName::Cpu)
        .description(tr!("settings.lsp.description"))
        .groups(vec![
            SettingGroup::new()
                .title(tr!("settings.lsp.timeouts"))
                .items(vec![
                    SettingItem::new(
                        tr!("settings.lsp.startup"),
                        timeouts_number_field(
                            weak_self,
                            |form| form.startup_secs,
                            |form, val| form.startup_secs = val,
                        ),
                    )
                    .description(tr!("settings.lsp.startup_hint")),
                    SettingItem::new(
                        tr!("settings.lsp.request"),
                        timeouts_number_field(
                            weak_self,
                            |form| form.request_secs,
                            |form, val| form.request_secs = val,
                        ),
                    )
                    .description(tr!("settings.lsp.request_hint")),
                ]),
            SettingGroup::new().item(save_timeouts_item(weak_self)),
            warmup_group(weak_self),
            SettingGroup::new().item(save_warmup_item(weak_self)),
            servers_group(weak_self, muted),
            SettingGroup::new().item(save_servers_item(weak_self)),
        ])
}

/// The readiness-warmup group: the probe's four timings — how long the
/// whole probe gets, how long one request within it gets, the pause
/// between probes, and how many clean-but-symbol-less rounds convince
/// the probe the file defines nothing.
fn warmup_group(weak_self: Option<&WeakEntity<SettingsScreen>>) -> SettingGroup {
    SettingGroup::new()
        .title(tr!("settings.lsp.warmup"))
        .items(vec![
            SettingItem::new(
                tr!("settings.lsp.timeout"),
                warmup_number_field(
                    weak_self,
                    NumberFieldOptions {
                        min: 0.0,
                        max: 3600.0,
                        step: 0.5,
                    },
                    |form| form.timeout_secs,
                    |form, val| form.timeout_secs = val,
                ),
            )
            .description(tr!("settings.lsp.timeout_hint")),
            SettingItem::new(
                tr!("settings.lsp.probe_timeout"),
                warmup_number_field(
                    weak_self,
                    NumberFieldOptions {
                        min: 0.0,
                        max: 300.0,
                        step: 0.5,
                    },
                    |form| form.probe_timeout_secs,
                    |form, val| form.probe_timeout_secs = val,
                ),
            )
            .description(tr!("settings.lsp.probe_timeout_hint")),
            SettingItem::new(
                tr!("settings.lsp.delay"),
                warmup_number_field(
                    weak_self,
                    NumberFieldOptions {
                        min: 0.0,
                        max: 60.0,
                        step: 0.1,
                    },
                    |form| form.probe_delay_secs,
                    |form, val| form.probe_delay_secs = val,
                ),
            )
            .description(tr!("settings.lsp.delay_hint")),
            SettingItem::new(
                tr!("settings.lsp.rounds"),
                warmup_number_field(
                    weak_self,
                    NumberFieldOptions {
                        min: 1.0,
                        max: 100.0,
                        step: 1.0,
                    },
                    |form| rounds_as_f64(form.symbolless_rounds),
                    |form, val| form.symbolless_rounds = rounds_from_f64(val),
                ),
            )
            .description(tr!("settings.lsp.rounds_hint")),
        ])
}

/// The Git providers page: the preconfigured instances (GitHub and
/// GitLab by device flow, Gitea by pasted token) and the custom
/// instances the user adds — a GitHub Enterprise, a self-hosted
/// GitLab or Gitea — each signed in with a personal access token.
/// No credential is typed or kept in the config file: the flows
/// issue them, the per-instance token stores keep them.
fn git_providers_page(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    cx: &Context<SettingsScreen>,
) -> SettingPage {
    let muted = cx.theme().muted_foreground;
    SettingPage::new(tr!("settings.git.title"))
        .icon(IconName::Github)
        .description(tr!("settings.git.description"))
        .groups(vec![
            device_auth_group(Forge::Github, weak_self, muted),
            device_auth_group(Forge::Gitlab, weak_self, muted),
            gitea_default_group(weak_self, muted),
            custom_instances_group(weak_self, muted),
            add_instance_group(weak_self),
        ])
}

/// One device-flow forge's account group: the sign-in's state and
/// the button that drives it.
fn device_auth_group(
    forge: Forge,
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    muted: gpui_kit::Hsla,
) -> SettingGroup {
    let weak = weak_self.cloned();
    SettingGroup::new()
        .title(forge.name())
        .item(SettingItem::render(move |_options, _window, cx| {
            // Snapshot the state once per frame — the element builds
            // from owned data, so the handlers can be 'static.
            let view = entity::read_weak(weak.as_ref(), cx, |screen| match forge {
                Forge::Github => screen.github_auth.clone(),
                Forge::Gitlab => screen.gitlab_auth.clone(),
            })
            .unwrap_or(DeviceAuthView::SignedOut);

            match view {
                DeviceAuthView::SignedOut => v_flex().gap_2().child(status_line(
                    tr!("settings.git.signed_out"),
                    Some(sign_in_button(forge, weak.clone())),
                    muted,
                )),
                DeviceAuthView::Starting => v_flex().gap_2().child(status_line(
                    &tr!("settings.git.starting", forge = forge.name()),
                    None::<Button>,
                    muted,
                )),
                DeviceAuthView::Waiting {
                    user_code,
                    verification_uri,
                } => v_flex()
                    .gap_2()
                    .child(status_line(
                        &tr!("settings.git.visit", verification_uri = verification_uri),
                        Some(ui::copy::copy_button(
                            match forge {
                                Forge::Github => "copy-github-uri",
                                Forge::Gitlab => "copy-gitlab-uri",
                            },
                            verification_uri,
                            tr!("settings.git.copy_url"),
                        )),
                        muted,
                    ))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .child(user_code.clone()),
                            )
                            .child(ui::copy::copy_button(
                                match forge {
                                    Forge::Github => "copy-github-user-code",
                                    Forge::Gitlab => "copy-gitlab-user-code",
                                },
                                user_code,
                                tr!("settings.git.copy_code"),
                            )),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(tr!("settings.git.waiting")),
                    ),
                DeviceAuthView::SignedIn { login } => {
                    let status = login.map_or_else(
                        || tr!("settings.git.signed_in").to_owned(),
                        |login| tr!("settings.git.signed_in_as", login = login),
                    );
                    v_flex().gap_2().child(status_line(
                        &status,
                        Some(sign_out_button(forge, weak.clone())),
                        muted,
                    ))
                }
            }
        }))
        .footer(move |_window, _cx| {
            v_flex().gap_1().child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("settings.git.oauth", forge = forge.name())),
            )
        })
}

/// The preconfigured Gitea instance's group: the sign-in's state
/// and a token form. Gitea has no device flow diffslicer can ride,
/// so the reviewer pastes a token the instance issued; it is
/// validated against `gitea.com` before it stands.
fn gitea_default_group(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    muted: gpui_kit::Hsla,
) -> SettingGroup {
    let weak = weak_self.cloned();
    SettingGroup::new()
        .title("Gitea (gitea.com)")
        .item(SettingItem::render(move |_options, _window, cx| {
            let Some((token_input, signing_in)) = entity::read_weak(weak.as_ref(), cx, |screen| {
                (
                    screen.gitea_default_token.clone(),
                    screen.gitea_default_signing_in,
                )
            }) else {
                return v_flex().into_any_element();
            };
            let login = ProviderInstance::default_for(ProviderKind::Gitea)
                .and_then(|instance| git_providers::credential_login(&instance));
            let signed_in = login.is_some();
            let status = login.map_or_else(
                || tr!("settings.git.signed_out").to_owned(),
                |login| tr!("settings.git.signed_in_as", login = login),
            );
            let mut view = v_flex().gap_2().child(status_line(
                status,
                signed_in.then(|| {
                    let weak = weak.clone();
                    Button::new("sign-out-gitea-default")
                        .label(tr!("settings.git.sign_out"))
                        .on_click(move |_, _, cx| {
                            entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                                if let Some(instance) =
                                    ProviderInstance::default_for(ProviderKind::Gitea)
                                {
                                    screen.sign_out_instance(&instance, cx);
                                }
                            });
                        })
                }),
                muted,
            ));
            // Signed in, the status and Sign out are the whole group —
            // the token form belongs only to the signed-out state.
            if !signed_in {
                let weak = weak.clone();
                view = view
                    .child(div().text_sm().child(tr!("settings.git.token")))
                    .child(Input::new(&token_input).w(rems(16.)).mask_toggle())
                    .child(
                        Button::new("sign-in-gitea-default")
                            .label(if signing_in {
                                tr!("settings.git.validating")
                            } else {
                                tr!("settings.git.sign_in_token")
                            })
                            .disabled(signing_in)
                            .on_click(move |_, _, cx| {
                                entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                                    screen.start_gitea_default_sign_in(cx);
                                });
                            }),
                    );
            }
            view.into_any_element()
        }))
}

/// The custom instances group: every instance the user added, with
/// its sign-in state and the controls that drive it — update edits
/// the instance in place, remove forgets both definition and
/// credential.
fn custom_instances_group(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    muted: gpui_kit::Hsla,
) -> SettingGroup {
    let weak = weak_self.cloned();
    SettingGroup::new()
        .title(tr!("settings.git.instances"))
        .item(SettingItem::render(move |_options, _window, cx| {
            let rows = entity::read_weak(weak.as_ref(), cx, |screen| screen.custom_rows.clone())
                .unwrap_or_default();
            if rows.is_empty() {
                return v_flex()
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(tr!("settings.git.empty")),
                    )
                    .into_any_element();
            }
            v_flex()
                .gap_2()
                .children(rows.into_iter().map(|row| {
                    let instance = row.instance.clone();
                    let status = row.login.map_or_else(
                        || tr!("settings.git.instance_signed_out", url = instance.web_url()),
                        |login| format!("{} — @{login}", instance.web_url()),
                    );
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child(instance.name.clone()),
                        )
                        .child(status_line(
                            status,
                            Some(
                                h_flex()
                                    .gap_2()
                                    .child(custom_update_button(&instance, weak.clone()))
                                    .child(custom_remove_button(&instance, weak.clone())),
                            ),
                            muted,
                        ))
                        .into_any_element()
                }))
                .into_any_element()
        }))
}

/// The Add-an-instance group: just the button — the form itself is
/// the popup [`open_add_instance_dialog`] opens. The token is
/// validated against the instance before it stands, so a failed
/// validation adds nothing.
fn add_instance_group(weak_self: Option<&WeakEntity<SettingsScreen>>) -> SettingGroup {
    let weak = weak_self.cloned();
    SettingGroup::new()
        .title(tr!("settings.git.add_title"))
        .item(SettingItem::render(move |_options, _window, _cx| {
            let weak = weak.clone();
            h_flex().justify_end().child(
                Button::new("add-instance")
                    .label(tr!("settings.git.add"))
                    .on_click(move |_, window, cx| {
                        open_add_instance_dialog(weak.as_ref(), window, cx, None);
                    }),
            )
        }))
}

/// Open the Add/Update-instance dialog: a type dropdown, a display
/// name, the instance's web URL, and a personal access token. The
/// form belongs to this opening — created before the builder runs,
/// since the dialog layer may rebuild it — seeded from `editing`
/// when this opening updates an instance, with the token always
/// blank (a stored credential is never shown). The layer owns the
/// overlay, Esc, and the one-time initial focus. Submit hands the
/// snapshot to the screen and closes only on acceptance; a refusal
/// toasts and the dialog stays. The `on_ok` prop keeps the keyboard
/// path: Enter runs the same submit.
/// A fresh Add/Update dialog draft, seeded from `editing` when the
/// opening updates an instance. The token always starts blank — a
/// stored credential is never shown.
#[expect(clippy::used_underscore_binding)]
fn new_add_instance_form(
    window: &mut Window,
    cx: &mut gpui_kit::App,
    editing: Option<ProviderInstance>,
) -> Entity<AddInstanceForm> {
    let form = cx.new(|cx| AddInstanceForm {
        kind: editing
            .as_ref()
            .map_or(ProviderKind::Github, |old| old.kind),
        name: cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(tr!("settings.git.example"));
            if let Some(old) = &editing {
                input.set_value(old.name.clone(), window, cx);
            }
            input
        }),
        url: cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("https://gh.example.com");
            if let Some(old) = &editing {
                input.set_value(old.web_url(), window, cx);
            }
            input
        }),
        token: cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(if editing.is_some() {
                    tr!("settings.git.keep_token")
                } else {
                    tr!("settings.git.paste_token")
                })
                .masked(true)
        }),
        editing,
        _url_subscription: None,
    });
    // Typing in the URL field repaints the dialog, so the token
    // link under it tracks the host as it is written.
    form.update(cx, |form, cx| {
        let url = form.url.clone();
        form._url_subscription =
            Some(cx.subscribe(&url, |_form, _input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
    });
    form
}

fn open_add_instance_dialog(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    window: &mut Window,
    cx: &mut gpui_kit::App,
    editing: Option<ProviderInstance>,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let form = new_add_instance_form(window, cx, editing);
    let weak_self = weak_self.cloned();
    let initial_focus = Cell::new(true);
    // The dialog's id arrives with `open_dialog`'s return; the
    // buttons close through it once the user can click them.
    let dialog_id = Rc::new(Cell::new(None::<DialogId>));
    let id_ref = dialog_id.clone();
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            form.read(cx).name.focus_handle(cx).focus(window, cx);
        }
        let id_cancel = id_ref.clone();
        let cancel = Button::new("add-instance-cancel")
            .ghost()
            .small()
            .label(tr!("common.cancel"))
            .on_click(move |_, window, cx| {
                if let Some(id) = id_cancel.get() {
                    window.close_dialog_by_id(id, cx);
                }
            });
        let draft = form.read(cx);
        let editing = draft.editing.is_some();
        let weak_submit = weak_self.clone();
        let form_submit = form.clone();
        let id_submit = id_ref.clone();
        let submit = Button::new("add-instance-submit")
            .small()
            .label(if editing {
                tr!("settings.git.save_changes")
            } else {
                tr!("settings.git.add_sign_in")
            })
            .on_click(move |_, window, cx| {
                if submit_add_instance(weak_submit.as_ref(), &form_submit, cx)
                    && let Some(id) = id_submit.get()
                {
                    window.close_dialog_by_id(id, cx);
                }
            });
        let weak_ok = weak_self.clone();
        let form_ok = form.clone();
        dialog
            .title(if editing {
                tr!("settings.git.edit_title")
            } else {
                tr!("settings.git.add_title")
            })
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if editing {
                        tr!("settings.git.edit_hint")
                    } else {
                        tr!("settings.git.add_hint")
                    }),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_sm().child(tr!("settings.git.type")))
                            .child(add_instance_type_dropdown(form.clone(), cx))
                            .child(provider_doc(draft.kind, cx.theme().muted_foreground)),
                    )
                    .child(dialog_field(
                        tr!("settings.git.display_name"),
                        &draft.name,
                        false,
                    ))
                    .child(dialog_field(tr!("settings.git.url"), &draft.url, false))
                    .when_some(
                        token_create_link(draft.kind, draft.url.read(cx).value().as_ref()),
                        gpui_kit::ParentElement::child,
                    )
                    .child(dialog_field(
                        tr!("settings.git.personal_token"),
                        &draft.token,
                        true,
                    )),
            )
            .button_props(
                DialogButtonProps::default()
                    .on_ok(move |_, _, cx| submit_add_instance(weak_ok.as_ref(), &form_ok, cx)),
            )
            .footer(DialogFooter::new().child(cancel).child(submit))
    });
    dialog_id.set(Some(id));
}

/// Submit the Add/Update-instance dialog's draft: snapshot the
/// form and hand it to the screen, whose submit validates the
/// token (or renames in place when no token is given). Whether the
/// submit was accepted decides the dialog's close.
fn submit_add_instance(
    weak: Option<&WeakEntity<SettingsScreen>>,
    form: &Entity<AddInstanceForm>,
    cx: &mut gpui_kit::App,
) -> bool {
    let draft = form.read(cx);
    let (editing, kind, name, url, token) = (
        draft.editing.clone(),
        draft.kind,
        draft.name.read(cx).value().to_string(),
        draft.url.read(cx).value().to_string(),
        draft.token.read(cx).value().to_string(),
    );
    entity::with_weak(weak, cx, |screen, cx| {
        screen.submit_custom_instance(editing, kind, &name, &url, token, cx)
    })
    .unwrap_or(false)
}

/// The type dropdown: the standing kind as its label over the
/// checked menu; a pick writes the form and repaints the label.
fn add_instance_type_dropdown(
    form: Entity<AddInstanceForm>,
    cx: &gpui_kit::App,
) -> impl IntoElement {
    let current = form.read(cx).kind;
    // The trigger takes the form's whole width — a spread child row
    // pins the label left and the chevron right, since a Button's
    // own justify styles its outer box, not its content row. The
    // menu anchors centered under it and stretches to the form's
    // width (the 448px dialog less its 16px padding), so it never
    // hangs off to one side.
    Button::new("add-instance-type")
        .debug_selector(|| "add-instance-type".to_owned())
        .ghost()
        .small()
        .w_full()
        .accessibility_label(tr!("settings.git.type"))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .child(div().child(current.as_str().to_owned()))
                .child(Icon::new(IconName::ChevronDown).size_3()),
        )
        .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _window, _cx| {
            let mut menu = menu.min_w(px(416.));
            for kind in [
                ProviderKind::Github,
                ProviderKind::Gitlab,
                ProviderKind::Gitea,
            ] {
                let form = form.clone();
                menu = menu.item(
                    PopupMenuItem::new(kind.as_str())
                        .checked(current == kind)
                        .on_click(move |_, _, cx| {
                            form.update(cx, |form, cx| {
                                form.kind = kind;
                                cx.notify();
                            });
                        }),
                );
            }
            menu
        })
}

/// The token-creation page for `kind` on `host` — the link under
/// the URL field, and the `{host}` template the provider notes use.
fn token_url(kind: ProviderKind, host: &str) -> String {
    match kind {
        ProviderKind::Github => format!("https://{host}/settings/tokens"),
        ProviderKind::Gitlab => format!("https://{host}/-/profile/personal_access_tokens"),
        ProviderKind::Gitea => format!("https://{host}/user/settings/applications"),
    }
}

/// The clickable "Create a token" link under the URL field: only
/// while the URL as typed names a host, so an empty (or not yet
/// parseable) URL shows no link.
fn token_create_link(kind: ProviderKind, url: &str) -> Option<Button> {
    let instance = ProviderInstance::from_web_url(kind, "", url).ok()?;
    let url = token_url(kind, &instance.host);
    Some(
        Button::new("create-token-link")
            .ghost()
            .small()
            .icon(IconName::ExternalLink)
            .label(tr!("settings.git.create_token"))
            .tooltip(tr!("settings.git.open_url", url = url))
            .on_click(move |_, _, _| {
                github_auth::open_browser(&url);
            }),
    )
}

/// The selected provider's setup notes, under its Type dropdown:
/// where its API rides and where to mint a token with the scopes
/// diffslicer's sign-in requires. `{host}` stands for the instance
/// URL being entered.
fn provider_doc(kind: ProviderKind, muted: gpui_kit::Hsla) -> impl IntoElement {
    let (api, scopes) = match kind {
        ProviderKind::Github => (
            tr!("settings.git.github_api"),
            tr!("settings.git.github_scopes"),
        ),
        ProviderKind::Gitlab => (
            tr!("settings.git.gitlab_api"),
            tr!("settings.git.gitlab_scopes"),
        ),
        ProviderKind::Gitea => (
            tr!("settings.git.gitea_api"),
            tr!("settings.git.gitea_scopes"),
        ),
    };
    let token_page = tr!("settings.git.token_page", url = token_url(kind, "{host}"));
    v_flex()
        .gap_1()
        .child(div().text_sm().text_color(muted).child(api))
        .child(div().text_sm().text_color(muted).child(token_page))
        .child(div().text_sm().text_color(muted).child(scopes))
}

/// One labeled input of the Add-instance dialog.
fn dialog_field(label: &str, input: &Entity<InputState>, masked: bool) -> impl IntoElement {
    let mut field = Input::new(input).w_full();
    if masked {
        field = field.mask_toggle();
    }
    v_flex()
        .gap_1()
        .child(div().text_sm().child(label.to_owned()))
        .child(field)
}

/// The Update button for one custom instance: opens the
/// Add/Update dialog seeded from the instance, so its type, name,
/// URL, and token can be changed in place.
fn custom_update_button(
    instance: &ProviderInstance,
    weak: Option<WeakEntity<SettingsScreen>>,
) -> Button {
    let instance = instance.clone();
    Button::new(format!("update-custom-{}", instance.id))
        .label(tr!("common.update"))
        .on_click(move |_, window, cx| {
            open_add_instance_dialog(weak.as_ref(), window, cx, Some(instance.clone()));
        })
}

/// The remove button for one custom instance: forgets the
/// credential and the instance definition.
fn custom_remove_button(
    instance: &ProviderInstance,
    weak: Option<WeakEntity<SettingsScreen>>,
) -> Button {
    let instance = instance.clone();
    Button::new(format!("remove-custom-{}", instance.id))
        .label(tr!("common.remove"))
        .on_click(move |_, _, cx| {
            entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                screen.remove_custom_instance(&instance, cx);
            });
        })
}

/// A row's standing shape: the status text and, when one stands, the
/// control beside it — status left, control right. The forge account
/// pages and the updates group both ride it. The control rides any
/// element — the sign-in button and the copy control alike.
fn status_line(
    status: impl Into<String>,
    control: Option<impl IntoElement>,
    muted: gpui_kit::Hsla,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(div().text_sm().text_color(muted).child(status.into()))
        .when_some(control, gpui_kit::ParentElement::child)
}

/// The sign-out button: forgets the stored sign-in.
fn sign_out_button(forge: Forge, weak: Option<WeakEntity<SettingsScreen>>) -> Button {
    Button::new(format!("sign-out-{}", forge.name().to_ascii_lowercase()))
        .label(tr!("settings.git.sign_out"))
        .on_click(move |_, _, cx| {
            entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                screen.sign_out_forge(forge, cx);
            });
        })
}

/// The sign-in button: starts the device flow through the screen's
/// handle.
fn sign_in_button(forge: Forge, weak: Option<WeakEntity<SettingsScreen>>) -> Button {
    Button::new(format!("sign-in-{}", forge.name().to_ascii_lowercase()))
        .label(tr!("settings.git.sign_in", forge = forge.name()))
        .on_click(move |_, _, cx| {
            entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                screen.start_forge_sign_in(forge, cx);
            });
        })
}

/// A number input over one of the timeouts form's fields: the value and
/// set closures travel through the screen's handle. The set notifies —
/// the field reads the value at render time.
fn timeouts_number_field(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    read: fn(&LspTimeoutsForm) -> f64,
    write: fn(&mut LspTimeoutsForm, f64),
) -> SettingField<f64> {
    let weak_read = weak_self.cloned();
    let weak_write = weak_self.cloned();
    SettingField::number_input(
        NumberFieldOptions {
            min: 0.0,
            max: 3600.0,
            step: 0.5,
        },
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |screen| read(&screen.timeouts_form))
                .unwrap_or_default()
        },
        move |val: f64, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |screen, cx| {
                write(&mut screen.timeouts_form, val);
                cx.notify();
            });
        },
    )
}

/// The timeouts page's Save row: reads the form, writes the config
/// file, lets the root reload it and rebuild the open sessions.
fn save_timeouts_item(weak_self: Option<&WeakEntity<SettingsScreen>>) -> SettingItem {
    let weak = weak_self.cloned();
    SettingItem::render(move |options, _window, _cx| {
        // The render closure runs on every frame — the click handler
        // takes its own handle per run.
        let weak = weak.clone();
        h_flex().w_full().justify_end().child(
            Button::new("save-lsp-timeouts")
                .label(tr!("common.save"))
                .with_size(options.size())
                .on_click(move |_, _, cx| {
                    entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                        screen.save_lsp_timeouts(cx);
                    });
                }),
        )
    })
}

/// A number input over one of the warmup form's fields: the value and
/// set closures travel through the screen's handle. The rounds field is
/// a usize underneath; its read/write closures do the casting. The set
/// notifies — the field reads the value at render time.
fn warmup_number_field(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    options: NumberFieldOptions,
    read: fn(&LspWarmupForm) -> f64,
    write: fn(&mut LspWarmupForm, f64),
) -> SettingField<f64> {
    let weak_read = weak_self.cloned();
    let weak_write = weak_self.cloned();
    SettingField::number_input(
        options,
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |screen| read(&screen.warmup_form))
                .unwrap_or_default()
        },
        move |val: f64, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |screen, cx| {
                write(&mut screen.warmup_form, val);
                cx.notify();
            });
        },
    )
}

/// The number input's f64 into the form's usize round count. The field's
/// own bounds (1..=100) keep the value in range, so the cast can neither
/// truncate a meaningful amount nor flip the sign; the clamp stands in
/// for the bounds check the number field already performs.
#[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
fn rounds_from_f64(val: f64) -> usize {
    let rounds = val as usize;
    rounds.max(1)
}

/// The form's usize round count as the number input's f64. A round
/// count never comes close to the precision f64 loses (its mantissa
/// covers 2^53), so the cast is exact in practice.
#[allow(clippy::cast_precision_loss)]
const fn rounds_as_f64(rounds: usize) -> f64 {
    rounds as f64
}

/// The output-token cap as the number input's f64. `None` reads as 0 —
/// "no cap", the provider default. A cap never comes close to the
/// precision f64 loses (its mantissa covers 2^53), so the cast is exact
/// in practice.
#[allow(clippy::cast_precision_loss)]
fn max_tokens_as_f64(max_tokens: Option<u64>) -> f64 {
    max_tokens.map_or(0.0, |tokens| tokens as f64)
}

/// The number input's f64 back into the output-token cap. The field's
/// own bounds (`0..=1_000_000`) keep the value in range, so the cast can
/// neither truncate a meaningful amount nor flip the sign; zero — the
/// field's floor — stands for "unset", the provider default.
#[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
fn max_tokens_from_f64(val: f64) -> Option<u64> {
    let tokens = val as u64;
    (tokens > 0).then_some(tokens)
}

/// The warmup group's Save row: reads the form, writes the config file,
/// lets the root reload it.
fn save_warmup_item(weak_self: Option<&WeakEntity<SettingsScreen>>) -> SettingItem {
    let weak = weak_self.cloned();
    SettingItem::render(move |options, _window, _cx| {
        let weak = weak.clone();
        h_flex().w_full().justify_end().child(
            Button::new("save-lsp-warmup")
                .label(tr!("common.save"))
                .with_size(options.size())
                .on_click(move |_, _, cx| {
                    entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                        screen.save_lsp_warmup(cx);
                    });
                }),
        )
    })
}

/// The servers group's Save row: flushes the open widgets, parses and
/// validates every draft, writes the whole `[lsp]` table, lets the root
/// reload it and rebuild the open sessions.
fn save_servers_item(weak_self: Option<&WeakEntity<SettingsScreen>>) -> SettingItem {
    let weak = weak_self.cloned();
    SettingItem::render(move |options, _window, _cx| {
        let weak = weak.clone();
        h_flex().w_full().justify_end().child(
            Button::new("save-servers")
                .label(tr!("settings.lsp.save"))
                .with_size(options.size())
                .on_click(move |_, _, cx| {
                    entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                        screen.save_servers(cx);
                    });
                }),
        )
    })
}

/// One server row's render-time snapshot: everything the row's element
/// needs, owned so the click handlers can be 'static. The inputs travel
/// as entity clones — cheap handles; the entities themselves stay on the
/// draft.
struct ServerRow {
    index: usize,
    name: String,
    expanded: bool,
    inputs: Option<ServerInputs>,
}

/// The servers group: every effective server (the built-in defaults
/// merged with the user's config), each a collapsed row that opens into
/// its five editable fields, plus the Add-server row. The footer spells
/// out the managed-list tradeoff.
fn servers_group(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    muted: gpui_kit::Hsla,
) -> SettingGroup {
    let weak = weak_self.cloned();
    SettingGroup::new()
        .title(tr!("settings.lsp.servers"))
        .item(SettingItem::render(move |_options, _window, cx| {
            // Snapshot the list once per frame: the rows' click handlers
            // are 'static, so they travel through weak handles and row
            // indices.
            let rows: Vec<ServerRow> = entity::read_weak(weak.as_ref(), cx, |screen| {
                screen
                    .servers
                    .iter()
                    .enumerate()
                    .map(|(index, draft)| ServerRow {
                        index,
                        name: draft.name.clone(),
                        expanded: draft.expanded,
                        inputs: draft.inputs.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();

            let mut list = v_flex().gap_2();
            for row in rows {
                // The widgets materialize in the toggle and add handlers;
                // rendering only reads what exists. A row that is open
                // without widgets (never in practice) renders its header
                // alone.
                list = list.child(server_row(
                    row.index,
                    &row.name,
                    row.expanded,
                    row.inputs.as_ref(),
                    muted,
                    weak.clone(),
                ));
            }
            list.child(add_server_row(weak.clone()))
        }))
        .footer(move |_window, _cx| {
            v_flex().gap_1().child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("settings.lsp.servers_hint")),
            )
        })
}

/// One server's row: a clickable header (chevron + name) that toggles
/// the section, a Remove button, and — while open — the five fields.
/// Collapsing flushes the widgets back into the draft's strings and
/// drops them.
fn server_row(
    index: usize,
    name: &str,
    expanded: bool,
    inputs: Option<&ServerInputs>,
    muted: gpui_kit::Hsla,
    weak: Option<WeakEntity<SettingsScreen>>,
) -> impl IntoElement {
    // The header: a button whose icon is the chevron and whose label is
    // the server's name. Click toggles the section; opening it
    // materializes the widgets, closing it flushes them back into the
    // draft's strings and drops them.
    let toggle = weak.clone();
    let header = h_flex()
        .items_center()
        .gap_2()
        .w_full()
        .child(
            Button::new(format!("toggle-server-{index}"))
                .flex_1()
                .icon(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .label(name.to_owned())
                .on_click(move |_, window, cx| {
                    entity::with_weak(toggle.as_ref(), cx, |screen, cx| {
                        if let Some(draft) = screen.servers.get_mut(index) {
                            if draft.expanded {
                                draft.flush_inputs(cx);
                                draft.inputs = None;
                                draft.expanded = false;
                            } else {
                                draft.expanded = true;
                                if draft.inputs.is_none() {
                                    draft.inputs = Some(ServerInputs::materialize(
                                        &draft.name,
                                        &draft.cmd,
                                        &draft.file_extensions,
                                        &draft.root_markers,
                                        &draft.language_ids,
                                        window,
                                        cx,
                                    ));
                                }
                            }
                            cx.notify();
                        }
                    });
                }),
        )
        .child(remove_server_button(index, weak));

    let mut row = v_flex().gap_1().child(header);
    if let Some(inputs) = inputs {
        row = row.child(server_fields(inputs, muted));
    }
    row
}

/// The row's Remove button: drops the draft — its widgets go with it.
fn remove_server_button(index: usize, weak: Option<WeakEntity<SettingsScreen>>) -> Button {
    let weak_remove = weak;
    Button::new(format!("remove-server-{index}"))
        .label(tr!("common.remove"))
        .on_click(move |_, _, cx| {
            entity::with_weak(weak_remove.as_ref(), cx, |screen, cx| {
                if index < screen.servers.len() {
                    screen.servers.remove(index);
                    cx.notify();
                }
            });
        })
}

/// The Add-server row: pushes a blank, already-open draft with its
/// widgets materialized.
fn add_server_row(weak: Option<WeakEntity<SettingsScreen>>) -> impl IntoElement {
    h_flex().justify_end().child(
        Button::new("add-server")
            .label(tr!("settings.lsp.add"))
            .on_click(move |_, window, cx| {
                entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                    let mut draft = ServerDraft::blank();
                    draft.inputs = Some(ServerInputs::materialize(
                        &draft.name,
                        &draft.cmd,
                        &draft.file_extensions,
                        &draft.root_markers,
                        &draft.language_ids,
                        window,
                        cx,
                    ));
                    screen.servers.push(draft);
                    cx.notify();
                });
            }),
    )
}

/// The five fields of an open server section, each a labeled input whose
/// label spells out the flat format it expects.
fn server_fields(inputs: &ServerInputs, muted: gpui_kit::Hsla) -> impl IntoElement {
    v_flex()
        .gap_2()
        .pt_1()
        .child(server_field(tr!("settings.lsp.name"), &inputs.name, muted))
        .child(server_field(
            tr!("settings.lsp.command"),
            &inputs.cmd,
            muted,
        ))
        .child(server_field(
            tr!("settings.lsp.extensions"),
            &inputs.file_extensions,
            muted,
        ))
        .child(server_field(
            tr!("settings.lsp.markers"),
            &inputs.root_markers,
            muted,
        ))
        .child(server_field(
            tr!("settings.lsp.ids"),
            &inputs.language_ids,
            muted,
        ))
}

/// One labeled input of a server section.
fn server_field(
    label: &str,
    input: &Entity<InputState>,
    muted: gpui_kit::Hsla,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(div().text_sm().text_color(muted).child(label.to_owned()))
        .child(Input::new(input).w_full())
}

// ----------------------------------------------------------------------
// The flat spellings, parsed
// ----------------------------------------------------------------------

/// The server editor's flat spellings, parsed into the config layer's
/// serializable form. A draft that cannot be written back — a blank or
/// whitespace-bearing name, an empty command, a malformed language-id
/// pair — comes back as an `Err` with a message fit for a toast.
fn server_draft(draft: &ServerDraft) -> Result<LspServerDraft, String> {
    let name = draft.name.trim();
    if name.is_empty() {
        return Err(tr!("settings.lsp.no_name").to_owned());
    }
    if name.contains(char::is_whitespace) {
        return Err(tr!("settings.lsp.space", name = name));
    }
    let cmd = split_cmd(&draft.cmd);
    if cmd.is_empty() {
        return Err(tr!("settings.lsp.no_command", name = name));
    }
    Ok(LspServerDraft {
        name: name.to_owned(),
        cmd,
        file_extensions: split_list(&draft.file_extensions),
        root_markers: split_list(&draft.root_markers),
        language_ids: parse_language_ids(&draft.language_ids)?,
    })
}

/// A command's words: split on any whitespace, dropping the empties.
fn split_cmd(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(std::borrow::ToOwned::to_owned)
        .collect()
}

/// A comma-separated list: trim each item, drop the empties.
fn split_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(std::borrow::ToOwned::to_owned)
        .collect()
}

/// `extension=language` pairs: comma-separated, each with a non-empty
/// half on both sides of the `=`. A malformed pair names itself in the
/// error so the user can find it.
fn parse_language_ids(text: &str) -> Result<HashMap<String, String>, String> {
    let mut pairs = HashMap::new();
    for item in text
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let Some((extension, language_id)) = item.split_once('=') else {
            return Err(tr!("settings.lsp.no_equals", item = item));
        };
        let extension = extension.trim();
        let language_id = language_id.trim();
        if extension.is_empty() || language_id.is_empty() {
            return Err(tr!("settings.lsp.empty_pair", item = item));
        }
        pairs.insert(extension.to_owned(), language_id.to_owned());
    }
    Ok(pairs)
}

/// The UI settings page: theme, the diff viewer's style, line wrapping,
/// the Tests filter, and highlighting — each applied and persisted as it
/// changes. The values live on the root; the fields write through it.
fn ui_page(
    weak_root: Option<&WeakEntity<DiffslicerApp>>,
    cx: &Context<SettingsScreen>,
) -> SettingPage {
    SettingPage::new(tr!("settings.ui"))
        .icon(IconName::Palette)
        .groups(vec![
            SettingGroup::new()
                .title(tr!("settings.appearance.title"))
                .items(vec![
                    SettingItem::new(tr!("settings.appearance.theme"), theme_field(weak_root, cx))
                        .description(tr!("settings.appearance.theme_description")),
                    SettingItem::new(
                        tr!("settings.appearance.language"),
                        language_field(weak_root),
                    )
                    .description(tr!("settings.appearance.language_description")),
                ]),
            SettingGroup::new()
                .title(tr!("settings.diff.title"))
                .items(vec![
                    SettingItem::new(tr!("settings.diff.style"), diff_mode_field(weak_root))
                        .description(tr!("settings.diff.style_description")),
                    SettingItem::new(tr!("diff.wrap"), wrap_field(weak_root))
                        .description(tr!("settings.diff.wrap_description")),
                    SettingItem::new(tr!("settings.diff.tests"), tests_field(weak_root))
                        .description(tr!("settings.diff.tests_description")),
                    SettingItem::new(tr!("settings.diff.syntax"), syntax_field(weak_root))
                        .description(tr!("settings.diff.syntax_description")),
                ]),
        ])
}

/// The About page: the app's identity — moved here from the top menu's
/// old About dialog. The tagline rides the page description; the version
/// and the update check stand in their own groups.
fn about_page(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    cx: &Context<SettingsScreen>,
) -> SettingPage {
    let muted = cx.theme().muted_foreground;
    SettingPage::new(tr!("settings.about.title"))
        .icon(IconName::Info)
        .description(tr!("settings.about.description"))
        .groups(vec![
            SettingGroup::new().item(SettingItem::new(
                tr!("settings.about.version"),
                SettingField::render(move |_options, _window, _cx| {
                    div()
                        .text_sm()
                        .text_color(muted)
                        // build.rs emits DIFFSLICER_VERSION: the release tag in CI,
                        // the workspace version for plain builds.
                        .child(env!("DIFFSLICER_VERSION"))
                }),
            )),
            updates_group(weak_self, muted),
        ])
}

/// The updates group: the check's state and the controls that drive it
/// — the on-the-spot check, and the install where the app may write
/// itself. A package-managed install gets the notification alone: the
/// row points at the release page, and the package manager stays the
/// one that updates.
fn updates_group(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    muted: gpui_kit::Hsla,
) -> SettingGroup {
    let weak = weak_self.cloned();
    SettingGroup::new()
        .title(tr!("updates.title"))
        .item(SettingItem::render(move |_options, _window, cx| {
            // Snapshot the state once per frame — the element builds
            // from owned data, so the handlers can be 'static.
            let view = entity::read_weak(weak.as_ref(), cx, |screen| screen.update.clone())
                .unwrap_or(UpdateView::Idle);
            match view {
                UpdateView::Idle => v_flex().gap_2().child(status_line(
                    tr!("updates.description"),
                    Some(check_update_button(weak.clone(), tr!("updates.check"))),
                    muted,
                )),
                UpdateView::Checking => v_flex().gap_2().child(status_line(
                    tr!("updates.checking"),
                    None::<Button>,
                    muted,
                )),
                UpdateView::UpToDate => v_flex().gap_2().child(status_line(
                    &tr!("updates.latest", version = update::current_version()),
                    Some(check_update_button(
                        weak.clone(),
                        tr!("updates.check_again"),
                    )),
                    muted,
                )),
                UpdateView::Available {
                    latest,
                    release_url,
                    target,
                } => match target {
                    // A managed install never self-modifies: the row
                    // names the situation and points at the release.
                    InstallTarget::Managed => v_flex().gap_2().child(status_line(
                        &tr!("updates.managed", latest = latest),
                        Some(view_release_button(release_url)),
                        muted,
                    )),
                    _ => v_flex()
                        .gap_2()
                        .child(status_line(
                            &tr!(
                                "updates.newer",
                                latest = latest,
                                current = update::current_version()
                            ),
                            None::<Button>,
                            muted,
                        ))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(install_update_button(weak.clone(), &latest))
                                .child(check_update_button(
                                    weak.clone(),
                                    tr!("updates.check_again"),
                                )),
                        ),
                },
                UpdateView::Installing { latest } => v_flex().gap_2().child(status_line(
                    &tr!("updates.installing", latest = latest),
                    None::<Button>,
                    muted,
                )),
                UpdateView::Installed { version } => v_flex().gap_2().child(status_line(
                    &tr!("updates.installed", version = version),
                    Some(check_update_button(
                        weak.clone(),
                        tr!("updates.check_again"),
                    )),
                    muted,
                )),
                UpdateView::Failed(message) => v_flex().gap_2().child(status_line(
                    &message,
                    Some(check_update_button(weak.clone(), tr!("common.try_again"))),
                    muted,
                )),
            }
        }))
}

/// The check button: runs the on-the-spot check through the screen's
/// handle — cache or no cache, the button asks GitHub now.
fn check_update_button(weak: Option<WeakEntity<SettingsScreen>>, label: &'static str) -> Button {
    Button::new("check-for-updates")
        .label(label)
        .on_click(move |_, _, cx| {
            entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                screen.check_for_updates(cx);
            });
        })
}

/// The install button: replaces the app in place through the screen's
/// handle, where the install site is the app's own to write.
fn install_update_button(weak: Option<WeakEntity<SettingsScreen>>, latest: &str) -> Button {
    Button::new("install-update")
        .label(tr!("updates.install", latest = latest))
        .on_click(move |_, _, cx| {
            entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                screen.install_update(cx);
            });
        })
}

/// The release-page button: opens the release in the system browser —
/// the managed install's only move, the package manager doing the rest.
fn view_release_button(url: String) -> Button {
    Button::new("view-release-page")
        .ghost()
        .label(tr!("updates.release"))
        .on_click(move |_, _, _| {
            github_auth::open_browser(&url);
        })
}

// ----------------------------------------------------------------------
// The fields
// ----------------------------------------------------------------------

/// Dropdown options as owned (value, label) pairs: the settings
/// component wants `SharedString`s.
fn option_pairs<T: Copy>(
    options: &[(T, &str)],
    spelling: fn(T) -> &'static str,
) -> Vec<(SharedString, SharedString)> {
    options
        .iter()
        .map(|(variant, label)| (spelling(*variant).into(), (*label).into()))
        .collect()
}

/// A dropdown over one of the LLM form's fields: the value and set
/// closures travel through the screen's handle. The set notifies — the
/// dropdown's label reads the value at render time.
fn form_dropdown(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    options: Vec<(SharedString, SharedString)>,
    read: fn(&LlmForm) -> SharedString,
    write: fn(&mut LlmForm, String),
) -> SettingField<SharedString> {
    let weak_read = weak_self.cloned();
    let weak_write = weak_self.cloned();
    SettingField::dropdown(
        options,
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |screen| read(&screen.llm_form))
                .unwrap_or_default()
        },
        move |val: SharedString, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |screen, cx| {
                write(&mut screen.llm_form, val.to_string());
                cx.notify();
            });
        },
    )
}

/// A number input over one of the LLM form's numeric fields, like the
/// timeouts and warmup fields but on `screen.llm_form`. The set
/// notifies — the field reads the value at render time.
fn llm_number_field(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    options: NumberFieldOptions,
    read: fn(&LlmForm) -> f64,
    write: fn(&mut LlmForm, f64),
) -> SettingField<f64> {
    let weak_read = weak_self.cloned();
    let weak_write = weak_self.cloned();
    SettingField::number_input(
        options,
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |screen| read(&screen.llm_form))
                .unwrap_or_default()
        },
        move |val: f64, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |screen, cx| {
                write(&mut screen.llm_form, val);
                cx.notify();
            });
        },
    )
}

/// The input state behind a [`form_text_field`]: the widget and the
/// subscription feeding keystrokes into the form.
struct FormInputState {
    input: Entity<InputState>,
    _subscription: gpui::Subscription,
}

/// A text input over one of the LLM form's string fields, keyed by a
/// stable field name. `SettingField::input` keys its state by
/// page/group/item position and captures the write closure on first
/// render, so a field that moves when the provider changes — Model
/// is item 1 for the HTTP backends, item 0 for the CLIs — inherits
/// another field's input and writer: typing a path in the Settings
/// file field landed in the Model field. This renders its own keyed
/// state instead, so each field keeps its input and its writer.
fn form_text_field(
    weak_self: Option<&WeakEntity<SettingsScreen>>,
    key: &'static str,
    read: fn(&LlmForm) -> String,
    write: fn(&mut LlmForm, String),
) -> SettingField<SharedString> {
    let weak_read = weak_self.cloned();
    let weak_write = weak_self.cloned();
    SettingField::render(move |_options, window, cx: &mut gpui::App| {
        let value: SharedString = entity::read_weak(weak_read.as_ref(), cx, |screen| {
            read(&screen.llm_form).into()
        })
        .unwrap_or_default();
        let weak_write = weak_write.clone();
        let state = window.use_keyed_state(key, cx, {
            let value = value.clone();
            move |window, cx| {
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                let subscription = cx.subscribe(&input, move |_, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let val = input.read(cx).value().to_string();
                        entity::with_weak(weak_write.as_ref(), cx, |screen, _cx| {
                            write(&mut screen.llm_form, val);
                        });
                    }
                });
                FormInputState {
                    input,
                    _subscription: subscription,
                }
            }
        });
        // Sync the displayed value when the form changed underneath
        // it — picking a provider resets the backend to fresh fields.
        state.update(cx, |state, cx| {
            if state.input.read(cx).value() != value {
                state.input.update(cx, |input, cx| {
                    input.set_value(value.clone(), window, cx);
                });
            }
        });
        Input::new(&state.read(cx).input).w(rems(16.))
    })
}

/// A masked input field: the built-in input cannot mask, so it renders
/// the screen's input entity directly. The API key rides it.
fn masked_field(input: &Entity<InputState>) -> SettingField<SharedString> {
    let entity = input.clone();
    SettingField::render(move |_options, _window, _cx| {
        Input::new(&entity).w(rems(16.)).mask_toggle()
    })
}

/// The Save row: reads the form, writes the config file, lets the root
/// reload it and re-check the gate.
fn save_item(weak_self: Option<&WeakEntity<SettingsScreen>>) -> SettingItem {
    let weak = weak_self.cloned();
    SettingItem::render(move |options, _window, _cx| {
        // The render closure runs on every frame — the click handler
        // takes its own handle per run.
        let weak = weak.clone();
        h_flex().w_full().justify_end().child(
            Button::new("save-llm")
                .label(tr!("common.save"))
                .with_size(options.size())
                .on_click(move |_, _, cx| {
                    entity::with_weak(weak.as_ref(), cx, |screen, cx| {
                        screen.save_llm(cx);
                    });
                }),
        )
    })
}

/// The theme dropdown's options, sorted alphabetically by name
/// (case-insensitive) so the flavors sit together — the registry's own
/// order groups defaults and light themes before dark ones, scattering
/// them across the menu.
fn sorted_theme_options<'a>(
    themes: impl Iterator<Item = &'a Rc<ThemeConfig>>,
) -> Vec<(SharedString, SharedString)> {
    let mut names: Vec<SharedString> = themes.map(|theme| theme.name.clone()).collect();
    names.sort_by_key(|name| name.to_lowercase());
    names.into_iter().map(|name| (name.clone(), name)).collect()
}

fn language_field(weak_root: Option<&WeakEntity<DiffslicerApp>>) -> SettingField<SharedString> {
    let options = crate::i18n::LANGUAGES
        .iter()
        .map(|language| (language.id.clone().into(), language.name.clone().into()))
        .collect();
    let weak_read = weak_root.cloned();
    let weak_write = weak_root.cloned();
    SettingField::dropdown(
        options,
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |root| root.ui.lang.clone().into())
                .unwrap_or_else(|| crate::i18n::DEFAULT.into())
        },
        move |val: SharedString, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |root, cx| {
                root.set_language(&val, cx);
            });
        },
    )
}

/// The theme dropdown: the registry's themes headed by "System" — follow
/// the OS appearance (the default); a named theme pins it explicitly.
/// Applied and persisted as it changes. The list is long, so the menu
/// scrolls.
fn theme_field(
    weak_root: Option<&WeakEntity<DiffslicerApp>>,
    cx: &Context<SettingsScreen>,
) -> SettingField<SharedString> {
    let mut options: Vec<(SharedString, SharedString)> =
        vec![("".into(), tr!("settings.appearance.system").into())];
    options.extend(sorted_theme_options(
        ThemeRegistry::global(cx).themes().values(),
    ));
    let weak_read = weak_root.cloned();
    let weak_write = weak_root.cloned();
    SettingField::scrollable_dropdown(
        options,
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |root| {
                root.ui.theme.as_deref().unwrap_or("").into()
            })
            .unwrap_or_default()
        },
        move |val: SharedString, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |root, cx| {
                let name = (!val.is_empty()).then(|| val.to_string());
                root.set_theme(name.as_deref(), cx);
            });
        },
    )
}

/// The diff style dropdown (Unified | Split | Dynamic): applied and
/// persisted as it changes; open review pages pick the setting up when
/// they render. Dynamic resolves per chunk — split by default, unified
/// when the chunk's files carry only additions or only deletions.
fn diff_mode_field(weak_root: Option<&WeakEntity<DiffslicerApp>>) -> SettingField<SharedString> {
    let options = [
        (DiffModePref::Unified, tr!("diff.unified")),
        (DiffModePref::Split, tr!("diff.split")),
        (DiffModePref::Dynamic, tr!("diff.dynamic")),
    ];
    let weak_read = weak_root.cloned();
    let weak_write = weak_root.cloned();
    SettingField::dropdown(
        option_pairs(&options, DiffModePref::as_str),
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |root| {
                root.ui.diff_mode.as_str().into()
            })
            .unwrap_or_default()
        },
        move |val: SharedString, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |root, cx| {
                root.set_diff_mode(DiffModePref::from_spelling(&val), cx);
            });
        },
    )
}

/// The wrap-lines switch: long diff lines wrap at the pane width instead
/// of scrolling horizontally. Applied and persisted as it flips; open
/// review pages pick the setting up when they render.
fn wrap_field(weak_root: Option<&WeakEntity<DiffslicerApp>>) -> SettingField<bool> {
    let weak_read = weak_root.cloned();
    let weak_write = weak_root.cloned();
    SettingField::switch(
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |root| root.ui.wrap).unwrap_or_default()
        },
        move |val: bool, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |root, cx| {
                root.set_wrap(val, cx);
            });
        },
    )
}

/// The Tests-in-diffs dropdown: which hunks the review stack shows, by
/// test content — Show (every hunk), Hide (test hunks out; a chunk left
/// with only test hunks drops out), Only tests (test hunks in; a chunk
/// without them drops out). Applied and persisted as it changes; the
/// value is the same one the review sidebar's View section writes.
fn tests_field(weak_root: Option<&WeakEntity<DiffslicerApp>>) -> SettingField<SharedString> {
    // The labels here are the settings page's own; the review sidebar's
    // dropdown spells the same values With / Without / Only.
    let options = [
        (TestsFilter::With, tr!("settings.diff.show")),
        (TestsFilter::Without, tr!("settings.diff.hide")),
        (TestsFilter::Only, tr!("settings.diff.only")),
    ];
    let weak_read = weak_root.cloned();
    let weak_write = weak_root.cloned();
    SettingField::dropdown(
        option_pairs(&options, TestsFilter::as_str),
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |root| {
                root.ui.tests_filter.as_str().into()
            })
            .unwrap_or_default()
        },
        move |val: SharedString, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |root, cx| {
                root.set_tests_filter(TestsFilter::from_spelling(&val), cx);
            });
        },
    )
}

/// The syntax-highlighting switch: applied and persisted as it flips.
fn syntax_field(weak_root: Option<&WeakEntity<DiffslicerApp>>) -> SettingField<bool> {
    let weak_read = weak_root.cloned();
    let weak_write = weak_root.cloned();
    SettingField::switch(
        move |cx: &gpui_kit::App| {
            entity::read_weak(weak_read.as_ref(), cx, |root| root.ui.syntax_highlight)
                .unwrap_or_default()
        },
        move |val: bool, cx: &mut gpui_kit::App| {
            entity::with_weak(weak_write.as_ref(), cx, |root, cx| {
                root.set_syntax_highlight(val, cx);
            });
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_options_sort_alphabetically_by_name() {
        let make_theme = |theme_name: &str| -> Rc<ThemeConfig> {
            Rc::new(
                serde_json::from_value(serde_json::json!({
                    "name": theme_name,
                    "mode": "dark",
                }))
                .expect("a bare theme config parses"),
            )
        };
        let options = sorted_theme_options(
            [
                make_theme("Gruvbox Light"),
                make_theme("Catppuccin Mocha"),
                make_theme("Default Dark"),
                make_theme("Catppuccin Latte"),
                make_theme("Gruvbox Dark"),
            ]
            .iter(),
        );
        let names: Vec<&str> = options.iter().map(|(value, _)| value.as_ref()).collect();
        assert_eq!(
            names,
            [
                "Catppuccin Latte",
                "Catppuccin Mocha",
                "Default Dark",
                "Gruvbox Dark",
                "Gruvbox Light",
            ]
        );
    }

    #[test]
    fn api_type_spelling_matches_serde() {
        for (api_type, _) in api_type_options() {
            let spelled = api_type_str(api_type);
            assert_eq!(
                serde_json::to_string(&api_type).expect("serializes"),
                format!("\"{spelled}\""),
            );
            assert_eq!(api_type_from(spelled), api_type);
        }
    }

    #[test]
    fn reasoning_spelling_matches_serde() {
        for (reasoning, _) in reasoning_options() {
            let spelled = reasoning_str(reasoning);
            assert_eq!(
                serde_json::to_string(&reasoning).expect("serializes"),
                format!("\"{spelled}\""),
            );
            assert_eq!(reasoning_from(spelled), reasoning);
        }
    }

    #[test]
    fn context_mode_spelling_matches_serde() {
        for (context_mode, _) in context_mode_options() {
            let spelled = context_mode_str(context_mode);
            assert_eq!(
                serde_json::to_string(&context_mode).expect("serializes"),
                format!("\"{spelled}\""),
            );
            assert_eq!(context_mode_from(spelled), context_mode);
        }
    }

    /// A draft with every field filled, for the parse tests.
    fn full_draft() -> ServerDraft {
        ServerDraft {
            name: "my-server".to_owned(),
            cmd: "my-server --stdio".to_owned(),
            file_extensions: "rs, rust".to_owned(),
            root_markers: "Cargo.toml".to_owned(),
            language_ids: "rs=rust, ry=rat".to_owned(),
            expanded: false,
            inputs: None,
        }
    }

    #[test]
    fn a_full_draft_parses_into_the_serializable_form() {
        let draft = full_draft();
        let parsed = server_draft(&draft).expect("parses");
        assert_eq!(parsed.name, "my-server");
        assert_eq!(parsed.cmd, ["my-server", "--stdio"]);
        assert_eq!(parsed.file_extensions, ["rs", "rust"]);
        assert_eq!(parsed.root_markers, ["Cargo.toml"]);
        assert_eq!(parsed.language_ids.get("rs"), Some(&"rust".to_owned()));
        assert_eq!(parsed.language_ids.get("ry"), Some(&"rat".to_owned()));
    }

    #[test]
    fn a_blank_or_whitespace_carrying_name_is_rejected() {
        let mut draft = full_draft();
        draft.name = "   ".to_owned();
        assert!(server_draft(&draft).is_err(), "blank name");
        draft.name = "my server".to_owned();
        assert!(server_draft(&draft).is_err(), "space in name");
    }

    #[test]
    fn an_empty_command_is_rejected() {
        let mut draft = full_draft();
        draft.cmd = "   ".to_owned();
        let err = server_draft(&draft).expect_err("empty command");
        assert!(
            err.contains("my-server"),
            "the error names the server: {err}"
        );
    }

    #[test]
    fn the_flat_spellings_split_as_documented() {
        assert_eq!(split_cmd("  a   b\tc "), ["a", "b", "c"]);
        assert_eq!(split_list(" rs , rust ,, "), ["rs", "rust"]);
        assert_eq!(split_list(""), Vec::<String>::new());
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn max_tokens_round_trips_through_the_number_input_with_zero_as_unset() {
        assert_eq!(max_tokens_as_f64(None), 0.0);
        assert_eq!(max_tokens_from_f64(0.0), None);
        for tokens in [1_u64, 4096, 16_384, 1_000_000] {
            assert_eq!(max_tokens_as_f64(Some(tokens)), tokens as f64);
            assert_eq!(max_tokens_from_f64(tokens as f64), Some(tokens));
        }
    }

    #[test]
    fn language_id_pairs_parse_and_malformed_ones_name_themselves() {
        let pairs = parse_language_ids(" rs = rust ").expect("parses");
        assert_eq!(pairs.get("rs"), Some(&"rust".to_owned()));

        let err = parse_language_ids("rs").expect_err("missing =");
        assert!(err.contains("rs"), "the error names the pair: {err}");
        let err = parse_language_ids("rs=").expect_err("empty half");
        assert!(err.contains("rs="), "the error names the pair: {err}");
    }

    /// The screen seeds the server editor from the effective config:
    /// every server of the merged map, sorted by name (the map's
    /// iteration order is random), its fields spelled flat the way the
    /// inputs and the parser expect.
    #[gpui_kit::test]
    fn the_server_editor_seeds_from_the_effective_config(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let config = screen_test_config();
        let (screen, cx) =
            cx.add_window_view(|window, cx| SettingsScreen::new(&config, None, window, cx));

        let seeded = cx.update(|_window, cx| {
            screen
                .read(cx)
                .servers
                .iter()
                .map(|draft| {
                    (
                        draft.name.clone(),
                        draft.cmd.clone(),
                        draft.file_extensions.clone(),
                        draft.language_ids.clone(),
                    )
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(
            seeded,
            [
                (
                    "alpha".to_owned(),
                    "alpha --stdio".to_owned(),
                    "rs, rust".to_owned(),
                    "rs=rust".to_owned()
                ),
                (
                    "beta".to_owned(),
                    "beta".to_owned(),
                    "bt".to_owned(),
                    String::new()
                ),
            ]
        );
    }

    /// The whole screen draws: every page's tree builds each frame —
    /// the page builders all run, so a panic in any of them (a field
    /// helper, the servers group, the warmup knobs) surfaces here.
    #[gpui_kit::test]
    fn the_settings_screen_draws(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let config = screen_test_config();
        let (_screen, cx) =
            cx.add_window_view(|window, cx| SettingsScreen::new(&config, None, window, cx));
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|window, cx| {
                _ = window.draw(cx);
            });
        }
    }

    /// The GitHub page draws in every sign-in state — including the
    /// codes' waiting shape, whose copy controls own their text: a
    /// panic in any state branch surfaces here.
    #[gpui_kit::test]
    fn the_github_page_draws_in_every_sign_in_state(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let config = screen_test_config();
        let (screen, cx) =
            cx.add_window_view(|window, cx| SettingsScreen::new(&config, None, window, cx));
        // The page reads the state through the screen's own handle —
        // without it every render falls back to signed-out.
        let weak_self = screen.downgrade();
        screen.update(cx, |screen, _| screen.set_weak_self(weak_self));

        let states = [
            DeviceAuthView::SignedOut,
            DeviceAuthView::Starting,
            DeviceAuthView::Waiting {
                user_code: "WDJB-MJHT".to_owned(),
                verification_uri: "https://github.com/login/device".to_owned(),
            },
            DeviceAuthView::SignedIn {
                login: Some("octocat".to_owned()),
            },
        ];
        for state in states {
            cx.update(|_window, cx| {
                screen.update(cx, |screen, cx| {
                    screen.github_auth = state.clone();
                    cx.notify();
                });
            });
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update(|window, cx| {
                    _ = window.draw(cx);
                });
            }
        }
    }

    /// The updates row draws in every state — including the available
    /// shape, whose install and check controls own their labels, and
    /// the managed install, which carries the release-page button
    /// instead: a panic in any state branch surfaces here.
    #[gpui_kit::test]
    fn the_updates_row_draws_in_every_state(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let config = screen_test_config();
        let (screen, cx) =
            cx.add_window_view(|window, cx| SettingsScreen::new(&config, None, window, cx));
        // The row reads the state through the screen's own handle —
        // without it every render falls back to idle.
        let weak_self = screen.downgrade();
        screen.update(cx, |screen, _| screen.set_weak_self(weak_self));

        let states = [
            UpdateView::Idle,
            UpdateView::Checking,
            UpdateView::UpToDate,
            UpdateView::Available {
                latest: "0.2.0".to_owned(),
                release_url: "https://github.com/diffslicer/diffslicer/releases/tag/0.2.0"
                    .to_owned(),
                target: InstallTarget::Binary(std::path::PathBuf::from(
                    "/home/u/.local/bin/diffslicer-desktop",
                )),
            },
            UpdateView::Available {
                latest: "0.2.0".to_owned(),
                release_url: "https://github.com/diffslicer/diffslicer/releases/tag/0.2.0"
                    .to_owned(),
                target: InstallTarget::Managed,
            },
            UpdateView::Installing {
                latest: "0.2.0".to_owned(),
            },
            UpdateView::Installed {
                version: "0.2.0".to_owned(),
            },
            UpdateView::Failed("the GitHub API returned 403".to_owned()),
        ];
        for state in states {
            cx.update(|_window, cx| {
                screen.update(cx, |screen, cx| {
                    screen.update = state.clone();
                    cx.notify();
                });
            });
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update(|window, cx| {
                    _ = window.draw(cx);
                });
            }
        }
    }

    /// The widgets materialize seeded with the draft's strings, and
    /// [`ServerDraft::flush_inputs`] reads them back — the round trip
    /// the editor's collapse and Save both rely on.
    #[gpui_kit::test]
    fn a_draft_materializes_its_widgets_and_flushes_them_back(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        // The window view carries the window the widgets need; the
        // screen itself stays idle here.
        let config = screen_test_config();
        let (_screen, cx) =
            cx.add_window_view(|window, cx| SettingsScreen::new(&config, None, window, cx));
        let mut draft = ServerDraft {
            name: "alpha".to_owned(),
            cmd: "alpha --stdio".to_owned(),
            file_extensions: "rs, rust".to_owned(),
            root_markers: "Cargo.toml".to_owned(),
            language_ids: "rs=rust".to_owned(),
            expanded: false,
            inputs: None,
        };
        cx.update(|window, cx| {
            draft.inputs = Some(ServerInputs::materialize(
                &draft.name,
                &draft.cmd,
                &draft.file_extensions,
                &draft.root_markers,
                &draft.language_ids,
                window,
                cx,
            ));
            let inputs = draft.inputs.as_ref().expect("materialized");
            assert_eq!(inputs.name.read(cx).value(), "alpha");
            assert_eq!(inputs.cmd.read(cx).value(), "alpha --stdio");
            assert_eq!(inputs.file_extensions.read(cx).value(), "rs, rust");
            assert_eq!(inputs.root_markers.read(cx).value(), "Cargo.toml");
            assert_eq!(inputs.language_ids.read(cx).value(), "rs=rust");

            // Typing moves the widget, not the string: the flush is what
            // carries the edit back into the draft.
            inputs.cmd.update(cx, |input, cx| {
                input.set_value("gopls".to_owned(), window, cx);
            });
            assert_eq!(draft.cmd, "alpha --stdio", "the string lags the widget");
            draft.flush_inputs(cx);
        });
        assert_eq!(draft.cmd, "gopls", "the flush carried the edit back");
    }

    /// A small config for the screen tests: an LLM section and two
    /// servers — `beta` listed first in the document, to prove the
    /// editor sorts the rows by name.
    fn screen_test_config() -> DiffslicerConfig {
        toml::from_str(
            r#"
            [llm]
            api_type = "openai"
            base_url = "https://api.example.test/v1"
            reasoning = "medium"
            api_key = "sk-test"
            model = "some-model"

            [lsp.beta]
            cmd = ["beta"]
            file_extensions = ["bt"]
            root_markers = []
            language_ids = {}

            [lsp.alpha]
            cmd = ["alpha", "--stdio"]
            file_extensions = ["rs", "rust"]
            root_markers = ["Cargo.toml"]
            language_ids = { rs = "rust" }
            "#,
        )
        .expect("the config parses")
    }
}
