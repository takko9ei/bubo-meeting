use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryProfile {
    Default,
    UserConfig,
    DefaultSandbox,
    DefaultProvider,
    #[default]
    RespectUserConfig,
    RespectUserRules,
    Minimal,
    LocalJson,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ConnectionReport {
    pub(super) path: PathBuf,
    pub(super) version: String,
    pub(super) text: String,
    pub(super) model: String,
}

impl SummaryProfile {
    pub(super) fn from_bridge<'a, D>(deserializer: D) -> Result<Option<Self>, D::Error>
    where
        D: serde::Deserializer<'a>,
    {
        // Older apps can still use the bridge environment if a newer script adds a profile.
        let profile = Option::<String>::deserialize(deserializer)?;
        Ok(profile.and_then(|name| serde_json::from_value(name.into()).ok()))
    }
}
