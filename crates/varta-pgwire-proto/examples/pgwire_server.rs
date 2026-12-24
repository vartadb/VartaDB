#![allow(clippy::unwrap_used, clippy::expect_used)]

use varta_engine_adapter::{Credentials, EncryptionKey, ExperimentalEngineAdapter, SecretString};
use varta_pgwire_proto::engine_bridge::spawn_loopback_server_with_adapter;
use varta_pgwire_proto::PgServerConfig;

#[tokio::main]
async fn main() {
    let dir = std::env::temp_dir().join(format!("varta-pgwire-w4-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let adapter =
        ExperimentalEngineAdapter::open_on_disk(dir, EncryptionKey::from_bytes([0x42u8; 32]))
            .await
            .unwrap();
    let pass = SecretString::new("vartapass".to_string());
    adapter.bootstrap_owner("varta", &pass).unwrap();
    let creds = Credentials {
        username: "varta".to_string(),
        password: pass,
    };
    let cfg = PgServerConfig::default();
    let (addr, _cancels, _handle) = spawn_loopback_server_with_adapter(cfg, adapter, creds)
        .await
        .unwrap();
    println!("LISTENING={addr}");
    tokio::signal::ctrl_c().await.ok();
}
