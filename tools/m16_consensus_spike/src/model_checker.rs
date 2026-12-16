use std::collections::{BTreeSet, HashSet, VecDeque};

use crate::raft::{LogEntry, LogIndex, Message, RaftNode, Role, Term, NUM_VOTERS};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AckedCommit {
    pub idx: LogIndex,
    pub term: Term,
    pub value: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelState {
    pub nodes: [RaftNode; NUM_VOTERS],
    pub inflight: BTreeSet<Message>,
    pub acked: BTreeSet<AckedCommit>,
    pub crashes_used: u8,
    pub dups_used: u8,
    pub drops_used: u8,
}

#[derive(Clone, Debug)]
pub struct ModelConfig {
    pub max_term: Term,
    pub max_log_len: usize,
    pub max_crashes: u8,
    pub max_dups: u8,
    pub max_drops: u8,
    pub max_inflight: usize,
    pub max_states: usize,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            max_term: 2,
            max_log_len: 2,
            max_crashes: 1,
            max_dups: 1,
            max_drops: 2,
            max_inflight: 6,
            max_states: 250_000,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ModelCheckReport {
    pub states_explored: usize,
    pub transitions_explored: usize,
    pub max_depth_reached: usize,
    pub elections_observed: usize,
    pub commits_observed: usize,
    pub acks_observed: usize,
    pub crashes_observed: usize,
    pub violations: Vec<String>,
}

impl ModelCheckReport {
    pub fn passed(&self) -> bool {
        self.violations.is_empty() && self.states_explored > 0
    }
}

pub fn check_invariants(state: &ModelState) -> Vec<String> {
    let mut violations = Vec::new();

    // 1. ElectionSafety: at most one Leader per term.
    for i in 0..NUM_VOTERS {
        for j in (i + 1)..NUM_VOTERS {
            let a = &state.nodes[i];
            let b = &state.nodes[j];
            if a.role == Role::Leader && b.role == Role::Leader && a.current_term == b.current_term
            {
                violations.push(format!(
                    "ElectionSafety violated: nodes {} and {} both Leader in term {}",
                    i, j, a.current_term
                ));
            }
        }
    }

    // 2. LogMatching: if two logs have an entry at index idx with the same term,
    //    their prefixes 1..=idx are identical.
    for i in 0..NUM_VOTERS {
        for j in (i + 1)..NUM_VOTERS {
            let a = &state.nodes[i];
            let b = &state.nodes[j];
            let min_len = a.log.len().min(b.log.len());
            for k in (0..min_len).rev() {
                if a.log[k].term == b.log[k].term {
                    if a.log[..=k] != b.log[..=k] {
                        violations.push(format!(
                            "LogMatching violated between node {} and {} at idx {}",
                            i,
                            j,
                            k + 1
                        ));
                    }
                    break;
                }
            }
        }
    }

    // 3. StateMachineSafety: applied_index <= commit_index, and no two nodes apply
    //    different entries at the same log index.
    for i in 0..NUM_VOTERS {
        let a = &state.nodes[i];
        if a.applied_index > a.commit_index {
            violations.push(format!(
                "StateMachineSafety violated: node {} applied_index {} > commit_index {}",
                i, a.applied_index, a.commit_index
            ));
        }
        for (j, b) in state.nodes.iter().enumerate().skip(i + 1) {
            let min_applied = a.applied_history.len().min(b.applied_history.len());
            for idx in 0..min_applied {
                if a.applied_history[idx] != b.applied_history[idx] {
                    violations.push(format!(
                        "StateMachineSafety violated: node {} and {} applied different entries at idx {}: {:?} vs {:?}",
                        i,
                        j,
                        idx + 1,
                        a.applied_history[idx],
                        b.applied_history[idx]
                    ));
                }
            }
        }
    }

    // 4. LeaderCompleteness & AcknowledgedCommitPreserved:
    //    Every acknowledged commit MUST be present in at least a quorum of nodes' durable logs
    //    and in the log of any active Leader (since Leaders have >= committed log).
    for ack in &state.acked {
        let idx = ack.idx as usize;
        let matching_quorum = state
            .nodes
            .iter()
            .filter(|n| {
                n.log
                    .get(idx - 1)
                    .map(|e: &LogEntry| e.term == ack.term && e.value == ack.value)
                    .unwrap_or(false)
            })
            .count();
        if matching_quorum < crate::raft::QUORUM {
            violations.push(format!(
                "AcknowledgedCommitPreserved violated: ack {:?} present on only {} nodes",
                ack, matching_quorum
            ));
        }
        for n in &state.nodes {
            if n.role == Role::Leader {
                let has_ack = n
                    .log
                    .get(idx - 1)
                    .map(|e| e.term == ack.term && e.value == ack.value)
                    .unwrap_or(false);
                if !has_ack {
                    violations.push(format!(
                        "LeaderCompleteness violated: Leader {} (term {}) missing ack {:?}",
                        n.id, n.current_term, ack
                    ));
                }
            }
        }
    }

    violations
}

pub fn run_exhaustive_model_check(cfg: &ModelConfig) -> ModelCheckReport {
    let init = ModelState {
        nodes: [
            RaftNode::new(0, 8),
            RaftNode::new(1, 8),
            RaftNode::new(2, 8),
        ],
        inflight: BTreeSet::new(),
        acked: BTreeSet::new(),
        crashes_used: 0,
        dups_used: 0,
        drops_used: 0,
    };

    let mut visited: HashSet<ModelState> = HashSet::new();
    let mut queue: VecDeque<(ModelState, usize)> = VecDeque::new();
    visited.insert(init.clone());
    queue.push_back((init, 0));

    let mut report = ModelCheckReport {
        states_explored: 0,
        transitions_explored: 0,
        max_depth_reached: 0,
        elections_observed: 0,
        commits_observed: 0,
        acks_observed: 0,
        crashes_observed: 0,
        violations: Vec::new(),
    };

    while let Some((state, depth)) = queue.pop_front() {
        report.states_explored += 1;
        report.max_depth_reached = report.max_depth_reached.max(depth);

        let inv = check_invariants(&state);
        if !inv.is_empty() {
            report.violations = inv;
            return report;
        }

        if report.states_explored >= cfg.max_states {
            break;
        }

        let mut push_next = |next: ModelState| {
            report.transitions_explored += 1;
            if visited.insert(next.clone()) {
                queue.push_back((next, depth + 1));
            }
        };

        // 1. StartElection
        for i in 0..NUM_VOTERS {
            if state.nodes[i].role != Role::Crashed
                && state.nodes[i].role != Role::Leader
                && state.nodes[i].current_term < cfg.max_term
                && state.inflight.len() < cfg.max_inflight
            {
                let mut next = state.clone();
                let msgs = next.nodes[i].start_election();
                for m in msgs {
                    next.inflight.insert(m);
                }
                report.elections_observed += 1;
                push_next(next);
            }
        }

        // 2. ClientPropose (values 1 and 2)
        for i in 0..NUM_VOTERS {
            if state.nodes[i].role == Role::Leader && state.nodes[i].log.len() < cfg.max_log_len {
                for val in [1u8, 2u8] {
                    let mut next = state.clone();
                    let key = (next.nodes[i].log.len() as u64) + 1;
                    if next.nodes[i].propose(val, 1, key).is_ok() {
                        push_next(next);
                    }
                }
            }
        }

        // 3. SendAppendEntries
        for i in 0..NUM_VOTERS {
            if state.nodes[i].role == Role::Leader && state.inflight.len() < cfg.max_inflight {
                for peer in 0..NUM_VOTERS {
                    if peer != i {
                        let mut next = state.clone();
                        if let Some(m) = next.nodes[i].send_append_entries(peer) {
                            if next.inflight.insert(m) {
                                push_next(next);
                            }
                        }
                    }
                }
            }
        }

        // 4. DeliverMessage (and optional Duplicate / Drop)
        for msg in &state.inflight {
            // Deliver (removing from inflight)
            {
                let mut next = state.clone();
                next.inflight.remove(msg);
                let prev_commit = next.nodes[msg.to].commit_index;
                let resps = next.nodes[msg.to].handle_message(msg.clone());
                if next.nodes[msg.to].commit_index > prev_commit {
                    report.commits_observed += 1;
                }
                for r in resps {
                    next.inflight.insert(r);
                }
                push_next(next);
            }

            // Duplicate delivery (keep msg in inflight)
            if state.dups_used < cfg.max_dups {
                let mut next = state.clone();
                next.dups_used += 1;
                let resps = next.nodes[msg.to].handle_message(msg.clone());
                for r in resps {
                    next.inflight.insert(r);
                }
                push_next(next);
            }

            // Drop message
            if state.drops_used < cfg.max_drops {
                let mut next = state.clone();
                next.drops_used += 1;
                next.inflight.remove(msg);
                push_next(next);
            }
        }

        // 5. ApplyCommitted (and ack ONLY AFTER apply on Leader)
        for i in 0..NUM_VOTERS {
            if state.nodes[i].role != Role::Crashed
                && state.nodes[i].applied_index < state.nodes[i].commit_index
            {
                let mut next = state.clone();
                let applied = next.nodes[i].apply_committed();
                if next.nodes[i].role == Role::Leader {
                    for (idx, term, val, _, _) in applied {
                        next.acked.insert(AckedCommit {
                            idx,
                            term,
                            value: val,
                        });
                        report.acks_observed += 1;
                    }
                }
                push_next(next);
            }
        }

        // 6. CrashNode / RestartNode
        for i in 0..NUM_VOTERS {
            if state.nodes[i].role != Role::Crashed && state.crashes_used < cfg.max_crashes {
                let mut next = state.clone();
                next.crashes_used += 1;
                next.nodes[i].crash();
                report.crashes_observed += 1;
                push_next(next);
            } else if state.nodes[i].role == Role::Crashed {
                let mut next = state.clone();
                next.nodes[i].restart();
                push_next(next);
            }
        }
    }

    report
}
