use rig::message::Message;

use crate::config::{ContextMode, DiffslicerConfig};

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
