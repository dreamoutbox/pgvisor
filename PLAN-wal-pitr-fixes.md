# Plan: WAL Archiving, `PGVISOR_S3_*` Env Standardization, and PITR Recovery Fixes

## Overview

Address the four issues identified in `PGVISOR_WAL.md`:
1. Safe, timeline-aware WAL retention pruning (`BackupManager::prune_retention`).
2. Standardize all S3 storage environment variables to `PGVISOR_S3_*` (breaking change, removing legacy `S3_*` names).
3. Fix `RecoveryTarget::Latest` so it creates `recovery.signal` and replays archived WAL.
4. Make shadow recovery timeout configurable (`PGVISOR_RESTORE_TIMEOUT_SECS`), add configurable `archive_timeout`, and perform best-effort `pg_switch_wal()` + archive flush before PITR restores.

---

### Phase 1: Timeline-aware WAL segment parsing & safe retention pruning [STATUS: DONE]
- Goal: Prevent `BackupManager::prune_retention` from deleting `.history` files or WAL segments needed across timeline boundaries.
- Tasks:
  - [x] Create `crates/pgvisor-core/src/backup/wal_segment_name.rs` defining `WalSegmentName { timeline: u32, log_id: u32, seg_id: u32 }` with `parse(&str) -> Option<Self>` matching strict 24-hex-character PostgreSQL WAL segment filenames.
  - [x] Export `WalSegmentName` from `crates/pgvisor-core/src/backup/mod.rs`.
  - [x] Update `BackupManager::prune_retention` in `crates/pgvisor-core/src/backup/manager.rs` to:
    - Skip any object under `clusters/<cluster_id>/wal/` that does not parse as a `WalSegmentName` (preserving `.history`, `.backup`, and `.partial` files).
    - Parse `oldest_retained.start_wal` into `WalSegmentName`; if parsing fails, log a warning and skip WAL pruning rather than deleting blindly.
    - Delete a WAL segment `seg` only when `(seg.log_id, seg.seg_id) < (cutoff.log_id, cutoff.seg_id)` and `seg.timeline <= cutoff.timeline` (and never delete segments on a timeline referenced by a retained snapshot whose `start_wal` is at or before `seg`).
  - [x] Add unit tests in `crates/pgvisor-core/src/backup/wal_segment_name_test.rs` and `crates/pgvisor-core/src/backup/manager.rs` tests covering multi-timeline WAL segments (`00000001...`, `00000002...`), `.history` preservation, and invalid `start_wal` fallback.
- Done when: `cargo nextest run --test-threads 1 --fail-fast -p pgvisor-core` passes with new multi-timeline pruning tests green.

---

### Phase 2: Standardize S3 environment variables to `PGVISOR_S3_*` [STATUS: DONE]
- Goal: Use `PGVISOR_S3_ENDPOINT`, `PGVISOR_S3_BUCKET`, `PGVISOR_S3_ACCESS_KEY`, and `PGVISOR_S3_SECRET_KEY` everywhere (breaking change; drop unprefixed `S3_*` variables) and eliminate duplicated env-loading in `wal.rs`.
- Tasks:
  - [x] Update `BackupScheduleConfig::from_env()` in `crates/pgvisor-core/src/backup/manager.rs` to read only `PGVISOR_S3_ENDPOINT`, `PGVISOR_S3_BUCKET`, `PGVISOR_S3_ACCESS_KEY`, `PGVISOR_S3_SECRET_KEY` (and remove `S3_RETENTION_DAYS` fallback, keeping `PGVISOR_BACKUP_RETENTION_DAYS`).
  - [x] Extract a shared helper in `crates/pgvisor-sidecar/src/wal.rs` (or a small sidecar backup-config helper) that calls `BackupScheduleConfig::from_env()` with the sidecar `http://minio:9000` default when `PGVISOR_S3_ENDPOINT` is unset, and use it in both `crates/pgvisor-sidecar/src/wal.rs` (`run_archive_wal`, `run_restore_wal`) and `crates/pgvisor-sidecar/src/main.rs`.
  - [x] Update `crates/pgvisor-dashboard/src/client/client_dashboard_state.rs` to read `PGVISOR_S3_ENDPOINT` and `PGVISOR_S3_BUCKET`.
  - [x] Update `crates/pgvisor-cli/src/setup/env_template.rs`, `compose_template.rs`, `generated_secrets.rs`, and `crates/pgvisor-cli/tests/setup_command_test.rs` to emit and assert `PGVISOR_S3_*`.
  - [x] Update compose, stack, and helper scripts:
    - `docker-compose.yml`, `docker-compose.with-tls.yml`
    - `examples/docker-compose.yml`, `examples/docker-compose.add-node4.yml`, `examples/scripts/init-s3-bucket.sh`
    - `stacks/docker-stack.yml`, `stacks/docker-stack.add-node.yml`
    - `scripts/init-s3-bucket.sh`, `scripts/lib/s3-common.sh`, `tests/lib/swarm-helper.sh`
    - `dev-take-backups-snapshot-s3.sh`, `dev-import-backups-snapshot-s3.sh`, `dev-inspect-backup.sh`, `dev-inspect-timeline.sh`
    - Regenerate `composes/docker-compose.*.yml` via `scripts/generate_test_composes.py` (updating the generator if it references `S3_*`).
  - [x] Update `DEVELOPMENT.md` references to `PGVISOR_S3_*`.
- Done when: `rg "\bS3_(ENDPOINT|BUCKET|ACCESS_KEY|SECRET_KEY|RETENTION_DAYS)\b" crates/ docker-compose*.yml composes/ examples/ stacks/ scripts/ tests/ dev-*.sh` returns zero matches, and `cargo nextest run --test-threads 1 --fail-fast` passes.

---

### Phase 3: Fix `RecoveryTarget::Latest` archive recovery (`recovery.signal`) [STATUS: DONE]
- Goal: Ensure `RecoveryTarget::Latest` creates `recovery.signal` and configures PostgreSQL to replay all archived WAL segments through promotion.
- Tasks:
  - [x] Add `pub enable_recovery: bool` (default `false`) to `PostgresConfig` in `crates/pgvisor-sidecar/src/config.rs`.
  - [x] Update `ConfigGenerator::write_configs` in `crates/pgvisor-sidecar/src/config.rs` to create `recovery.signal` when `config.enable_recovery || config.recovery_target_time.is_some() || config.recovery_target_xid.is_some()`.
  - [x] Update `ConfigGenerator::write_postgresql_conf` to write `recovery_target_timeline = 'latest'` when `config.enable_recovery` is true and neither `recovery_target_time` nor `recovery_target_xid` is set.
  - [x] Update `PostgresSupervisor::generate_staging_config` in `crates/pgvisor-sidecar/src/supervisor.rs` to set `staging_config.enable_recovery = true` for all `RecoveryTarget` variants (`Time`, `Xid`, `Latest`).
  - [x] Update `PostgresSupervisor::restore_from_snapshot` to clear `enable_recovery = false`, `recovery_target_xid = None`, and `recovery_target_inclusive = None` on `prod_config` before restarting production PostgreSQL.
  - [x] Add unit tests in `crates/pgvisor-sidecar/src/config.rs` and `crates/pgvisor-sidecar/src/supervisor.rs` verifying `RecoveryTarget::Latest` creates `recovery.signal`, writes `restore_command`, `recovery_target_timeline = 'latest'`, and `recovery_target_action = 'promote'`, and cleans recovery fields on production restart.
- Done when: `cargo nextest run --test-threads 1 --fail-fast -p pgvisor-sidecar` passes with new `RecoveryTarget::Latest` unit tests green.

---

### Phase 4: Configurable shadow recovery timeout & `archive_timeout` [STATUS: DONE]
- Goal: Prevent large WAL replays from aborting after 15 seconds and allow periodic WAL flushing on low-traffic clusters.
- Tasks:
  - [x] Add a helper in `crates/pgvisor-sidecar/src/supervisor.rs` reading `PGVISOR_RESTORE_TIMEOUT_SECS` (default `300`, minimum `15`) and pass `timeout_secs * 2` (500 ms interval) to `wait_shadow_ready` in `restore_from_snapshot`.
  - [x] Add `pub archive_timeout_secs: Option<u32>` (default `None`) to `PostgresConfig` in `crates/pgvisor-sidecar/src/config.rs`, populated in `crates/pgvisor-sidecar/src/main.rs` from `PGVISOR_ARCHIVE_TIMEOUT_SECS` (default `60` if unset or `0` to disable).
  - [x] Emit `archive_timeout = <secs>` in `ConfigGenerator::write_postgresql_conf` when `archive_command.is_some()` and `archive_timeout_secs` is `Some(s)` with `s > 0`.
  - [x] Add unit tests covering `PGVISOR_RESTORE_TIMEOUT_SECS` parsing and `archive_timeout` config generation.
- Done when: `cargo nextest run --test-threads 1 --fail-fast -p pgvisor-sidecar` passes and generated `postgresql.conf` includes `archive_timeout` when configured.

---

### Phase 5: Best-effort `pg_switch_wal()` & archive flush before PITR restore [STATUS: DONE]
- Goal: Flush the active WAL segment to S3 before starting targeted PITR recovery so recent transactions are available in object storage.
- Tasks:
  - [x] Add a best-effort helper `flush_leader_wal_to_archive(state: &ApiState)` in `crates/pgvisor-sidecar/src/api/backup/orchestrator.rs` that:
    - Executes `SELECT pg_walfile_name(pg_switch_wal())` on the leader via `state.sql_runner`.
    - Polls `SELECT last_archived_wal FROM pg_stat_archiver` every 500 ms (up to 10 seconds) until `last_archived_wal` reaches or passes the switched segment name (using `WalSegmentName` comparison).
    - Logs a warning and returns without failing if the leader is unreachable, in recovery, or archiver polling times out (so disaster recovery of an unhealthy leader still proceeds).
  - [x] Call `flush_leader_wal_to_archive(state).await` in `restore_backup_locked` when `target.is_some()`, before pausing standbys / launching shadow recovery.
  - [x] Update `PGVISOR_WAL.md` and `.agents/path-lookup/backup.md` to document the new `WalSegmentName` module, `PGVISOR_S3_*` env vars, `PGVISOR_RESTORE_TIMEOUT_SECS`, `PGVISOR_ARCHIVE_TIMEOUT_SECS`, and pre-restore WAL switch.
  - [x] Run full test suite (`cargo nextest run --test-threads 1 --fail-fast`) and verify PITR integration tests (`./tests/test-incremental-pitr.sh`, `./tests/test-timeline-divergence.sh`) if Docker is available.
- Done when: `cargo nextest run --test-threads 1 --fail-fast` passes across the workspace and `PGVISOR_WAL.md` reflects the updated behavior.

---

### Phase 6: Add `PGVISOR_S3_REGION` environment variable support [STATUS: DONE]
- Goal: Make OpenDAL S3 region configurable via `PGVISOR_S3_REGION` (defaulting to `us-east-1`) and align CLI/scripts/compose from `S3_REGION` to `PGVISOR_S3_REGION`.
- Tasks:
  - [x] Add `region: String` (serde default `"us-east-1"`) to `BackupScheduleConfig` in `crates/pgvisor-core/src/backup/manager.rs`, read `PGVISOR_S3_REGION` in `from_env()`, and pass `.region(&self.region)` in `build_operator()`.
  - [x] Switch `S3_REGION` to `PGVISOR_S3_REGION` in `crates/pgvisor-cli/src/setup/env_template.rs`, `compose_template.rs`, `scripts/init-s3-bucket.sh`, `scripts/lib/s3-common.sh`, `examples/scripts/init-s3-bucket.sh`, `examples/docker-compose.yml`, and `examples/docker-compose.add-node4.yml`.
  - [x] Add unit tests in `crates/pgvisor-core/src/backup/manager.rs` and `crates/pgvisor-cli/tests/setup_command_test.rs` asserting `PGVISOR_S3_REGION` parsing and emission.
- Done when: `cargo nextest run --test-threads 1 --fail-fast` passes and `PGVISOR_S3_REGION` flows into OpenDAL `S3::region()`.

---

### Phase 7: Remove silent S3 default fallbacks and warn on missing/legacy env vars [STATUS: DONE]
- Goal: Never silently fall back to `http://minio:9000` / `pgvisor-backups` / `minioadmin` when `PGVISOR_S3_*` vars are missing; emit clear warnings (including legacy `S3_*` detection) instead.
- Tasks:
  - [x] Add `BackupError::ConfigMissing(String)` in `crates/pgvisor-core/src/backup/manager.rs`.
  - [x] Update `BackupScheduleConfig::from_env()` to leave `minio_endpoint`, `minio_bucket`, `access_key`, and `secret_key` empty when their `PGVISOR_S3_*` env vars are unset (no silent dev defaults), add `missing_s3_env_vars(&self)` and `warn_if_unconfigured(&self)` (warning on missing `PGVISOR_S3_*` vars and detecting legacy `S3_*` vars), and have `build_operator()` return `Err(BackupError::ConfigMissing(...))` when any required S3 var is empty.
  - [x] Update `crates/pgvisor-sidecar/src/wal.rs` to remove `DEFAULT_SIDECAR_S3_ENDPOINT` fallback, call `warn_if_unconfigured()`, and emit clear warnings to stderr on missing `PGVISOR_S3_*` / legacy `S3_*` vars in `run_archive_wal` and `run_restore_wal`.
  - [x] Update `crates/pgvisor-dashboard/src/client/client_dashboard_state.rs` to warn when `PGVISOR_S3_ENDPOINT` or `PGVISOR_S3_BUCKET` is missing (noting legacy `S3_*` if set) instead of silently defaulting to `http://minio:9000` / `pgvisor-backups`.
  - [x] Add unit tests verifying missing `PGVISOR_S3_*` vars fail `build_operator()` with `BackupError::ConfigMissing` and return the expected missing var list, and update `PGVISOR_WAL.md`.
- Done when: `cargo nextest run --test-threads 1 --fail-fast` passes across the workspace with no silent S3 credential/endpoint fallbacks in `from_env()` or `wal.rs`.

---

## Unknowns, risks, assumptions

- **`archive_timeout` default (Phase 4):** Assumes `PGVISOR_ARCHIVE_TIMEOUT_SECS` defaults to `60` seconds (set `0` to disable). On idle clusters, a 60s `archive_timeout` only archives a segment if at least one WAL record was written since the last switch (PostgreSQL skips empty switches).
- **`RecoveryTarget::Latest` timeline behavior (Phase 3):** Assumes `recovery_target_timeline = 'latest'` is desired for `Latest` so PostgreSQL follows timeline switches in the archive, whereas `Time` and `Xid` keep `'current'` to avoid accidental cross-timeline overrun.
