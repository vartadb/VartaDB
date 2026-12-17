#![forbid(unsafe_code)]
//! Track H isolated prototype: VartaCache RESP2 ephemeral cache.

pub mod resp2;
pub mod server;
pub mod store;

pub use resp2::{parse_resp2, RespError, RespValue};
pub use server::{execute_resp_command, spawn_loopback_server};
pub use store::{CacheError, CacheIsolationPolicy, CacheOrigin, VartaCache};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::Mutex;

    use super::*;

    fn cmd(parts: &[&str]) -> Vec<u8> {
        let items = parts
            .iter()
            .map(|s| RespValue::BulkString(Some(s.as_bytes().to_vec())))
            .collect();
        RespValue::Array(Some(items)).serialize()
    }

    #[test]
    fn resp2_roundtrip_and_bounds() {
        let val = RespValue::Array(Some(vec![
            RespValue::SimpleString("OK".to_string()),
            RespValue::Integer(42),
            RespValue::BulkString(None),
            RespValue::BulkString(Some(b"hello".to_vec())),
        ]));
        let bytes = val.serialize();
        let (parsed, used) = parse_resp2(&bytes, 1024, 64).expect("parse");
        assert_eq!(used, bytes.len());
        assert_eq!(parsed, val);

        // Oversized bulk rejection
        let big = b"$100\r\n";
        assert!(matches!(
            parse_resp2(big, 16, 16),
            Err(RespError::BulkTooLarge { .. })
        ));
    }

    #[test]
    fn lru_eviction_and_memory_cap_enforced() {
        // Each entry is 70 bytes; budget 160 bytes fits 2 entries, not 3
        let mut cache = VartaCache::new(160);
        assert!(!cache.policy.authoritative);
        assert_eq!(cache.policy.origin, CacheOrigin::EphemeralCache);

        cache
            .set("k1".to_string(), b"val1".to_vec(), None)
            .expect("k1");
        cache
            .set("k2".to_string(), b"val2".to_vec(), None)
            .expect("k2");
        // Touch k1 so k2 becomes LRU
        assert_eq!(cache.get("k1"), Some(b"val1".to_vec()));
        cache
            .set("k3".to_string(), b"val3".to_vec(), None)
            .expect("k3");

        assert!(cache.used_bytes() <= 160);
        assert_eq!(cache.get("k2"), None);
        assert_eq!(cache.get("k1"), Some(b"val1".to_vec()));
        assert_eq!(cache.get("k3"), Some(b"val3".to_vec()));

        // Oversized single entry rejected
        assert!(matches!(
            cache.set("big".to_string(), vec![b'x'; 300], None),
            Err(CacheError::EntryTooLarge { .. })
        ));
    }

    #[tokio::test]
    async fn expiration_incr_decr_and_concurrency() {
        let cache = Arc::new(Mutex::new(VartaCache::new(1024 * 1024)));
        let (addr, handle) = spawn_loopback_server(Arc::clone(&cache))
            .await
            .expect("server");

        // Test TTL & INCR/DECR over TCP
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        stream
            .write_all(&cmd(&["SET", "ephemeral", "v", "PX", "40"]))
            .await
            .expect("set");
        let mut buf = [0u8; 256];
        let n = stream.read(&mut buf).await.expect("read");
        assert!(String::from_utf8_lossy(&buf[..n]).starts_with("+OK"));

        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        stream
            .write_all(&cmd(&["GET", "ephemeral"]))
            .await
            .expect("get");
        let n = stream.read(&mut buf).await.expect("read");
        assert_eq!(&buf[..n], b"$-1\r\n");

        stream
            .write_all(&cmd(&["SET", "bad_int", "abc"]))
            .await
            .expect("set");
        let _ = stream.read(&mut buf).await.expect("read");
        stream
            .write_all(&cmd(&["INCR", "bad_int"]))
            .await
            .expect("incr");
        let n = stream.read(&mut buf).await.expect("read");
        assert!(String::from_utf8_lossy(&buf[..n]).starts_with("-ERR"));

        // Concurrent INCRs
        let mut tasks = Vec::new();
        for _ in 0..10 {
            let c = Arc::clone(&cache);
            tasks.push(tokio::spawn(async move {
                for _ in 0..10 {
                    let req = RespValue::Array(Some(vec![
                        RespValue::BulkString(Some(b"INCR".to_vec())),
                        RespValue::BulkString(Some(b"counter".to_vec())),
                    ]));
                    let _ = execute_resp_command(&c, req).await;
                }
            }));
        }
        for t in tasks {
            t.await.expect("join");
        }
        let final_val = cache.lock().await.get("counter");
        assert_eq!(final_val, Some(b"100".to_vec()));

        handle.abort();
    }

    #[test]
    fn snapshot_persistence_restores_live_and_skips_expired() {
        let dir = std::env::temp_dir().join(format!("varta_cache_snap_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let snap_path = dir.join("cache.json");

        let mut cache = VartaCache::new(1024 * 1024);
        cache
            .set("persist".to_string(), b"yes".to_vec(), Some(60_000))
            .expect("set");
        cache
            .set("expired".to_string(), b"no".to_vec(), Some(1))
            .expect("set");
        std::thread::sleep(std::time::Duration::from_millis(10));
        cache.save_snapshot(&snap_path).expect("save");

        let mut reloaded = VartaCache::load_snapshot(&snap_path, 1024 * 1024).expect("load");
        assert_eq!(reloaded.get("persist"), Some(b"yes".to_vec()));
        assert_eq!(reloaded.get("expired"), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
