### If you want to modify SQL proxy routing, pooling, failover detection, or PgDog config, then check:

- `pgdog/pgdog.toml` = Canonical PgDog proxy config (port 5432, `read_write_split = "exclude_primary"`, `passthrough_auth = "enabled_plain"`, LSN checks, healthcheck/ban timeouts, and `role = "auto"` nodes)
- `pgdog/users.toml` = PgDog default `postgres` user mapping (`all_databases = true`)
- `docker-compose.yml` = `pgvisor-proxy` service running `ghcr.io/pgdogdev/pgdog:v0.1.65` with mounted `pgdog.toml` and `users.toml`
- `scripts/generate_test_composes.py` = Generates all 24 test compose profiles and `proxy-failover-proxy2` overlay referencing `../pgdog/`
- `crates/pgvisor-cli/src/setup/pgdog_template.rs` = Generates `pgdog/pgdog.toml` and `pgdog/users.toml` during `pgvisor setup`
- `crates/pgvisor-cli/src/setup/compose_template.rs` = Renders the `pgvisor-proxy` PgDog service in generated `docker-compose.yml`
- `stacks/docker-stack.yml` = Docker Swarm stack deploying PgDog with Swarm `configs` (`pgdog_config`, `pgdog_users`)
- `crates/pgvisor-core/src/protocol/message.rs` = PostgreSQL 3.0 wire protocol codec still used by `pgvisor-core::pg_client` (sidecar/dashboard)
- `trash/pgvisor-proxy/` = Retired custom Rust proxy kept for reference on `experimental/use-pgdog`

### If you want to modify TLS/SSL encryption on the proxy or backend nodes, then check:

- `pgdog/pgdog.tls.toml` = TLS-enabled PgDog config (`tls_certificate`, `tls_private_key`, `tls_client_required = true`)
- `docker-compose.with-tls.yml` = Mounts `pgdog/pgdog.tls.toml`, `pgdog/users.toml`, and `certs/proxy.crt`/`certs/proxy.key` into PgDog
- `crates/pgvisor-core/src/tls.rs` = `TlsCertPair` self-signed certificate generation used by `pgvisor-sidecar` nodes
- `tests/test-tls.sh` = Integration test verifying node cert generation, mounted proxy certs, plain connection rejection, encrypted queries, and `openssl s_client` STARTTLS handshake
- `dev-generate-ssl.sh` = Developer helper script generating local CA, proxy, node, and client certificates
- `knowledges/tls-certificate-deployment-models.md` = Documentation of shared cluster vs per-node certificate deployment and renewal models
