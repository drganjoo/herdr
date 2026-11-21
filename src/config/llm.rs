use serde::Deserialize;

/// `[llm]`: the language model herdr uses for its own features, such as
/// agent summaries. Any server that speaks the OpenAI chat completions API
/// works, including Ollama and llama.cpp.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    /// Base URL of an OpenAI-compatible API, including the `/v1` suffix.
    /// Empty disables every LLM feature.
    pub base_url: String,
    /// Model name sent with each request.
    pub model: String,
    /// Bearer token, when the server needs one. Prefer `api_key_env`.
    pub api_key: String,
    /// Environment variable that holds the bearer token. Wins over `api_key`.
    pub api_key_env: String,
    /// Seconds to wait for one reply before giving up. Default: 30.
    pub timeout_seconds: u16,
    pub summaries: LlmSummariesConfig,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            api_key_env: String::new(),
            timeout_seconds: 30,
            summaries: LlmSummariesConfig::default(),
        }
    }
}

impl LlmConfig {
    /// True when a server and model are configured.
    pub fn configured(&self) -> bool {
        !self.base_url.trim().is_empty() && !self.model.trim().is_empty()
    }

    /// The bearer token: the named environment variable, else `api_key`.
    #[cfg_attr(not(feature = "llm"), allow(dead_code))] // only the Rig client reads it
    pub fn resolved_api_key(&self) -> String {
        let name = self.api_key_env.trim();
        if !name.is_empty() {
            if let Ok(value) = std::env::var(name) {
                return value;
            }
        }
        self.api_key.clone()
    }
}

/// `[llm.summaries]`: one-line agent titles written from the user's prompt
/// and the agent's reply after each turn.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmSummariesConfig {
    /// Summarize agent turns. Needs `[llm]` `base_url` and `model`. Default: true.
    pub enabled: bool,
    /// Hard limit on a summary's length in characters. Default: 60.
    pub max_chars: u16,
    /// Words the model is asked to stay within. Default: 8.
    pub max_words: u16,
    /// Append each summary to a journal so titles survive restarts and you
    /// can review what each agent did. Default: true.
    pub journal: bool,
}

impl Default for LlmSummariesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_chars: 60,
            max_words: 8,
            journal: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_config_is_unconfigured_by_default() {
        let config = LlmConfig::default();
        assert!(!config.configured());
        assert!(config.summaries.enabled);
        assert_eq!(config.summaries.max_chars, 60);
    }

    #[test]
    fn llm_config_parses_server_model_and_summary_limits() {
        let config: LlmConfig = toml::from_str(
            r#"
base_url = "http://192.0.2.10:11434/v1"
model = "qwen3-coder:30b"
timeout_seconds = 10

[summaries]
max_chars = 40
journal = false
"#,
        )
        .expect("llm config");
        assert!(config.configured());
        assert_eq!(config.timeout_seconds, 10);
        assert_eq!(config.summaries.max_chars, 40);
        assert!(!config.summaries.journal);
        assert_eq!(config.summaries.max_words, 8);
    }

    #[test]
    fn api_key_env_wins_over_inline_key() {
        let config = LlmConfig {
            api_key: "inline".into(),
            api_key_env: "HERDR_TEST_LLM_KEY_THAT_IS_NOT_SET".into(),
            ..LlmConfig::default()
        };
        assert_eq!(config.resolved_api_key(), "inline");
    }
}
