//! The OpenAI-shaped HTTP endpoint through rig. The agent is built
//! once at construction; a call goes straight to the endpoint.

use rig::{AgentBuilder, message::Message, providers::openai::OpenAIConfig};
use secrecy::ExposeSecret;

use super::{Provider, group_via_agent};
use crate::{config::APIConfig, error::DiffslicerResult, llm::types::GroupResponse};

#[derive(Clone)]
pub struct OpenAIProvider {
    agent: Box<rig::Agent>,
    reasoning: rig::completion::Effort,
}

impl OpenAIProvider {
    pub fn new(config: &APIConfig) -> Self {
        let model = OpenAIConfig::new(config.api_key.expose_secret())
            .with_base_url(&config.base_url)
            .client()
            .completion(&config.model);
        let mut agent_builder = AgentBuilder::new(model);
        if let Some(temp) = config.temperature {
            agent_builder = agent_builder.temperature(temp);
        }
        if let Some(max_tokens) = config.max_tokens {
            agent_builder = agent_builder.max_tokens(max_tokens);
        }
        Self {
            agent: Box::new(agent_builder.build()),
            reasoning: config.reasoning,
        }
    }
}

impl Provider for OpenAIProvider {
    async fn group_hunks(
        &self,
        msg: &Message,
        messages: &mut Vec<Message>,
    ) -> DiffslicerResult<GroupResponse> {
        group_via_agent(&self.agent, self.reasoning, msg, messages).await
    }
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::*;

    fn config(temperature: Option<f64>) -> APIConfig {
        APIConfig {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            reasoning: rig::completion::Effort::Low,
            api_key: SecretString::from("test-key"),
            model: "test-model".to_string(),
            temperature,
            max_tokens: None,
        }
    }

    #[test]
    fn new_builds_an_agent_with_or_without_temperature() {
        // Construction only: no network is touched until `group_hunks`.
        for temperature in [None, Some(0.2), Some(0.0)] {
            let _provider = OpenAIProvider::new(&config(temperature));
        }
    }

    #[test]
    fn new_builds_an_agent_with_a_configured_max_tokens() {
        let mut config = config(None);
        config.max_tokens = Some(4096);
        let _provider = OpenAIProvider::new(&config);
    }
}
