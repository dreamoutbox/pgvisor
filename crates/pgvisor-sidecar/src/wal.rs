use std::env;

use anyhow::Result;
use pgvisor_core::backup::{BackupManager, BackupScheduleConfig};

/// Loads sidecar backup storage configuration from `PGVISOR_S3_*` environment variables
/// and emits warnings if required variables are missing or legacy `S3_*` variables are set.
pub fn sidecar_backup_config_from_env() -> BackupScheduleConfig {
    let backup_config = BackupScheduleConfig::from_env();
    backup_config.warn_if_unconfigured();
    backup_config
}

fn build_wal_operator(operation: &str) -> Result<opendal::Operator> {
    let backup_config = BackupScheduleConfig::from_env();
    let legacy = BackupScheduleConfig::detected_legacy_s3_env_vars();
    if !legacy.is_empty() {
        eprintln!(
            "WARNING: Detected unsupported legacy S3_* env var(s) [{}]; rename them to PGVISOR_S3_*",
            legacy.join(", ")
        );
    }

    let missing = backup_config.missing_s3_env_vars();
    if !missing.is_empty() {
        let msg = format!(
            "S3 storage not configured for WAL {operation}; missing required env var(s): {}",
            missing.join(", ")
        );
        eprintln!("WARNING: {msg}");
        return Err(anyhow::anyhow!("{msg}"));
    }

    backup_config.build_operator().map_err(|e| {
        eprintln!("Failed to build OpenDAL operator for WAL {operation}: {e}");
        anyhow::anyhow!("{e}")
    })
}

/// Executes WAL segment archiving command to remote S3 storage.
pub async fn run_archive_wal(source_path: &str, file_name: &str) -> Result<()> {
    let cluster_id =
        env::var("PGVISOR_CLUSTER_ID").unwrap_or_else(|_| "pgvisor-cluster".to_string());
    let operator = build_wal_operator("archive")?;

    let manager = BackupManager::new(&cluster_id, operator);
    manager
        .archive_wal(source_path, file_name)
        .await
        .map_err(|e| {
            eprintln!("Failed to archive WAL segment {file_name}: {e}");
            anyhow::anyhow!("{e}")
        })?;

    Ok(())
}

/// Executes WAL segment restore command from remote S3 storage.
pub async fn run_restore_wal(file_name: &str, target_path: &str) -> Result<()> {
    let cluster_id =
        env::var("PGVISOR_CLUSTER_ID").unwrap_or_else(|_| "pgvisor-cluster".to_string());
    let operator = match build_wal_operator("restore") {
        Ok(op) => op,
        Err(_) => std::process::exit(1),
    };

    let manager = BackupManager::new(&cluster_id, operator);
    match manager.restore_wal(file_name, target_path).await {
        Ok(true) => Ok(()),
        Ok(false) => {
            // Non-zero exit code informs PostgreSQL that the requested WAL segment was not found in archive
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("Failed to restore WAL segment {file_name}: {e}");
            std::process::exit(1);
        }
    }
}
