use std::{path::PathBuf, process::Command, sync::LazyLock};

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
}

#[derive(Deserialize, Serialize)]
pub(super) struct DetectedProfile {
    pub(super) path: PathBuf,
    pub(super) bridge_profile: Option<SummaryProfile>,
    pub(super) profile: SummaryProfile,
}

impl SummaryProfile {
    pub(crate) fn alternatives(self) -> &'static [Self] {
        const PROFILES: &[SummaryProfile] = &[
            SummaryProfile::UserConfig,
            SummaryProfile::RespectUserConfig,
            SummaryProfile::RespectUserRules,
            SummaryProfile::Minimal,
        ];
        match self {
            Self::Default => PROFILES,
            Self::UserConfig | Self::DefaultSandbox | Self::DefaultProvider => &PROFILES[1..],
            Self::RespectUserConfig => &PROFILES[2..],
            Self::RespectUserRules => &PROFILES[3..],
            Self::Minimal => &[],
        }
    }

    pub(super) fn from_bridge<'a, D>(deserializer: D) -> Result<Option<Self>, D::Error>
    where
        D: serde::Deserializer<'a>,
    {
        // Older apps can still use the bridge environment if a newer script adds a profile.
        let profile = Option::<String>::deserialize(deserializer)?;
        Ok(profile.and_then(|name| serde_json::from_value(name.into()).ok()))
    }

    pub(crate) fn apply(self, command: &mut Command) {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Argument {
            Required(String),
            Optional {
                profiles: Vec<SummaryProfile>,
                args: Vec<String>,
            },
        }
        static ARGS: LazyLock<Vec<Argument>> = LazyLock::new(|| {
            serde_json::from_str(include_str!("summary-args.json"))
                .expect("valid bundled Codex summary arguments")
        });

        for argument in ARGS.iter() {
            match argument {
                Argument::Required(arg) => command.arg(arg),
                Argument::Optional { profiles, args } if profiles.contains(&self) => {
                    command.args(args)
                }
                Argument::Optional { .. } => continue,
            };
        }
    }
}
