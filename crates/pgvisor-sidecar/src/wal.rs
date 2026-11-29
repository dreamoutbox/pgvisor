use std::env;

use anyhow::Result;
use pgvisor_core::backup::{BackupManager, BackupScheduleConfig};

const DEFAULT_SIDECAR_S3_ENDPOINT: &str = "http://minio:9000";

/// Loads sidecar backup storage configuration from `PGVISOR_S3_*` environment variables,
/// defaulting the endpoint to `http://minio:9000` for in-cluster Docker/Compose deployments.
pub fn sidecar_backup_config_from_env() -> BackupScheduleConfig {
    let mut backup_config = BackupScheduleConfig::from_env();
    if env::var("PGVISOR_S3_ENDPOINT").is_err() {
        backup_config.minio_endpoint = DEFAULT_SIDECAR_S3_ENDPOINT.to_string();
    }
    backup_config
}

/// Executes WAL segment archiving command to remote S3/MinIO storage.
pub async fn run_archive_wal(source_path: &str, file_name: &str) -> Result<()> {
    let cluster_id =
        env::var("PGVISOR_CLUSTER_ID").unwrap_or_else(|_| "pgvisor-cluster".to_string());
    let backup_config = sidecar_backup_config_from_env();

    let operator = backup_config.build_operator().map_err(|e| {
        eprintln!("Failed to build OpenDAL operator for WAL archive: {e}");
        anyhow::anyhow!("{e}")
    })?;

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

/// Executes WAL segment restore command from remote S3/MinIO storage.
pub async fn run_restore_wal(file_name: &str, target_path: &str) -> Result<()> {
    let cluster_id =
        env::var("PGVISOR_CLUSTER_ID").unwrap_or_else(|_| "pgvisor-cluster".to_string());
    let backup_config = sidecar_backup_config_from_env();

    let operator = backup_config.build_operator().map_err(|e| {
        eprintln!("Failed to build OpenDAL operator for WAL restore: {e}");
        anyhow::anyhow!("{e}")
    })?;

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
