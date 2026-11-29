use std::sync::Arc;

use pgvisor_core::backup::BackupScheduleConfig;
use tracing::warn;

use super::sidecar_client::SidecarClient;

const UNCONFIGURED_STORAGE_LABEL: &str = "not configured";

/// Shared state for the standalone UI-only PgVisor dashboard service.
#[derive(Clone)]
pub struct ClientDashboardState {
    pub sidecar_client: Arc<SidecarClient>,
    pub cluster_id: String,
    pub storage_endpoint: String,
    pub storage_bucket: String,
    pub retention_days: u32,
    pub keep_count: Option<usize>,
}

impl ClientDashboardState {
    /// Creates [`ClientDashboardState`] connected to `sidecar_client`.
    pub fn new(sidecar_client: Arc<SidecarClient>, cluster_id: impl Into<String>) -> Self {
        let legacy = BackupScheduleConfig::detected_legacy_s3_env_vars();
        if !legacy.is_empty() {
            warn!(
                legacy_vars = %legacy.join(", "),
                "Dashboard detected unsupported legacy S3_* env var(s); rename them to PGVISOR_S3_*"
            );
        }

        let storage_endpoint = std::env::var("PGVISOR_S3_ENDPOINT")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                warn!("PGVISOR_S3_ENDPOINT is not set; dashboard will display storage endpoint as unconfigured");
                UNCONFIGURED_STORAGE_LABEL.to_string()
            });
        let storage_bucket = std::env::var("PGVISOR_S3_BUCKET")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                warn!("PGVISOR_S3_BUCKET is not set; dashboard will display storage bucket as unconfigured");
                UNCONFIGURED_STORAGE_LABEL.to_string()
            });
        let retention_days = std::env::var("PGVISOR_BACKUP_RETENTION_DAYS")
            .or_else(|_| std::env::var("BACKUP_RETENTION_DAYS"))
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(7);
        let keep_count = std::env::var("PGVISOR_BACKUP_KEEP_COUNT")
            .or_else(|_| std::env::var("BACKUP_KEEP_COUNT"))
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(Some(10), |n| if n == 0 { None } else { Some(n) });

        Self {
            sidecar_client,
            cluster_id: cluster_id.into(),
            storage_endpoint,
            storage_bucket,
            retention_days,
            keep_count,
        }
    }
}
