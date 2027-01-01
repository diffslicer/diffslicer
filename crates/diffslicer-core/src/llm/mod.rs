//! The grouping model layer: [`LLMClient`] asks a backend to group a
//! diff's hunks into reviewable patches. The client is only dispatch;
//! each backend's transport lives in its own module under
//! [`providers`] — rig for the HTTP APIs, `codex` and `claude_code`
//! for the subscription CLIs.

use rig::message::Message;

use crate::config::{ContextMode, DiffslicerConfig};

mod client;
mod providers;
mod types;

pub use client::LLMClient;
pub use types::{GroupResponse, GroupedPatch};

/// Grouping preferences that can change without rebuilding a provider.
pub struct PromptConfig {
    pub context_mode: ContextMode,
    language: Option<String>,
}

impl PromptConfig {
    pub fn new(config: &DiffslicerConfig) -> Self {
        Self {
            context_mode: config.llm.context_mode,
            language: config.language.clone(),
        }
    }

    /// Seed a fresh grouping conversation once, before the first user turn.
    pub fn initial_messages(&self) -> Vec<Message> {
        let mut messages = Vec::new();
        if let Some(language) = &self.language {
            messages.push(Message::system(format!(
                "For patches titles use the following language: {language}."
            )));
        }
        messages
    }
}
