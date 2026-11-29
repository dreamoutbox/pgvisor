use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::cli::UpArgs;
use crate::config::{ClusterServices, EnvFile};
use crate::docker::{CommandExecutor, ComposeRunner, HealthWaiter, PreflightChecker};
use crate::error::CliError;

/// Executes `pgvisor up` to start the cluster and wait for healthchecks.
pub struct UpCommand<'a> {
    executor: &'a dyn CommandExecutor,
    poll_interval: Duration,
}

impl<'a> UpCommand<'a> {
    /// Creates an `UpCommand` with the default 1-second health poll interval.
    pub fn new(executor: &'a dyn CommandExecutor) -> Self {
        Self {
            executor,
            poll_interval: Duration::from_secs(1),
        }
    }

    /// Overrides the healthcheck poll interval (primarily for deterministic tests).
    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }

    /// Verifies setup files, runs preflight checks, starts containers, and prints connection info.
    pub fn execute(&self, dir: &Path, args: &UpArgs, silent: bool) -> Result<(), CliError> {
        let compose_file = dir.join("docker-compose.yml");
        if !compose_file.is_file() {
            return Err(CliError::MissingComposeFile(compose_file));
        }

        Self::ensure_env_file(dir, silent)?;
        let compose = ComposeRunner::new(self.executor, dir);

        PreflightChecker::new(self.executor).check_docker()?;
        let env = EnvFile::load_optional(&dir.join(".env"))?;
        let image = env.get_or("PGVISOR_IMAGE", "dreamoutbox/pgvisor:latest");

        if args.build {
            if !Self::has_dockerfile(dir) {
                return Err(CliError::InvalidOption(format!(
                    "`--build` requires a Dockerfile in {} or its parent directory",
                    dir.display()
                )));
            }
            if !silent {
                println!("Building PgVisor Docker images from local source...");
            }
            compose.build()?;
        } else if !compose.image_exists(image)? {
            if !silent {
                println!("Pulling '{image}' from registry...");
            }
            compose.pull()?;
        }

        if !silent {
            println!("Starting PgVisor cluster...");
        }
        compose.up_detached()?;

        let required_services = ClusterServices::required_for_compose(compose.compose_file())?;
        if !silent {
            println!("Waiting for cluster services to become healthy...");
        }
        let waiter = HealthWaiter::new(
            self.executor,
            self.poll_interval,
            Duration::from_secs(args.timeout),
        );
        waiter.wait_for_services(&compose, &required_services)?;

        if !silent {
            Self::print_ready_banner(&env);
        }
        Ok(())
    }

    /// Resolves the advertised PostgreSQL proxy port from `PGVISOR_PROXY_PORT`, `PGVISOR_PORT`, or `"5432"`.
    pub fn resolve_proxy_port(env: &EnvFile) -> &str {
        env.get("PGVISOR_PROXY_PORT")
            .or_else(|| env.get("PGVISOR_PORT"))
            .unwrap_or("5432")
    }

    /// Formats the post-startup connection banner using resolved environment values.
    pub fn format_ready_banner(env: &EnvFile) -> String {
        let proxy_port = Self::resolve_proxy_port(env);
        let dash_bind = env.get_or("PGVISOR_DASHBOARD_BIND", "127.0.0.1");
        let dash_port = env.get_or("PGVISOR_DASHBOARD_PORT", "8080");
        let db_user = env.get_or("POSTGRES_USER", "postgres");
        let db_pass = env.get_or("POSTGRES_PASSWORD", "<configured-in-.env>");
        let superuser = env.get_or("PGVISOR_SUPERUSER", db_user);

        let mut out = String::with_capacity(640);
        // Writing to an in-memory String cannot fail.
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "========================================================="
        );
        let _ = writeln!(out, "  PgVisor PostgreSQL HA Cluster is Ready!");
        let _ = writeln!(
            out,
            "========================================================="
        );
        let _ = writeln!(out, "  - PostgreSQL L7 Proxy:  localhost:{proxy_port}");
        let _ = writeln!(out, "  - Web Management UI:    http://{dash_bind}:{dash_port}");
        if dash_bind == "127.0.0.1" {
            let _ = writeln!(
                out,
                "  - SSH Tunnel Command:   ssh -L {dash_port}:127.0.0.1:{dash_port} <user>@<server>"
            );
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "--- Connection Details ---");
        let _ = writeln!(
            out,
            "  psql -h localhost -p {proxy_port} -U {db_user} -d postgres"
        );
        let _ = writeln!(
            out,
            "  postgresql://{db_user}:{db_pass}@localhost:{proxy_port}/postgres"
        );
        let _ = writeln!(out);
        let _ = writeln!(out, "--- Dashboard Login ---");
        let _ = writeln!(
            out,
            "  Allowed superuser(s): {superuser} (password in .env)"
        );
        let _ = writeln!(out);
        let _ = writeln!(out, "--- Cluster Management ---");
        let _ = writeln!(out, "  pgvisor status | logs | restart | down | clean");
        let _ = writeln!(
            out,
            "========================================================="
        );
        out
    }

    fn ensure_env_file(dir: &Path, silent: bool) -> Result<(), CliError> {
        let env_path = dir.join(".env");
        let example_path = dir.join(".env.example");
        if !env_path.is_file() && example_path.is_file() {
            fs::copy(&example_path, &env_path).map_err(|source| CliError::Io {
                path: dir.join(".env"),
                source,
            })?;
            if !silent {
                println!(
                    "Copied {} to {}.",
                    example_path.display(),
                    env_path.display()
                );
            }
        }
        Ok(())
    }

    fn has_dockerfile(dir: &Path) -> bool {
        dir.join("Dockerfile").is_file()
            || dir.parent().is_some_and(|p| p.join("Dockerfile").is_file())
    }

    fn print_ready_banner(env: &EnvFile) {
        print!("{}", Self::format_ready_banner(env));
    }
}
