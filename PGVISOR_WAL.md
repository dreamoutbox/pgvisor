# PgVisor WAL Archiving & PITR Code Review

## Executive Summary

- **How WAL is uploaded to S3:** PostgreSQL's built-in `archive_command` invokes the `pgvisor-sidecar` binary (`pgvisor-sidecar archive %p %f`), which loads S3 credentials from environment variables and uploads each 16 MB WAL segment to S3-compatible object storage (SeaweedFS/MinIO/S3) via OpenDAL under `clusters/<cluster_id>/wal/<file_name>`.
- **`archive_command` vs. `restore_command`:** **Both** are used. `archive_command` is written to `postgresql.conf` on every node (`archive_mode = on`). `restore_command` (`pgvisor-sidecar restore %f %p`) is written only when `primary_conninfo` is `None` (leader and PITR shadow recovery) and is deliberately suppressed on streaming standbys.
- **How PITR restore works:** Restores run through a **shadow-staging** pipeline on the leader (`<pgdata>_staging` on `port + 1`) while production PostgreSQL stays up. The shadow instance boots with `recovery.signal`, `restore_command`, `recovery_target_timeline = 'current'`, `recovery_target_action = 'promote'`, and either `recovery_target_time` or `recovery_target_xid`. After WAL replay and promotion succeed, the sidecar atomically swaps the staging directory into `PGDATA`, restarts the leader, bumps `restore_epoch` (causing `pgvisor-proxy` to drain pooled connections), and re-clones all standbys via `pg_basebackup`.

---

## 1. How WAL Is Uploaded to S3 Storage

### 1.1 PostgreSQL Configuration

At sidecar startup (`crates/pgvisor-sidecar/src/main.rs`), `pgvisor-sidecar` resolves its own executable path (`env::current_exe()`) and builds `PostgresConfig`:

- `archive_command`: `Some("<sidecar_bin> archive %p %f")`
- `restore_command`: `Some("<sidecar_bin> restore %f %p")`

When `ConfigGenerator::write_postgresql_conf` (`crates/pgvisor-sidecar/src/config.rs`) writes `postgresql.conf`, it sets:

```ini
wal_level = replica
max_wal_senders = 10
wal_keep_size = '1GB'
hot_standby = on
track_commit_timestamp = on
archive_mode = on
archive_command = '<sidecar_bin> archive %p %f'
```

`track_commit_timestamp = on` is enabled so snapshots can record `last_transaction_time` and `last_transaction_xid` via `pg_last_committed_xact()` for PITR validation.

### 1.2 Archive Command Execution & OpenDAL Upload

When PostgreSQL completes a WAL segment (or switches WAL via `pg_switch_wal()`), its archiver process executes `<sidecar_bin> archive %p %f`:

1. **CLI dispatch (`crates/pgvisor-sidecar/src/main.rs`):** Before initializing the HTTP servers or supervisor, `main()` checks `args[1]` for `"archive"` / `"archive-wal"` and calls `wal::run_archive_wal(&args[2], &args[3])`.
2. **S3 operator setup (`crates/pgvisor-sidecar/src/wal.rs`):** `run_archive_wal` calls `BackupScheduleConfig::from_env()` reading `PGVISOR_S3_ENDPOINT`, `PGVISOR_S3_BUCKET`, `PGVISOR_S3_REGION` (default `us-east-1`), `PGVISOR_S3_ACCESS_KEY`, `PGVISOR_S3_SECRET_KEY`, and `PGVISOR_CLUSTER_ID`. If required `PGVISOR_S3_*` variables are missing (or legacy `S3_*` variables are set), it emits a clear warning without falling back to default credentials/endpoints and exits non-zero.
3. **OpenDAL upload (`crates/pgvisor-core/src/backup/manager.rs`):** `BackupManager::archive_wal(source_path, file_name)` opens the local WAL file (`%p`), reads it into a `Vec<u8>`, and writes it to OpenDAL at:
   ```text
   clusters/<cluster_id>/wal/<file_name>
   ```
   A zero exit code tells PostgreSQL the segment is safely archived; any error returns a non-zero exit code so PostgreSQL retries.

### 1.3 Object Storage Layout

`BackupManager` (`crates/pgvisor-core/src/backup/manager.rs`) uses a single bucket (`S3_BUCKET`, default `pgvisor-backups`) with two prefixes per cluster:

| Prefix / Key Pattern | Contents |
|---|---|
| `clusters/<cluster_id>/wal/<file_name>` | Archived 16 MB WAL segments and timeline `.history` / `.backup` files |
| `clusters/<cluster_id>/basebackups/<snapshot_id>.tar.gz` | Physical `pg_basebackup` archive (with `backup_label.old` stripped and `metadata.json` injected) |
| `clusters/<cluster_id>/basebackups/<snapshot_id>.json` | `BasebackupMeta` JSON (`snapshot_id`, `timeline`, `start_wal`, `start_lsn`, `backup_start_date`, `backup_finish_date`, `last_transaction_time`, `last_transaction_xid`, etc.) |

### 1.4 WAL Retention & Pruning

After each new basebackup is saved (`crates/pgvisor-sidecar/src/api/backup/orchestrator.rs`), `BackupManager::prune_retention` (`crates/pgvisor-core/src/backup/manager.rs`) prunes expired basebackups (by `retention_days` and `keep_count`, always retaining at least the newest snapshot) and then deletes WAL objects under `clusters/<cluster_id>/wal/` whose filename compares less than `oldest_retained.start_wal`.

Note: Scheduled `BackupType::Incremental` jobs (`crates/pgvisor-sidecar/src/scheduler.rs`) invoke `create_backup` (which runs `pg_basebackup -Ft -z -X fetch`), while continuous WAL archiving runs independently via PostgreSQL's `archive_command`.

---

## 2. `archive_command` vs. `restore_command` Usage

Both directives are implemented in `crates/pgvisor-sidecar/src/config.rs` and `crates/pgvisor-sidecar/src/wal.rs`:

| Directive | Command Template | Sidecar Handler | Written to `postgresql.conf` When | Behavior |
|---|---|---|---|---|
| `archive_command` | `<sidecar_bin> archive %p %f` | `wal::run_archive_wal` -> `BackupManager::archive_wal` | Always (whenever `config.archive_command` is `Some`, along with `archive_mode = on`) | Uploads `%p` to `clusters/<cluster_id>/wal/%f`. Returns exit code 0 on success. |
| `restore_command` | `<sidecar_bin> restore %f %p` | `wal::run_restore_wal` -> `BackupManager::restore_wal` | Only when `config.primary_conninfo.is_none()` (leader and PITR shadow staging) | Checks `operator.exists()` for `clusters/<cluster_id>/wal/%f`, downloads to `%p` with `sync_all()`, and returns 0. If missing or on error, exits with code `1` (signaling normal end of archived WAL to PostgreSQL). |

### Why Standbys Omit `restore_command`

In `crates/pgvisor-sidecar/src/config.rs`, `write_postgresql_conf` explicitly gates `restore_command`:

```rust
if let Some(restore_cmd) = &config.restore_command {
    // Standbys streaming from primary must NOT use restore_command pointing to
    // shared archive, preventing standby crashes from orphaned/divergent timeline history files.
    if config.primary_conninfo.is_none() {
        conf_content.push_str(&format!("restore_command = '{restore_cmd}'\n"));
    }
}
```

Standbys rely strictly on streaming replication from the primary (`primary_conninfo` + `standby.signal`) and are re-cloned via `pg_basebackup` after any leader restore.

---

## 3. How PITR Restore Works with WAL

### 3.1 End-to-End Architecture

```mermaid
sequenceDiagram
    participant Client as Client / Dashboard
    participant Leader as Leader Sidecar (API + Control)
    participant S3 as S3 / SeaweedFS (OpenDAL)
    participant Shadow as Shadow Postgres (port + 1)
    participant Standby as Standby Sidecars
    participant Proxy as pgvisor-proxy

    Client->>Leader: POST /api/backups/:id/restore or /api/backups/quick-restore
    Leader->>Leader: Acquire cluster backup lock & validate RecoveryTarget
    Leader->>Standby: POST /control/prepare-restore (status=Restoring, pause failover)
    Leader->>S3: Download basebackup .tar.gz + .json
    Leader->>Shadow: Extract to <pgdata>_staging, write recovery.signal + restore_command + recovery_target_*
    Shadow->>S3: pgvisor-sidecar restore %f %p (fetch WAL segments)
    Shadow-->>Leader: Reaches target, promotes, removes recovery.signal
    Leader->>Shadow: pg_ctl stop -m fast
    Leader->>Leader: Stop prod Postgres, atomic rename staging -> PGDATA, restart on port 5432
    Leader->>Leader: Bump restore_epoch
    Leader->>Standby: POST /control/resync (pg_basebackup -Fp -Xs -R from restored leader)
    Proxy->>Leader: Poll /control/status -> detects restore_epoch increase -> pool.drain_all()
```

### 3.2 API Entry Points & Snapshot Selection

All client-facing backup/restore endpoints live in `crates/pgvisor-sidecar/src/api/backup/handlers.rs` (leader-only for mutations):

- `POST /api/backups/:snapshot_id/restore` — Restores a specific snapshot, optionally with a `RecoveryTarget`:
  - `RecoveryTarget::Time(String)` (UTC or RFC 3339 timestamp)
  - `RecoveryTarget::Xid(String)` (positive integer transaction ID)
  - `RecoveryTarget::Latest`
- `POST /api/backups/quick-restore` — Accepts `{ "recovery_target_time": "..." }`, calls `find_best_backup_snapshot` (`crates/pgvisor-sidecar/src/api/backup/helpers.rs`) to pick the newest basebackup with `created_at <= target_time`, and invokes `restore_backup` with `RecoveryTarget::Time`.
- `GET /api/backups/best?target_time=...` — Previews which basebackup snapshot `quick-restore` will choose.
- `GET /api/backups/:snapshot_id/pitr-window` — Returns valid `[min_time, max_time]` bounds (`backup_finish_date` to `now`) and `last_transaction_time` for the dashboard PITR slider.

### 3.3 Pre-Flight Target Validation

Before touching any PostgreSQL process, `crates/pgvisor-core/src/backup/validation.rs` (called from both `orchestrator.rs` and `control/handlers.rs::handle_restore`) enforces:

- **Timestamp parsing & future guard:** Parses RFC 3339 or `YYYY-MM-DD HH:MM:SS` (with single-digit padding) and rejects timestamps more than 10 seconds in the future.
- **Forward-only lower bound (time):** Rejects targets earlier than `backup_finish_date - 60s` (falling back to `backup_start_date` / `created_at`), since PostgreSQL WAL replay can only move forward from a basebackup.
- **Forward-only lower bound (XID):** Rejects non-numeric XIDs or XIDs smaller than `snapshot.last_transaction_xid`.

### 3.4 Cluster Coordination & Failover Suppression

In `crates/pgvisor-sidecar/src/api/backup/orchestrator.rs::restore_backup_locked`:

1. **Cluster lock:** Acquires the leader's in-memory backup lock (`acquire_leader_lock`, returning HTTP 409 Conflict if another backup/restore is running).
2. **Pause standbys:** Sends `POST /control/prepare-restore` to all standby peers so their supervisor status becomes `ProcessStatus::Restoring`, preventing election/failover while the leader restarts.
3. **Execute leader restore:** Runs `handle_restore` locally on the leader (`crates/pgvisor-sidecar/src/control/handlers.rs`). If leader restore fails, sends `POST /control/cancel-restore` to all standbys so they return to `Running` without data loss.
4. **Re-sync standbys:** Because PITR promotes the leader onto a new timeline, standbys cannot resume streaming on the old timeline. The orchestrator sends `POST /control/resync` (up to `MAX_RESYNC_ATTEMPTS = 5`) to each standby, which runs `PostgresSupervisor::resync_from_primary` (`crates/pgvisor-sidecar/src/supervisor.rs`):
   - Waits for the restored primary via `pg_isready` before wiping local data.
   - Clears `PGDATA` and clones fresh data with `pg_basebackup -d <primary_conninfo> -D <data_dir> -Fp -Xs -R`.
   - Restarts PostgreSQL in standby mode (`standby.signal`, no `restore_command`).
5. **Proxy pool drain:** `handle_restore` increments `restore_epoch`. `RestoreEpochTracker` in `crates/pgvisor-proxy/src/restore_epoch_tracker.rs` observes the monotonic epoch increase via `/control/status` and calls `pool.drain_all()` so clients reconnect to the restored timeline.

### 3.5 Shadow-Staged Leader Restore & WAL Replay

`PostgresSupervisor::restore_from_snapshot` (`crates/pgvisor-sidecar/src/supervisor.rs`) performs the actual PITR recovery safely without taking down production until recovery succeeds:

1. **Extract to staging:** Clears/creates `<pgdata>_staging` (mode `0700`), extracts the basebackup tarball via `tar -xzf`, and removes residual `standby.signal`, `postgresql.auto.conf`, and `backup_label.old`.
2. **Build staging config (`generate_staging_config`):** Clones the leader's `PostgresConfig`, sets `port = config.port + 1` (e.g. `5433`), clears `primary_conninfo`, ensures `restore_command = "<sidecar_bin> restore %f %p"`, and applies the target:
   - `RecoveryTarget::Time(t)` -> `recovery_target_time` (converted via `to_postgres_timestamp` from RFC 3339 `T`/`Z` to `YYYY-MM-DD HH:MM:SS[.f]+00`), `recovery_target_timeline = 'current'`, `recovery_target_action = 'promote'`.
   - `RecoveryTarget::Xid(x)` -> `recovery_target_xid`, `recovery_target_inclusive = on`, `recovery_target_timeline = 'current'`, `recovery_target_action = 'promote'`.
   - `RecoveryTarget::Latest` -> `recovery_target_action = 'promote'`.
3. **Write configs & signal file:** `ConfigGenerator::write_configs` writes `postgresql.conf`, `pg_hba.conf`, and creates `recovery.signal` (when `recovery_target_time` or `recovery_target_xid` is set).
4. **Spawn shadow PostgreSQL:** Launches `postgres -D <staging_dir>`. PostgreSQL detects `recovery.signal`, reads `backup_label`, and repeatedly executes `restore_command` (`pgvisor-sidecar restore %f %p`) to fetch archived WAL segments from S3 until the target time/XID is reached, then promotes and removes `recovery.signal`.
5. **Wait for promotion (`wait_shadow_ready`):** Polls up to 30 times (every 500 ms = 15 s) checking for early process exit, waiting for `recovery.signal` to disappear, and verifying `pg_isready` on the shadow port.
   - **On failure:** Stops shadow Postgres, deletes `<pgdata>_staging`, restores supervisor status to `Running`, and leaves production `PGDATA` untouched.
6. **Atomic swap & restart:**
   - Stops shadow Postgres cleanly (`pg_ctl stop -m fast`).
   - Stops production Postgres (`self.stop()`).
   - Renames `PGDATA` -> `<pgdata>_old`, renames `<pgdata>_staging` -> `PGDATA`, removes `<pgdata>_old` and any leftover `recovery.signal`.
   - Clears `primary_conninfo`, `recovery_target_time`, and `recovery_target_action`, then starts production Postgres on port `5432` and waits for `pg_isready`.

---

## 4. Code Review Findings & Resolution Status

1. **`RecoveryTarget::Latest` archive recovery (`recovery.signal`) — Resolved:**
   - Added `enable_recovery: bool` to `PostgresConfig` (`crates/pgvisor-sidecar/src/config.rs`) and set it in `generate_staging_config` for all `RecoveryTarget` variants so `RecoveryTarget::Latest` creates `recovery.signal` and sets `recovery_target_timeline = 'latest'`.
2. **S3 env var consistency, region, & explicit warnings — Resolved:**
   - Standardized all crates, compose/stack files, and scripts on `PGVISOR_S3_ENDPOINT`, `PGVISOR_S3_BUCKET`, `PGVISOR_S3_REGION` (default `us-east-1`), `PGVISOR_S3_ACCESS_KEY`, and `PGVISOR_S3_SECRET_KEY`, and unified `crates/pgvisor-sidecar/src/wal.rs` onto `BackupScheduleConfig::from_env()`.
   - Removed silent `http://minio:9000` / `pgvisor-backups` / `minioadmin` fallbacks when `PGVISOR_S3_*` env vars are unset; sidecar and dashboard now log explicit warnings (and warn when legacy `S3_*` vars are detected).
3. **Shadow recovery timeout & `archive_timeout` — Resolved:**
   - `wait_shadow_ready` now uses `PGVISOR_RESTORE_TIMEOUT_SECS` (default `300` seconds, minimum `15` seconds) instead of a hardcoded 15-second limit.
   - `ConfigGenerator` now writes `archive_timeout` when `PGVISOR_ARCHIVE_TIMEOUT_SECS` is set (default `60` seconds; `0` disables).
4. **Pre-restore WAL flush — Resolved:**
   - `restore_backup_locked` (`crates/pgvisor-sidecar/src/api/backup/orchestrator.rs`) runs a best-effort `SELECT pg_walfile_name(pg_switch_wal())` and polls `pg_stat_archiver.last_archived_wal` (up to 10s) before targeted PITR restores.
5. **Timeline-safe WAL retention pruning — Resolved:**
   - Added `WalSegmentName` (`crates/pgvisor-core/src/backup/wal_segment_name.rs`) so `BackupManager::prune_retention` preserves non-WAL files (`.history`, `.backup`, `.partial`) and compares parsed `(timeline, log_id, seg_id)` safely across timeline boundaries.
