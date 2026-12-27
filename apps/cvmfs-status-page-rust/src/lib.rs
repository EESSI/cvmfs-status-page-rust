//! Internal composition API for the static generator and service; unpublished.
mod operations_http;
pub mod service;
pub mod updater;
use status_application::config::ConfigManager;
use status_storage::{Storage, StorageError};
use status_storage_fs::HistoryOptions;
use std::path::Path;
/// Validate all network settings before creating a store or opening a listener.
pub fn load_config(path: &Path) -> anyhow::Result<ConfigManager> {
    let config = ConfigManager::new(
        path.to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid configuration path"))?,
    )?;
    if let Some(external) = &config.config().external_metrics {
        status_sources::validate_external_metrics(external)?;
    }
    Ok(config)
}

pub fn storage(root: &Path, config: &ConfigManager) -> Result<Storage, StorageError> {
    let cfg = config.config();
    let history = cfg.history.enabled.then(|| {
        HistoryOptions::new(
            cfg.history.directory.clone(),
            cfg.history.retention_days_raw,
            cfg.history.retention_days_daily,
            config.expected_repositories(),
        )
    });
    status_storage_fs::open(root, history)
}

#[cfg(test)]
mod legacy_tests;
