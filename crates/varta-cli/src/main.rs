//! CLI entrypoint (`vartadb`) for VartaDB.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Write as _};
use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use varta_client::VartaClient;
use varta_core::{DurabilityMode, Engine, EngineConfig};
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
    },
    /// Execute a VQL query (or batch `.vql` file) against a running VartaDB server.
    Query {
        #[arg(long)]
        url: String,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long)]
        username: String,
        /// Path to a protected file containing the password (or reads from stdin if omitted).
        #[arg(long)]
        password_file: Option<PathBuf>,
        #[arg(long)]
        vql: Option<String>,
        /// Path to a `.vql` or `.sql` script file executed line-by-line.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Query language: `vartaql` (default) or `sql`.
        #[arg(long, default_value = "vartaql")]
        language: String,
    },
    /// Start an interactive VQL/SQL REPL shell against a running VartaDB server.
    Shell {
        #[arg(long)]
        url: String,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long)]
        username: String,
        /// Path to a protected file containing the password (or reads from stdin if omitted).
        #[arg(long)]
        password_file: Option<PathBuf>,
        /// Query language: `vartaql` (default) or `sql`.
        #[arg(long, default_value = "vartaql")]
        language: String,
    },
    /// Create a consistent encrypted backup from a data directory.
    Backup {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        key_file: PathBuf,
        #[arg(long)]
        dest_dir: PathBuf,
        #[arg(long)]
        backup_key_file: PathBuf,
    },
    /// Restore a verified encrypted backup (or PITR up to `--to-seq`) to a new directory.
    Restore {
        #[arg(long)]
        backup_dir: PathBuf,
        #[arg(long)]
        backup_key_file: PathBuf,
        #[arg(long)]
        target_dir: PathBuf,
        #[arg(long)]
        target_key_file: PathBuf,
        #[arg(long)]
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

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();
    let cli = Cli::parse();

    let res: Result<(), String> = match cli.command {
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
        } => {
            async {
                let key = EncryptionKey::load_from_file(&key_file).map_err(|e| e.to_string())?;
                let engine = Engine::open(EngineConfig {
                    durability: DurabilityMode::Disk {
                        data_dir,
                        disk_config: DiskConfig {
                            encryption_key: Some(key),
                            ..DiskConfig::default()
                        },
                    },
                    ..EngineConfig::default()
                })
                .await
                .map_err(|e| e.to_string())?;

                if let Some(user) = owner_user {
                    let pw = read_secret_from_file_or_stdin(owner_password_file.as_ref())?;
                    engine
                        .bootstrap_owner(user, &pw)
                        .map_err(|e| e.to_string())?;
                }

                let tls_cert_pem = tls_cert
                    .as_ref()
                    .map(|p| fs::read(p).map_err(|e| format!("read tls_cert: {e}")))
                    .transpose()?;
                let tls_key_pem = tls_key
                    .as_ref()
                    .map(|p| fs::read(p).map_err(|e| format!("read tls_key: {e}")))
                    .transpose()?;

                let mut handle = varta_server::start_server(
                    engine,
                    varta_server::ServerConfig {
                        bind_addr: bind,
                        tls_cert_pem,
                        tls_key_pem,
                        allow_insecure_loopback_plaintext,
                        backup_root_dir,
                        ..varta_server::ServerConfig::default()
                    },
                )
                .await
                .map_err(|e| e.to_string())?;

                println!("VartaDB listening on {}", handle.local_addr);
                let _ = tokio::signal::ctrl_c().await;
                handle.shutdown();
                Ok(())
            }
            .await
        }
        Commands::Query {
            url,
            ca_cert,
            username,
            password_file,
            vql,
            file,
            language,
        } => {
            async {
                let statements: Vec<String> = match (vql, file) {
                    (Some(q), None) => vec![q],
                    (None, Some(path)) => {
                        let content = fs::read_to_string(&path).map_err(|e| {
                            format!("failed reading VQL file '{}': {e}", path.display())
                        })?;
                        content
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty() && !l.starts_with("//"))
                            .map(ToString::to_string)
                            .collect()
                    }
                    _ => {
                        return Err(
                            "specify exactly one of --vql or --file".to_string()
                        );
                    }
                };
                let ca_pem = ca_cert
                    .as_ref()
                    .map(|p| fs::read(p).map_err(|e| format!("read ca_cert: {e}")))
                    .transpose()?;
                let pw = read_secret_from_file_or_stdin(password_file.as_ref())?;
                let mut client =
                    VartaClient::connect(url, ca_pem.as_deref()).map_err(|e| e.to_string())?;
                client
                    .login(&username, pw.expose())
                    .await
                    .map_err(|e| e.to_string())?;
                let lang = match language.to_ascii_lowercase().as_str() {
                    "vartaql" | "vql" => varta_protocol::QueryLanguage::VartaQl,
                    "sql" => varta_protocol::QueryLanguage::Sql,
                    other => {
                        return Err(format!(
                            "unsupported --language '{other}' (expected vartaql or sql)"
                        ));
                    }
                };
                for stmt in statements {
                    let resp = client
                        .query_with_language(&stmt, BTreeMap::new(), lang)
                        .await
                        .map_err(|e| e.to_string())?;
                    let out = serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?;
                    println!("{out}");
                }
                Ok(())
            }
            .await
        }
        Commands::Shell {
            url,
            ca_cert,
            username,
            password_file,
            language,
        } => {
            async {
                let mut current_lang = parse_cli_language(&language)?;
                let ca_pem = ca_cert
                    .as_ref()
                    .map(|p| fs::read(p).map_err(|e| format!("read ca_cert: {e}")))
                    .transpose()?;
                let pw = read_secret_from_file_or_stdin(password_file.as_ref())?;
                let mut client =
                    VartaClient::connect(url, ca_pem.as_deref()).map_err(|e| e.to_string())?;
                client
                    .login(&username, pw.expose())
                    .await
                    .map_err(|e| e.to_string())?;
                println!("Connected to VartaDB. Type statements, '.language vartaql|sql', 'begin'/'commit'/'rollback', or '.exit'.");

                let stdin = io::stdin();
                let mut active_txn: Option<String> = None;
                let mut line = String::new();
                loop {
                    let lang_tag = match current_lang {
                        varta_protocol::QueryLanguage::VartaQl => "vql",
                        varta_protocol::QueryLanguage::Sql => "sql",
                    };
                    let prompt = if active_txn.is_some() {
                        format!("{lang_tag}(txn)> ")
                    } else {
                        format!("{lang_tag}> ")
                    };
                    print!("{prompt}");
                    io::stdout()
                        .flush()
                        .map_err(|e| format!("stdout flush error: {e}"))?;
                    line.clear();
                    let read = stdin
                        .lock()
                        .read_line(&mut line)
                        .map_err(|e| format!("stdin read error: {e}"))?;
                    if read == 0 {
                        break;
                    }
                    let stmt = line.trim();
                    if stmt.is_empty() || stmt.starts_with("//") {
                        continue;
                    }
                    if stmt == ".exit" || stmt == ".quit" {
                        break;
                    }
                    if let Some(new_lang) = stmt.strip_prefix(".language ") {
                        match parse_cli_language(new_lang) {
                            Ok(l) => {
                                current_lang = l;
                                println!("Switched shell language to {:?}", current_lang);
                            }
                            Err(e) => eprintln!("error: {e}"),
                        }
                        continue;
                    }
                    match stmt {
                        "begin" => {
                            if active_txn.is_some() {
                                eprintln!("error: transaction already active");
                                continue;
                            }
                            match client.begin_transaction().await {
                                Ok(id) => {
                                    println!("Started transaction {id}");
                                    active_txn = Some(id);
                                }
                                Err(e) => eprintln!("error: {e}"),
                            }
                        }
                        "commit" => {
                            let Some(id) = active_txn.take() else {
                                eprintln!("error: no active transaction");
                                continue;
                            };
                            match client.commit_transaction(&id).await {
                                Ok(seq) => println!("Committed at seq={seq}"),
                                Err(e) => eprintln!("error: {e}"),
                            }
                        }
                        "rollback" => {
                            let Some(id) = active_txn.take() else {
                                eprintln!("error: no active transaction");
                                continue;
                            };
                            match client.rollback_transaction(&id).await {
                                Ok(()) => println!("Rolled back"),
                                Err(e) => eprintln!("error: {e}"),
                            }
                        }
                        _ => {
                            let res = match &active_txn {
                                Some(id) => {
                                    client
                                        .txn_query_with_language(
                                            id,
                                            stmt,
                                            BTreeMap::new(),
                                            current_lang,
                                        )
                                        .await
                                }
                                None => {
                                    client
                                        .query_with_language(stmt, BTreeMap::new(), current_lang)
                                        .await
                                }
                            };
                            match res {
                                Ok(resp) => {
                                    let out = serde_json::to_string_pretty(&resp)
                                        .map_err(|e| e.to_string())?;
                                    println!("{out}");
                                }
                                Err(e) => eprintln!("error: {e}"),
                            }
                        }
                    }
                }
                let _ = client.logout().await;
                Ok(())
            }
            .await
        }
        Commands::Backup {
            data_dir,
            key_file,
            dest_dir,
            backup_key_file,
        } => {
            async {
                let key = EncryptionKey::load_from_file(&key_file).map_err(|e| e.to_string())?;
                let backup_key =
                    EncryptionKey::load_from_file(&backup_key_file).map_err(|e| e.to_string())?;
                let engine = Engine::open(EngineConfig {
                    durability: DurabilityMode::Disk {
                        data_dir,
                        disk_config: DiskConfig {
                            encryption_key: Some(key),
                            ..DiskConfig::default()
                        },
                    },
                    ..EngineConfig::default()
                })
                .await
                .map_err(|e| e.to_string())?;
                let owner_pw = SecretString::new("local-backup-session-pass");
                let _ = engine.bootstrap_owner("__backup_cli", &owner_pw);
                let session = engine
                    .authenticate(varta_security::Credentials {
                        username: "__backup_cli".to_string(),
                        password: owner_pw,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                let seq = session
                    .backup(&dest_dir, Some(backup_key), false)
                    .await
                    .map_err(|e| e.to_string())?;
                println!("Backup created at '{}' (seq={seq})", dest_dir.display());
                Ok(())
            }
            .await
        }
        Commands::Restore {
            backup_dir,
            backup_key_file,
            target_dir,
            target_key_file,
            to_seq,
        } => (|| {
            let b_key =
                EncryptionKey::load_from_file(&backup_key_file).map_err(|e| e.to_string())?;
            let t_key =
                EncryptionKey::load_from_file(&target_key_file).map_err(|e| e.to_string())?;
            let seq = varta_core::restore_pitr(
                &backup_dir,
                &target_dir,
                Some(&b_key),
                Some(&t_key),
                to_seq,
                false,
            )
            .map_err(|e| e.to_string())?;
            println!("Restored backup to '{}' (seq={seq})", target_dir.display());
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
        eprintln!("error: {err}");
        std::process::exit(1);
    }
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

#[cfg(test)]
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
}
