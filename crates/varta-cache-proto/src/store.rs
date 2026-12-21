use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Strict architectural marker: VartaCache entries are ephemeral and never authoritative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheOrigin {
    EphemeralCache,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheIsolationPolicy {
    pub origin: CacheOrigin,
    pub authoritative: bool,
}

impl Default for CacheIsolationPolicy {
    fn default() -> Self {
        Self {
            origin: CacheOrigin::EphemeralCache,
            authoritative: false,
        }
    }
}

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("entry size {size} bytes exceeds max_memory_bytes {max}")]
    EntryTooLarge { size: usize, max: usize },
    #[error("ERR value is not an integer or out of range")]
    NotAnInteger,
    #[error("snapshot io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("snapshot serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    value: Vec<u8>,
    expires_at_ms: Option<u64>,
    last_access_gen: u64,
    approx_bytes: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct CacheSnapshot {
    policy: CacheIsolationPolicy,
    entries: HashMap<String, CacheEntry>,
}

/// Bounded-memory, LRU-evicting, TTL-supporting ephemeral cache.
#[derive(Debug)]
pub struct VartaCache {
    pub policy: CacheIsolationPolicy,
    max_memory_bytes: usize,
    used_bytes: usize,
    access_gen: u64,
    entries: HashMap<String, CacheEntry>,
    lru_queue: VecDeque<(String, u64)>,
    pub evictions: u64,
}

impl VartaCache {
    pub fn new(max_memory_bytes: usize) -> Self {
        Self {
            policy: CacheIsolationPolicy::default(),
            max_memory_bytes,
            used_bytes: 0,
            access_gen: 0,
            entries: HashMap::new(),
            lru_queue: VecDeque::new(),
            evictions: 0,
        }
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn entry_cost(key: &str, val: &[u8]) -> usize {
        key.len() + val.len() + 64
    }

    fn is_expired(entry: &CacheEntry, now: u64) -> bool {
        entry.expires_at_ms.is_some_and(|exp| now >= exp)
    }

    fn remove_entry(&mut self, key: &str) -> bool {
        if let Some(old) = self.entries.remove(key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.approx_bytes);
            true
        } else {
            false
        }
    }

    pub fn sweep_expired(&mut self) -> usize {
        let now = Self::now_ms();
        let expired_keys: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| Self::is_expired(e, now))
            .map(|(k, _)| k.clone())
            .collect();
        let count = expired_keys.len();
        for k in expired_keys {
            self.remove_entry(&k);
        }
        count
    }

    fn evict_until_fits(&mut self, needed: usize, skip_key: Option<&str>) {
        self.sweep_expired();
        while self.used_bytes + needed > self.max_memory_bytes {
            let Some((cand_key, cand_gen)) = self.lru_queue.pop_front() else {
                break;
            };
            if skip_key == Some(cand_key.as_str()) {
                continue;
            }
            let should_evict = self
                .entries
                .get(&cand_key)
                .is_some_and(|e| e.last_access_gen == cand_gen);
            if should_evict {
                self.remove_entry(&cand_key);
                self.evictions += 1;
            }
        }
    }

    pub fn set(
        &mut self,
        key: String,
        value: Vec<u8>,
        ttl_ms: Option<u64>,
    ) -> Result<(), CacheError> {
        let cost = Self::entry_cost(&key, &value);
        if cost > self.max_memory_bytes {
            return Err(CacheError::EntryTooLarge {
                size: cost,
                max: self.max_memory_bytes,
            });
        }
        self.remove_entry(&key);
        self.evict_until_fits(cost, Some(&key));

        self.access_gen = self.access_gen.wrapping_add(1);
        let gen = self.access_gen;
        let expires_at_ms = ttl_ms.map(|ms| Self::now_ms().saturating_add(ms));

        self.used_bytes += cost;
        self.entries.insert(
            key.clone(),
            CacheEntry {
                value,
                expires_at_ms,
                last_access_gen: gen,
                approx_bytes: cost,
            },
        );
        self.lru_queue.push_back((key, gen));
        Ok(())
    }

    pub fn get(&mut self, key: &str) -> Option<Vec<u8>> {
        let now = Self::now_ms();
        let expired = self
            .entries
            .get(key)
            .is_some_and(|e| Self::is_expired(e, now));
        if expired {
            self.remove_entry(key);
            return None;
        }
        self.access_gen = self.access_gen.wrapping_add(1);
        let gen = self.access_gen;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_access_gen = gen;
            let val = entry.value.clone();
            self.lru_queue.push_back((key.to_string(), gen));
            Some(val)
        } else {
            None
        }
    }

    pub fn del(&mut self, keys: &[String]) -> usize {
        let mut deleted = 0usize;
        for k in keys {
            if self.remove_entry(k) {
                deleted += 1;
            }
        }
        deleted
    }

    pub fn exists(&mut self, keys: &[String]) -> usize {
        let now = Self::now_ms();
        let mut count = 0usize;
        for k in keys {
            if let Some(e) = self.entries.get(k) {
                if Self::is_expired(e, now) {
                    self.remove_entry(k);
                } else {
                    count += 1;
                }
            }
        }
        count
    }

    pub fn expire(&mut self, key: &str, seconds: u64) -> bool {
        let now = Self::now_ms();
        if let Some(e) = self.entries.get(key) {
            if Self::is_expired(e, now) {
                self.remove_entry(key);
                return false;
            }
        } else {
            return false;
        }
        if let Some(e) = self.entries.get_mut(key) {
            e.expires_at_ms = Some(now.saturating_add(seconds.saturating_mul(1000)));
            true
        } else {
            false
        }
    }

    pub fn ttl(&mut self, key: &str) -> i64 {
        let now = Self::now_ms();
        match self.entries.get(key) {
            None => -2,
            Some(e) => match e.expires_at_ms {
                None => -1,
                Some(exp) if now >= exp => {
                    self.remove_entry(key);
                    -2
                }
                Some(exp) => ((exp - now) / 1000) as i64,
            },
        }
    }

    pub fn incr_by(&mut self, key: &str, delta: i64) -> Result<i64, CacheError> {
        let current = match self.get(key) {
            None => 0i64,
            Some(bytes) => {
                let s = std::str::from_utf8(&bytes).map_err(|_| CacheError::NotAnInteger)?;
                s.parse::<i64>().map_err(|_| CacheError::NotAnInteger)?
            }
        };
        let next = current.checked_add(delta).ok_or(CacheError::NotAnInteger)?;
        let existing_exp = self.entries.get(key).and_then(|e| e.expires_at_ms);
        let ttl_ms = existing_exp.map(|exp| exp.saturating_sub(Self::now_ms()));
        self.set(key.to_string(), next.to_string().into_bytes(), ttl_ms)?;
        Ok(next)
    }

    pub fn flushdb(&mut self) {
        self.entries.clear();
        self.lru_queue.clear();
        self.used_bytes = 0;
    }

    pub fn save_snapshot(&mut self, path: &Path) -> Result<(), CacheError> {
        self.sweep_expired();
        let snap = CacheSnapshot {
            policy: self.policy,
            entries: self.entries.clone(),
        };
        let bytes = serde_json::to_vec(&snap)?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn load_snapshot(path: &Path, max_memory_bytes: usize) -> Result<Self, CacheError> {
        let bytes = std::fs::read(path)?;
        let snap: CacheSnapshot = serde_json::from_slice(&bytes)?;
        let mut cache = Self::new(max_memory_bytes);
        let now = Self::now_ms();
        for (k, v) in snap.entries {
            if !Self::is_expired(&v, now) {
                let ttl_ms = v.expires_at_ms.map(|exp| exp.saturating_sub(now));
                let _ = cache.set(k, v.value, ttl_ms);
            }
        }
        Ok(cache)
    }
}
