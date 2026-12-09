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
    #[serde(default)]
    pub(super) options: ConnectionOptions,
    #[serde(default)]
    pub(super) version: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ConnectionReport {
    pub(super) path: PathBuf,
    pub(super) version: String,
    pub(super) text: String,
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

    pub(super) fn args(self) -> impl Iterator<Item = &'static str> {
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

        // The runtime supplies schema, output path and stdin/argument itself.
        ARGS.iter()
            .flat_map(move |argument| match argument {
                Argument::Required(arg) => std::slice::from_ref(arg),
                Argument::Optional { profiles, args } if profiles.contains(&self) => {
                    args.as_slice()
                }
                Argument::Optional { .. } => &[],
            })
            .map(String::as_str)
            .take_while(|arg| *arg != "--json")
    }

    pub(crate) fn overrides_model(self) -> bool {
        self.args()
            .any(|arg| arg.starts_with("model_provider=") || matches!(arg, "-m" | "--model"))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ConnectionOptions {
    pub plain_output: bool,
    pub prompt_argument: bool,
    pub inline_schema: bool,
    pub app_work_directory: bool,
    pub login_shell: bool,
    pub no_model_overrides: bool,
}

impl ConnectionOptions {
    pub(super) fn apply_profile(self, profile: SummaryProfile, command: &mut Command) {
        let mut args = profile.args().peekable();
        while let Some(arg) = args.next() {
            if self.no_model_overrides
                && (matches!(arg, "-m" | "--model")
                    || (matches!(arg, "-c" | "--config")
                        && args.peek().is_some_and(|value| {
                            value.starts_with("model_provider=") || value.starts_with("model=")
                        })))
            {
                args.next();
                continue;
            }
            command.arg(arg);
        }
    }
}
