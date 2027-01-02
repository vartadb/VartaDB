//! CLI entrypoint (`vartadb`) for VartaDB.

#![forbid(unsafe_code)]

use clap::{Parser, Subcommand};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Write as _};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

mod repl;

use repl::{
    append_history, complete_token, default_profiles_path, exit_code_for_error, format_rows_output,
    highlight_query_ansi, is_statement_complete, load_profiles, save_profiles, split_statements,
    ConnectionProfile, OutputFormat,
};
use varta_client::VartaClient;
use varta_core::{format_and_validate_vartaql, DurabilityMode, Engine, EngineConfig};
use varta_security::{EncryptionKey, SecretString};
use varta_storage::{DiskConfig, DiskJournal};

#[derive(Debug, Parser)]
#[command(
    name = "vartadb",
    version,
    about = "VartaDB database CLI (Developer Preview)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Initialize a new VartaDB data directory and encryption key.
    Init {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        key_file: PathBuf,
    },
    /// Start the VartaDB TLS HTTP server.
    Serve {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        key_file: PathBuf,
        #[arg(long, default_value = "127.0.0.1:7443")]
        bind: SocketAddr,
        #[arg(long)]
        tls_cert: Option<PathBuf>,
        #[arg(long)]
        tls_key: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        allow_insecure_loopback_plaintext: bool,
        #[arg(long)]
        owner_user: Option<String>,
        /// Path to a protected file containing the owner bootstrap password (never pass via CLI args).
        #[arg(long)]
        owner_password_file: Option<PathBuf>,
        /// Optional isolated root directory enabling `/v1/admin/backup` and `/v1/admin/restore`.
        #[arg(long)]
        backup_root_dir: Option<PathBuf>,
        /// Optional loopback-only bind address for the experimental PostgreSQL v3 wire listener.
        /// Disabled by default. Shares the single authoritative Engine instance and requires
        /// `--owner-user` + `--owner-password-file`.
        #[arg(long)]
        pgwire_bind: Option<SocketAddr>,
        /// Enable the encrypted durable SecurityCatalog (`VDBSECC1`, `ADR-0027`).
        /// Default is false for legacy migration safety; auto-enforced if catalog files exist on disk.
        #[arg(long, default_value_t = false)]
        durable_security_catalog: bool,
        /// Bounded graceful shutdown drain timeout in seconds (1..=300) for HTTP and PGWire.
        #[arg(long, default_value_t = 10)]
        shutdown_timeout_secs: u64,
        /// Optional maximum concurrent sessions across HTTP and PGWire (1..=65536).
        /// Preserves existing engine and adapter defaults when omitted.
        #[arg(long)]
        max_sessions: Option<usize>,
        /// Explicitly opt in to advertising `sessions_management = "VERIFIED"` and tracking
        /// persistent HTTP login sessions in the unified `SessionRegistry` (for live Studio
        /// Phase 6 qualification). Defaults to `false` (`UNSUPPORTED`) and never bypasses any
        /// auth, RBAC, tenant scoping, CSRF, or session lifecycle check.
        #[arg(long, default_value_t = false)]
        experimental_sessions_management: bool,
    },
    /// Execute a VQL query (or batch `.vql` file) against a running VartaDB server.
    /// Execute a single VartaQL/SQL query or script file against a running VartaDB server.
    Query {
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long)]
        username: Option<String>,
        /// Connection profile name from `~/.vartadb/profiles.json`.
        #[arg(long)]
        profile: Option<String>,
        /// Target database name.
        #[arg(long)]
        database: Option<String>,
        /// Path to a protected file containing the password (or reads from `VARTADB_PASSWORD` / stdin).
        #[arg(long)]
        password_file: Option<PathBuf>,
        #[arg(long)]
        vql: Option<String>,
        /// Path to a `.vql` or `.sql` script file (`-` for stdin).
        #[arg(short = 'f', long)]
        file: Option<PathBuf>,
        /// Query language: `vartaql` (default) or `sql`.
        #[arg(long, default_value = "vartaql")]
        language: String,
        /// Optional negotiated language version (`0.4` default, `0.2-legacy`, or `S1/S2` for SQL).
        #[arg(long, alias = "dialect")]
        language_version: Option<String>,
        /// Output format: `json` (default for query), `table`, or `csv`.
        #[arg(long, alias = "format", default_value = "json")]
        output: String,
        /// Print query execution timing to stderr.
        #[arg(long)]
        timing: bool,
        /// Per-statement execution timeout in milliseconds.
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Stop on first statement error when executing a script file.
        #[arg(long)]
        fail_fast: bool,
        /// Wrap script file execution in a single transaction (`BEGIN`..`COMMIT`, `ROLLBACK` on error).
        #[arg(long)]
        in_txn: bool,
    },
    /// Start an interactive VartaQL/SQL REPL shell against a running VartaDB server.
    Shell {
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long)]
        username: Option<String>,
        /// Connection profile name from `~/.vartadb/profiles.json`.
        #[arg(long)]
        profile: Option<String>,
        /// Target database name.
        #[arg(long)]
        database: Option<String>,
        /// Path to a protected file containing the password (or reads from `VARTADB_PASSWORD` / stdin).
        #[arg(long)]
        password_file: Option<PathBuf>,
        /// Query language: `vartaql` (default) or `sql`.
        #[arg(long, default_value = "vartaql")]
        language: String,
        /// Optional negotiated language version (`0.4` default, `0.2-legacy`, or `S1/S2` for SQL).
        #[arg(long, alias = "dialect")]
        language_version: Option<String>,
        /// Output format: `table` (default for shell), `json`, or `csv`.
        #[arg(long, alias = "format", default_value = "table")]
        output: String,
        /// Show query execution timing on stderr.
        #[arg(long)]
        timing: bool,
        /// Per-statement execution timeout in milliseconds.
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Opt-in path for redacted command history persistence.
        #[arg(long)]
        history_file: Option<PathBuf>,
        /// Disable ANSI syntax highlighting in interactive mode.
        #[arg(long)]
        no_color: bool,
        /// Force interactive prompt output (for cross-platform terminal testing).
        #[arg(long)]
        interactive: bool,
    },
    /// Manage saved connection profiles (never stores passwords or tokens).
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Offline VartaQL v0.4 canonical formatter, scope validator, and `0.2-legacy` migration tool.
    Format {
        #[arg(long)]
        vql: Option<String>,
        /// Path to a `.vql` file containing one statement per non-empty, non-comment line.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Source dialect version (`0.4` default or `0.2-legacy` for semantically equivalent migration).
        #[arg(long, default_value = "0.4")]
        source_version: String,
    },
    /// Create a consistent encrypted backup from a data directory.
    ///
    /// If the directory contains `security_catalog.vdb` or `security_catalog.initialized`,
    /// `--durable-security-catalog`, `--owner-user`, and `--owner-password-file` are mandatory
    /// and must authenticate a principal with `Backup` (or `Admin`) permission.
    Backup {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        key_file: PathBuf,
        #[arg(long)]
        dest_dir: PathBuf,
        #[arg(long)]
        backup_key_file: PathBuf,
        /// Enable durable SecurityCatalog mode (required when catalog files exist in `--data-dir`).
        #[arg(long, default_value_t = false)]
        durable_security_catalog: bool,
        /// Username of a principal with `Backup` or `Admin` permission.
        #[arg(long)]
        owner_user: Option<String>,
        /// Path to a protected file containing the principal's password (never pass via CLI args).
        #[arg(long)]
        owner_password_file: Option<PathBuf>,
    },
    /// Restore a verified encrypted backup (or PITR up to `--to-commit-seq` / `--to-wal-seq`) to a new directory.
    Restore {
        #[arg(long)]
        backup_dir: PathBuf,
        #[arg(long)]
        backup_key_file: PathBuf,
        #[arg(long)]
        target_dir: PathBuf,
        #[arg(long)]
        target_key_file: PathBuf,
        /// Target logical DML commit sequence (`EngineMetrics::latest_commit_seq`) for PITR.
        #[arg(long, conflicts_with_all = ["to_wal_seq", "to_seq"])]
        to_commit_seq: Option<u64>,
        /// Target 1-based physical WAL frame sequence (`EngineMetrics::latest_wal_seq`) for PITR.
        #[arg(long, conflicts_with_all = ["to_commit_seq", "to_seq"])]
        to_wal_seq: Option<u64>,
        /// Legacy alias for `--to-wal-seq` (NOT a DML CommitSeq; see `W71-PITR-SEQ-DRIFT`).
        #[arg(long, conflicts_with_all = ["to_commit_seq", "to_wal_seq"])]
        to_seq: Option<u64>,
    },
    /// Read-only inspection of a VartaDB data directory.
    Inspect {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        key_file: PathBuf,
    },
}

fn read_secret_from_file_or_stdin(path: Option<&PathBuf>) -> Result<SecretString, String> {
    match path {
        Some(p) => {
            let s = fs::read_to_string(p)
                .map_err(|e| format!("failed to read password file '{}': {e}", p.display()))?;
            Ok(SecretString::new(s.trim_end_matches(['\r', '\n'])))
        }
        None => {
            let stdin = io::stdin();
            let mut line = String::new();
            stdin
                .lock()
                .read_line(&mut line)
                .map_err(|e| format!("failed reading password from stdin: {e}"))?;
            Ok(SecretString::new(line.trim_end_matches(['\r', '\n'])))
        }
    }
}

#[derive(Debug, Subcommand)]
enum ProfileAction {
    /// List saved connection profiles.
    List,
    /// Save or update a connection profile (credentials are never persisted).
    Set {
        name: String,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        database: Option<String>,
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        vql_version: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
    },
    /// Remove a saved connection profile.
    Remove { name: String },
}

#[derive(Debug)]
struct CliExit {
    code: u8,
    message: String,
}

impl From<String> for CliExit {
    fn from(message: String) -> Self {
        Self { code: 1, message }
    }
}

impl From<varta_types::VartaError> for CliExit {
    fn from(err: varta_types::VartaError) -> Self {
        Self {
            code: exit_code_for_error(&err),
            message: format!("[SQLSTATE {}] {err}", err.sqlstate()),
        }
    }
}

impl CliExit {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: 2,
            message: message.into(),
        }
    }

    fn varta(err: varta_types::VartaError) -> Self {
        Self::from(err)
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt::init();
    let cli = Cli::parse();

    let res: Result<(), CliExit> = match cli.command {
        Commands::Init { data_dir, key_file } => (|| {
            let key = EncryptionKey::generate();
            fs::write(&key_file, key.as_bytes())
                .map_err(|e| format!("failed to write key file: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("failed to chmod key file: {e}"))?;
            }
            let cfg = DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            };
            let (_journal, rec) = DiskJournal::open(&data_dir, &cfg).map_err(|e| e.to_string())?;
            println!(
                "Initialized VartaDB at '{}' (checkpoint_seq={})",
                data_dir.display(),
                rec.checkpoint_seq
            );
            Ok(())
        })(),
        Commands::Serve {
            data_dir,
            key_file,
            bind,
            tls_cert,
            tls_key,
            allow_insecure_loopback_plaintext,
            owner_user,
            owner_password_file,
            backup_root_dir,
            pgwire_bind,
            durable_security_catalog,
            shutdown_timeout_secs,
            max_sessions,
            experimental_sessions_management,
        } => {
            async {
                if !(1..=300).contains(&shutdown_timeout_secs) {
                    return Err(CliExit::from(format!(
                        "--shutdown-timeout-secs must be between 1 and 300, got {shutdown_timeout_secs}"
                    )));
                }
                let (session_cfg, pg_max_sessions) = match max_sessions {
                    None => (
                        varta_core::SessionRegistryConfig::default(),
                        varta_engine_adapter::AdapterBudgets::default().max_sessions,
                    ),
                    Some(total) => {
                        if !(1..=65_536).contains(&total) {
                            return Err(CliExit::usage(format!(
                                "--max-sessions must be between 1 and 65536, got {total}"
                            )));
                        }
                        let cfg = varta_core::SessionRegistryConfig {
                            max_total_sessions: total,
                            max_sessions_per_tenant: varta_core::DEFAULT_MAX_SESSIONS_PER_TENANT
                                .min(total),
                            max_sessions_per_protocol:
                                varta_core::DEFAULT_MAX_SESSIONS_PER_PROTOCOL.min(total),
                            ..varta_core::SessionRegistryConfig::default()
                        };
                        let pg_cap = cfg.max_sessions_per_protocol.min(cfg.max_total_sessions);
                        (cfg, pg_cap)
                    }
                };
                let drain_timeout = std::time::Duration::from_secs(shutdown_timeout_secs);
                let key = EncryptionKey::load_from_file(&key_file).map_err(|e| e.to_string())?;
                let engine = Engine::open(EngineConfig {
                    durability: DurabilityMode::Disk {
                        data_dir,
                        disk_config: DiskConfig {
                            encryption_key: Some(key),
                            ..DiskConfig::default()
                        },
                    },
                    durable_security_catalog,
                    ..EngineConfig::default()
                })
                .await
                .map_err(|e| e.to_string())?;

                let mut bootstrapped_creds: Option<varta_security::Credentials> = None;
                if let Some(user) = owner_user {
                    let pw = read_secret_from_file_or_stdin(owner_password_file.as_ref())?;
                    match engine.bootstrap_owner(&user, &pw) {
                        Ok(_) => {}
                        Err(err) if err.code == varta_types::ErrorCode::AlreadyExists => {
                            // Verify supplied owner credentials against the persisted security catalog.
                            let _ = engine
                                .authenticate(varta_security::Credentials {
                                    username: user.clone(),
                                    password: pw.clone(),
                                })
                                .await
                                .map_err(|e| e.to_string())?;
                        }
                        Err(err) => return Err(CliExit::from(err.to_string())),
                    }
                    bootstrapped_creds = Some(varta_security::Credentials {
                        username: user,
                        password: pw,
                    });
                }

                // Construct ONE shared ActiveQueryRegistry + SessionRegistry across HTTP and PGWire.
                let active_queries = Arc::new(varta_core::ActiveQueryRegistry::default());
                let session_registry = Arc::new(
                    varta_core::SessionRegistry::with_active_query_registry(
                        session_cfg,
                        Arc::clone(&active_queries),
                    ),
                );

                let mut pgwire_handle = if let Some(pg_bind) = pgwire_bind {
                    if !pg_bind.ip().is_loopback() {
                        return Err(CliExit::from(format!(
                            "experimental --pgwire-bind must be a loopback address, got {pg_bind}"
                        )));
                    }
                    let creds = bootstrapped_creds.ok_or_else(|| {
                        "--pgwire-bind requires --owner-user and --owner-password-file".to_string()
                    })?;
                    let pg_budgets = varta_engine_adapter::AdapterBudgets {
                        max_sessions: pg_max_sessions,
                        ..varta_engine_adapter::AdapterBudgets::default()
                    };
                    let adapter =
                        varta_engine_adapter::ExperimentalEngineAdapter::from_engine_with_registries(
                            engine.clone(),
                            pg_budgets,
                            Arc::clone(&active_queries),
                            Arc::clone(&session_registry),
                        );
                    let pg_cfg = varta_pgwire_proto::PgServerConfig {
                        require_password: Some(creds.password.expose().to_string()),
                        ..varta_pgwire_proto::PgServerConfig::default()
                    };
                    let pg_srv =
                        varta_pgwire_proto::engine_bridge::spawn_bound_loopback_server_with_adapter_graceful(
                            pg_bind, pg_cfg, adapter, creds,
                        )
                        .await
                        .map_err(|e| format!("failed to start PGWire listener: {e}"))?;
                    // Coordinate shared SessionRegistry drain after BOTH listeners finish draining.
                    pg_srv.set_drain_session_registry_on_exit(false);
                    println!(
                        "VartaDB PGWire (experimental, loopback) listening on {}",
                        pg_srv.local_addr
                    );
                    Some(pg_srv)
                } else {
                    None
                };

                let tls_cert_pem = tls_cert
                    .as_ref()
                    .map(|p| fs::read(p).map_err(|e| format!("read tls_cert: {e}")))
                    .transpose()?;
                let tls_key_pem = tls_key
                    .as_ref()
                    .map(|p| fs::read(p).map_err(|e| format!("read tls_key: {e}")))
                    .transpose()?;

                let mut handle = match varta_server::start_server(
                    engine,
                    varta_server::ServerConfig {
                        bind_addr: bind,
                        tls_cert_pem,
                        tls_key_pem,
                        allow_insecure_loopback_plaintext,
                        backup_root_dir,
                        shared_query_registry: Some(Arc::clone(&active_queries)),
                        shared_session_registry: Some(Arc::clone(&session_registry)),
                        drain_session_registry_on_exit: false,
                        experimental_sessions_management,
                        ..varta_server::ServerConfig::default()
                    },
                )
                .await
                {
                    Ok(h) => h,
                    Err(e) => {
                        if let Some(pg) = pgwire_handle.as_mut() {
                            let _ = pg.shutdown_and_wait(std::time::Duration::from_secs(1)).await;
                        }
                        let _ = session_registry.drain_all();
                        return Err(CliExit::from(e.to_string()));
                    }
                };

                println!("VartaDB listening on {}", handle.local_addr);
                let mut signals = ShutdownSignals::install()?;
                let sig = signals.recv().await;
                println!(
                    "VartaDB received {sig}; initiating graceful shutdown (timeout={shutdown_timeout_secs}s)"
                );

                // Stop accepting new connections on BOTH listeners immediately.
                handle.begin_shutdown();
                if let Some(pg) = pgwire_handle.as_mut() {
                    pg.begin_shutdown();
                }

                // Repeated signal immediately cancels active queries and accelerates drain,
                // while still running engine.shutdown_and_wait() for durable lock release.
                let http_force = handle.force_cancel_trigger();
                let pg_force = pgwire_handle.as_ref().map(|pg| pg.force_cancel_trigger());
                let second_sig_watcher = tokio::spawn(async move {
                    let sig2 = signals.recv().await;
                    println!(
                        "VartaDB received repeated {sig2}; cancelling active work and forcing listener drain"
                    );
                    let cancelled_http = http_force.trigger();
                    if let Some(pf) = pg_force {
                        pf.trigger();
                    }
                    cancelled_http
                });

                // Drain PGWire and HTTP concurrently while the shared Engine stays alive.
                let (pg_report, http_report) = match pgwire_handle.as_mut() {
                    Some(pg) => {
                        let (pr, hr) = tokio::join!(
                            pg.shutdown_and_wait(drain_timeout),
                            handle.drain_listeners_and_wait(drain_timeout),
                        );
                        (Some(pr), hr)
                    }
                    None => (None, handle.drain_listeners_and_wait(drain_timeout).await),
                };
                second_sig_watcher.abort();
                // Drain the shared SessionRegistry only after all listeners finish draining.
                let _ = session_registry.drain_all();

                // Shut down secondary databases and primary engine once listeners are closed.
                let engines_shutdown = handle.shutdown_engines().await;
                println!(
                    "VartaDB shutdown complete: http_drained={} http_forced={} http_clean={} pg_drained={} pg_forced={} engines={}",
                    http_report.drained_connections,
                    http_report.forced_connections,
                    http_report.drained_cleanly,
                    pg_report.map_or(0, |r| r.drained_connections),
                    pg_report.map_or(0, |r| r.forced_connections),
                    engines_shutdown,
                );
                Ok(())
            }
            .await
        }
        Commands::Query {
            url,
            ca_cert,
            username,
            profile,
            database,
            password_file,
            vql,
            file,
            language,
            language_version,
            output,
            timing,
            timeout_ms,
            fail_fast,
            in_txn,
        } => {
            async {
                let resolved = resolve_connection_args(
                    profile.as_deref(),
                    url,
                    username,
                    database,
                    Some(language),
                    language_version,
                    ca_cert,
                )?;
                let lang = parse_cli_language(resolved.language.as_deref().unwrap_or("vartaql"))
                    .map_err(CliExit::usage)?;
                let out_fmt = OutputFormat::parse(&output).map_err(CliExit::varta)?;
                let is_sql = lang == varta_protocol::QueryLanguage::Sql;
                let statements: Vec<String> = match (vql, file) {
                    (Some(q), None) => vec![q],
                    (None, Some(path)) => {
                        let content = if path.as_os_str() == "-" {
                            let mut buf = String::new();
                            io::Read::read_to_string(&mut io::stdin(), &mut buf)
                                .map_err(|e| format!("failed reading stdin: {e}"))?;
                            buf
                        } else {
                            fs::read_to_string(&path).map_err(|e| {
                                format!("failed reading script '{}': {e}", path.display())
                            })?
                        };
                        split_statements(&content, is_sql)
                    }
                    _ => {
                        return Err(CliExit::usage("specify exactly one of --vql or --file"));
                    }
                };
                let mut client = connect_and_login(&resolved, password_file.as_ref()).await?;
                if let Some(ref db) = resolved.database {
                    client.set_database(Some(db.clone()));
                }

                let txn_id = if in_txn {
                    Some(client.begin_transaction().await.map_err(CliExit::varta)?)
                } else {
                    None
                };

                let mut first_err: Option<CliExit> = None;
                for stmt in statements {
                    let started = std::time::Instant::now();
                    let res = exec_query_cancellable(
                        &client,
                        txn_id.as_deref(),
                        &stmt,
                        lang,
                        resolved.vql_version.as_deref(),
                        timeout_ms,
                    )
                    .await;
                    let elapsed = started.elapsed();
                    match res {
                        Ok(resp) => {
                            render_query_response(&resp, out_fmt)?;
                            if timing {
                                eprintln!("elapsed: {:.2} ms", elapsed.as_secs_f64() * 1000.0);
                            }
                        }
                        Err(e) => {
                            let exit = CliExit::varta(e);
                            if fail_fast || in_txn {
                                if let Some(ref tid) = txn_id {
                                    let _ = client.rollback_transaction(tid).await;
                                }
                                return Err(exit);
                            }
                            eprintln!("error: {}", exit.message);
                            if first_err.is_none() {
                                first_err = Some(exit);
                            }
                        }
                    }
                }
                if let Some(tid) = txn_id {
                    client
                        .commit_transaction(&tid)
                        .await
                        .map_err(CliExit::varta)?;
                }
                if let Some(err) = first_err {
                    return Err(err);
                }
                Ok(())
            }
            .await
        }
        Commands::Shell {
            url,
            ca_cert,
            username,
            profile,
            database,
            password_file,
            language,
            language_version,
            output,
            timing,
            timeout_ms,
            history_file,
            no_color,
            interactive,
        } => {
            async {
                let resolved = resolve_connection_args(
                    profile.as_deref(),
                    url,
                    username,
                    database,
                    Some(language),
                    language_version,
                    ca_cert,
                )?;
                let mut current_lang =
                    parse_cli_language(resolved.language.as_deref().unwrap_or("vartaql"))
                        .map_err(CliExit::usage)?;
                let mut current_version = resolved.vql_version.clone();
                let mut current_format = OutputFormat::parse(&output).map_err(CliExit::varta)?;
                let mut show_timing = timing;

                let mut client = connect_and_login(&resolved, password_file.as_ref()).await?;
                if let Some(ref db) = resolved.database {
                    client.set_database(Some(db.clone()));
                }

                let hist_path = resolve_history_path(history_file);
                let is_interactive_term = io::IsTerminal::is_terminal(&io::stdin()) || interactive;
                let is_tty = is_interactive_term && !no_color;
                eprintln!(
                    "Connected to VartaDB. Language: {:?}. Type '\\help' for meta-commands.",
                    current_lang
                );

                let stdin = io::stdin();
                let mut active_txn: Option<String> = None;
                let mut buffer = String::new();
                loop {
                    let lang_tag = match current_lang {
                        varta_protocol::QueryLanguage::VartaQl => "vql",
                        varta_protocol::QueryLanguage::Sql => "sql",
                    };
                    let db_tag = client.current_database().unwrap_or("default");
                    if is_interactive_term {
                        if buffer.is_empty() {
                            if active_txn.is_some() {
                                eprint!("vartadb({db_tag})[{lang_tag}](txn)> ");
                            } else {
                                eprint!("vartadb({db_tag})[{lang_tag}]> ");
                            }
                        } else {
                            eprint!("   ...> ");
                        }
                        let _ = io::stderr().flush();
                    }

                    let mut line = String::new();
                    let n = stdin
                        .read_line(&mut line)
                        .map_err(|e| format!("stdin read failed: {e}"))?;
                    if n == 0 {
                        if !buffer.trim().is_empty() {
                            let stmt = std::mem::take(&mut buffer);
                            if let Some(ref hp) = hist_path {
                                let _ = append_history(hp, &stmt);
                            }
                            run_shell_statement(
                                &client,
                                &mut active_txn,
                                &stmt,
                                current_lang,
                                current_version.as_deref(),
                                current_format,
                                show_timing,
                                timeout_ms,
                            )
                            .await?;
                        }
                        break;
                    }
                    let trimmed = line.trim();
                    if buffer.is_empty() && (trimmed.is_empty() || trimmed.starts_with("//")) {
                        continue;
                    }

                    if buffer.is_empty() && is_legacy_dot_meta(trimmed) {
                        if let Some(raw_vql) = trimmed.strip_prefix(".format ") {
                            let is_fmt_kw = matches!(
                                raw_vql.trim().to_ascii_lowercase().as_str(),
                                "table" | "json" | "csv"
                            );
                            if !is_fmt_kw {
                                eprintln!(
                                    "[DEPRECATED] '.format <vql>' is deprecated; use 'vartadb format' or '\\fmt <vql>'."
                                );
                                let limits = EngineConfig::default().vql_limits;
                                match format_and_validate_vartaql(
                                    raw_vql,
                                    current_version.as_deref(),
                                    &limits,
                                ) {
                                    Ok(formatted) => println!("{formatted}"),
                                    Err(e) => eprintln!("error [{}]: {}", e.code.as_str(), e.message),
                                }
                                continue;
                            }
                        }
                        let canonical = convert_legacy_dot_meta(trimmed);
                        eprintln!(
                            "[DEPRECATED] dot-prefixed meta-command '{}' is deprecated; use '{}' instead.",
                            trimmed.split_whitespace().next().unwrap_or(trimmed),
                            canonical.split_whitespace().next().unwrap_or(&canonical)
                        );
                        if let Some(ref hp) = hist_path {
                            let _ = append_history(hp, trimmed);
                        }
                        if handle_shell_meta(
                            &canonical,
                            &mut client,
                            &mut current_lang,
                            &mut current_version,
                            &mut current_format,
                            &mut show_timing,
                            &mut buffer,
                            &active_txn,
                        )
                        .await?
                        {
                            break;
                        }
                        continue;
                    }

                    if buffer.is_empty() && trimmed.starts_with('\\') {
                        if let Some(ref hp) = hist_path {
                            let _ = append_history(hp, trimmed);
                        }
                        if handle_shell_meta(
                            trimmed,
                            &mut client,
                            &mut current_lang,
                            &mut current_version,
                            &mut current_format,
                            &mut show_timing,
                            &mut buffer,
                            &active_txn,
                        )
                        .await?
                        {
                            break;
                        }
                        continue;
                    }

                    if trimmed == "\\g" {
                        let stmt = std::mem::take(&mut buffer);
                        if !stmt.trim().is_empty() {
                            if let Some(ref hp) = hist_path {
                                let _ = append_history(hp, &stmt);
                            }
                            run_shell_statement(
                                &client,
                                &mut active_txn,
                                &stmt,
                                current_lang,
                                current_version.as_deref(),
                                current_format,
                                show_timing,
                                timeout_ms,
                            )
                            .await?;
                        }
                        continue;
                    }
                    if trimmed == "\\r" || trimmed == "\\reset" {
                        buffer.clear();
                        eprintln!("query buffer cleared");
                        continue;
                    }

                    if !buffer.is_empty() {
                        buffer.push('\n');
                    }
                    buffer.push_str(line.trim_end_matches(['\r', '\n']));

                    if is_tty {
                        let _highlighted = highlight_query_ansi(
                            trimmed,
                            current_lang == varta_protocol::QueryLanguage::Sql,
                        );
                        let _hints = complete_token(
                            trimmed.split_whitespace().last().unwrap_or(""),
                            current_lang == varta_protocol::QueryLanguage::Sql,
                            &[],
                            &[],
                        );
                    }

                    let is_sql = current_lang == varta_protocol::QueryLanguage::Sql;
                    if is_statement_complete(&buffer, is_sql) {
                        let stmt = std::mem::take(&mut buffer);
                        if let Some(ref hp) = hist_path {
                            let _ = append_history(hp, &stmt);
                        }
                        run_shell_statement(
                            &client,
                            &mut active_txn,
                            &stmt,
                            current_lang,
                            current_version.as_deref(),
                            current_format,
                            show_timing,
                            timeout_ms,
                        )
                        .await?;
                    }
                }
                let _ = client.logout().await;
                Ok(())
            }
            .await
        }
        Commands::Profile { action } => (|| {
            let path = default_profiles_path();
            match action {
                ProfileAction::List => {
                    let profiles = load_profiles(&path).map_err(CliExit::varta)?;
                    if profiles.is_empty() {
                        println!("No saved profiles at {}", path.display());
                    } else {
                        for (name, p) in profiles {
                            println!(
                                "{name}: url={} user={} db={} lang={}",
                                p.url.as_deref().unwrap_or("-"),
                                p.user.as_deref().unwrap_or("-"),
                                p.database.as_deref().unwrap_or("default"),
                                p.language.as_deref().unwrap_or("vartaql"),
                            );
                        }
                    }
                    Ok(())
                }
                ProfileAction::Set {
                    name,
                    url,
                    user,
                    database,
                    language,
                    vql_version,
                    ca_cert,
                } => {
                    let mut profiles = load_profiles(&path).map_err(CliExit::varta)?;
                    let entry = profiles.entry(name.clone()).or_default();
                    if url.is_some() {
                        entry.url = url;
                    }
                    if user.is_some() {
                        entry.user = user;
                    }
                    if database.is_some() {
                        entry.database = database;
                    }
                    if language.is_some() {
                        entry.language = language;
                    }
                    if vql_version.is_some() {
                        entry.vql_version = vql_version;
                    }
                    if ca_cert.is_some() {
                        entry.tls_ca = ca_cert;
                    }
                    save_profiles(&path, &profiles).map_err(CliExit::varta)?;
                    eprintln!(
                        "Saved profile '{name}' to {} (credentials not persisted).",
                        path.display()
                    );
                    Ok(())
                }
                ProfileAction::Remove { name } => {
                    let mut profiles = load_profiles(&path).map_err(CliExit::varta)?;
                    if profiles.remove(&name).is_none() {
                        return Err(CliExit::usage(format!("profile '{name}' not found")));
                    }
                    save_profiles(&path, &profiles).map_err(CliExit::varta)?;
                    eprintln!("Removed profile '{name}'.");
                    Ok(())
                }
            }
        })(),
        Commands::Format {
            vql,
            file,
            source_version,
        } => (|| {
            let formatted = run_cli_format(vql, file, &source_version)?;
            for line in formatted {
                println!("{line}");
            }
            Ok(())
        })(),
        Commands::Backup {
            data_dir,
            key_file,
            dest_dir,
            backup_key_file,
            durable_security_catalog,
            owner_user,
            owner_password_file,
        } => {
            async {
                let key = EncryptionKey::load_from_file(&key_file).map_err(|e| e.to_string())?;
                let backup_key =
                    EncryptionKey::load_from_file(&backup_key_file).map_err(|e| e.to_string())?;
                let cat_path = data_dir.join(varta_core::SECURITY_CATALOG_FILE);
                let marker_path = data_dir.join(varta_core::SECURITY_CATALOG_INIT_MARKER);
                let has_sec_catalog = fs::symlink_metadata(&cat_path).is_ok()
                    || fs::symlink_metadata(&marker_path).is_ok();
                let auth_requested = durable_security_catalog
                    || owner_user.is_some()
                    || owner_password_file.is_some();

                let auth_creds = if has_sec_catalog || auth_requested {
                    if !durable_security_catalog {
                        return Err(CliExit::usage(
                            "data directory has an initialized security catalog; --durable-security-catalog, --owner-user, and --owner-password-file are required",
                        ));
                    }
                    let Some(user) = owner_user.filter(|u| !u.trim().is_empty()) else {
                        return Err(CliExit::usage(
                            "--owner-user is required with --durable-security-catalog",
                        ));
                    };
                    let Some(pw_file) = owner_password_file else {
                        return Err(CliExit::usage(
                            "--owner-password-file is required with --durable-security-catalog",
                        ));
                    };
                    let pw = read_secret_from_file_or_stdin(Some(&pw_file))?;
                    Some(varta_security::Credentials {
                        username: user,
                        password: pw,
                    })
                } else {
                    None
                };

                let engine = Engine::open(EngineConfig {
                    durability: DurabilityMode::Disk {
                        data_dir,
                        disk_config: DiskConfig {
                            encryption_key: Some(key),
                            ..DiskConfig::default()
                        },
                    },
                    durable_security_catalog: has_sec_catalog || durable_security_catalog,
                    ..EngineConfig::default()
                })
                .await
                .map_err(CliExit::varta)?;

                let op_res: Result<varta_core::BackupOutcome, CliExit> = async {
                    let session = if let Some(creds) = auth_creds {
                        engine.authenticate(creds).await.map_err(CliExit::varta)?
                    } else {
                        // Legacy non-durable-catalog local directory only (neither
                        // security_catalog.vdb nor security_catalog.initialized exists).
                        let owner_pw = SecretString::new("local-backup-session-pass");
                        let _ = engine
                            .bootstrap_owner("__backup_cli", &owner_pw)
                            .map_err(CliExit::varta)?;
                        engine
                            .authenticate(varta_security::Credentials {
                                username: "__backup_cli".to_string(),
                                password: owner_pw,
                            })
                            .await
                            .map_err(CliExit::varta)?
                    };
                    let outcome_res = session
                        .backup_outcome(&dest_dir, Some(backup_key), false)
                        .await
                        .map_err(CliExit::varta);
                    drop(session);
                    outcome_res
                }
                .await;

                engine.shutdown_and_wait().await;
                let outcome = op_res?;
                println!(
                    "Backup created at '{}' (commit_seq={}, wal_seq={}, frames_copied={})",
                    dest_dir.display(),
                    outcome.commit_seq,
                    outcome.wal_seq,
                    outcome.frames_copied
                );
                Ok(())
            }
            .await
        }
        Commands::Restore {
            backup_dir,
            backup_key_file,
            target_dir,
            target_key_file,
            to_commit_seq,
            to_wal_seq,
            to_seq,
        } => (|| {
            let b_key =
                EncryptionKey::load_from_file(&backup_key_file).map_err(|e| e.to_string())?;
            let t_key =
                EncryptionKey::load_from_file(&target_key_file).map_err(|e| e.to_string())?;
            if let Some(cs) = to_commit_seq {
                let seq = varta_core::restore_pitr_to_commit_seq(
                    &backup_dir,
                    &target_dir,
                    Some(&b_key),
                    Some(&t_key),
                    cs,
                    false,
                )
                .map_err(|e| e.to_string())?;
                println!(
                    "Restored backup to '{}' (commit_seq={seq})",
                    target_dir.display()
                );
            } else if let Some(ws) = to_wal_seq {
                let seq = varta_core::restore_pitr_to_wal_seq(
                    &backup_dir,
                    &target_dir,
                    Some(&b_key),
                    Some(&t_key),
                    ws,
                    false,
                )
                .map_err(|e| e.to_string())?;
                println!(
                    "Restored backup to '{}' (wal_seq={seq})",
                    target_dir.display()
                );
            } else if let Some(ws) = to_seq {
                eprintln!(
                    "WARNING: --to-seq targets a 1-based WAL frame sequence (wal_seq), NOT a DML CommitSeq (W71-PITR-SEQ-DRIFT). Prefer --to-commit-seq or --to-wal-seq."
                );
                let seq = varta_core::restore_pitr(
                    &backup_dir,
                    &target_dir,
                    Some(&b_key),
                    Some(&t_key),
                    Some(ws),
                    false,
                )
                .map_err(|e| e.to_string())?;
                println!(
                    "Restored backup to '{}' (wal_seq={seq})",
                    target_dir.display()
                );
            } else {
                let outcome = varta_core::restore_backup_outcome(
                    &backup_dir,
                    &target_dir,
                    Some(&b_key),
                    Some(&t_key),
                    false,
                )
                .map_err(|e| e.to_string())?;
                let cs_label = outcome
                    .commit_seq
                    .map_or_else(|| "unavailable".to_string(), |v| v.to_string());
                let ws_label = outcome
                    .wal_seq
                    .map_or_else(|| "unavailable".to_string(), |v| v.to_string());
                println!(
                    "Restored backup to '{}' (commit_seq={cs_label}, wal_seq={ws_label}, commit_seq_verified={})",
                    target_dir.display(),
                    outcome.commit_seq_verified
                );
            }
            Ok(())
        })(),
        Commands::Inspect { data_dir, key_file } => (|| {
            let key = EncryptionKey::load_from_file(&key_file).map_err(|e| e.to_string())?;
            let cfg = DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            };
            let (journal, rec) = DiskJournal::open(&data_dir, &cfg).map_err(|e| e.to_string())?;
            println!(
                "manifest_version={} encrypted={} checkpoint_seq={} latest_seq={} replayed_wal={}",
                journal.manifest().format_version,
                journal.manifest().encrypted,
                rec.checkpoint_seq,
                rec.latest_seq,
                rec.replayed_wal_entries.len()
            );
            Ok(())
        })(),
    };

    if let Err(err) = res {
        eprintln!("error: {}", err.message);
        return std::process::ExitCode::from(err.code);
    }
    std::process::ExitCode::SUCCESS
}

fn resolve_connection_args(
    profile_name: Option<&str>,
    url: Option<String>,
    username: Option<String>,
    database: Option<String>,
    language: Option<String>,
    vql_version: Option<String>,
    ca_cert: Option<PathBuf>,
) -> std::result::Result<ConnectionProfile, CliExit> {
    let mut prof = if let Some(name) = profile_name {
        let path = default_profiles_path();
        let profiles = load_profiles(&path).map_err(CliExit::varta)?;
        profiles
            .get(name)
            .cloned()
            .ok_or_else(|| CliExit::usage(format!("connection profile '{name}' not found")))?
    } else {
        ConnectionProfile::default()
    };
    if url.is_some() {
        prof.url = url;
    }
    if username.is_some() {
        prof.user = username;
    }
    if database.is_some() {
        prof.database = database;
    }
    if let Some(lang) = language {
        if prof.language.is_none() || lang != "vartaql" {
            prof.language = Some(lang);
        }
    }
    if vql_version.is_some() {
        prof.vql_version = vql_version;
    }
    if ca_cert.is_some() {
        prof.tls_ca = ca_cert;
    }
    if prof.url.is_none() {
        return Err(CliExit::usage(
            "missing server --url (or specify --profile with a saved url)",
        ));
    }
    if prof.user.is_none() {
        return Err(CliExit::usage(
            "missing --username (or specify --profile with a saved user)",
        ));
    }
    Ok(prof)
}

async fn connect_and_login(
    prof: &ConnectionProfile,
    password_file: Option<&PathBuf>,
) -> std::result::Result<VartaClient, CliExit> {
    let url = prof
        .url
        .as_deref()
        .ok_or_else(|| CliExit::usage("missing server URL"))?;
    let user = prof
        .user
        .as_deref()
        .ok_or_else(|| CliExit::usage("missing username"))?;
    let ca_pem = prof
        .tls_ca
        .as_ref()
        .map(|p| fs::read(p).map_err(|e| CliExit::from(format!("read ca_cert: {e}"))))
        .transpose()?;
    let pw = if password_file.is_none() {
        if let Ok(env_pw) = std::env::var("VARTADB_PASSWORD") {
            SecretString::new(env_pw)
        } else {
            read_secret_from_file_or_stdin(None)?
        }
    } else {
        read_secret_from_file_or_stdin(password_file)?
    };
    let mut client = VartaClient::connect(url, ca_pem.as_deref()).map_err(CliExit::varta)?;
    client
        .login(user, pw.expose())
        .await
        .map_err(CliExit::varta)?;
    Ok(client)
}

fn resolve_history_path(cli_path: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = cli_path {
        return Some(p);
    }
    if std::env::var("VARTADB_HISTORY").ok().as_deref() == Some("1") {
        if let Ok(home) = std::env::var("HOME") {
            return Some(PathBuf::from(home).join(".vartadb_history"));
        }
        return Some(PathBuf::from(".vartadb_history"));
    }
    None
}

async fn exec_query_cancellable(
    client: &VartaClient,
    txn_id: Option<&str>,
    stmt: &str,
    lang: varta_protocol::QueryLanguage,
    version: Option<&str>,
    timeout_ms: Option<u64>,
) -> varta_types::Result<varta_protocol::QueryResponse> {
    let fut = async {
        match txn_id {
            Some(tid) => {
                client
                    .txn_query_with_version(tid, stmt, BTreeMap::new(), lang, version)
                    .await
            }
            None => {
                client
                    .query_with_version(stmt, BTreeMap::new(), lang, version)
                    .await
            }
        }
    };
    let timed = async {
        if let Some(ms) = timeout_ms {
            match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
                Ok(res) => res,
                Err(_) => Err(varta_types::VartaError::new(
                    varta_types::ErrorCode::DeadlineExceeded,
                    format!("query timed out after {ms} ms"),
                )),
            }
        } else {
            fut.await
        }
    };
    tokio::select! {
        res = timed => res,
        _ = tokio::signal::ctrl_c() => {
            Err(varta_types::VartaError::cancelled("query cancelled by Ctrl+C"))
        }
    }
}

fn render_query_response(
    resp: &varta_protocol::QueryResponse,
    fmt: OutputFormat,
) -> std::result::Result<(), CliExit> {
    match resp {
        varta_protocol::QueryResponse::Rows { rows, .. } => {
            if fmt == OutputFormat::Json {
                let out = serde_json::to_string_pretty(resp).map_err(|e| e.to_string())?;
                println!("{out}");
            } else {
                let rendered = format_rows_output(rows, fmt);
                if !rendered.is_empty() {
                    println!("{rendered}");
                }
            }
        }
        varta_protocol::QueryResponse::Mutated { affected } => {
            if fmt == OutputFormat::Json {
                let out = serde_json::to_string_pretty(resp).map_err(|e| e.to_string())?;
                println!("{out}");
            } else {
                eprintln!("OK ({affected} row(s) affected)");
            }
        }
        varta_protocol::QueryResponse::Explain { plan } => {
            if fmt == OutputFormat::Json {
                let out = serde_json::to_string_pretty(resp).map_err(|e| e.to_string())?;
                println!("{out}");
            } else {
                println!("{plan}");
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_shell_statement(
    client: &VartaClient,
    active_txn: &mut Option<String>,
    stmt: &str,
    lang: varta_protocol::QueryLanguage,
    version: Option<&str>,
    fmt: OutputFormat,
    show_timing: bool,
    timeout_ms: Option<u64>,
) -> std::result::Result<(), CliExit> {
    let trimmed = stmt.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "begin" | "begin;" => match client.begin_transaction().await {
            Ok(tid) => {
                *active_txn = Some(tid.clone());
                eprintln!("transaction started: {tid}");
            }
            Err(e) => eprintln!("error: {e}"),
        },
        "commit" | "commit;" => match active_txn.take() {
            Some(tid) => match client.commit_transaction(&tid).await {
                Ok(seq) => eprintln!("committed at seq {seq}"),
                Err(e) => eprintln!("error: {e}"),
            },
            None => eprintln!("error: no active transaction"),
        },
        "rollback" | "rollback;" => match active_txn.take() {
            Some(tid) => match client.rollback_transaction(&tid).await {
                Ok(()) => eprintln!("rolled back"),
                Err(e) => eprintln!("error: {e}"),
            },
            None => eprintln!("error: no active transaction"),
        },
        _ => {
            let started = std::time::Instant::now();
            let res = exec_query_cancellable(
                client,
                active_txn.as_deref(),
                trimmed,
                lang,
                version,
                timeout_ms,
            )
            .await;
            let elapsed = started.elapsed();
            match res {
                Ok(resp) => {
                    render_query_response(&resp, fmt)?;
                    if show_timing {
                        eprintln!("elapsed: {:.2} ms", elapsed.as_secs_f64() * 1000.0);
                    }
                }
                Err(e) => eprintln!("error [SQLSTATE {}]: {e}", e.sqlstate()),
            }
        }
    }
    Ok(())
}

fn is_legacy_dot_meta(line: &str) -> bool {
    let cmd = line.split_whitespace().next().unwrap_or("");
    matches!(
        cmd,
        ".help" | ".language" | ".version" | ".format" | ".tables" | ".quit" | ".exit"
    )
}

fn convert_legacy_dot_meta(line: &str) -> String {
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    let mapped = match cmd {
        ".help" => "\\help",
        ".language" => "\\language",
        ".version" => "\\version",
        ".format" => "\\format",
        ".tables" => "\\tables",
        ".quit" | ".exit" => "\\quit",
        other => other,
    };
    if rest.is_empty() {
        mapped.to_string()
    } else {
        format!("{mapped} {rest}")
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_shell_meta(
    line: &str,
    client: &mut VartaClient,
    current_lang: &mut varta_protocol::QueryLanguage,
    current_version: &mut Option<String>,
    current_format: &mut OutputFormat,
    show_timing: &mut bool,
    buffer: &mut String,
    active_txn: &Option<String>,
) -> std::result::Result<bool, CliExit> {
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();
    match cmd {
        "\\q" | "\\quit" => return Ok(true),
        "\\?" | "\\help" => {
            eprintln!("Canonical backslash meta-commands:");
            eprintln!("  \\help, \\?                Show this help");
            eprintln!("  \\language [vartaql|sql]  Show or switch query language (alias \\l)");
            eprintln!(
                "  \\version [0.4|0.2-legacy|default]  Show or switch language version (alias \\v)"
            );
            eprintln!("  \\databases               List databases (alias \\db)");
            eprintln!("  \\use <db>                Switch active database");
            eprintln!("  \\tables                  List tables/collections (alias \\dt)");
            eprintln!("  \\describe <table>        Describe table schema (alias \\d)");
            eprintln!("  \\indexes <table>         List table indexes (alias \\di)");
            eprintln!("  \\format [table|json|csv] Show or switch output format (alias \\f)");
            eprintln!("  \\timing [on|off]         Toggle query timing display");
            eprintln!("  \\features                Show server capability manifest");
            eprintln!("  \\g / \\reset              Execute or clear multiline buffer");
            eprintln!("  \\quit, \\q                Exit shell");
        }
        "\\l" | "\\language" => {
            if arg.is_empty() {
                eprintln!("Current language: {current_lang:?}");
            } else {
                match parse_cli_language(arg) {
                    Ok(lang) => {
                        *current_lang = lang;
                        eprintln!("Switched language to {current_lang:?}");
                    }
                    Err(e) => eprintln!("error: {e}"),
                }
            }
        }
        "\\v" | "\\version" => {
            if arg.is_empty() {
                eprintln!(
                    "Current language_version: {}",
                    current_version.as_deref().unwrap_or("default")
                );
            } else {
                *current_version = if arg.eq_ignore_ascii_case("default") {
                    None
                } else {
                    Some(arg.to_string())
                };
                eprintln!(
                    "Switched language_version to {}",
                    current_version.as_deref().unwrap_or("default")
                );
            }
        }
        "\\f" | "\\format" => {
            if arg.is_empty() {
                eprintln!("Current output format: {}", current_format.as_str());
            } else {
                match OutputFormat::parse(arg) {
                    Ok(fmt) => {
                        *current_format = fmt;
                        eprintln!("Switched output format to {}", fmt.as_str());
                    }
                    Err(e) => eprintln!("error: {e}"),
                }
            }
        }
        "\\timing" => {
            *show_timing = match arg.to_ascii_lowercase().as_str() {
                "" => !*show_timing,
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                _ => {
                    eprintln!("error: expected 'on' or 'off'");
                    return Ok(false);
                }
            };
            eprintln!("Timing is {}", if *show_timing { "on" } else { "off" });
        }
        "\\db" | "\\databases" => match client.databases().await {
            Ok(resp) => {
                for db in resp.databases {
                    println!("{} (collections={})", db.name, db.collection_count);
                }
            }
            Err(e) => eprintln!("error: {e}"),
        },
        "\\use" => {
            if arg.is_empty() {
                eprintln!("error: usage: \\use <database>");
            } else if active_txn.is_some() {
                eprintln!("error: cannot switch database inside an active transaction");
            } else {
                client.set_database(Some(arg.to_string()));
                eprintln!("Switched active database to '{arg}'");
            }
        }
        "\\dt" | "\\tables" => match client.catalog().await {
            Ok(cat) => {
                for coll in cat.collections {
                    println!(
                        "{} (strict={}, fields={}, indexes={})",
                        coll.name,
                        coll.strict,
                        coll.fields.len(),
                        coll.indexes.len()
                    );
                }
            }
            Err(e) => eprintln!("error: {e}"),
        },
        "\\d" | "\\describe" => {
            if arg.is_empty() {
                eprintln!("error: usage: \\describe <table>");
            } else {
                match client.catalog().await {
                    Ok(cat) => {
                        if let Some(coll) = cat.collections.into_iter().find(|c| c.name == arg) {
                            println!("Table: {} (strict={})", coll.name, coll.strict);
                            for f in coll.fields {
                                println!(
                                    "  {} : {} (required={}, nullable={})",
                                    f.name, f.field_type, f.required, f.nullable
                                );
                            }
                            let mut params = BTreeMap::new();
                            params.insert(
                                "1".to_string(),
                                serde_json::Value::String(coll.name.clone()),
                            );
                            match client
                                .query_with_language(
                                    "SELECT constraint_name, constraint_type FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS WHERE table_name = $1 ORDER BY constraint_name ASC;",
                                    params.clone(),
                                    varta_protocol::QueryLanguage::Sql,
                                )
                                .await
                            {
                                Ok(varta_protocol::QueryResponse::Rows { rows, .. }) if !rows.is_empty() => {
                                    println!("Constraints:");
                                    for r in rows {
                                        let cname = r
                                            .get("constraint_name")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        let ctype = r
                                            .get("constraint_type")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        println!("  {cname} : {ctype}");
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => eprintln!("warning: constraint lookup failed: {e}"),
                            }
                            if let Ok(varta_protocol::QueryResponse::Rows { rows, .. }) = client
                                .query_with_language(
                                    "SELECT constraint_name, referenced_table_name, referenced_column_name FROM INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS WHERE table_name = $1;",
                                    params,
                                    varta_protocol::QueryLanguage::Sql,
                                )
                                .await
                            {
                                for r in rows {
                                    let cname = r
                                        .get("constraint_name")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let rt = r
                                        .get("referenced_table_name")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let rc = r
                                        .get("referenced_column_name")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    println!("  {cname} -> REFERENCES {rt}({rc})");
                                }
                            }
                        } else {
                            eprintln!("error: table '{arg}' not found");
                        }
                    }
                    Err(e) => eprintln!("error [SQLSTATE {}]: {e}", e.sqlstate()),
                }
            }
        }
        "\\complete" => {
            let is_sql = *current_lang == varta_protocol::QueryLanguage::Sql;
            let (mut tables, mut cols) = (Vec::new(), Vec::new());
            if let Ok(cat) = client.catalog().await {
                for coll in cat.collections {
                    tables.push(coll.name.clone());
                    for f in coll.fields {
                        cols.push(f.name.clone());
                        cols.push(format!("{}.{}", coll.name, f.name));
                    }
                }
            }
            for m in complete_token(arg, is_sql, &tables, &cols) {
                println!("{m}");
            }
        }
        "\\di" | "\\indexes" => {
            if arg.is_empty() {
                eprintln!("error: usage: \\indexes <table>");
            } else {
                match client.catalog().await {
                    Ok(cat) => {
                        if let Some(coll) = cat.collections.into_iter().find(|c| c.name == arg) {
                            for idx in coll.indexes {
                                println!(
                                    "  {} ({}) unique={}",
                                    idx.name,
                                    idx.fields.join(", "),
                                    idx.unique
                                );
                            }
                        } else {
                            eprintln!("error: table '{arg}' not found");
                        }
                    }
                    Err(e) => eprintln!("error: {e}"),
                }
            }
        }
        "\\features" => match client.capabilities().await {
            Ok(caps) => {
                let out = serde_json::to_string_pretty(&caps).map_err(|e| e.to_string())?;
                println!("{out}");
            }
            Err(e) => eprintln!("error: {e}"),
        },
        "\\r" | "\\reset" => {
            buffer.clear();
            eprintln!("query buffer cleared");
        }
        other => {
            eprintln!("error: unknown meta-command '{other}' (type \\help for list)");
        }
    }
    Ok(false)
}

fn parse_cli_language(raw: &str) -> Result<varta_protocol::QueryLanguage, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "vartaql" | "vql" => Ok(varta_protocol::QueryLanguage::VartaQl),
        "sql" => Ok(varta_protocol::QueryLanguage::Sql),
        other => Err(format!(
            "unsupported --language '{other}' (expected 'vartaql' or 'sql')"
        )),
    }
}

#[allow(dead_code)]
fn to_core_language(lang: varta_protocol::QueryLanguage) -> varta_core::QueryLanguage {
    match lang {
        varta_protocol::QueryLanguage::VartaQl => varta_core::QueryLanguage::VartaQl,
        varta_protocol::QueryLanguage::Sql => varta_core::QueryLanguage::Sql,
    }
}

fn run_cli_format(
    vql: Option<String>,
    file: Option<PathBuf>,
    source_version: &str,
) -> Result<Vec<String>, String> {
    let statements: Vec<String> = match (vql, file) {
        (Some(q), None) => vec![q],
        (None, Some(path)) => {
            let content = fs::read_to_string(&path)
                .map_err(|e| format!("failed reading VartaQL file '{}': {e}", path.display()))?;
            content
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with("//"))
                .map(ToString::to_string)
                .collect()
        }
        _ => return Err("specify exactly one of --vql or --file".to_string()),
    };
    let limits = EngineConfig::default().vql_limits;
    let mut out = Vec::with_capacity(statements.len());
    for (idx, stmt) in statements.iter().enumerate() {
        let formatted = format_and_validate_vartaql(stmt, Some(source_version), &limits)
            .map_err(|e| format!("statement {} [{}]: {}", idx + 1, e.code.as_str(), e.message))?;
        out.push(formatted);
    }
    Ok(out)
}

/// Race-free reusable OS signal listener handling `SIGINT` and (on Unix) `SIGTERM`.
struct ShutdownSignals {
    #[cfg(unix)]
    sigint: tokio::signal::unix::Signal,
    #[cfg(unix)]
    sigterm: tokio::signal::unix::Signal,
}

impl ShutdownSignals {
    fn install() -> Result<Self, String> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let sigint = signal(SignalKind::interrupt())
                .map_err(|e| format!("failed to install SIGINT handler: {e}"))?;
            let sigterm = signal(SignalKind::terminate())
                .map_err(|e| format!("failed to install SIGTERM handler: {e}"))?;
            Ok(Self { sigint, sigterm })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {})
        }
    }

    async fn recv(&mut self) -> &'static str {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = self.sigint.recv() => "SIGINT",
                _ = self.sigterm.recv() => "SIGTERM",
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            "SIGINT"
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_language_for_query_and_shell() {
        assert_eq!(
            parse_cli_language("vartaql").ok(),
            Some(varta_protocol::QueryLanguage::VartaQl)
        );
        assert_eq!(
            parse_cli_language("SQL").ok(),
            Some(varta_protocol::QueryLanguage::Sql)
        );
        assert!(parse_cli_language("python").is_err());

        let parsed = Cli::try_parse_from([
            "vartadb",
            "shell",
            "--url",
            "https://127.0.0.1:7443",
            "--username",
            "admin",
            "--language",
            "sql",
        ]);
        assert!(parsed.is_ok());
    }

    #[test]
    fn vql13_vl26_028_cli_format_roundtrip_legacy_migration_and_rejections() {
        let parsed_query = Cli::try_parse_from([
            "vartadb",
            "query",
            "--url",
            "https://127.0.0.1:7443",
            "--username",
            "admin",
            "--vql",
            "users.limit(5)",
            "--language-version",
            "0.2-legacy",
        ]);
        assert!(parsed_query.is_ok());

        let parsed_fmt = Cli::try_parse_from([
            "vartadb",
            "format",
            "--vql",
            "users.limit(5)",
            "--source-version",
            "0.2-legacy",
        ]);
        assert!(parsed_fmt.is_ok());

        // 1. Canonical 0.4 roundtrip
        let out_04 = run_cli_format(
            Some(
                r#"orders.where(status == "paid").group(cid).aggregate(c = count()).take(5)"#
                    .to_string(),
            ),
            None,
            "0.4",
        )
        .expect("canonical 0.4 format");
        assert_eq!(
            out_04,
            vec![r#"orders.where(status == "paid").group(cid).aggregate(c = count()).take(5)"#]
        );

        // 2. Semantically equivalent 0.2-legacy -> canonical 0.4 migration
        let migrated = run_cli_format(
            Some(
                r#"orders.where(status == "paid").group_by(cid).agg(c = count()).limit(5)"#
                    .to_string(),
            ),
            None,
            "0.2-legacy",
        )
        .expect("0.2-legacy migration");
        assert_eq!(
            migrated,
            vec![r#"orders.where(status == "paid").group(cid).aggregate(c = count()).take(5)"#]
        );

        // 3. Batch file formatting in isolated temporary directory
        let tmp_path =
            std::env::temp_dir().join(format!("vartadb_vql13_fmt_{}.vql", std::process::id()));
        fs::write(
            &tmp_path,
            "// comment ignored\nusers.where(active == true).sort(_id asc).limit(3)\n",
        )
        .expect("write temp vql");
        let file_migrated = run_cli_format(None, Some(tmp_path.clone()), "0.2-legacy")
            .expect("batch file migration");
        let _ = fs::remove_file(&tmp_path);
        assert_eq!(
            file_migrated,
            vec!["users.where(active == true).sort(_id asc).take(3)"]
        );

        // 4. Negative: 0.4 rejects legacy aliases; formatter rejects inequivalent stage orders & bad versions
        let err_04 = run_cli_format(Some("users.limit(5)".to_string()), None, "0.4")
            .expect_err("0.4 must reject .limit");
        assert!(err_04.contains("INVALID_QUERY"));

        let err_limit_sort = run_cli_format(
            Some("users.limit(2).sort(age desc)".to_string()),
            None,
            "0.2-legacy",
        )
        .expect_err("inequivalent limit-before-sort must fail");
        assert!(err_limit_sort.contains("INVALID_QUERY"));

        let err_dropped_col = run_cli_format(
            Some("users.select(name).sort(age desc)".to_string()),
            None,
            "0.2-legacy",
        )
        .expect_err("post-projection dropped field must fail");
        assert!(err_dropped_col.contains("UNKNOWN_FIELD"));

        let err_dangling_group = run_cli_format(
            Some("users.group_by(dept).limit(2)".to_string()),
            None,
            "0.2-legacy",
        )
        .expect_err("dangling group_by without agg must fail");
        assert!(err_dangling_group.contains("INVALID_QUERY"));

        let err_unsup_ver = run_cli_format(Some("users.take(2)".to_string()), None, "9.9")
            .expect_err("unknown version must fail");
        assert!(err_unsup_ver.contains("UNSUPPORTED_VERSION"));
    }
}
