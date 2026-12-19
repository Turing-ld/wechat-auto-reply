use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::models::{
    ContactsFile, TaskSnapshot, CONTACTS_SCHEMA_VERSION, TASK_SCHEMA_VERSION,
};

pub const CONTACTS_FILE_NAME: &str = "contacts.json";
pub const TASK_FILE_NAME: &str = "task.json";

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("读写文件失败 ({path}): {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("序列化 JSON 失败: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("原子替换文件失败 ({path}): {source}")]
    Persist {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("文件 {file_name} 已损坏或版本不受支持，已保留原件并拒绝覆盖: {reason}")]
    PreservedFileProtected { file_name: String, reason: String },
}

#[derive(Debug, Clone)]
pub enum FileLoadStatus<T> {
    Missing,
    Loaded(T),
    Corrupted { path: PathBuf, message: String },
    UnsupportedVersion {
        path: PathBuf,
        found_version: u32,
        expected_version: u32,
    },
}

/// Atomically writes `value` as pretty JSON to `path` by writing to a temp file in the same
/// directory, calling `sync_all`, and persisting (atomic rename/replace).
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), StorageError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| StorageError::Io {
        path: parent.display().to_string(),
        source,
    })?;

    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');

    let mut tmp = NamedTempFile::new_in(parent).map_err(|source| StorageError::Io {
        path: parent.display().to_string(),
        source,
    })?;
    tmp.write_all(&bytes).map_err(|source| StorageError::Io {
        path: tmp.path().display().to_string(),
        source,
    })?;
    tmp.as_file().sync_all().map_err(|source| StorageError::Io {
        path: tmp.path().display().to_string(),
        source,
    })?;
    tmp.persist(path).map_err(|err| StorageError::Persist {
        path: path.display().to_string(),
        source: err.error,
    })?;
    sync_parent_dir(parent);
    Ok(())
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}

fn load_versioned_json<T: DeserializeOwned>(
    path: &Path,
    expected_version: u32,
) -> FileLoadStatus<T> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return FileLoadStatus::Missing;
        }
        Err(err) => {
            return FileLoadStatus::Corrupted {
                path: path.to_path_buf(),
                message: format!("无法读取文件: {}", err),
            }
        }
    };
    let val: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(err) => {
            return FileLoadStatus::Corrupted {
                path: path.to_path_buf(),
                message: format!("JSON 格式错误: {}", err),
            }
        }
    };
    let version = match val.get("version").and_then(|v| v.as_u64()) {
        Some(v) => match u32::try_from(v) {
            Ok(ver) => ver,
            Err(_) => {
                return FileLoadStatus::Corrupted {
                    path: path.to_path_buf(),
                    message: format!("version 字段超出范围: {}", v),
                }
            }
        },
        None => {
            return FileLoadStatus::Corrupted {
                path: path.to_path_buf(),
                message: "缺少整数 version 字段".to_string(),
            }
        }
    };
    if version != expected_version {
        return FileLoadStatus::UnsupportedVersion {
            path: path.to_path_buf(),
            found_version: version,
            expected_version,
        };
    }
    match serde_json::from_value::<T>(val) {
        Ok(parsed) => FileLoadStatus::Loaded(parsed),
        Err(err) => FileLoadStatus::Corrupted {
            path: path.to_path_buf(),
            message: format!("数据结构不符合 v{} 规范: {}", expected_version, err),
        },
    }
}

#[derive(Debug, Clone)]
pub struct LocalStore {
    data_dir: PathBuf,
    contacts_protected_reason: Option<String>,
    task_protected_reason: Option<String>,
}

impl LocalStore {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            contacts_protected_reason: None,
            task_protected_reason: None,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn contacts_path(&self) -> PathBuf {
        self.data_dir.join(CONTACTS_FILE_NAME)
    }

    pub fn task_path(&self) -> PathBuf {
        self.data_dir.join(TASK_FILE_NAME)
    }

    pub fn contacts_protected_reason(&self) -> Option<&str> {
        self.contacts_protected_reason.as_deref()
    }

    pub fn task_protected_reason(&self) -> Option<&str> {
        self.task_protected_reason.as_deref()
    }

    pub fn load_contacts(&mut self) -> FileLoadStatus<ContactsFile> {
        let status = load_versioned_json::<ContactsFile>(&self.contacts_path(), CONTACTS_SCHEMA_VERSION);
        self.contacts_protected_reason = match &status {
            FileLoadStatus::Corrupted { message, .. } => Some(message.clone()),
            FileLoadStatus::UnsupportedVersion {
                found_version,
                expected_version,
                ..
            } => Some(format!(
                "不支持的文件版本 {}（当前仅支持 {}）",
                found_version, expected_version
            )),
            FileLoadStatus::Missing | FileLoadStatus::Loaded(_) => None,
        };
        status
    }

    pub fn load_task(&mut self) -> FileLoadStatus<TaskSnapshot> {
        let status = load_versioned_json::<TaskSnapshot>(&self.task_path(), TASK_SCHEMA_VERSION);
        self.task_protected_reason = match &status {
            FileLoadStatus::Corrupted { message, .. } => Some(message.clone()),
            FileLoadStatus::UnsupportedVersion {
                found_version,
                expected_version,
                ..
            } => Some(format!(
                "不支持的文件版本 {}（当前仅支持 {}）",
                found_version, expected_version
            )),
            FileLoadStatus::Missing | FileLoadStatus::Loaded(_) => None,
        };
        status
    }

    pub fn save_contacts(&self, contacts: &ContactsFile) -> Result<(), StorageError> {
        if let Some(reason) = &self.contacts_protected_reason {
            return Err(StorageError::PreservedFileProtected {
                file_name: CONTACTS_FILE_NAME.to_string(),
                reason: reason.clone(),
            });
        }
        atomic_write_json(&self.contacts_path(), contacts)
    }

    pub fn save_task(&self, task: &TaskSnapshot) -> Result<(), StorageError> {
        if let Some(reason) = &self.task_protected_reason {
            return Err(StorageError::PreservedFileProtected {
                file_name: TASK_FILE_NAME.to_string(),
                reason: reason.clone(),
            });
        }
        atomic_write_json(&self.task_path(), task)
    }

    /// Removes only `task.json`, leaving `contacts.json` untouched.
    /// Refuses to delete a corrupted or unsupported-version `task.json` so the original is preserved.
    pub fn clear_task(&self) -> Result<(), StorageError> {
        if let Some(reason) = &self.task_protected_reason {
            return Err(StorageError::PreservedFileProtected {
                file_name: TASK_FILE_NAME.to_string(),
                reason: reason.clone(),
            });
        }
        let path = self.task_path();
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StorageError::Io {
                path: path.display().to_string(),
                source,
            }),
        }
    }
}
