use std::{process::Command, sync::LazyLock};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryProfile {
    #[default]
    Default,
    UserConfig,
    DefaultSandbox,
    DefaultProvider,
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

    pub(crate) fn apply(self, command: &mut Command) {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Argument {
            Required(String),
            Optional {
                drop_from: SummaryProfile,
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
                Argument::Optional { drop_from, args } if self < *drop_from => command.args(args),
                Argument::Optional { .. } => continue,
            };
        }
    }
}
