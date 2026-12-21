#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use tokio::sync::Mutex;
use varta_cache_proto::server::spawn_loopback_server;
use varta_cache_proto::VartaCache;

#[tokio::main]
async fn main() {
    let cache = Arc::new(Mutex::new(VartaCache::new(64 * 1024 * 1024)));
    let (addr, _handle) = spawn_loopback_server(cache).await.unwrap();
    println!("LISTENING={addr}");
    tokio::signal::ctrl_c().await.ok();
}
