//! Where the restart state of the accounts lives (plan 09, stage A).
//!
//! Each account owns a directory with a few small documents, written through
//! [`JsonStateFile`]: `positions.json` and `day_start.json` for an account on
//! the AI loop, `grid-<figi>.json` for every grid instrument. Nothing here
//! decides what is stored — the owners do — this module only names the files,
//! so that a restart looks where the previous run wrote.

use mb_config::TradingConfig;
use mb_execution::{JsonStateFile, StateBackend};
use mb_store::PostgresSyncClient;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const DEFAULT_STATE_DIR: &str = "data/state";

/// The state directory of account `index`: `state_dir` from the config (`data/state`
/// by default, next to the decision memory the example config keeps in `data/`)
/// plus one subdirectory per account.
///
/// The key is what the config says — the account id when there is one, else the
/// broker — with the account's position appended: a sandbox account only gets
/// its number once the broker hands it out, and two accounts may share a
/// placeholder id.
pub fn account_state_dir(config: &TradingConfig, index: usize) -> PathBuf {
    let account = config
        .accounts
        .get(index)
        .expect("account_state_dir: index within config.accounts");
    let name = account
        .account_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .unwrap_or(&account.broker);
    let root = config.state_dir.as_deref().unwrap_or(DEFAULT_STATE_DIR);
    Path::new(root).join(format!("{}-{index}", path_component(name)))
}

/// Stable identifier of account `index` in `runtime_state`: the same
/// `name-index` stem as its state directory.
pub fn account_state_id(config: &TradingConfig, index: usize) -> String {
    account_state_dir(config, index)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("account-{index}"))
}

/// Attach the Postgres `runtime_state` backend to a stage-A JSON document when
/// a database is configured; without one the document stays on disk.
pub fn attach_backend(
    file: JsonStateFile,
    backend: Option<&Arc<dyn StateBackend>>,
    account_id: &str,
    key: &str,
) -> JsonStateFile {
    match backend {
        Some(backend) => file.with_backend(backend.clone(), account_id, key),
        None => file,
    }
}

/// The sync state backend over [`PostgresSyncClient`]: `runtime_state` rows
/// written/read through the dedicated writer thread.
pub struct PostgresStateBackend {
    client: PostgresSyncClient,
}

impl PostgresStateBackend {
    pub fn new(client: PostgresSyncClient) -> Self {
        Self { client }
    }
}

impl StateBackend for PostgresStateBackend {
    fn load(&self, account_id: &str, key: &str) -> anyhow::Result<Option<serde_json::Value>> {
        self.client.load_state(account_id, key)
    }

    fn save(&self, account_id: &str, key: &str, value: &serde_json::Value) -> anyhow::Result<()> {
        self.client.save_state(account_id, key, value)
    }
}

/// Open positions of an account on the AI loop, with their stop ids.
pub fn positions_file(dir: &Path) -> JsonStateFile {
    JsonStateFile::new(dir.join("positions.json"))
}

/// The daily-loss anchor of an account on the AI loop.
pub fn day_start_file(dir: &Path) -> JsonStateFile {
    JsonStateFile::new(dir.join("day_start.json"))
}

/// The book of the grid on `figi`: its live orders by level, its state and its
/// daily-loss anchor.
pub fn grid_file(dir: &Path, figi: &str) -> JsonStateFile {
    JsonStateFile::new(dir.join(format!("grid-{}.json", path_component(figi))))
}

/// `raw` reduced to letters, digits, `-` and `_`, so that it is one path
/// component whatever an account id or a FIGI contains.
fn path_component(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "account".to_string()
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> TradingConfig {
        let account = |id: Option<&str>, broker: &str| {
            let id = id
                .map(|id| format!("\"{id}\""))
                .unwrap_or_else(|| "null".to_string());
            format!(
                r#"{{ "account_id": {id}, "broker": "{broker}", "instruments": [],
                    "strategy": {{ "strategy": "grid", "parameters": {{
                      "interval_size": "1h", "days_back_to_consider": 30,
                      "quantity_limit": 1, "check_interval": 60 }} }} }}"#
            )
        };
        let accounts = [
            account(Some("main"), "tinkoff"),
            account(None, "finam"),
            account(Some("main/id with space"), "tinkoff"),
        ];
        serde_json::from_str(&format!(
            r#"{{ "type": "trading_config", "credential": {{ "token": "t" }},
                "mode": "sandbox", "accounts": [{}] }}"#,
            accounts.join(",")
        ))
        .unwrap()
    }

    #[test]
    fn every_account_gets_its_own_stable_directory() {
        let cfg = config();
        let dirs: Vec<PathBuf> = (0..3).map(|i| account_state_dir(&cfg, i)).collect();
        assert_eq!(dirs[0], Path::new("data/state/main-0"));
        // No account id: the broker names the directory.
        assert_eq!(dirs[1], Path::new("data/state/finam-1"));
        // A repeated or exotic id stays one path component and never collides.
        assert_eq!(dirs[2], Path::new("data/state/main_id_with_space-2"));
        assert_ne!(dirs[0], dirs[2]);
    }

    #[test]
    fn state_dir_from_the_config_replaces_the_default() {
        let mut cfg = config();
        cfg.state_dir = Some("/var/lib/bot".to_string());
        assert_eq!(account_state_dir(&cfg, 0), Path::new("/var/lib/bot/main-0"));
    }

    #[test]
    fn files_are_named_after_what_they_hold() {
        let dir = Path::new("data/state/main-0");
        assert_eq!(positions_file(dir).path(), dir.join("positions.json"));
        assert_eq!(day_start_file(dir).path(), dir.join("day_start.json"));
        assert_eq!(
            grid_file(dir, "BBG004730N88").path(),
            dir.join("grid-BBG004730N88.json")
        );
        assert_eq!(
            grid_file(dir, "a/b").path(),
            dir.join("grid-a_b.json"),
            "a FIGI that is not a plain name stays one path component"
        );
    }
}
