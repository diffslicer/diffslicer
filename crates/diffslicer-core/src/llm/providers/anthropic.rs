//! The Anthropic HTTP endpoint through rig. The agent is built once
//! at construction; a call goes straight to the endpoint.

use rig::{
    AgentBuilder, catalog::Catalog, message::Message, providers::anthropic::AnthropicConfig,
    providers::registry::ProviderId,
};
use secrecy::ExposeSecret;

use super::{Provider, group_via_agent};
use crate::{config::APIConfig, error::DiffslicerResult, llm::types::GroupResponse};

#[derive(Clone)]
pub struct AnthropicProvider {
    agent: Box<rig::Agent>,
    reasoning: rig::completion::Effort,
}

impl AnthropicProvider {
    pub fn new(config: &APIConfig) -> Self {
        let model = AnthropicConfig::new(config.api_key.expose_secret())
            .with_base_url(&config.base_url)
            .client()
            .completion(&config.model);
        let mut agent_builder = AgentBuilder::new(model);
        if let Some(temp) = config.temperature {
            agent_builder = agent_builder.temperature(temp);
        }
        if let Some(max_tokens) = config
            .max_tokens
            .or_else(|| fallback_max_tokens(&config.model))
        {
            agent_builder = agent_builder.max_tokens(max_tokens);
        }
        Self {
            agent: Box::new(agent_builder.build()),
            reasoning: config.reasoning,
        }
    }
}

/// The output cap for a model name rig cannot default `max_tokens` for.
/// Anthropic requires the field; rig fills it in from its catalog for the
/// Claude models it lists — and for the `claude-opus-4`, `claude-sonnet-4`
/// and `claude-haiku-4-5` families by name — but a name it does not know
/// (a gateway's alias, a deployment's own) matches neither, so the request
/// would be refused before it leaves. The config's `max_tokens` wins over
/// this.
const FALLBACK_MAX_TOKENS: u64 = 16_384;

/// The cap to send for `model` when the config names none, or `None` when
/// rig already defaults one.
fn fallback_max_tokens(model: &str) -> Option<u64> {
    (!rig_defaults_max_tokens(model)).then_some(FALLBACK_MAX_TOKENS)
}

/// Whether rig's Anthropic wire defaults `max_tokens` for `model`,
/// mirroring its resolution: a catalog entry that lists an output limit —
/// the id as listed, or under its gateway `anthropic/` spelling — else one
/// of the families rig falls back on. Keep in step with rig's
/// `default_max_tokens_for_model`.
fn rig_defaults_max_tokens(model: &str) -> bool {
    let catalog_spec = |id: &str| {
        ProviderId::catalog(rig::providers::anthropic::PROVIDER_NAME)
            .and_then(|provider| Catalog::builtin().get(provider, id))
            .map(|resolved| resolved.spec)
    };
    if let Some(spec) = catalog_spec(model).or_else(|| {
        model
            .strip_prefix(&format!("{}/", rig::providers::anthropic::PROVIDER_NAME))
            .and_then(catalog_spec)
    }) {
        return spec.max_output_tokens.is_some();
    }
    ["claude-opus-4", "claude-sonnet-4", "claude-haiku-4-5"]
        .iter()
        .any(|prefix| model.starts_with(prefix))
}

impl Provider for AnthropicProvider {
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
            let _provider = AnthropicProvider::new(&config(temperature));
        }
    }

    #[test]
    fn new_builds_an_agent_with_a_configured_max_tokens() {
        let mut config = config(None);
        config.max_tokens = Some(4096);
        let _provider = AnthropicProvider::new(&config);
    }

    #[test]
    fn a_model_rig_defaults_keeps_its_default_and_an_unknown_gets_the_fallback() {
        // The cases rig's own tests pin for its built-in catalog: listed
        // models, dated snapshots of them, and the families rig falls back
        // on default; anything else needs the fallback.
        for model in [
            "claude-sonnet-4-6",
            "claude-haiku-4-5",
            "claude-opus-4-1-20250805",
            "claude-sonnet-4-20250514",
            "claude-opus-4.6",
            "anthropic/claude-sonnet-4-6",
        ] {
            assert!(rig_defaults_max_tokens(model), "{model}");
            assert_eq!(fallback_max_tokens(model), None, "{model}");
        }
        for model in ["claude-3-opus", "anthropic/claude-3-opus", "poop"] {
            assert!(!rig_defaults_max_tokens(model), "{model}");
            assert_eq!(
                fallback_max_tokens(model),
                Some(FALLBACK_MAX_TOKENS),
                "{model}"
            );
        }
    }
}
