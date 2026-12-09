use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::store::Store;

pub struct AppPaths {
    pub root: PathBuf,
    pub models: PathBuf,
    _lock: File,
}

impl AppPaths {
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
