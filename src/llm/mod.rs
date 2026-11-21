//! herdr's model client. Every LLM feature goes through [`LlmClient`] so the
//! library behind it (Rig, behind the `llm` cargo feature) stays an
//! implementation detail and features can grow past one-shot completions.

use std::time::Duration;

use crate::config::LlmConfig;

/// One request: instructions for the model plus the text to work on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmPrompt {
    pub system: String,
    pub user: String,
    pub max_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(feature = "llm"), allow(dead_code))] // builds without Rig only report Unavailable
pub enum LlmError {
    /// No server or model is configured, or this build has no LLM support.
    Unavailable,
    Timeout,
    Provider(String),
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("no LLM server is configured"),
            Self::Timeout => f.write_str("the LLM server did not reply in time"),
            Self::Provider(message) => write!(f, "LLM request failed: {message}"),
        }
    }
}

/// A configured model endpoint. Cheap to clone; safe to move into tasks.
#[derive(Clone)]
pub struct LlmClient {
    timeout: Duration,
    #[cfg(feature = "llm")]
    model: rig_core::Model<rig_core::providers::openai::wire::Chat>,
}

impl std::fmt::Debug for LlmClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmClient")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl LlmClient {
    /// A client for `config`, or `None` when no server and model are set or
    /// this build was compiled without the `llm` feature.
    pub fn from_config(config: &LlmConfig) -> Option<Self> {
        if !config.configured() {
            return None;
        }
        let timeout = Duration::from_secs(u64::from(config.timeout_seconds.max(1)));
        Self::connect(config, timeout)
    }

    #[cfg(feature = "llm")]
    fn connect(config: &LlmConfig, timeout: Duration) -> Option<Self> {
        use rig_core::providers::openai::{wire::OPENAI, OpenAIConfig};

        let mut provider = OpenAIConfig::with_key(&OPENAI, config.resolved_api_key())
            .with_base_url(config.base_url.trim().trim_end_matches('/'));
        // Local servers usually take no credential, and llama.cpp rejects an
        // empty `Authorization` header, so send one only when a key is set.
        provider.auth = rig_core::providers::openai::wire::Auth::OptionalBearer;
        let model = provider.client().chat(config.model.trim());
        Some(Self { timeout, model })
    }

    #[cfg(not(feature = "llm"))]
    fn connect(_config: &LlmConfig, _timeout: Duration) -> Option<Self> {
        None
    }

    /// Ask the model and return its text reply.
    pub async fn complete(&self, prompt: LlmPrompt) -> Result<String, LlmError> {
        #[cfg(feature = "llm")]
        {
            use rig_core::completion::CompletionRequest;

            let request = CompletionRequest::new(prompt.user)
                .preamble(prompt.system)
                .max_tokens(prompt.max_tokens)
                .temperature(0.2);
            match tokio::time::timeout(self.timeout, self.model.call(request)).await {
                Err(_) => Err(LlmError::Timeout),
                Ok(Err(error)) => Err(LlmError::Provider(error.to_string())),
                Ok(Ok(response)) => match response.error {
                    Some(error) => Err(LlmError::Provider(error)),
                    None => Ok(response.text()),
                },
            }
        }
        #[cfg(not(feature = "llm"))]
        {
            let _ = prompt;
            Err(LlmError::Unavailable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconfigured_llm_has_no_client() {
        assert!(LlmClient::from_config(&LlmConfig::default()).is_none());
    }

    #[cfg(feature = "llm")]
    #[test]
    fn configured_llm_builds_a_client_without_network_access() {
        let config = LlmConfig {
            base_url: "http://127.0.0.1:9/v1".into(),
            model: "test-model".into(),
            ..LlmConfig::default()
        };
        assert!(LlmClient::from_config(&config).is_some());
    }
}
