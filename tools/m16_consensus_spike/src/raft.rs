use std::collections::{BTreeMap, BTreeSet};

pub type NodeId = usize;
pub type Term = u64;
pub type LogIndex = u64;

pub const NUM_VOTERS: usize = 3;
pub const QUORUM: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Follower,
    Candidate,
    Leader,
    Crashed,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogEntry {
    pub term: Term,
    pub value: u8,
    pub client_id: u32,
    pub idempotency_key: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RpcPayload {
    RequestVoteReq {
        last_log_idx: LogIndex,
        last_log_term: Term,
    },
    RequestVoteResp {
        granted: bool,
    },
    AppendEntriesReq {
        prev_idx: LogIndex,
        prev_term: Term,
        entries: Vec<LogEntry>,
        leader_commit: LogIndex,
    },
    AppendEntriesResp {
        success: bool,
        match_idx: LogIndex,
    },
    SnapshotInstallReq {
        last_included_idx: LogIndex,
        last_included_term: Term,
        state_kv: BTreeMap<u32, u8>,
        checksum: u64,
    },
    SnapshotInstallResp {
        success: bool,
        match_idx: LogIndex,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Message {
    pub from: NodeId,
    pub to: NodeId,
    pub term: Term,
    pub payload: RpcPayload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProposeError {
    NotLeader { leader_hint: Option<NodeId> },
    Overloaded,
    UnknownCommit,
    IdempotencyConflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadIndexError {
    NotLeader,
    QuorumUnavailable,
    StaleLeader,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RaftNode {
    pub id: NodeId,
    // Durable state (persisted via fsync on real disk):
    pub current_term: Term,
    pub voted_for: Option<NodeId>,
    pub log: Vec<LogEntry>, // 1-indexed logically: log[idx - 1]
    pub applied_index: LogIndex,
    pub snapshot_idx: LogIndex,
    pub snapshot_term: Term,
    pub state_machine: BTreeMap<u32, u8>,
    pub applied_history: Vec<(LogIndex, Term, u8)>,
    pub idempotency_cache: BTreeMap<(u32, u64), (LogIndex, u8)>,

    // Volatile state:
    pub role: Role,
    pub commit_index: LogIndex,
    pub votes_granted: BTreeSet<NodeId>,
    pub next_index: [LogIndex; NUM_VOTERS],
    pub match_index: [LogIndex; NUM_VOTERS],
    pub inflight_proposals: usize,
    pub max_inflight_proposals: usize,
    pub read_index_acks: BTreeSet<NodeId>,
}

pub fn compute_snapshot_checksum(
    last_idx: LogIndex,
    last_term: Term,
    kv: &BTreeMap<u32, u8>,
) -> u64 {
    // Deterministic FNV-1a 64-bit checksum for spike verification (non-cryptographic;
    // production M16 uses AeadCipher XChaCha20-Poly1305 + SHA-256).
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in last_idx
        .to_le_bytes()
        .iter()
        .chain(last_term.to_le_bytes().iter())
    {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    for (k, v) in kv {
        for b in k.to_le_bytes().iter().chain(std::iter::once(v)) {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    hash
}

impl RaftNode {
    pub fn new(id: NodeId, max_inflight_proposals: usize) -> Self {
        Self {
            id,
            current_term: 0,
            voted_for: None,
            log: Vec::new(),
            applied_index: 0,
            snapshot_idx: 0,
            snapshot_term: 0,
            state_machine: BTreeMap::new(),
            applied_history: Vec::new(),
            idempotency_cache: BTreeMap::new(),
            role: Role::Follower,
            commit_index: 0,
            votes_granted: BTreeSet::new(),
            next_index: [1; NUM_VOTERS],
            match_index: [0; NUM_VOTERS],
            inflight_proposals: 0,
            max_inflight_proposals,
            read_index_acks: BTreeSet::new(),
        }
    }

    pub fn last_log_idx(&self) -> LogIndex {
        self.snapshot_idx + self.log.len() as LogIndex
    }

    pub fn last_log_term(&self) -> Term {
        self.log
            .last()
            .map(|e| e.term)
            .unwrap_or(self.snapshot_term)
    }

    pub fn term_at(&self, idx: LogIndex) -> Option<Term> {
        if idx == 0 {
            return Some(0);
        }
        if idx == self.snapshot_idx {
            return Some(self.snapshot_term);
        }
        if idx < self.snapshot_idx {
            return None;
        }
        let offset = (idx - self.snapshot_idx - 1) as usize;
        self.log.get(offset).map(|e| e.term)
    }

    pub fn entry_at(&self, idx: LogIndex) -> Option<&LogEntry> {
        if idx <= self.snapshot_idx {
            return None;
        }
        let offset = (idx - self.snapshot_idx - 1) as usize;
        self.log.get(offset)
    }

    pub fn start_election(&mut self) -> Vec<Message> {
        if self.role == Role::Crashed {
            return Vec::new();
        }
        self.current_term += 1;
        self.role = Role::Candidate;
        self.voted_for = Some(self.id);
        self.votes_granted.clear();
        self.votes_granted.insert(self.id);
        self.read_index_acks.clear();

        let last_log_idx = self.last_log_idx();
        let last_log_term = self.last_log_term();
        (0..NUM_VOTERS)
            .filter(|&peer| peer != self.id)
            .map(|peer| Message {
                from: self.id,
                to: peer,
                term: self.current_term,
                payload: RpcPayload::RequestVoteReq {
                    last_log_idx,
                    last_log_term,
                },
            })
            .collect()
    }

    pub fn propose(
        &mut self,
        value: u8,
        client_id: u32,
        idempotency_key: u64,
    ) -> Result<LogIndex, ProposeError> {
        if self.role != Role::Leader {
            return Err(ProposeError::NotLeader { leader_hint: None });
        }
        if let Some((prev_idx, prev_val)) =
            self.idempotency_cache.get(&(client_id, idempotency_key))
        {
            if *prev_val == value {
                return Ok(*prev_idx);
            }
            return Err(ProposeError::IdempotencyConflict);
        }
        if self.inflight_proposals >= self.max_inflight_proposals {
            return Err(ProposeError::Overloaded);
        }
        self.inflight_proposals += 1;
        let entry = LogEntry {
            term: self.current_term,
            value,
            client_id,
            idempotency_key,
        };
        self.log.push(entry);
        let idx = self.last_log_idx();
        self.match_index[self.id] = idx;
        Ok(idx)
    }

    pub fn send_append_entries(&self, peer: NodeId) -> Option<Message> {
        if self.role != Role::Leader || peer == self.id {
            return None;
        }
        let next_idx = self.next_index[peer];
        if next_idx <= self.snapshot_idx {
            let checksum = compute_snapshot_checksum(
                self.snapshot_idx,
                self.snapshot_term,
                &self.state_machine,
            );
            return Some(Message {
                from: self.id,
                to: peer,
                term: self.current_term,
                payload: RpcPayload::SnapshotInstallReq {
                    last_included_idx: self.snapshot_idx,
                    last_included_term: self.snapshot_term,
                    state_kv: self.state_machine.clone(),
                    checksum,
                },
            });
        }

        let prev_idx = next_idx - 1;
        let prev_term = self.term_at(prev_idx).unwrap_or(0);
        let start_offset = (next_idx - self.snapshot_idx - 1) as usize;
        let entries = if start_offset < self.log.len() {
            self.log[start_offset..].to_vec()
        } else {
            Vec::new()
        };
        Some(Message {
            from: self.id,
            to: peer,
            term: self.current_term,
            payload: RpcPayload::AppendEntriesReq {
                prev_idx,
                prev_term,
                entries,
                leader_commit: self.commit_index,
            },
        })
    }

    pub fn handle_message(&mut self, msg: Message) -> Vec<Message> {
        if self.role == Role::Crashed {
            return Vec::new();
        }
        if msg.term > self.current_term {
            self.current_term = msg.term;
            self.role = Role::Follower;
            self.voted_for = None;
            self.votes_granted.clear();
            self.read_index_acks.clear();
        }

        match msg.payload {
            RpcPayload::RequestVoteReq {
                last_log_idx,
                last_log_term,
            } => {
                let term_ok = msg.term >= self.current_term;
                let my_last_term = self.last_log_term();
                let my_last_idx = self.last_log_idx();
                let log_ok = last_log_term > my_last_term
                    || (last_log_term == my_last_term && last_log_idx >= my_last_idx);
                let vote_ok = self.voted_for.is_none() || self.voted_for == Some(msg.from);
                let granted = term_ok && log_ok && vote_ok;
                if granted {
                    self.voted_for = Some(msg.from);
                }
                vec![Message {
                    from: self.id,
                    to: msg.from,
                    term: self.current_term,
                    payload: RpcPayload::RequestVoteResp { granted },
                }]
            }
            RpcPayload::RequestVoteResp { granted } => {
                if self.role == Role::Candidate && msg.term == self.current_term && granted {
                    self.votes_granted.insert(msg.from);
                    if self.votes_granted.len() >= QUORUM {
                        self.role = Role::Leader;
                        let next = self.last_log_idx() + 1;
                        self.next_index = [next; NUM_VOTERS];
                        self.match_index = [0; NUM_VOTERS];
                        self.match_index[self.id] = self.last_log_idx();
                        self.inflight_proposals = 0;
                        self.read_index_acks.clear();
                        self.read_index_acks.insert(self.id);
                    }
                }
                Vec::new()
            }
            RpcPayload::AppendEntriesReq {
                prev_idx,
                prev_term,
                entries,
                leader_commit,
            } => {
                if msg.term < self.current_term {
                    return vec![Message {
                        from: self.id,
                        to: msg.from,
                        term: self.current_term,
                        payload: RpcPayload::AppendEntriesResp {
                            success: false,
                            match_idx: 0,
                        },
                    }];
                }
                self.role = Role::Follower;
                let log_ok =
                    prev_idx <= self.snapshot_idx || self.term_at(prev_idx) == Some(prev_term);
                if !log_ok {
                    return vec![Message {
                        from: self.id,
                        to: msg.from,
                        term: self.current_term,
                        payload: RpcPayload::AppendEntriesResp {
                            success: false,
                            match_idx: 0,
                        },
                    }];
                }

                // Append / reconcile conflicting suffix idempotently.
                let mut cur_idx = prev_idx;
                for entry in entries {
                    cur_idx += 1;
                    if cur_idx <= self.snapshot_idx {
                        continue;
                    }
                    let offset = (cur_idx - self.snapshot_idx - 1) as usize;
                    if offset < self.log.len() {
                        if self.log[offset].term != entry.term {
                            self.log.truncate(offset);
                            self.log.push(entry);
                        }
                    } else {
                        self.log.push(entry);
                    }
                }

                let last_idx = self.last_log_idx();
                if leader_commit > self.commit_index {
                    self.commit_index = leader_commit.min(last_idx);
                }

                vec![Message {
                    from: self.id,
                    to: msg.from,
                    term: self.current_term,
                    payload: RpcPayload::AppendEntriesResp {
                        success: true,
                        match_idx: prev_idx.max(cur_idx).min(last_idx),
                    },
                }]
            }
            RpcPayload::AppendEntriesResp { success, match_idx } => {
                if self.role == Role::Leader && msg.term == self.current_term {
                    if success {
                        if match_idx > self.match_index[msg.from] {
                            self.match_index[msg.from] = match_idx;
                        }
                        self.next_index[msg.from] = self.match_index[msg.from] + 1;
                        self.read_index_acks.insert(msg.from);
                        self.advance_commit_index();
                    } else if self.next_index[msg.from] > 1 {
                        self.next_index[msg.from] -= 1;
                    }
                }
                Vec::new()
            }
            RpcPayload::SnapshotInstallReq {
                last_included_idx,
                last_included_term,
                state_kv,
                checksum,
            } => {
                if msg.term < self.current_term {
                    return vec![Message {
                        from: self.id,
                        to: msg.from,
                        term: self.current_term,
                        payload: RpcPayload::SnapshotInstallResp {
                            success: false,
                            match_idx: 0,
                        },
                    }];
                }
                self.role = Role::Follower;
                let expected =
                    compute_snapshot_checksum(last_included_idx, last_included_term, &state_kv);
                if checksum != expected {
                    // Reject corrupted snapshot before mutating state (atomic staging abort).
                    return vec![Message {
                        from: self.id,
                        to: msg.from,
                        term: self.current_term,
                        payload: RpcPayload::SnapshotInstallResp {
                            success: false,
                            match_idx: self.applied_index,
                        },
                    }];
                }
                if last_included_idx > self.snapshot_idx {
                    // Atomic swap: truncate covered log entries and advance snapshot + applied_index.
                    let drop_count = (last_included_idx - self.snapshot_idx) as usize;
                    if drop_count >= self.log.len() {
                        self.log.clear();
                    } else {
                        self.log.drain(0..drop_count);
                    }
                    self.snapshot_idx = last_included_idx;
                    self.snapshot_term = last_included_term;
                    self.state_machine = state_kv;
                    if self.commit_index < last_included_idx {
                        self.commit_index = last_included_idx;
                    }
                    if self.applied_index < last_included_idx {
                        self.applied_index = last_included_idx;
                    }
                }
                vec![Message {
                    from: self.id,
                    to: msg.from,
                    term: self.current_term,
                    payload: RpcPayload::SnapshotInstallResp {
                        success: true,
                        match_idx: self.applied_index,
                    },
                }]
            }
            RpcPayload::SnapshotInstallResp { success, match_idx } => {
                if self.role == Role::Leader && msg.term == self.current_term && success {
                    if match_idx > self.match_index[msg.from] {
                        self.match_index[msg.from] = match_idx;
                    }
                    self.next_index[msg.from] = self.match_index[msg.from] + 1;
                }
                Vec::new()
            }
        }
    }

    fn advance_commit_index(&mut self) {
        let last = self.last_log_idx();
        for idx in (self.commit_index + 1)..=last {
            if self.term_at(idx) == Some(self.current_term) {
                let count = self.match_index.iter().filter(|&&m| m >= idx).count();
                if count >= QUORUM {
                    self.commit_index = idx;
                }
            }
        }
    }

    /// Apply committed entries sequentially and advance durable `applied_index`.
    /// Returns newly applied `(index, term, value, client_id, idempotency_key)` tuples.
    pub fn apply_committed(&mut self) -> Vec<(LogIndex, Term, u8, u32, u64)> {
        if self.role == Role::Crashed {
            return Vec::new();
        }
        let mut newly_applied = Vec::new();
        while self.applied_index < self.commit_index {
            let next_idx = self.applied_index + 1;
            if let Some(entry) = self.entry_at(next_idx).cloned() {
                self.applied_index = next_idx;
                self.state_machine.insert(entry.client_id, entry.value);
                self.applied_history
                    .push((next_idx, entry.term, entry.value));
                self.idempotency_cache.insert(
                    (entry.client_id, entry.idempotency_key),
                    (next_idx, entry.value),
                );
                if self.inflight_proposals > 0 {
                    self.inflight_proposals -= 1;
                }
                newly_applied.push((
                    next_idx,
                    entry.term,
                    entry.value,
                    entry.client_id,
                    entry.idempotency_key,
                ));
            } else {
                break;
            }
        }
        newly_applied
    }

    /// Compact log up to `applied_index` into an atomic snapshot.
    pub fn take_snapshot(&mut self) {
        if self.applied_index > self.snapshot_idx {
            if let Some(term) = self.term_at(self.applied_index) {
                let drop_count = (self.applied_index - self.snapshot_idx) as usize;
                if drop_count <= self.log.len() {
                    self.log.drain(0..drop_count);
                    self.snapshot_idx = self.applied_index;
                    self.snapshot_term = term;
                }
            }
        }
    }

    /// Linearizable `ReadIndex` check: requires active Leader + quorum heartbeat acks
    /// in current term + `applied_index >= commit_index`.
    pub fn check_read_index(&self) -> Result<LogIndex, ReadIndexError> {
        if self.role != Role::Leader {
            return Err(ReadIndexError::NotLeader);
        }
        if self.read_index_acks.len() < QUORUM {
            return Err(ReadIndexError::QuorumUnavailable);
        }
        if self.applied_index < self.commit_index {
            return Err(ReadIndexError::StaleLeader);
        }
        Ok(self.commit_index)
    }

    pub fn crash(&mut self) {
        self.role = Role::Crashed;
        // Volatile state lost; durable current_term, voted_for, log, applied_index, snapshot remain.
        self.commit_index = self.applied_index;
        self.votes_granted.clear();
        self.next_index = [1; NUM_VOTERS];
        self.match_index = [0; NUM_VOTERS];
        self.inflight_proposals = 0;
        self.read_index_acks.clear();
    }

    pub fn restart(&mut self) {
        if self.role == Role::Crashed {
            self.role = Role::Follower;
            self.commit_index = self.applied_index;
        }
    }
}
