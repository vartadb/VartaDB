use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

use crate::resp2::{
    parse_resp2, RespError, RespValue, DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_BULK_BYTES,
};
use crate::store::VartaCache;

pub async fn execute_resp_command(cache: &Arc<Mutex<VartaCache>>, cmd: RespValue) -> RespValue {
    let items = match cmd {
        RespValue::Array(Some(items)) if !items.is_empty() => items,
        _ => return RespValue::Error("ERR invalid command frame".to_string()),
    };

    let mut args: Vec<Vec<u8>> = Vec::with_capacity(items.len());
    for item in items {
        match item {
            RespValue::BulkString(Some(b)) => args.push(b),
            RespValue::SimpleString(s) => args.push(s.into_bytes()),
            _ => return RespValue::Error("ERR command arguments must be bulk strings".to_string()),
        }
    }

    let op = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
    let mut guard = cache.lock().await;

    match op.as_str() {
        "PING" => RespValue::SimpleString("PONG".to_string()),
        "GET" => {
            if args.len() != 2 {
                return RespValue::Error("ERR wrong number of arguments for 'get'".to_string());
            }
            let k = String::from_utf8_lossy(&args[1]);
            RespValue::BulkString(guard.get(&k))
        }
        "SET" => {
            if args.len() < 3 {
                return RespValue::Error("ERR wrong number of arguments for 'set'".to_string());
            }
            let key = String::from_utf8_lossy(&args[1]).into_owned();
            let val = args[2].clone();
            let mut ttl_ms: Option<u64> = None;
            if args.len() == 5 {
                let opt = String::from_utf8_lossy(&args[3]).to_ascii_uppercase();
                let num_str = String::from_utf8_lossy(&args[4]);
                let num: u64 = match num_str.parse() {
                    Ok(n) => n,
                    Err(_) => {
                        return RespValue::Error(
                            "ERR value is not an integer or out of range".to_string(),
                        )
                    }
                };
                match opt.as_str() {
                    "EX" => ttl_ms = Some(num.saturating_mul(1000)),
                    "PX" => ttl_ms = Some(num),
                    _ => return RespValue::Error("ERR syntax error".to_string()),
                }
            } else if args.len() != 3 {
                return RespValue::Error("ERR syntax error".to_string());
            }
            match guard.set(key, val, ttl_ms) {
                Ok(()) => RespValue::SimpleString("OK".to_string()),
                Err(e) => RespValue::Error(format!("ERR {e}")),
            }
        }
        "DEL" => {
            let keys: Vec<String> = args[1..]
                .iter()
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            RespValue::Integer(guard.del(&keys) as i64)
        }
        "EXISTS" => {
            let keys: Vec<String> = args[1..]
                .iter()
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            RespValue::Integer(guard.exists(&keys) as i64)
        }
        "EXPIRE" => {
            if args.len() != 3 {
                return RespValue::Error("ERR wrong number of arguments for 'expire'".to_string());
            }
            let key = String::from_utf8_lossy(&args[1]);
            let secs: u64 = match String::from_utf8_lossy(&args[2]).parse() {
                Ok(n) => n,
                Err(_) => {
                    return RespValue::Error(
                        "ERR value is not an integer or out of range".to_string(),
                    )
                }
            };
            RespValue::Integer(i64::from(guard.expire(&key, secs)))
        }
        "TTL" => {
            if args.len() != 2 {
                return RespValue::Error("ERR wrong number of arguments for 'ttl'".to_string());
            }
            let key = String::from_utf8_lossy(&args[1]);
            RespValue::Integer(guard.ttl(&key))
        }
        "INCR" => {
            if args.len() != 2 {
                return RespValue::Error("ERR wrong number of arguments for 'incr'".to_string());
            }
            let key = String::from_utf8_lossy(&args[1]);
            match guard.incr_by(&key, 1) {
                Ok(n) => RespValue::Integer(n),
                Err(e) => RespValue::Error(e.to_string()),
            }
        }
        "DECR" => {
            if args.len() != 2 {
                return RespValue::Error("ERR wrong number of arguments for 'decr'".to_string());
            }
            let key = String::from_utf8_lossy(&args[1]);
            match guard.incr_by(&key, -1) {
                Ok(n) => RespValue::Integer(n),
                Err(e) => RespValue::Error(e.to_string()),
            }
        }
        "DBSIZE" => RespValue::Integer(guard.len() as i64),
        "FLUSHDB" => {
            guard.flushdb();
            RespValue::SimpleString("OK".to_string())
        }
        _ => RespValue::Error(format!("ERR unknown command '{op}'")),
    }
}

async fn handle_client(mut stream: TcpStream, cache: Arc<Mutex<VartaCache>>) {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
        loop {
            match parse_resp2(&buf, DEFAULT_MAX_BULK_BYTES, DEFAULT_MAX_ARRAY_LEN) {
                Ok((val, used)) => {
                    buf.drain(..used);
                    let resp = execute_resp_command(&cache, val).await;
                    if stream.write_all(&resp.serialize()).await.is_err() {
                        return;
                    }
                }
                Err(RespError::Incomplete) => break,
                Err(e) => {
                    let err = RespValue::Error(format!("ERR {e}"));
                    let _ = stream.write_all(&err.serialize()).await;
                    return;
                }
            }
        }
    }
}

pub async fn spawn_loopback_server(
    cache: Arc<Mutex<VartaCache>>,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let c = Arc::clone(&cache);
            tokio::spawn(async move {
                handle_client(stream, c).await;
            });
        }
    });
    Ok((addr, handle))
}
