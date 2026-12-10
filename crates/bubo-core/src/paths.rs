use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{
    asr::{AsrModel, DEFAULT_GLOSSARY, TranscribeOptions},
    codex::{BRIDGE_FILE, DEFAULT_SUMMARY_TIMEOUT_SECS, has_current_runtime, model_id},
    store::Store,
    summary::Codex,
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub codex_path: String,
    pub codex_model: String,
    pub summary_timeout_secs: u32,
    pub chinese_prompt: bool,
    pub restore_punctuation: bool,
    pub glossary: Vec<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            codex_path: String::new(),
            codex_model: String::new(),
            summary_timeout_secs: DEFAULT_SUMMARY_TIMEOUT_SECS,
            chinese_prompt: true,
            restore_punctuation: true,
            glossary: DEFAULT_GLOSSARY.lines().map(str::to_owned).collect(),
        }
    }
}

impl Preferences {
    pub fn apply_transcription(&self, options: &mut TranscribeOptions) {
        options.chinese_prompt = self.chinese_prompt;
        options.glossary.clone_from(&self.glossary);
    }
}

pub struct AppPaths {
    pub root: PathBuf,
    pub models: PathBuf,
    _lock: File,
}

impl AppPaths {
    pub fn codex(&self) -> io::Result<Codex> {
        let preferences = self.preferences()?;
        let mut codex = if preferences.codex_path.is_empty() {
            Codex::default()
        } else {
            Codex::new(&preferences.codex_path)
        };
        codex.timeout = Duration::from_secs(u64::from(
            preferences
                .summary_timeout_secs
                .min(DEFAULT_SUMMARY_TIMEOUT_SECS),
        ));
        codex.selected_model = model_id(&preferences.codex_model).map(str::to_owned);
        Ok(codex.with_storage(self.root.clone()))
    }

    pub fn has_codex_bridge(&self) -> bool {
        self.root.join(BRIDGE_FILE).is_file()
    }

    pub fn has_codex_runtime(&self) -> bool {
        has_current_runtime(&self.root)
    }

    pub fn asr_model(&self) -> io::Result<AsrModel> {
        match File::open(self.root.join("asr-model.json")) {
            Ok(file) => Ok(serde_json::from_reader(file)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(AsrModel::default()),
            Err(error) => Err(error),
        }
    }

    pub fn set_asr_model(&self, model: AsrModel) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(file.as_file_mut(), &model)?;
        file.as_file().sync_all()?;
        file.persist(self.root.join("asr-model.json"))?;
        File::open(&self.root)?.sync_all()
    }

    pub fn preferences(&self) -> io::Result<Preferences> {
        match File::open(self.root.join("preferences.json")) {
            Ok(file) => Ok(serde_json::from_reader(file)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Preferences::default()),
            Err(error) => Err(error),
        }
    }

    pub fn set_preferences(&self, preferences: &Preferences) -> io::Result<()> {
        if preferences.summary_timeout_secs == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "纪要生成超时至少为 1 秒",
            ));
        }
        if !preferences.codex_model.is_empty() && model_id(&preferences.codex_model).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Codex 模型名格式无效",
            ));
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(file.as_file_mut(), preferences)?;
        file.as_file().sync_all()?;
        file.persist(self.root.join("preferences.json"))?;
        File::open(&self.root)?.sync_all()
    }

    pub fn open(root: &Path) -> Result<(Self, Store), Box<dyn std::error::Error>> {
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("workspace.lock"))?;
        lock.try_lock().map_err(|error| {
            io::Error::other(format!(
                "无法锁定应用数据目录，请关闭其他 Bubo 实例：{error}"
            ))
        })?;
        let audio = root.join("meetings");
        let store = Store::open(root.join("meetings.sqlite3"), &audio)?;
        for entry in fs::read_dir(audio)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".wav-import-")
                && entry.file_type()?.is_dir()
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        let models = root.join("models");
        Ok((
            Self {
                root,
                models,
                _lock: lock,
            },
            store,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_turbo_and_persists_model_selection() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, store) = AppPaths::open(dir.path()).unwrap();
        assert_eq!(paths.asr_model().unwrap(), AsrModel::LargeV3Turbo);
        paths.set_asr_model(AsrModel::Base).unwrap();
        drop((paths, store));

        let (paths, _) = AppPaths::open(dir.path()).unwrap();
        assert_eq!(paths.asr_model().unwrap(), AsrModel::Base);
        paths.set_asr_model(AsrModel::LargeV3Turbo).unwrap();
        assert_eq!(paths.asr_model().unwrap(), AsrModel::LargeV3Turbo);
    }

    #[test]
    fn loads_existing_preferences_and_persists_summary_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, _) = AppPaths::open(dir.path()).unwrap();
        fs::write(
            paths.root.join("preferences.json"),
            r#"{"glossary":["SSQ"]}"#,
        )
        .unwrap();
        let mut preferences = paths.preferences().unwrap();
        assert_eq!(preferences.glossary, ["SSQ"]);
        assert_eq!(preferences.summary_timeout_secs, 300);
        preferences.summary_timeout_secs = 90;
        paths.set_preferences(&preferences).unwrap();
        assert_eq!(paths.codex().unwrap().timeout, Duration::from_secs(90));
        preferences.summary_timeout_secs = 0;
        assert!(paths.set_preferences(&preferences).is_err());
        assert_eq!(paths.preferences().unwrap().summary_timeout_secs, 90);
    }
}
