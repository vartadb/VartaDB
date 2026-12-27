use thiserror::Error;

pub const DEFAULT_MAX_BULK_BYTES: usize = 512 * 1024;
pub const DEFAULT_MAX_ARRAY_LEN: usize = 1024;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RespError {
    #[error("incomplete frame")]
    Incomplete,
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("bulk string size {size} exceeds max {max}")]
    BulkTooLarge { size: usize, max: usize },
    #[error("array len {len} exceeds max {max}")]
    ArrayTooLarge { len: usize, max: usize },
}

/// RESP2 protocol value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RespValue {
    SimpleString(String),
    Error(String),
    Integer(i64),
    BulkString(Option<Vec<u8>>),
    Array(Option<Vec<RespValue>>),
}

impl RespValue {
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            RespValue::SimpleString(s) => {
                out.push(b'+');
                out.extend_from_slice(s.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            RespValue::Error(e) => {
                out.push(b'-');
                out.extend_from_slice(e.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            RespValue::Integer(n) => {
                out.push(b':');
                out.extend_from_slice(n.to_string().as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            RespValue::BulkString(None) => out.extend_from_slice(b"$-1\r\n"),
            RespValue::BulkString(Some(bytes)) => {
                out.push(b'$');
                out.extend_from_slice(bytes.len().to_string().as_bytes());
                out.extend_from_slice(b"\r\n");
                out.extend_from_slice(bytes);
                out.extend_from_slice(b"\r\n");
            }
            RespValue::Array(None) => out.extend_from_slice(b"*-1\r\n"),
            RespValue::Array(Some(items)) => {
                out.push(b'*');
                out.extend_from_slice(items.len().to_string().as_bytes());
                out.extend_from_slice(b"\r\n");
                for item in items {
                    item.encode_into(out);
                }
            }
        }
    }
}

/// Parse one RESP2 frame from `buf`, returning `(value, bytes_consumed)`.
pub fn parse_resp2(
    buf: &[u8],
    max_bulk: usize,
    max_array: usize,
) -> Result<(RespValue, usize), RespError> {
    if buf.is_empty() {
        return Err(RespError::Incomplete);
    }
    match buf[0] {
        b'+' => {
            let (line, next) = read_line(&buf[1..])?;
            Ok((
                RespValue::SimpleString(String::from_utf8_lossy(line).into_owned()),
                1 + next,
            ))
        }
        b'-' => {
            let (line, next) = read_line(&buf[1..])?;
            Ok((
                RespValue::Error(String::from_utf8_lossy(line).into_owned()),
                1 + next,
            ))
        }
        b':' => {
            let (line, next) = read_line(&buf[1..])?;
            let s = std::str::from_utf8(line)
                .map_err(|_| RespError::Protocol("invalid utf8 integer".to_string()))?;
            let n: i64 = s
                .parse()
                .map_err(|_| RespError::Protocol(format!("invalid integer: {s}")))?;
            Ok((RespValue::Integer(n), 1 + next))
        }
        b'$' => {
            let (line, next) = read_line(&buf[1..])?;
            let s = std::str::from_utf8(line)
                .map_err(|_| RespError::Protocol("invalid utf8 bulk len".to_string()))?;
            let len: isize = s
                .parse()
                .map_err(|_| RespError::Protocol(format!("invalid bulk len: {s}")))?;
            if len == -1 {
                return Ok((RespValue::BulkString(None), 1 + next));
            }
            if len < -1 {
                return Err(RespError::Protocol(format!("negative bulk len: {len}")));
            }
            let ulen = len as usize;
            if ulen > max_bulk {
                return Err(RespError::BulkTooLarge {
                    size: ulen,
                    max: max_bulk,
                });
            }
            let data_start = 1 + next;
            let total = data_start + ulen + 2;
            if buf.len() < total {
                return Err(RespError::Incomplete);
            }
            if &buf[data_start + ulen..total] != b"\r\n" {
                return Err(RespError::Protocol("missing CRLF after bulk".to_string()));
            }
            Ok((
                RespValue::BulkString(Some(buf[data_start..data_start + ulen].to_vec())),
                total,
            ))
        }
        b'*' => {
            let (line, next) = read_line(&buf[1..])?;
            let s = std::str::from_utf8(line)
                .map_err(|_| RespError::Protocol("invalid utf8 array len".to_string()))?;
            let len: isize = s
                .parse()
                .map_err(|_| RespError::Protocol(format!("invalid array len: {s}")))?;
            if len == -1 {
                return Ok((RespValue::Array(None), 1 + next));
            }
            if len < -1 {
                return Err(RespError::Protocol(format!("negative array len: {len}")));
            }
            let ulen = len as usize;
            if ulen > max_array {
                return Err(RespError::ArrayTooLarge {
                    len: ulen,
                    max: max_array,
                });
            }
            let mut pos = 1 + next;
            let mut items = Vec::with_capacity(ulen);
            for _ in 0..ulen {
                let (val, used) = parse_resp2(&buf[pos..], max_bulk, max_array)?;
                items.push(val);
                pos += used;
            }
            Ok((RespValue::Array(Some(items)), pos))
        }
        other => Err(RespError::Protocol(format!(
            "unexpected RESP2 prefix byte: 0x{other:02X}"
        ))),
    }
}

fn read_line(buf: &[u8]) -> Result<(&[u8], usize), RespError> {
    for i in 0..buf.len().saturating_sub(1) {
        if buf[i] == b'\r' && buf[i + 1] == b'\n' {
            return Ok((&buf[..i], i + 2));
        }
    }
    Err(RespError::Incomplete)
}
