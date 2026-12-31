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
};

/// A JSON document on disk that holds one piece of restart state.
#[derive(Debug, Clone)]
pub struct JsonStateFile {
    path: PathBuf,
}

impl JsonStateFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stored document; `None` when there is none yet.
    ///
    /// A document that cannot be read or parsed is an error rather than
    /// `None`: the caller starts without the state, but hears about it.
    pub fn load<T: DeserializeOwned>(&self) -> Result<Option<T>> {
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

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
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
