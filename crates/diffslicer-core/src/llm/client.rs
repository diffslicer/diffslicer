//! The thin dispatch over the providers: pick one by `api_type` at
//! construction, forward every grouping attempt to it. All transport
//! knowledge lives in [`super::providers`].

use rig::message::Message;

use super::{
    providers::{
        Provider, anthropic::AnthropicProvider, claude_code::ClaudeCodeProvider,
        codex::CodexProvider, openai::OpenAIProvider,
    },
    types::GroupResponse,
};
use crate::{config::LLMConfig, error::DiffslicerResult};

#[derive(Clone)]
enum Selected {
    OpenAI(Box<OpenAIProvider>),
    Anthropic(Box<AnthropicProvider>),
    Codex(CodexProvider),
    ClaudeCode(ClaudeCodeProvider),
}

#[derive(Clone)]
pub struct LLMClient {
    provider: Selected,
}

impl LLMClient {
    pub fn new(config: &LLMConfig) -> Self {
        let provider = match &config.backend {
            crate::config::BackendConfig::OpenAI(api) => {
                Selected::OpenAI(Box::new(OpenAIProvider::new(api)))
            }
            crate::config::BackendConfig::Anthropic(api) => {
                Selected::Anthropic(Box::new(AnthropicProvider::new(api)))
            }
            crate::config::BackendConfig::Codex(codex) => {
                Selected::Codex(CodexProvider::new(codex))
            }
            crate::config::BackendConfig::ClaudeCode(claude) => {
                Selected::ClaudeCode(ClaudeCodeProvider::new(claude))
            }
        };
        Self { provider }
    }

    /// Group the hunks in `msg` into patches.
    ///
    /// `messages` is the conversation so far for *this* split: the
    /// caller's array, passed in by the caller and extended with the
    /// exchange this call makes. The client keeps no history of its
    /// own, so a split never sees another split's diffs or groupings —
    /// the array starts empty per split and only the attempts inside
    /// it accumulate.
    pub async fn group_hunks(
        &self,
        msg: impl Into<Message>,
        messages: &mut Vec<Message>,
    ) -> DiffslicerResult<GroupResponse> {
        let msg: Message = msg.into();
        let (name, result) = match &self.provider {
            Selected::OpenAI(provider) => ("openai", provider.group_hunks(&msg, messages).await),
            Selected::Anthropic(provider) => {
                ("anthropic", provider.group_hunks(&msg, messages).await)
            }
            Selected::Codex(provider) => ("codex", provider.group_hunks(&msg, messages).await),
            Selected::ClaudeCode(provider) => {
                ("claude-code", provider.group_hunks(&msg, messages).await)
            }
        };
        // The one place every backend's failure funnels through: the
        // caller retries or toasts, but the log file should carry the
        // provider and its complaint even when the toast fades.
        if let Err(err) = &result {
            tracing::error!("llm grouping via {name} failed: {err}");
        }
        result
    }
}
