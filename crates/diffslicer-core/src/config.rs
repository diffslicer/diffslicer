use std::{collections::HashMap, time::Duration};

use secrecy::SecretString;
use serde::Deserialize as _;

/// The backend family an [`LLMConfig`] names: the discriminant of
/// [`BackendConfig`], kept as its own enum for the settings form's
/// provider dropdown.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LLMApiType {
    #[default]
    OpenAI,
    Anthropic,
    /// The Muse (`codex exec`), signed in with a `ChatGPT`
    /// subscription: no API key, base URL, or API credits needed.
    Codex,
    /// Claude Code (`claude -p`), signed in with a Claude
    /// subscription: no API key, base URL, or API credits needed.
    #[serde(rename = "claude-code")]
    ClaudeCode,
}

const fn default_reasoning() -> rig::completion::Effort {
    rig::completion::Effort::Medium
}

/// One backend's `[llm]` fields, tagged by `api_type`.
///
/// Each variant carries exactly the fields its transport has: an
/// HTTP endpoint's credential and URL, or a subscription CLI's
/// binary, model, and its own session settings.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(tag = "api_type", rename_all = "lowercase")]
pub enum BackendConfig {
    OpenAI(APIConfig),
    Anthropic(APIConfig),
    Codex(CodexConfig),
    #[serde(rename = "claude-code")]
    ClaudeCode(ClaudeCodeConfig),
}

impl BackendConfig {
    /// The backend family this config names.
    #[must_use]
    pub const fn api_type(&self) -> LLMApiType {
        match self {
            Self::OpenAI(_) => LLMApiType::OpenAI,
            Self::Anthropic(_) => LLMApiType::Anthropic,
            Self::Codex(_) => LLMApiType::Codex,
            Self::ClaudeCode(_) => LLMApiType::ClaudeCode,
        }
    }

    /// Whether this backend rides a subscription CLI (`codex` /
    /// `claude-code`) instead of an HTTP endpoint.
    #[must_use]
    pub const fn is_cli_backend(&self) -> bool {
        matches!(self, Self::Codex(_) | Self::ClaudeCode(_))
    }

    #[must_use]
    pub const fn reasoning(&self) -> rig::completion::Effort {
        match self {
            Self::OpenAI(config) | Self::Anthropic(config) => config.reasoning,
            Self::Codex(config) => config.reasoning,
            Self::ClaudeCode(config) => config.reasoning,
        }
    }

    pub const fn set_reasoning(&mut self, reasoning: rig::completion::Effort) {
        match self {
            Self::OpenAI(config) | Self::Anthropic(config) => config.reasoning = reasoning,
            Self::Codex(config) => config.reasoning = reasoning,
            Self::ClaudeCode(config) => config.reasoning = reasoning,
        }
    }

    #[must_use]
    pub fn model(&self) -> &str {
        match self {
            Self::OpenAI(config) | Self::Anthropic(config) => &config.model,
            Self::Codex(config) => &config.model,
            Self::ClaudeCode(config) => &config.model,
        }
    }

    pub fn set_model(&mut self, model: String) {
        match self {
            Self::OpenAI(config) | Self::Anthropic(config) => config.model = model,
            Self::Codex(config) => config.model = model,
            Self::ClaudeCode(config) => config.model = model,
        }
    }

    /// The HTTP fields, when this is an endpoint backend.
    #[must_use]
    pub const fn api_config(&self) -> Option<&APIConfig> {
        match self {
            Self::OpenAI(config) | Self::Anthropic(config) => Some(config),
            Self::Codex(_) | Self::ClaudeCode(_) => None,
        }
    }

    /// The HTTP fields, when this is an endpoint backend.
    pub const fn api_config_mut(&mut self) -> Option<&mut APIConfig> {
        match self {
            Self::OpenAI(config) | Self::Anthropic(config) => Some(config),
            Self::Codex(_) | Self::ClaudeCode(_) => None,
        }
    }
}

fn serialize_api_key<S>(key: &SecretString, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(secrecy::ExposeSecret::expose_secret(key))
}

fn deserialize_api_key<'de, D>(deserializer: D) -> Result<SecretString, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(SecretString::from(String::deserialize(deserializer)?))
}

/// An OpenAI-shaped or Anthropic HTTP endpoint.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct APIConfig {
    #[serde(default)]
    pub base_url: String,
    #[serde(
        default,
        deserialize_with = "deserialize_api_key",
        serialize_with = "serialize_api_key"
    )]
    pub api_key: SecretString,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_reasoning")]
    pub reasoning: rig::completion::Effort,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// The completion request's output-token cap; absent means the
    /// provider's own default. Anthropic requires the field: rig supplies
    /// it for the Claude models it lists, but a name it does not know — a
    /// gateway's alias, a deployment's own — needs this set, or the
    /// request is refused before it leaves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
}

/// The Muse, signed in with a `ChatGPT` subscription.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct CodexConfig {
    /// The `codex` executable: the first entry is the binary, the
    /// rest are prefix arguments. Empty stands for `codex` on `PATH`.
    #[serde(default)]
    pub cmd: Vec<String>,
    /// The model to run. Empty stands for codex's own default — the
    /// model in `~/.codex/config.toml`.
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_reasoning")]
    pub reasoning: rig::completion::Effort,
    /// A codex profile (`-p <profile>`) layering a
    /// `~/.codex/<profile>.config.toml` over the base config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

/// Claude Code, signed in with a Claude subscription.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClaudeCodeConfig {
    /// The `claude` executable, in the same shape as
    /// [`CodexConfig::cmd`]. Empty stands for `claude` on `PATH`.
    #[serde(default)]
    pub cmd: Vec<String>,
    /// The model to run. Empty stands for Claude Code's own default.
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_reasoning")]
    pub reasoning: rig::completion::Effort,
    /// A `--settings` file for the run — e.g. one pointing Claude
    /// Code at a third-party gateway instead of Anthropic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextMode {
    #[default]
    Minimal,
    Full,
}

/// The `[llm]` section: the backend, tagged by `api_type`, plus how
/// much diff context each hunk carries into the grouping prompt.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct LLMConfig {
    #[serde(flatten)]
    pub backend: BackendConfig,
    /// Defaults to [`ContextMode::default`] — a config written before
    /// the key existed keeps parsing and stands at the minimal mode.
    #[serde(default)]
    pub context_mode: ContextMode,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct LSPConfig {
    pub cmd: Vec<String>,
    pub file_extensions: Vec<String>,
    pub root_markers: Vec<String>,
    pub language_ids: HashMap<String, String>,
}

/// Startup-timeout fallback, in seconds: a cold launch
/// (rust-analyzer's first index) can legitimately take a while.
pub const DEFAULT_LSP_STARTUP_SECS: f64 = 30.0;
/// Request-timeout fallback, in seconds.
///
/// A cold server can block a single query for the better part of a
/// minute — rust-analyzer answers an analysis request only once its
/// index of a few-GB workspace is ready, and under memory pressure
/// that takes a while — so the default leaves that headroom instead
/// of failing queries that would have answered.
pub const DEFAULT_LSP_REQUEST_SECS: f64 = 60.0;

/// Timeouts (seconds) of the language-server lifecycle, applied to
/// every server. Configurable per deployment — tests can drop them to
/// fractions of a second — through the `[lsp_timeouts]` section.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct LspTimeouts {
    /// Seconds a server process gets to start and finish the
    /// `initialize` handshake.
    #[serde(default = "default_lsp_startup_secs")]
    pub startup_secs: f64,
    /// Seconds every request after startup gets before it counts as
    /// failed.
    #[serde(default = "default_lsp_request_secs")]
    pub request_secs: f64,
}

const fn default_lsp_startup_secs() -> f64 {
    DEFAULT_LSP_STARTUP_SECS
}

const fn default_lsp_request_secs() -> f64 {
    DEFAULT_LSP_REQUEST_SECS
}

impl Default for LspTimeouts {
    fn default() -> Self {
        Self {
            startup_secs: DEFAULT_LSP_STARTUP_SECS,
            request_secs: DEFAULT_LSP_REQUEST_SECS,
        }
    }
}

impl LspTimeouts {
    /// The startup timeout as a [`Duration`]: a non-positive or
    /// non-finite configured value falls back to the default rather
    /// than stalling (or instantly failing) every server.
    #[must_use]
    pub fn startup_timeout(&self) -> Duration {
        sanitize_secs(self.startup_secs, DEFAULT_LSP_STARTUP_SECS)
    }

    /// The per-request timeout as a [`Duration`], same fallback rule.
    #[must_use]
    pub fn request_timeout(&self) -> Duration {
        sanitize_secs(self.request_secs, DEFAULT_LSP_REQUEST_SECS)
    }
}

fn sanitize_secs(secs: f64, default: f64) -> Duration {
    if secs.is_finite() && secs > 0.0 {
        Duration::from_secs_f64(secs)
    } else {
        Duration::from_secs_f64(default)
    }
}

/// Readiness-probe deadline fallback, in seconds: the whole wait a
/// server's index load gets before diffslicer stops holding queries and lets
/// them through to a possibly-empty answer.
pub const DEFAULT_LSP_WARMUP_TIMEOUT_SECS: f64 = 60.0;
/// One probe request's patience fallback, in seconds.
pub const DEFAULT_LSP_PROBE_TIMEOUT_SECS: f64 = 5.0;
/// Pause-between-probes fallback, in seconds.
pub const DEFAULT_LSP_PROBE_DELAY_SECS: f64 = 0.5;
/// Clean-but-symbol-less rounds fallback: how many in a row convince the
/// probe the file defines nothing to ask about.
pub const DEFAULT_LSP_SYMBOLLESS_ROUNDS: usize = 3;

/// Timings of the readiness probe a server runs before it answers
/// analysis queries.
///
/// Configurable through the `[lsp_warmup]` section; a config without it
/// stands at the defaults. The probe is what diffslicer's warmup waits on:
/// a server still loading its project index answers a query with an
/// empty result, and a caller that asks once reads that silence as "no
/// definition here".
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
pub struct LspWarmup {
    /// Seconds the whole readiness probe gets before diffslicer gives up
    /// waiting and lets queries through to a possibly-empty answer.
    #[serde(default = "default_lsp_warmup_timeout_secs")]
    pub timeout_secs: f64,
    /// Seconds a single probe request gets before it counts as "not yet"
    /// rather than a failure — a server busy indexing may not answer.
    #[serde(default = "default_lsp_probe_timeout_secs")]
    pub probe_timeout_secs: f64,
    /// Seconds between probes — an index does not arrive between
    /// microseconds.
    #[serde(default = "default_lsp_probe_delay_secs")]
    pub probe_delay_secs: f64,
    /// How many clean-but-symbol-less rounds convince the probe the file
    /// defines nothing to ask about; a configured value below one counts
    /// as one.
    #[serde(default = "default_lsp_symbolless_rounds")]
    pub symbolless_rounds: usize,
}

const fn default_lsp_warmup_timeout_secs() -> f64 {
    DEFAULT_LSP_WARMUP_TIMEOUT_SECS
}

const fn default_lsp_probe_timeout_secs() -> f64 {
    DEFAULT_LSP_PROBE_TIMEOUT_SECS
}

const fn default_lsp_probe_delay_secs() -> f64 {
    DEFAULT_LSP_PROBE_DELAY_SECS
}

const fn default_lsp_symbolless_rounds() -> usize {
    DEFAULT_LSP_SYMBOLLESS_ROUNDS
}

impl Default for LspWarmup {
    fn default() -> Self {
        Self {
            timeout_secs: DEFAULT_LSP_WARMUP_TIMEOUT_SECS,
            probe_timeout_secs: DEFAULT_LSP_PROBE_TIMEOUT_SECS,
            probe_delay_secs: DEFAULT_LSP_PROBE_DELAY_SECS,
            symbolless_rounds: DEFAULT_LSP_SYMBOLLESS_ROUNDS,
        }
    }
}

impl LspWarmup {
    /// The overall readiness deadline as a [`Duration`]: a non-positive
    /// or non-finite configured value falls back to the default rather
    /// than stalling (or instantly giving up) on the wait.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        sanitize_secs(self.timeout_secs, DEFAULT_LSP_WARMUP_TIMEOUT_SECS)
    }

    /// One probe request's patience as a [`Duration`], same fallback rule.
    #[must_use]
    pub fn probe_timeout(&self) -> Duration {
        sanitize_secs(self.probe_timeout_secs, DEFAULT_LSP_PROBE_TIMEOUT_SECS)
    }

    /// The pause between probes as a [`Duration`], same fallback rule.
    #[must_use]
    pub fn probe_delay(&self) -> Duration {
        sanitize_secs(self.probe_delay_secs, DEFAULT_LSP_PROBE_DELAY_SECS)
    }

    /// How many symbol-less rounds end the probe; a configured zero (or
    /// anything below one) counts as one.
    #[must_use]
    pub fn symbolless_rounds(&self) -> usize {
        self.symbolless_rounds.max(1)
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct DiffslicerConfig {
    /// BCP 47 tag for model-generated patch titles. An unset language
    /// leaves the grouping conversation unchanged.
    #[serde(default)]
    pub language: Option<String>,
    pub llm: LLMConfig,
    /// Language servers are optional: a config with only `[llm]`
    /// reviews without LSP enrichment, which degrades gracefully.
    #[serde(default)]
    pub lsp: HashMap<String, LSPConfig>,
    /// Timeouts of the language-server lifecycle; a config without
    /// the `[lsp_timeouts]` section stands at the defaults.
    #[serde(default)]
    pub lsp_timeouts: LspTimeouts,
    /// Timings of the readiness probe servers run before answering
    /// analysis queries; a config without the `[lsp_warmup]` section
    /// stands at the defaults.
    #[serde(default)]
    pub lsp_warmup: LspWarmup,
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;

    use super::*;

    const SAMPLE: &str = r#"
        [llm]
        api_type = "openai"
        base_url = "https://api.example.test/v1"
        reasoning = "medium"
        api_key = "sk-test"
        model = "some-model"
        temperature = 0.2

        [lsp.rust]
        cmd = ["rust-analyzer"]
        file_extensions = ["rs"]
        root_markers = ["Cargo.toml", ".git"]
        language_ids = { rs = "rust" }
    "#;

    #[test]
    fn parses_a_full_config_file() {
        let config: DiffslicerConfig = toml::from_str(SAMPLE).unwrap();
        assert_eq!(config.llm.backend.api_type(), LLMApiType::OpenAI);
        let api = config.llm.backend.api_config().expect("http backend");
        assert_eq!(api.base_url, "https://api.example.test/v1");
        assert_eq!(api.model, "some-model");
        assert_eq!(api.temperature, Some(0.2));
        assert_eq!(api.api_key.expose_secret(), "sk-test");
        let rust = &config.lsp["rust"];
        assert_eq!(rust.cmd, vec!["rust-analyzer".to_string()]);
        assert_eq!(rust.file_extensions, vec!["rs".to_string()]);
        assert_eq!(
            rust.language_ids.get("rs").map(String::as_str),
            Some("rust")
        );
    }

    #[test]
    fn temperature_is_optional_and_anthropic_spelling_is_accepted() {
        let config: DiffslicerConfig = toml::from_str(
            &SAMPLE
                .replace("temperature = 0.2", "")
                .replace("\"openai\"", "\"anthropic\""),
        )
        .unwrap();
        assert_eq!(config.llm.backend.api_type(), LLMApiType::Anthropic);
        assert_eq!(config.llm.backend.api_config().unwrap().temperature, None);
    }

    #[test]
    fn max_tokens_is_optional_and_parsed_when_set() {
        let config: DiffslicerConfig = toml::from_str(SAMPLE).unwrap();
        assert_eq!(config.llm.backend.api_config().unwrap().max_tokens, None);
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "anthropic"
            reasoning = "low"
            api_key = "secret"
            model = "gateway-alias"
            max_tokens = 16384
            "#,
        )
        .unwrap();
        assert_eq!(
            config.llm.backend.api_config().unwrap().max_tokens,
            Some(16384)
        );
    }

    #[test]
    fn a_config_without_lsp_parses_with_no_servers() {
        // A minimal user config: just the LLM, no language servers.
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "openai"
            base_url = "https://chat.example.stream/v1"
            reasoning = "low"
            api_key = "secret"
            model = "any-lol"
            "#,
        )
        .unwrap();
        assert!(config.lsp.is_empty());
        assert_eq!(config.llm.backend.model(), "any-lol");
        assert_eq!(config.llm.backend.api_config().unwrap().temperature, None);
    }

    #[test]
    fn a_codex_config_needs_no_endpoint_or_credential() {
        // The ChatGPT subscription rides the Muse's sign-in: a
        // codex config carries no base URL, API key, or model, and no
        // `cmd` (the binary on PATH stands) or `profile`.
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "codex"
            reasoning = "medium"
            "#,
        )
        .unwrap();
        assert_eq!(config.llm.backend.api_type(), LLMApiType::Codex);
        assert!(config.llm.backend.is_cli_backend());
        assert!(config.llm.backend.api_config().is_none());
        let codex = match &config.llm.backend {
            BackendConfig::Codex(codex) => codex,
            other => panic!("expected codex, got {other:?}"),
        };
        assert_eq!(codex.cmd, Vec::<String>::new());
        assert_eq!(codex.model, "");
        assert_eq!(codex.profile, None);
    }

    #[test]
    fn a_codex_config_can_name_its_binary_and_profile() {
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "codex"
            reasoning = "low"
            model = "gpt-5-codex"
            cmd = ["/opt/codex/bin/codex"]
            profile = "diffslicer"
            "#,
        )
        .unwrap();
        let codex = match &config.llm.backend {
            BackendConfig::Codex(codex) => codex,
            other => panic!("expected codex, got {other:?}"),
        };
        assert_eq!(codex.cmd, vec!["/opt/codex/bin/codex"]);
        assert_eq!(codex.model, "gpt-5-codex");
        assert_eq!(codex.profile.as_deref(), Some("diffslicer"));
    }

    #[test]
    fn a_claude_code_config_needs_no_endpoint_or_credential() {
        // As with codex, the Claude subscription rides the CLI's
        // sign-in; the spelling is the hyphenated `claude-code`.
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "claude-code"
            reasoning = "high"
            model = "sonnet"
            cmd = ["/opt/claude"]
            settings = "/home/test/.claude/diffslicer-settings.json"
            "#,
        )
        .unwrap();
        assert_eq!(config.llm.backend.api_type(), LLMApiType::ClaudeCode);
        assert!(config.llm.backend.is_cli_backend());
        let claude = match &config.llm.backend {
            BackendConfig::ClaudeCode(claude) => claude,
            other => panic!("expected claude-code, got {other:?}"),
        };
        assert_eq!(claude.cmd, vec!["/opt/claude"]);
        assert_eq!(claude.model, "sonnet");
        assert_eq!(
            claude.settings.as_deref(),
            Some("/home/test/.claude/diffslicer-settings.json")
        );
    }

    #[test]
    fn a_backend_round_trips_through_serialization() {
        // The settings form writes the `[llm]` section from the enum
        // itself, so serialize and parse must land back on the same
        // backend.
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "codex"
            reasoning = "low"
            cmd = ["codex"]
            profile = "diffslicer"
            "#,
        )
        .unwrap();
        let again: LLMConfig = toml::from_str(&toml::to_string(&config.llm).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(&again).unwrap(),
            serde_json::to_value(&config.llm).unwrap()
        );
    }

    #[test]
    fn unknown_api_type_is_rejected() {
        let result: Result<DiffslicerConfig, _> =
            toml::from_str(&SAMPLE.replace("\"openai\"", "\"gemini\""));
        assert!(result.is_err());
    }

    #[test]
    fn context_mode_parses_and_defaults_to_minimal() {
        // A config predating the key stands at the default — the old
        // behavior — instead of failing to parse.
        let config: DiffslicerConfig = toml::from_str(SAMPLE).unwrap();
        assert_eq!(config.llm.context_mode, ContextMode::default());
        assert_eq!(config.llm.context_mode, ContextMode::Minimal);

        let config: DiffslicerConfig =
            toml::from_str(&SAMPLE.replace("temperature = 0.2", "context_mode = \"full\""))
                .unwrap();
        assert_eq!(config.llm.context_mode, ContextMode::Full);
    }

    #[test]
    fn unknown_context_mode_is_rejected() {
        let result: Result<DiffslicerConfig, _> =
            toml::from_str(&SAMPLE.replace("temperature = 0.2", "context_mode = \"lots\""));
        assert!(result.is_err());
    }

    #[test]
    fn lsp_timeouts_stand_at_the_defaults_when_absent() {
        let config: DiffslicerConfig = toml::from_str(SAMPLE).unwrap();
        assert_eq!(config.lsp_timeouts, LspTimeouts::default());
        assert_eq!(
            config.lsp_timeouts.startup_timeout(),
            Duration::from_secs(30)
        );
        assert_eq!(
            config.lsp_timeouts.request_timeout(),
            Duration::from_secs_f64(DEFAULT_LSP_REQUEST_SECS)
        );
    }

    #[test]
    fn lsp_timeouts_parse_from_the_config_file() {
        // Integer and fractional literals both land in the f64 fields.
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "openai"
            base_url = "https://api.example.test/v1"
            reasoning = "medium"
            api_key = "sk-test"
            model = "some-model"

            [lsp_timeouts]
            startup_secs = 30
            request_secs = 0.2
            "#,
        )
        .expect("the timeouts section parses");
        assert_eq!(config.lsp_timeouts.startup_secs, 30.0);
        assert_eq!(config.lsp_timeouts.request_secs, 0.2);
        assert_eq!(
            config.lsp_timeouts.request_timeout(),
            Duration::from_millis(200)
        );
    }

    #[test]
    fn partial_timeout_sections_keep_their_defaults() {
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "openai"
            base_url = "https://api.example.test/v1"
            reasoning = "medium"
            api_key = "sk-test"
            model = "some-model"

            [lsp_timeouts]
            request_secs = 2.5
            "#,
        )
        .expect("the partial section parses");
        assert_eq!(config.lsp_timeouts.startup_secs, DEFAULT_LSP_STARTUP_SECS);
        assert_eq!(config.lsp_timeouts.request_secs, 2.5);
    }

    #[test]
    fn timeout_accessors_fall_back_on_non_positive_values() {
        // Zero, negative, and NaN all stand at the defaults instead of
        // stalling (or instantly failing) every server.
        for bad in [0.0, -5.0, f64::NAN] {
            let timeouts = LspTimeouts {
                startup_secs: bad,
                request_secs: bad,
            };
            assert_eq!(timeouts.startup_timeout(), Duration::from_secs(30));
            assert_eq!(
                timeouts.request_timeout(),
                Duration::from_secs_f64(DEFAULT_LSP_REQUEST_SECS)
            );
        }
        let timeouts = LspTimeouts {
            startup_secs: 0.5,
            request_secs: 7.0,
        };
        assert_eq!(timeouts.startup_timeout(), Duration::from_millis(500));
        assert_eq!(timeouts.request_timeout(), Duration::from_secs(7));
    }

    #[test]
    fn lsp_warmup_stand_at_the_defaults_when_absent() {
        let config: DiffslicerConfig = toml::from_str(SAMPLE).unwrap();
        assert_eq!(config.lsp_warmup, LspWarmup::default());
        assert_eq!(
            config.lsp_warmup.timeout(),
            Duration::from_secs_f64(DEFAULT_LSP_WARMUP_TIMEOUT_SECS)
        );
        assert_eq!(
            config.lsp_warmup.probe_timeout(),
            Duration::from_secs_f64(DEFAULT_LSP_PROBE_TIMEOUT_SECS)
        );
        assert_eq!(
            config.lsp_warmup.probe_delay(),
            Duration::from_secs_f64(DEFAULT_LSP_PROBE_DELAY_SECS)
        );
        assert_eq!(
            config.lsp_warmup.symbolless_rounds(),
            DEFAULT_LSP_SYMBOLLESS_ROUNDS
        );
    }

    #[test]
    fn lsp_warmup_parse_from_the_config_file() {
        // Integer and fractional literals both land in the f64 fields;
        // the round count lands in its usize field.
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "openai"
            base_url = "https://api.example.test/v1"
            reasoning = "medium"
            api_key = "sk-test"
            model = "some-model"

            [lsp_warmup]
            timeout_secs = 90
            probe_timeout_secs = 2.5
            probe_delay_secs = 0.1
            symbolless_rounds = 5
            "#,
        )
        .expect("the warmup section parses");
        assert_eq!(config.lsp_warmup.timeout_secs, 90.0);
        assert_eq!(config.lsp_warmup.probe_timeout_secs, 2.5);
        assert_eq!(config.lsp_warmup.probe_delay_secs, 0.1);
        assert_eq!(config.lsp_warmup.symbolless_rounds, 5);
        assert_eq!(config.lsp_warmup.timeout(), Duration::from_secs(90));
        assert_eq!(
            config.lsp_warmup.probe_timeout(),
            Duration::from_millis(2500)
        );
        assert_eq!(config.lsp_warmup.probe_delay(), Duration::from_millis(100));
        assert_eq!(config.lsp_warmup.symbolless_rounds(), 5);
    }

    #[test]
    fn partial_warmup_section_keeps_its_defaults() {
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "openai"
            base_url = "https://api.example.test/v1"
            reasoning = "medium"
            api_key = "sk-test"
            model = "some-model"

            [lsp_warmup]
            probe_delay_secs = 1.5
            "#,
        )
        .expect("the partial section parses");
        assert_eq!(
            config.lsp_warmup.timeout_secs,
            DEFAULT_LSP_WARMUP_TIMEOUT_SECS
        );
        assert_eq!(config.lsp_warmup.probe_delay_secs, 1.5);
        assert_eq!(
            config.lsp_warmup.symbolless_rounds,
            DEFAULT_LSP_SYMBOLLESS_ROUNDS
        );
    }

    #[test]
    fn warmup_accessors_fall_back_on_non_positive_values() {
        // Zero, negative, and NaN durations stand at the defaults rather
        // than stalling (or instantly giving up) the wait; a zero round
        // count counts as one.
        for bad in [0.0, -5.0, f64::NAN] {
            let warmup = LspWarmup {
                timeout_secs: bad,
                probe_timeout_secs: bad,
                probe_delay_secs: bad,
                symbolless_rounds: 0,
            };
            assert_eq!(
                warmup.timeout(),
                Duration::from_secs_f64(DEFAULT_LSP_WARMUP_TIMEOUT_SECS)
            );
            assert_eq!(
                warmup.probe_timeout(),
                Duration::from_secs_f64(DEFAULT_LSP_PROBE_TIMEOUT_SECS)
            );
            assert_eq!(
                warmup.probe_delay(),
                Duration::from_secs_f64(DEFAULT_LSP_PROBE_DELAY_SECS)
            );
            assert_eq!(warmup.symbolless_rounds(), 1);
        }
        let warmup = LspWarmup {
            timeout_secs: 12.0,
            probe_timeout_secs: 1.0,
            probe_delay_secs: 0.25,
            symbolless_rounds: 4,
        };
        assert_eq!(warmup.timeout(), Duration::from_secs(12));
        assert_eq!(warmup.probe_timeout(), Duration::from_secs(1));
        assert_eq!(warmup.probe_delay(), Duration::from_millis(250));
        assert_eq!(warmup.symbolless_rounds(), 4);
    }

    #[test]
    fn a_legacy_github_section_is_ignored() {
        // The GitHub integration moved to the OAuth device flow: the
        // config file holds no credential. A file still carrying the
        // old `[github] token` section parses — the unknown keys are
        // simply ignored, and the sign-in lives in its own store.
        let config: DiffslicerConfig = toml::from_str(
            r#"
            [llm]
            api_type = "openai"
            base_url = "https://api.example.test/v1"
            reasoning = "medium"
            api_key = "sk-test"
            model = "some-model"

            [github]
            token = "ghp_test"
            "#,
        )
        .expect("the legacy config parses");
        assert_eq!(config.llm.backend.api_config().unwrap().model, "some-model");
    }
}
