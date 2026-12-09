use std::{env, fs, path::PathBuf};

use serde::Deserialize;
use toml::Table;

use super::{ConnectionOptions, SummaryProfile};

/// Public slugs in the Codex 0.173.0 bundled catalog. Access still requires a live probe.
pub(crate) const FALLBACK_MODELS: &[&str] = &["gpt-6.2-sol", "gpt-6.1-sol", "gpt-6-luna"];

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Selection {
    model: Option<String>,
    model_provider: Option<String>,
}

pub(crate) fn model_id(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
        }))
    .then_some(value)
}

#[derive(Default)]
pub(crate) struct ModelConfig {
    user: Selection,
    websocket_providers: Vec<String>,
}

impl ModelConfig {
    pub(crate) fn read() -> Self {
        let directory = env::var_os("CODEX_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::home_dir().map(|path| path.join(".codex")));
        directory
            .and_then(|path| fs::read_to_string(path.join("config.toml")).ok())
            .and_then(|source| Self::parse(&source))
            .unwrap_or_default()
    }

    fn parse(source: &str) -> Option<Self> {
        let config: Table = toml::from_str(source).ok()?;
        let mut user: Selection = config.clone().try_into().ok()?;
        if let Some(profile) = config
            .get("profile")
            .and_then(toml::Value::as_str)
            .and_then(|name| config.get("profiles")?.get(name))
            .and_then(|profile| Selection::deserialize(profile.clone()).ok())
        {
            user.model = profile.model.or(user.model);
            user.model_provider = profile.model_provider.or(user.model_provider);
        }
        let websocket_providers = config
            .get("model_providers")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flatten()
            .filter(|(name, provider)| {
                !matches!(
                    name.as_str(),
                    "openai"
                        | "amazon-bedrock"
                        | "amazon-bedrock-runtime"
                        | "gcp"
                        | "ollama"
                        | "lmstudio"
                ) && !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                    && provider
                        .get("base_url")
                        .and_then(toml::Value::as_str)
                        .is_none_or(|url| url.starts_with("https://"))
                    && provider
                        .get("supports_websockets")
                        .and_then(toml::Value::as_bool)
                        == Some(true)
            })
            .map(|(name, _)| name.clone())
            .collect();
        Some(Self {
            user,
            websocket_providers,
        })
    }

    pub(crate) fn effective<'a>(
        &'a self,
        profile: SummaryProfile,
        options: ConnectionOptions,
        explicit: Option<&'a str>,
    ) -> (Option<&'a str>, &'a str) {
        let configured = profile != SummaryProfile::Default;
        let forced_provider = !options.no_model_overrides && profile.overrides_provider();
        let provider = if configured && !forced_provider {
            self.user
                .model_provider
                .as_deref()
                .and_then(model_id)
                .unwrap_or("openai")
        } else {
            "openai"
        };
        let model = explicit.or_else(|| configured.then_some(self.user.model.as_deref()).flatten());
        (model.and_then(model_id), provider)
    }

    pub(crate) fn can_force_https(&self, provider: &str) -> bool {
        self.websocket_providers.iter().any(|name| name == provider)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_model_and_provider_names_and_applies_cli_precedence() {
        let config = ModelConfig::parse(
            r#"
            model = 'user-model'
            model_provider = 'custom'
            profile = 'work'
            [profiles.work]
            model = 'work-model'
            [model_providers.custom]
            supports_websockets = true
            experimental_bearer_token = 'secret-value'
            [model_providers.openai]
            supports_websockets = true
            [model_providers.local]
            base_url = 'http://localhost:8000'
            supports_websockets = true
        "#,
        )
        .unwrap();
        let options = ConnectionOptions::default();
        assert_eq!(
            config.effective(SummaryProfile::RespectUserConfig, options, None),
            (Some("work-model"), "custom")
        );
        assert_eq!(
            config.effective(SummaryProfile::UserConfig, options, Some("fixed-model")),
            (Some("fixed-model"), "openai")
        );
        assert_eq!(
            config.effective(SummaryProfile::Default, options, None),
            (None, "openai")
        );
        assert!(config.can_force_https("custom"));
        assert!(!config.can_force_https("openai"));
        assert!(!config.can_force_https("local"));
    }
}
