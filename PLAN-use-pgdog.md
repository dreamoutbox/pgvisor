# Plan: Replace `pgvisor-proxy` with PgDog (`experimental/use-pgdog`)

## Agreed Design Decisions

- **Branch & Retirement**: Work on git branch `experimental/use-pgdog`. Move `crates/pgvisor-proxy` to `./trash/pgvisor-proxy` and remove it from the Cargo workspace and `Dockerfile` so Rust does not check or build it while preserving reference code.
- **Packaging**: Use upstream `ghcr.io/pgdogdev/pgdog` directly in Docker Compose / Swarm / `pgvisor setup` with mounted `pgdog.toml` and `users.toml`.
- **Port & Read/Write Splitting**: Listen on port `5432` inside PgDog (`port = 5432`) for drop-in compatibility. Use `role = "auto"` for all cluster nodes and `read_write_split = "include_primary_if_replica_banned"` so reads hit standbys when healthy and fall back to the primary if all standbys are down.
- **Dynamic Events**: Keep PgDog pure (no custom sidecar watcher). Failover and switchover rely on `role = "auto"` (`pg_is_in_recovery()`). Scale-out (`add-node`) updates `pgdog.toml` and reloads PgDog (`SIGHUP` / admin `RELOAD;`). Restore relies on PgDog healthchecks/reconnects first; only add an admin `RECONNECT;` hook if restore tests surface stale pooled connections.
- **Authentication**: Enable `passthrough_auth = "enabled_plain"` alongside a default `postgres` entry in `users.toml` so dynamically created PostgreSQL roles work without editing `users.toml`.
- **TLS**: Mount PEM cert/key files into PgDog via a TLS-enabled `pgdog.toml` (`tls_certificate`, `tls_private_key`, `tls_client_required = true`) rather than auto-generating certs inside the proxy container.
- **Scope**: Full migration across Docker Compose, TLS, test compose generator & integration tests, `pgvisor-cli` setup templates, Docker Swarm stacks, examples, and docs.

---

### Phase 1: Create branch and retire `pgvisor-proxy` crate [STATUS: DONE]
- Goal: Isolate `pgvisor-proxy` in `./trash/` so the Rust workspace and Docker image build cleanly without it.
- Tasks:
  - [x] Create and check out git branch `experimental/use-pgdog`.
  - [x] Move `crates/pgvisor-proxy` to `trash/pgvisor-proxy`.
  - [x] Remove `"crates/pgvisor-proxy"` from workspace `members` in `Cargo.toml` and add `"trash"` to workspace `exclude` (plus add `trash/` to `.dockerignore`).
  - [x] Remove `-p pgvisor-proxy` and `COPY --from=builder .../pgvisor-proxy` from `Dockerfile`.
  - [x] Check `crates/pgvisor-core/src/protocol/tracker.rs` for unused proxy-only code (keep `protocol/message.rs` and `pgwire` since `pgvisor-core::pg_client` and `pgvisor-sidecar` still use them).
- Done when: `cargo nextest run --test-threads 1 --fail-fast` passes and `./dev-docker-build-image.sh` builds `dreamoutbox/pgvisor:latest` without `pgvisor-proxy`.

### Phase 2: Add PgDog config and wire root `docker-compose.yml` [STATUS: TODO]
- Goal: Run upstream `ghcr.io/pgdogdev/pgdog` as the cluster SQL proxy in root `docker-compose.yml`.
- Tasks:
  - [ ] Create `pgdog/pgdog.toml` with `port = 5432`, `read_write_split = "include_primary_if_replica_banned"`, `passthrough_auth = "enabled_plain"`, tuned healthcheck/ban timeouts for fast failover, and `[[databases]]` entries for `pgvisor-node1`, `pgvisor-node2`, and `pgvisor-node3` (`name = "postgres"`, `role = "auto"`).
  - [ ] Create `pgdog/users.toml` with the default `postgres` user entry (`all_databases = true`).
  - [ ] Replace the `pgvisor-proxy` service definition in `docker-compose.yml` to use `ghcr.io/pgdogdev/pgdog` (pinned image tag), mounting `./pgdog/pgdog.toml:/pgdog/pgdog.toml:ro` and `./pgdog/users.toml:/pgdog/users.toml:ro`, exposing `5432:5432`, and keeping `container_name: pgvisor-proxy` for script/test compatibility.
  - [ ] Remove unused `proxy_tls_data` volume from non-TLS `docker-compose.yml` if no longer referenced.
- Done when: `docker compose up -d` starts cleanly; via `localhost:5432`, `SELECT pg_is_in_recovery()` returns `t` (standby), writes (`CREATE TABLE`/`INSERT`) succeed on the leader, and a newly created SQL role can authenticate through PgDog.

### Phase 3: Migrate TLS configuration and `test-tls.sh` [STATUS: TODO]
- Goal: Support client-to-PgDog TLS using mounted PEM certificates and keep TLS integration tests green.
- Tasks:
  - [ ] Create `pgdog/pgdog.tls.toml` extending the base config with `tls_certificate`, `tls_private_key`, and `tls_client_required = true`.
  - [ ] Update `docker-compose.with-tls.yml` so `pgvisor-proxy` uses `ghcr.io/pgdogdev/pgdog` with mounted `pgdog.tls.toml`, `users.toml`, and `./certs/proxy.crt` + `./certs/proxy.key`.
  - [ ] Update `scripts/generate_test_composes.py` (`tls` profile) and `tests/test-tls.sh` to generate/mount PEM certificates (e.g., via `dev-generate-ssl.sh` or test-scoped cert generation before `cluster_up`) and verify PgDog TLS handshake (`sslmode=require`, plain rejection, `openssl s_client -starttls postgres`) instead of asserting proxy self-generation in `/var/lib/postgresql/tls`.
- Done when: `./tests/test-tls.sh` passes end-to-end.

### Phase 4: Regenerate test composes and verify integration tests [STATUS: TODO]
- Goal: Migrate all 24 generated test profiles and integration tests to PgDog and verify routing, failover, scale-out, and restore behavior.
- Tasks:
  - [ ] Update `scripts/generate_test_composes.py` to rewrite `./pgdog:` volume paths to `../pgdog:`, update the `proxy-failover-proxy2` overlay to use `ghcr.io/pgdogdev/pgdog`, and regenerate all `composes/docker-compose.*.yml`.
  - [ ] Update `tests/test-add-node.sh` to supply a 4-node `pgdog.toml` and trigger PgDog reload (`kill -HUP` / admin `RELOAD;`) after `pgvisor-node4` joins.
  - [ ] Run and fix any PgDog-specific assertions in routing/transaction/failover/auth tests (`test-routing.sh`, `test-transaction.sh`, `test-proxy-failover.sh`, `test-users-permissions.sh`, `test-failover.sh`, `test-switchover.sh`, `test-double-failure.sh`, `test-restart-leader.sh`).
  - [ ] Run restore/PITR tests (`test-backup-restore.sh`, `test-incremental-pitr.sh`, `test-promoted-restore.sh`, `test-timeline-divergence.sh`, `test-restore-failure-rollback.sh`); if stale pooled connections occur after timeline rewind, add an admin `RECONNECT;` call during restore coordination.
  - [ ] Update helper/dev scripts that reference `pgvisor-proxy` internals (`tests/lib/helper.sh`, `dev-dump-logs.sh`, `dev-loadtest.sh`).
- Done when: `./test.sh` passes across the Docker Compose integration test suite.

### Phase 5: Update `pgvisor-cli` setup templates and CLI tests [STATUS: TODO]
- Goal: Make `pgvisor setup` generate a PgDog-backed cluster (`docker-compose.yml`, `pgdog.toml`, `users.toml`).
- Tasks:
  - [ ] Add `pgdog.toml` and `users.toml` templates in `crates/pgvisor-cli/src/setup/` (one type per file per repo conventions) parameterized with `POSTGRES_USER`, `POSTGRES_PASSWORD`, and TLS options.
  - [ ] Update `crates/pgvisor-cli/src/setup/compose_template.rs`, `setup_command.rs`, `env_template.rs`, and `commands/up_command.rs` to write `pgdog.toml` + `users.toml` and render the `ghcr.io/pgdogdev/pgdog` service.
  - [ ] Update CLI tests (`crates/pgvisor-cli/tests/setup_command_test.rs`, `cli_args_test.rs`, `lifecycle_commands_test.rs`) and `tests/test-cli-setup.sh`.
- Done when: `cargo nextest run --test-threads 1 --fail-fast -p pgvisor-cli` and `./tests/test-cli-setup.sh` pass.

### Phase 6: Migrate Docker Swarm stacks, examples, and documentation [STATUS: TODO]
- Goal: Bring Swarm deployments, examples, and documentation in sync with PgDog.
- Tasks:
  - [ ] Update `stacks/docker-stack.yml`, `stacks/docker-stack.add-node.yml`, and `tests/lib/swarm-helper.sh` to run `ghcr.io/pgdogdev/pgdog` with mounted/Swarm-config `pgdog.toml` and `users.toml`.
  - [ ] Update `examples/docker-compose.yml`, `examples/docker-compose.add-node4.yml`, `examples/docker-compose.demo-app.yml`, and `examples/demo_app/` to use PgDog.
  - [ ] Update documentation (`README.md`, `ARCHITECTURE.md`, `DEVELOPMENT.md`, `AGENTS.md`, `docs/src/content/docs/*.mdx`, `knowledges/proxy-sidecar-communication.md`, `knowledges/tls-certificate-deployment-models.md`, `.agents/path-lookup/proxy.md`, and `TODO.md`).
- Done when: Swarm tests (`tests/test-swarm-*.sh`) pass and `rg "pgvisor-proxy"` shows no unintended stale binary/crate references outside `trash/` and historical plans/postmortems.

---

## Unknowns, risks, assumptions

- **Dynamic databases**: PgDog requires each database name (e.g., `postgres`) to be listed in `pgdog.toml` `[[databases]]`. If any test or example creates and connects to a custom database via `CREATE DATABASE` through the proxy, it will need a matching `[[databases]]` entry or direct node connection.
- **Failover query buffering**: `pgvisor-proxy` buffered in-flight queries during failover (`pause_client_traffic`). PgDog uses healthchecks, `role = "auto"`, and replica banning (`ban_timeout`), which may briefly return connection errors during primary cutover — verify whether failover tests need retry adjustments or PgDog timeout tuning (`healthcheck_interval`, `rollback_timeout`, `ban_timeout`).
- **Restore timeline rewind**: After `POST /control/restore`, PostgreSQL restarts on a rewound timeline. If PgDog keeps idle/cached server connections or needs an explicit pool reset, we may need an admin `RECONNECT;` call in Phase 4.
- **Plaintext passthrough auth without TLS**: `passthrough_auth = "enabled_plain"` requests plaintext passwords from clients (PgDog recommends TLS in production). Verify `psql` / `libpq` client compatibility in non-TLS dev/test profiles.
- **Image pinning**: Pin `ghcr.io/pgdogdev/pgdog` to a specific semver release tag (not floating `:latest`) in Phase 2 once we verify the exact latest stable tag and its config schema.
