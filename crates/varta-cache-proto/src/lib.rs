#![forbid(unsafe_code)]
//! Track H isolated prototype: VartaCache RESP2 ephemeral cache.

pub mod resp2;
pub mod server;
pub mod store;

pub use resp2::{parse_resp2, RespError, RespValue};
pub use server::{
    execute_resp_command, execute_resp_command_with_auth, spawn_authenticated_loopback_server,
    spawn_loopback_server, CacheAuthConfig,
};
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

    #[tokio::test]
    async fn malformed_resp2_negative_tests() {
        // Parser-level negative cases
        assert!(parse_resp2(b"@unknown\r\n", 1024, 64).is_err());
        assert!(parse_resp2(b":not_an_int\r\n", 1024, 64).is_err());
        assert!(parse_resp2(b"*-5\r\n", 1024, 64).is_err());
        assert!(parse_resp2(b"$5\r\nabc\r\n", 1024, 64).is_err()); // truncated bulk
        assert!(parse_resp2(b"+OK\n", 1024, 64).is_err()); // missing \r

        // Loopback TCP server rejects malformed RESP2 cleanly without crashing
        let cache = Arc::new(Mutex::new(VartaCache::new(64 * 1024)));
        let (addr, handle) = spawn_loopback_server(Arc::clone(&cache))
            .await
            .expect("server");
        let mut s = TcpStream::connect(addr).await.expect("connect");
        s.write_all(b"@bad_prefix\r\n").await.expect("write");
        s.flush().await.expect("flush");
        let mut buf = [0u8; 256];
        let n = s.read(&mut buf).await.unwrap_or(0);
        // Either -ERR response or clean connection close
        if n > 0 {
            assert!(String::from_utf8_lossy(&buf[..n]).starts_with('-'));
        }

        // Server remains healthy for valid clients
        let mut s2 = TcpStream::connect(addr).await.expect("connect 2");
        s2.write_all(&cmd(&["PING"])).await.expect("ping");
        let n2 = s2.read(&mut buf).await.expect("read 2");
        assert!(String::from_utf8_lossy(&buf[..n2]).starts_with("+PONG"));
        handle.abort();
    }

    #[tokio::test]
    async fn ttl_expiry_under_load() {
        let mut cache = VartaCache::new(4 * 1024 * 1024);
        for i in 0..250 {
            cache
                .set(format!("short:{i}"), b"v".to_vec(), Some(25))
                .expect("set short");
            cache
                .set(format!("long:{i}"), b"v".to_vec(), Some(60_000))
                .expect("set long");
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        for i in 0..250 {
            assert_eq!(cache.get(&format!("short:{i}")), None);
            assert_eq!(cache.get(&format!("long:{i}")), Some(b"v".to_vec()));
        }
    }

    #[test]
    fn bounded_memory_lru_eviction_pressure() {
        let mut cache = VartaCache::new(1024);
        for i in 0..200 {
            cache
                .set(format!("k:{i:03}"), vec![b'a'; 16], None)
                .expect("set under pressure");
            assert!(cache.used_bytes() <= 1024);
        }
        // Most recent key must still be present; earliest must have been evicted
        assert!(cache.get("k:199").is_some());
        assert!(cache.get("k:000").is_none());
    }

    #[tokio::test]
    async fn concurrent_multi_task_tcp_access() {
        let cache = Arc::new(Mutex::new(VartaCache::new(1024 * 1024)));
        let (addr, handle) = spawn_loopback_server(Arc::clone(&cache))
            .await
            .expect("server");

        let mut tasks = Vec::new();
        for t_id in 0..8 {
            tasks.push(tokio::spawn(async move {
                let mut stream = TcpStream::connect(addr).await.expect("connect");
                let mut buf = [0u8; 512];
                for iter in 0..10 {
                    let key = format!("t{t_id}:k{iter}");
                    stream
                        .write_all(&cmd(&["SET", &key, "ok"]))
                        .await
                        .expect("set");
                    let n = stream.read(&mut buf).await.expect("r1");
                    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("+OK"));

                    stream.write_all(&cmd(&["GET", &key])).await.expect("get");
                    let n = stream.read(&mut buf).await.expect("r2");
                    assert!(String::from_utf8_lossy(&buf[..n]).contains("ok"));

                    stream
                        .write_all(&cmd(&["INCR", "shared_seq"]))
                        .await
                        .expect("incr");
                    let n = stream.read(&mut buf).await.expect("r3");
                    assert!(String::from_utf8_lossy(&buf[..n]).starts_with(':'));
                }
            }));
        }
        for t in tasks {
            t.await.expect("task join");
        }
        assert_eq!(cache.lock().await.get("shared_seq"), Some(b"80".to_vec()));
        handle.abort();
    }

    #[tokio::test]
    async fn snapshot_restart_recovery_over_tcp() {
        let dir = std::env::temp_dir().join(format!("varta_cache_tcp_snap_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let snap_path = dir.join("restart.json");

        // Phase 1: populate and snapshot
        {
            let cache = Arc::new(Mutex::new(VartaCache::new(1024 * 1024)));
            let (addr, handle) = spawn_loopback_server(Arc::clone(&cache))
                .await
                .expect("server 1");
            let mut s = TcpStream::connect(addr).await.expect("c1");
            let mut buf = [0u8; 256];
            s.write_all(&cmd(&["SET", "session:1", "active", "EX", "120"]))
                .await
                .expect("set");
            let _ = s.read(&mut buf).await.expect("r");
            cache.lock().await.save_snapshot(&snap_path).expect("save");
            handle.abort();
        }

        // Phase 2: restart from snapshot on a new TCP server
        {
            let reloaded = VartaCache::load_snapshot(&snap_path, 1024 * 1024).expect("load");
            let cache2 = Arc::new(Mutex::new(reloaded));
            let (addr2, handle2) = spawn_loopback_server(Arc::clone(&cache2))
                .await
                .expect("server 2");
            let mut s2 = TcpStream::connect(addr2).await.expect("c2");
            let mut buf = [0u8; 256];
            s2.write_all(&cmd(&["GET", "session:1"]))
                .await
                .expect("get");
            let n = s2.read(&mut buf).await.expect("r2");
            assert!(String::from_utf8_lossy(&buf[..n]).contains("active"));

            s2.write_all(&cmd(&["DBSIZE"])).await.expect("dbsize");
            let n = s2.read(&mut buf).await.expect("r3");
            assert_eq!(&buf[..n], b":1\r\n");
            handle2.abort();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_remains_strictly_isolated_from_authoritative_records() {
        let policy = CacheIsolationPolicy::default();
        assert!(!policy.authoritative);
        assert_eq!(policy.origin, CacheOrigin::EphemeralCache);

        let cache = VartaCache::new(4096);
        assert!(!cache.policy.authoritative);
        assert_eq!(cache.policy.origin, CacheOrigin::EphemeralCache);
    }

    #[tokio::test]
    async fn auth_enforced_rejects_unauthenticated_and_wrong_password() {
        let cache = Arc::new(Mutex::new(VartaCache::new(64 * 1024)));

        // Empty password must fail closed on server startup
        assert!(spawn_authenticated_loopback_server(Arc::clone(&cache), "")
            .await
            .is_err());

        let (addr, handle) =
            spawn_authenticated_loopback_server(Arc::clone(&cache), "CacheSecret!2026")
                .await
                .expect("auth server");
        let mut s = TcpStream::connect(addr).await.expect("connect");
        let mut buf = [0u8; 512];

        // Pre-auth commands MUST fail closed with -NOAUTH
        for pre_cmd in [
            vec!["PING"],
            vec!["GET", "secret"],
            vec!["SET", "secret", "leak"],
            vec!["DBSIZE"],
            vec!["FLUSHDB"],
        ] {
            s.write_all(&cmd(&pre_cmd)).await.expect("write pre");
            let n = s.read(&mut buf).await.expect("read pre");
            let reply = String::from_utf8_lossy(&buf[..n]);
            assert!(
                reply.starts_with("-NOAUTH"),
                "expected -NOAUTH for {pre_cmd:?}, got {reply:?}"
            );
        }

        // Wrong password and empty password MUST fail closed with -WRONGPASS
        for bad_pw in ["wrong", ""] {
            s.write_all(&cmd(&["AUTH", bad_pw]))
                .await
                .expect("write bad auth");
            let n = s.read(&mut buf).await.expect("read bad auth");
            let reply = String::from_utf8_lossy(&buf[..n]);
            assert!(
                reply.starts_with("-WRONGPASS"),
                "expected -WRONGPASS for bad auth, got {reply:?}"
            );
        }

        // Still unauthenticated after failed AUTH
        s.write_all(&cmd(&["GET", "secret"]))
            .await
            .expect("get after bad");
        let n = s.read(&mut buf).await.expect("read after bad");
        assert!(String::from_utf8_lossy(&buf[..n]).starts_with("-NOAUTH"));

        // Valid AUTH succeeds and unlocks commands for this connection only
        s.write_all(&cmd(&["AUTH", "CacheSecret!2026"]))
            .await
            .expect("write good auth");
        let n = s.read(&mut buf).await.expect("read good auth");
        assert_eq!(&buf[..n], b"+OK\r\n");

        s.write_all(&cmd(&["SET", "k", "v"])).await.expect("set");
        let n = s.read(&mut buf).await.expect("read set");
        assert_eq!(&buf[..n], b"+OK\r\n");

        // Second connection starts unauthenticated (no cross-connection auth leak)
        let mut s2 = TcpStream::connect(addr).await.expect("connect 2");
        s2.write_all(&cmd(&["GET", "k"])).await.expect("s2 get");
        let n = s2.read(&mut buf).await.expect("s2 read");
        assert!(String::from_utf8_lossy(&buf[..n]).starts_with("-NOAUTH"));

        handle.abort();
    }
}
