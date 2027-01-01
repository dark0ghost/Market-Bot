//! State that must survive a restart (plan 09, stage A).
//!
//! [`JsonStateFile`] is one small JSON document per owner — the open positions
//! of an account, the book of one grid — rewritten whole on every change. The
//! documents hold a few kilobytes at most, so a synchronous write costs less
//! than the bookkeeping of a debounced one; and it completes before the next
//! `await`, which is what makes the state complete when a crash interrupts the
//! tick.

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

/// A place where restart state is kept besides the JSON file (plan 09, stage
/// C): the `runtime_state` table in Postgres. Synchronous like the file, so
/// the owners (`PositionTracker`, `GridBot`, the daily-loss anchor) do not
/// change their timing: a save completes before the next `await`.
pub trait StateBackend: Send + Sync {
    fn load(&self, account_id: &str, key: &str) -> Result<Option<serde_json::Value>>;
    fn save(&self, account_id: &str, key: &str, value: &serde_json::Value) -> Result<()>;
}

#[derive(Clone)]
struct RemoteState {
    backend: Arc<dyn StateBackend>,
    account_id: String,
    key: String,
}

/// A JSON document that holds one piece of restart state. On disk by default;
/// with a [`StateBackend`] attached the same document lives in `runtime_state`
/// instead (the file is only read once to migrate stage-A state).
#[derive(Clone)]
pub struct JsonStateFile {
    path: PathBuf,
    remote: Option<RemoteState>,
}

impl std::fmt::Debug for JsonStateFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonStateFile")
            .field("path", &self.path)
            .field("remote", &self.remote.is_some())
            .finish()
    }
}

impl JsonStateFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            remote: None,
        }
    }

    /// Store this document in `runtime_state(account_id, key)` instead of the
    /// file. `path` is kept as the migration source from stage A.
    pub fn with_backend(
        mut self,
        backend: Arc<dyn StateBackend>,
        account_id: impl Into<String>,
        key: impl Into<String>,
    ) -> Self {
        self.remote = Some(RemoteState {
            backend,
            account_id: account_id.into(),
            key: key.into(),
        });
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stored document; `None` when there is none yet.
    ///
    /// A document that cannot be read or parsed is an error rather than
    /// `None`: the caller starts without the state, but hears about it.
    pub fn load<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        if let Some(remote) = &self.remote {
            if let Some(value) = remote.backend.load(&remote.account_id, &remote.key)? {
                return serde_json::from_value(value)
                    .with_context(|| format!("parse state {}/{}", remote.account_id, remote.key))
                    .map(Some);
            }
            // One-time migration from stage-A JSON state: read it, mirror it
            // into the backend and keep going.
            let json: serde_json::Value = match fs::read(&self.path) {
                Ok(bytes) => serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse state {}", self.path.display()))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => {
                    return Err(e).with_context(|| format!("read state {}", self.path.display()));
                }
            };
            remote
                .backend
                .save(&remote.account_id, &remote.key, &json)?;
            return serde_json::from_value(json)
                .with_context(|| format!("parse state {}/{}", remote.account_id, remote.key))
                .map(Some);
        }
        self.load_file()
    }

    fn load_file<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        match fs::read(&self.path) {
            Ok(bytes) => {
                let value = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse state {}", self.path.display()))?;
                Ok(Some(value))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read state {}", self.path.display())),
        }
    }

    /// Write `value` so that the file holds either the previous or the new
    /// document, never a mix: the new one goes to a temporary sibling, is
    /// flushed to disk and renamed over the target.
    pub fn save<T: Serialize>(&self, value: &T) -> Result<()> {
        if let Some(remote) = &self.remote {
            let json = serde_json::to_value(value)
                .with_context(|| format!("serialize state {}", self.path.display()))?;
            return remote.backend.save(&remote.account_id, &remote.key, &json);
        }
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let mut file =
            fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        serde_json::to_writer_pretty(&mut file, value)
            .with_context(|| format!("serialize state {}", self.path.display()))?;
        file.flush()?;
        // The content must reach the disk before the rename replaces the
        // previous document: after a crash the target is old or new, not empty.
        file.sync_all()?;
        fs::rename(&tmp, &self.path).with_context(|| format!("replace {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    /// A private directory per test, removed when the guard drops.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "mb-state-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            Scratch(dir)
        }

        fn file(&self, name: &str) -> JsonStateFile {
            JsonStateFile::new(self.0.join(name))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct Doc {
        day: chrono::NaiveDate,
        equity: f64,
    }

    #[test]
    fn missing_document_is_none() {
        let scratch = Scratch::new();
        assert_eq!(scratch.file("a.json").load::<Doc>().unwrap(), None);
    }

    #[test]
    fn document_survives_a_round_trip_through_a_fresh_handle() {
        let scratch = Scratch::new();
        let doc = Doc {
            day: chrono::NaiveDate::from_ymd_opt(2026, 12, 27).unwrap(),
            equity: 1000.0,
        };
        scratch.file("deep/dir/a.json").save(&doc).unwrap();

        // A new process would open the same path with a new handle.
        let same_path = JsonStateFile::new(scratch.0.join("deep/dir/a.json"));
        assert_eq!(same_path.load::<Doc>().unwrap(), Some(doc));
    }

    #[test]
    fn save_replaces_the_previous_document_and_leaves_no_temporary() {
        let scratch = Scratch::new();
        let file = scratch.file("a.json");
        file.save(&vec![1, 2, 3]).unwrap();
        file.save(&vec![4]).unwrap();
        assert_eq!(file.load::<Vec<i32>>().unwrap(), Some(vec![4]));

        let entries: Vec<_> = fs::read_dir(&scratch.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("a.json")]);
    }

    struct MemoryBackend(
        std::sync::Mutex<std::collections::HashMap<(String, String), serde_json::Value>>,
    );
    impl StateBackend for MemoryBackend {
        fn load(&self, account_id: &str, key: &str) -> Result<Option<serde_json::Value>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&(account_id.to_string(), key.to_string()))
                .cloned())
        }
        fn save(&self, account_id: &str, key: &str, value: &serde_json::Value) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .insert((account_id.to_string(), key.to_string()), value.clone());
            Ok(())
        }
    }

    #[test]
    fn backend_replaces_the_file_and_migrates_existing_json_once() {
        use std::sync::Arc;
        let scratch = Scratch::new();
        let legacy = scratch.file("positions.json");
        let doc = Doc {
            day: chrono::NaiveDate::from_ymd_opt(2026, 12, 27).unwrap(),
            equity: 42.0,
        };
        legacy.save(&doc).unwrap();
        let backend = Arc::new(MemoryBackend(std::sync::Mutex::new(Default::default())));
        let remote = JsonStateFile::with_backend(
            JsonStateFile::new(scratch.0.join("positions.json")),
            backend.clone(),
            "acc",
            "positions",
        );
        // File migration: the legacy document is read and mirrored.
        assert_eq!(remote.load::<Doc>().unwrap(), Some(doc.clone()));
        assert!(
            backend
                .0
                .lock()
                .unwrap()
                .contains_key(&("acc".to_string(), "positions".to_string()))
        );
        // A new value goes to the backend, and a fresh handle reads it back.
        let newer = Doc {
            day: doc.day,
            equity: 99.0,
        };
        remote.save(&newer).unwrap();
        let fresh = JsonStateFile::new(scratch.0.join("nowhere.json")).with_backend(
            backend.clone(),
            "acc",
            "positions",
        );
        assert_eq!(fresh.load::<Doc>().unwrap(), Some(newer));
        assert_eq!(
            legacy.load::<Doc>().unwrap(),
            Some(doc),
            "legacy file stays untouched"
        );
    }

    #[test]
    fn unreadable_document_is_an_error_not_an_empty_state() {
        let scratch = Scratch::new();
        let path = scratch.0.join("a.json");
        fs::create_dir_all(&scratch.0).unwrap();
        fs::write(&path, b"{ not json").unwrap();
        let err = JsonStateFile::new(&path).load::<Doc>().unwrap_err();
        assert!(err.to_string().contains("parse state"), "{err:#}");
    }
}
