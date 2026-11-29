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
2. **S3 operator setup (`crates/pgvisor-sidecar/src/wal.rs`):** `run_archive_wal` reads `S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY`, `S3_SECRET_KEY`, and `PGVISOR_CLUSTER_ID` from the process environment (falling back to MinIO dev defaults) and calls `BackupScheduleConfig::build_operator()`.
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

## 4. Code Review Findings & Caveats

1. **`RecoveryTarget::Latest` does not create `recovery.signal`:**
   - In `crates/pgvisor-sidecar/src/supervisor.rs::generate_staging_config`, `RecoveryTarget::Latest` sets only `recovery_target_action = Some("promote")` (leaving `recovery_target_time` and `recovery_target_xid` as `None`).
   - In `crates/pgvisor-sidecar/src/config.rs::write_configs` (line 147), `recovery.signal` is created only `if config.recovery_target_time.is_some() || config.recovery_target_xid.is_some()`.
   - As a result, a restore with `RecoveryTarget::Latest` will not create `recovery.signal` and PostgreSQL will start from the basebackup without entering archive recovery to replay subsequent WAL segments.
2. **Inconsistent S3 env var lookup in `wal.rs` vs `BackupScheduleConfig::from_env()`:**
   - `BackupScheduleConfig::from_env()` (`crates/pgvisor-core/src/backup/manager.rs`) checks both `S3_*` and `PGVISOR_S3_*` variables.
   - `run_archive_wal` and `run_restore_wal` (`crates/pgvisor-sidecar/src/wal.rs`) only read `S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY`, and `S3_SECRET_KEY`. If a deployment configures only `PGVISOR_S3_*`, basebackups would succeed while `archive_command` and `restore_command` would fall back to `http://minio:9000` / `minioadmin`.
   - `BackupScheduleConfig::build_operator()` also hardcodes `.region("us-east-1")`.
3. **15-second shadow recovery timeout:**
   - `restore_from_snapshot` calls `wait_shadow_ready(..., 30)` with a 500 ms poll interval (15 seconds total). Replaying a large number of archived WAL segments from remote S3 storage could exceed 15 seconds and trigger a rollback even when recovery is making healthy progress.
4. **No automatic `pg_switch_wal()` before restore:**
   - PostgreSQL only runs `archive_command` when a 16 MB WAL segment fills or `pg_switch_wal()` is executed. Recent transactions in the active, unswitched WAL segment are not yet in S3 unless `pg_switch_wal()` is called beforehand (or `archive_timeout` is configured, which `ConfigGenerator` does not currently set).
5. **Lexicographical WAL pruning across timelines:**
   - `BackupManager::prune_retention` (`crates/pgvisor-core/src/backup/manager.rs`, line 469) deletes any object under `clusters/<cluster_id>/wal/` where `wal_file < oldest_retained.start_wal.as_str()`. Because the first 8 hex characters of a WAL filename encode the timeline ID (e.g., `00000001...` vs `00000002...`), after a timeline increment this string comparison will also match and delete older timeline `.history` files or WAL segments needed by snapshots on earlier timelines if `oldest_retained` is on a higher timeline.
