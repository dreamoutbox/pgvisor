# Plan: Migrate Lifecycle Operations, README, and Scripts from `pgvisorctl.sh` to `pgvisor-cli`

Scope:
1. Ensure the native Rust `pgvisor` CLI (`crates/pgvisor-cli`) cleanly supports every lifecycle operation documented in `README.md` (`logs`, `logs <service>`, `status`, `restart`, `down`, `clean`) as well as running against `examples/`.
2. Update shell scripts still referencing `examples/pgvisorctl.sh` (`demo-launcher-entrypoint.sh`) to use the native `pgvisor` CLI.
3. Remove `pgvisorctl.sh` usage docs from `README.md` (and remaining docs) and recommend the native Rust `pgvisor` CLI binary instead.

## Current State Audit

`crates/pgvisor-cli` already implements `setup`, `up`, `down` (`stop` alias), `restart`, `status`, `logs` (with `--no-follow`, `--tail`, and service filters), `clean` (with confirmation prompt and `-y`/`--yes`), and global `-C`/`--dir` + `-s`/`--silent` flags.

Four concrete gaps remain before `examples/pgvisorctl.sh` can be retired:
1. **Ctrl-C on `pgvisor logs` returns an error**: `SystemCommandExecutor::run_interactive` (`crates/pgvisor-cli/src/docker/system_command_executor.rs`) treats any non-zero exit (including `SIGINT` signal 2 / exit code `130`) as `Err(CliError::CommandFailed)`, printing an error when users stop tailing logs.
2. **`pgvisor logs <service> --tail <N>` flag ordering**: `LogsArgs.services` (`crates/pgvisor-cli/src/cli/logs_args.rs`) uses `trailing_var_arg = true`, capturing flags placed after a service name into `services`, which causes `docker compose logs` to reject them.
3. **`pgvisor -C examples up --build` fails**: `UpCommand::execute` (`crates/pgvisor-cli/src/commands/up_command.rs`) requires `<dir>/Dockerfile`, whereas `examples/docker-compose.yml` uses `build.context: ..` (`../Dockerfile`).
4. **`.env` bootstrap and port banner parity for `examples/`**: `UpCommand::execute` does not copy `<dir>/.env.example` to `<dir>/.env` when `.env` is absent, and `print_ready_banner` only checks `PGVISOR_PROXY_PORT` instead of falling back to `PGVISOR_PORT` (used in `examples/docker-compose.yml`).

All shell scripts referencing `examples/pgvisorctl.sh`:
- `demo-launcher-entrypoint.sh` (only active shell script caller; `examples/run-demo-app.sh` invokes `docker compose` directly).

---

### Phase 1: Harden `pgvisor-cli` Lifecycle Parity and `examples/` Support [STATUS: DONE]
- Goal: Fix interactive `logs` UX, `logs` argument parsing, and `examples/` `up` parity so every operation from `README.md` and `examples/pgvisorctl.sh` works cleanly through `pgvisor`.
- Tasks:
  - [x] Update `SystemCommandExecutor::run_interactive` (`crates/pgvisor-cli/src/docker/system_command_executor.rs`) so `SIGINT` termination (Unix `ExitStatusExt::signal() == Some(2)` or exit code `130`) returns `Ok(0)` instead of `CliError::CommandFailed`.
  - [x] Remove `trailing_var_arg = true` on `LogsArgs.services` (`crates/pgvisor-cli/src/cli/logs_args.rs`) so `--no-follow` and `--tail` work before or after service names (e.g., `pgvisor logs pgvisor-proxy --tail 50`).
  - [x] Update `UpCommand::execute` (`crates/pgvisor-cli/src/commands/up_command.rs`) to:
    - Allow `--build` when either `<dir>/Dockerfile` or `<dir>/../Dockerfile` exists.
    - Copy `<dir>/.env.example` to `<dir>/.env` if `.env` is missing and `.env.example` exists, before constructing `ComposeRunner` and loading `EnvFile`.
    - Fall back from `PGVISOR_PROXY_PORT` to `PGVISOR_PORT` to `"5432"` in `print_ready_banner`.
  - [x] Add unit tests in `crates/pgvisor-cli/tests/cli_args_test.rs` and `crates/pgvisor-cli/tests/lifecycle_commands_test.rs` covering `logs` flag-after-service parsing, `up --build` with parent `Dockerfile`, `.env.example` auto-copy on `up`, and `PGVISOR_PORT` banner fallback.
  - [x] Extend `tests/test-cli-setup.sh` to run `pgvisor -C "${TMP_DIR}" logs --no-follow --tail 5` and `pgvisor -C "${TMP_DIR}" logs --no-follow --tail 5 pgvisor-proxy`.
- Done when: `cargo nextest run --test-threads 1 --fail-fast -p pgvisor-cli` and `cargo clippy -p pgvisor-cli --all-targets` pass cleanly.

### Phase 2: Migrate Shell Scripts from `examples/pgvisorctl.sh` to `pgvisor` CLI [STATUS: DONE]
- Goal: Replace all shell script references to `examples/pgvisorctl.sh` with the native `pgvisor` CLI binary and retire the legacy script.
- Tasks:
  - [x] Add an `install_pgvisor_cli` function in `demo-launcher-entrypoint.sh` that ensures `pgvisor` is available:
    1. Reuse `pgvisor` if already in `PATH`.
    2. Otherwise download the pre-built static musl release archive (`pgvisor-${PGVISOR_CLI_VERSION}-${ARCH}-unknown-linux-musl.tar.gz`) + `SHA256SUMS` from GitHub Releases (supporting `x86_64` and `aarch64`, defaulting `PGVISOR_CLI_VERSION` to `1.0.0` with `--cli-version` / env override), verify checksum, and install to `/usr/local/bin/pgvisor`.
    3. If download fails and `cargo` is available locally, fall back to `${INSTALL_DIR}/dev-build-cli.sh --release`.
  - [x] Update repo root detection in `demo-launcher-entrypoint.sh` from checking `examples/pgvisorctl.sh` to checking `examples/docker-compose.yml` and `Cargo.toml`.
  - [x] Replace `./pgvisorctl.sh up` and `./pgvisorctl.sh up --build` calls in `demo-launcher-entrypoint.sh` with `pgvisor -C "${INSTALL_DIR}/examples" up` and `pgvisor -C "${INSTALL_DIR}/examples" up --build`.
  - [x] Update comments, log messages, and the generated `DEMO_INFO.txt` / `/etc/motd` instructions in `demo-launcher-entrypoint.sh` (`status`, `logs`, `down`, `clean -y`) to use `pgvisor -C ${install_dir}/examples <cmd>`.
  - [x] Delete `examples/pgvisorctl.sh` (unless a thin deprecation shim is preferred; see assumptions).
- Done when: `bash -n demo-launcher-entrypoint.sh` succeeds and `rg "pgvisorctl" --glob "*.sh"` returns zero matches.

### Phase 3: Remove `pgvisorctl` Docs from `README.md` and Align Supporting Documentation [STATUS: DONE]
- Goal: Remove all `pgvisorctl.sh` usage instructions from `README.md` (and companion docs) and document the native Rust `pgvisor` CLI as the recommended tool for setup and lifecycle management.
- Tasks:
  - [x] Update `README.md`:
    - Update the Quick Start binary download `VERSION` from `0.4.0` to `1.0.0` (matching `crates/pgvisor-cli/Cargo.toml` and tag `v1.0.0`).
    - Remove the `Quick Start (From Repo Examples)` `./pgvisorctl.sh` section, recommending the native `pgvisor` CLI (with a short note that repo clones can also run `pgvisor -C examples up` or `docker compose -f examples/docker-compose.yml up -d`).
    - Update `Cluster Lifecycle & Operations` to use `pgvisor` (`pgvisor logs`, `pgvisor logs pgvisor-proxy`, `pgvisor status`, `pgvisor restart`, `pgvisor down`, `pgvisor clean`, plus `-C /opt/pgvisor` usage).
  - [x] Update remaining docs referencing `./pgvisorctl.sh` for consistency:
    - `DEVELOPMENT.md` (note on line 141 and project tree on line 194).
    - `examples/demo_app/README.md` (`pgvisor -C examples up`).
    - `docs/src/content/docs/quick-start.mdx`, `docs/src/content/docs/restore.mdx`, and `docs/src/pages/index.astro` (replace `./pgvisorctl.sh` commands with `pgvisor` CLI and bump `VERSION` to `1.0.0`).
    - Check off `fix ./pgvisorctl.sh usages leftover` in `TODO.md`.
  - [x] Update `.agents/path-lookup/cli.md` with any updated paths or lifecycle details.
- Done when: `rg "pgvisorctl" README.md DEVELOPMENT.md examples/ docs/` returns zero matches, `README.md` recommends `pgvisor` across Quick Start and Cluster Lifecycle & Operations, and `cargo nextest run --test-threads 1 --fail-fast` passes.

## Unknowns, Risks, Assumptions

- **Deleting vs. keeping `examples/pgvisorctl.sh`**: The plan assumes deleting `examples/pgvisorctl.sh` in Phase 2 once `demo-launcher-entrypoint.sh` and docs are migrated. If backwards compatibility for external bookmarks/scripts is desired, it can instead be reduced to a 10-line deprecation shim that prints a warning and `exec`s `pgvisor`.
- **Docs site scope (`docs/`)**: In addition to `README.md`, `docs/src/content/docs/quick-start.mdx`, `docs/src/content/docs/restore.mdx`, `docs/src/pages/index.astro`, `DEVELOPMENT.md`, and `examples/demo_app/README.md` also reference `./pgvisorctl.sh` (tracked in `TODO.md`). Phase 3 updates all of them; narrow to `README.md` only if you want docs site edits deferred.
- **GitHub Release binary availability for `demo-launcher-entrypoint.sh`**: Assumes release tag `v1.0.0` (or the value passed via `PGVISOR_CLI_VERSION`) publishes `pgvisor-<ver>-<target>.tar.gz` and `SHA256SUMS` from `.github/workflows/ci.yml`. Local dev runs without a published release fall back to `./dev-build-cli.sh --release` when `cargo` is present.
