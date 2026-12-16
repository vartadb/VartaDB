use std::collections::VecDeque;

use crate::raft::{
    compute_snapshot_checksum, Message, NodeId, ProposeError, RaftNode, ReadIndexError, Role,
    RpcPayload, NUM_VOTERS,
};

pub struct SimCluster {
    pub nodes: [RaftNode; NUM_VOTERS],
    pub network: VecDeque<Message>,
    pub partitioned: [[bool; NUM_VOTERS]; NUM_VOTERS],
    pub duplicate_next: bool,
    pub dropped_count: usize,
    pub duplicated_count: usize,
}

impl SimCluster {
    pub fn new(max_inflight_proposals: usize) -> Self {
        Self {
            nodes: [
                RaftNode::new(0, max_inflight_proposals),
                RaftNode::new(1, max_inflight_proposals),
                RaftNode::new(2, max_inflight_proposals),
            ],
            network: VecDeque::new(),
            partitioned: [[false; NUM_VOTERS]; NUM_VOTERS],
            duplicate_next: false,
            dropped_count: 0,
            duplicated_count: 0,
        }
    }

    pub fn isolate_node(&mut self, id: NodeId) {
        for peer in 0..NUM_VOTERS {
            if peer != id {
                self.partitioned[id][peer] = true;
                self.partitioned[peer][id] = true;
            }
        }
    }

    pub fn heal_partitions(&mut self) {
        self.partitioned = [[false; NUM_VOTERS]; NUM_VOTERS];
    }

    pub fn enqueue(&mut self, msgs: Vec<Message>) {
        for m in msgs {
            self.network.push_back(m);
        }
    }

    pub fn step_network(&mut self, max_steps: usize) -> usize {
        let mut steps = 0;
        while steps < max_steps {
            let Some(msg) = self.network.pop_front() else {
                break;
            };
            steps += 1;
            if self.partitioned[msg.from][msg.to] {
                self.dropped_count += 1;
                continue;
            }
            if self.duplicate_next {
                self.duplicate_next = false;
                self.duplicated_count += 1;
                self.network.push_back(msg.clone());
            }
            let resps = self.nodes[msg.to].handle_message(msg);
            self.enqueue(resps);
        }
        steps
    }

    pub fn elect_leader(&mut self, candidate: NodeId) -> Result<NodeId, &'static str> {
        let msgs = self.nodes[candidate].start_election();
        self.enqueue(msgs);
        self.step_network(64);
        if self.nodes[candidate].role == Role::Leader {
            Ok(candidate)
        } else {
            Err("failed to elect candidate")
        }
    }

    pub fn replicate_and_apply(&mut self, leader: NodeId) {
        for peer in 0..NUM_VOTERS {
            if let Some(m) = self.nodes[leader].send_append_entries(peer) {
                self.network.push_back(m);
            }
        }
        self.step_network(64);
        // Second round to propagate updated commit_index to followers.
        for peer in 0..NUM_VOTERS {
            if let Some(m) = self.nodes[leader].send_append_entries(peer) {
                self.network.push_back(m);
            }
        }
        self.step_network(64);
        for n in &mut self.nodes {
            n.apply_committed();
        }
    }

    pub fn leaders(&self) -> Vec<NodeId> {
        self.nodes
            .iter()
            .filter(|n| n.role == Role::Leader)
            .map(|n| n.id)
            .collect()
    }
}

#[derive(Debug)]
pub struct SimScenarioResult {
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

pub fn run_all_fault_injection_scenarios() -> Vec<SimScenarioResult> {
    vec![
        scenario_1_normal_quorum_commit_and_apply_ordering(),
        scenario_2_partition_minority_fail_closed_and_stale_leader_fencing(),
        scenario_3_read_index_enforced_and_fails_closed_on_partition(),
        scenario_4_duplicate_and_idempotency_replay(),
        scenario_5_crash_recovery_durable_log_and_applied_index(),
        scenario_6_rolling_crashes_preserve_acknowledged_commits(),
        scenario_7_atomic_snapshot_install_and_corruption_rejection(),
        scenario_8_overload_backpressure_budget_enforcement(),
    ]
}

fn scenario_1_normal_quorum_commit_and_apply_ordering() -> SimScenarioResult {
    let mut sim = SimCluster::new(16);
    let leader = sim.elect_leader(0).expect("elect node 0");
    let idx = sim.nodes[leader].propose(42, 100, 1).expect("propose");
    // Before replication: commit_index == 0, applied_index == 0 (no premature ack!).
    assert_eq!(sim.nodes[leader].commit_index, 0);
    assert_eq!(sim.nodes[leader].applied_index, 0);

    sim.replicate_and_apply(leader);
    let ok = sim.nodes[leader].commit_index >= idx
        && sim.nodes[leader].applied_index >= idx
        && sim.nodes[leader].state_machine.get(&100) == Some(&42);
    SimScenarioResult {
        name: "S1_normal_quorum_commit_and_apply_ordering",
        passed: ok,
        detail: format!(
            "leader={} commit_idx={} applied_idx={}",
            leader, sim.nodes[leader].commit_index, sim.nodes[leader].applied_index
        ),
    }
}

fn scenario_2_partition_minority_fail_closed_and_stale_leader_fencing() -> SimScenarioResult {
    let mut sim = SimCluster::new(16);
    let old_leader = sim.elect_leader(0).expect("elect 0");
    sim.nodes[old_leader].propose(10, 1, 1).unwrap();
    sim.replicate_and_apply(old_leader);

    // Isolate old_leader (node 0). Minority cannot commit!
    sim.isolate_node(old_leader);
    let _uncommitted = sim.nodes[old_leader].propose(99, 1, 2).unwrap();
    sim.replicate_and_apply(old_leader);
    assert_eq!(
        sim.nodes[old_leader].commit_index, 1,
        "minority must not advance commit_index"
    );

    // Majority {1, 2} elects node 1 in higher term and commits value 20 at idx 2.
    let new_leader = sim.elect_leader(1).expect("elect 1");
    sim.nodes[new_leader].propose(20, 1, 3).unwrap();
    sim.replicate_and_apply(new_leader);

    // Heal partition: old_leader is fenced, steps down, and truncates uncommitted 99 -> adopts 20.
    sim.heal_partitions();
    sim.replicate_and_apply(new_leader);

    let ok = sim.nodes[old_leader].role == Role::Follower
        && sim.nodes[old_leader].current_term == sim.nodes[new_leader].current_term
        && sim.nodes[old_leader].state_machine.get(&1) == Some(&20)
        && sim.leaders() == vec![new_leader];

    SimScenarioResult {
        name: "S2_partition_minority_fail_closed_and_stale_leader_fencing",
        passed: ok,
        detail: format!(
            "old_leader_role={:?} new_leader={} term={} synced_val={:?}",
            sim.nodes[old_leader].role,
            new_leader,
            sim.nodes[new_leader].current_term,
            sim.nodes[old_leader].state_machine.get(&1)
        ),
    }
}

fn scenario_3_read_index_enforced_and_fails_closed_on_partition() -> SimScenarioResult {
    let mut sim = SimCluster::new(16);
    let leader = sim.elect_leader(0).expect("elect 0");
    sim.nodes[leader].propose(7, 5, 1).unwrap();
    sim.replicate_and_apply(leader);

    let healthy_read = sim.nodes[leader].check_read_index();
    assert!(healthy_read.is_ok());

    // Simulate quorum loss on ReadIndex heartbeat check: clear acks except self and isolate.
    sim.isolate_node(leader);
    sim.nodes[leader].read_index_acks.clear();
    sim.nodes[leader].read_index_acks.insert(leader);
    sim.replicate_and_apply(leader);
    let partitioned_read = sim.nodes[leader].check_read_index();
    let follower_read = sim.nodes[1].check_read_index();

    let ok = healthy_read == Ok(1)
        && partitioned_read == Err(ReadIndexError::QuorumUnavailable)
        && follower_read == Err(ReadIndexError::NotLeader);

    SimScenarioResult {
        name: "S3_read_index_enforced_and_fails_closed_on_partition",
        passed: ok,
        detail: format!(
            "healthy={:?} partitioned={:?} follower={:?}",
            healthy_read, partitioned_read, follower_read
        ),
    }
}

fn scenario_4_duplicate_and_idempotency_replay() -> SimScenarioResult {
    let mut sim = SimCluster::new(16);
    let leader = sim.elect_leader(0).expect("elect 0");
    let idx1 = sim.nodes[leader].propose(55, 77, 9001).unwrap();
    sim.duplicate_next = true;
    sim.replicate_and_apply(leader);

    // Client retries same (client_id, idempotency_key) with same value -> returns original idx1.
    let retry_ok = sim.nodes[leader].propose(55, 77, 9001);
    // Client reuses key with different payload -> rejected with IdempotencyConflict.
    let conflict = sim.nodes[leader].propose(66, 77, 9001);

    let ok = retry_ok == Ok(idx1)
        && conflict == Err(ProposeError::IdempotencyConflict)
        && sim.nodes[leader].applied_history.len() == 1
        && sim.duplicated_count >= 1;

    SimScenarioResult {
        name: "S4_duplicate_and_idempotency_replay",
        passed: ok,
        detail: format!(
            "retry={:?} conflict={:?} applied_len={} dups={}",
            retry_ok,
            conflict,
            sim.nodes[leader].applied_history.len(),
            sim.duplicated_count
        ),
    }
}

fn scenario_5_crash_recovery_durable_log_and_applied_index() -> SimScenarioResult {
    let mut sim = SimCluster::new(16);
    let leader = sim.elect_leader(0).expect("elect 0");
    sim.nodes[leader].propose(33, 12, 1).unwrap();
    sim.replicate_and_apply(leader);

    // Crash node 2, propose another entry on majority {0, 1}, then restart node 2.
    sim.nodes[2].crash();
    sim.nodes[leader].propose(44, 12, 2).unwrap();
    sim.replicate_and_apply(leader);

    sim.nodes[2].restart();
    sim.replicate_and_apply(leader);

    let ok = sim.nodes[2].applied_index == 2
        && sim.nodes[2].state_machine.get(&12) == Some(&44)
        && sim.nodes[2].applied_history == sim.nodes[leader].applied_history;

    SimScenarioResult {
        name: "S5_crash_recovery_durable_log_and_applied_index",
        passed: ok,
        detail: format!(
            "recovered_applied_idx={} history_len={}",
            sim.nodes[2].applied_index,
            sim.nodes[2].applied_history.len()
        ),
    }
}

fn scenario_6_rolling_crashes_preserve_acknowledged_commits() -> SimScenarioResult {
    let mut sim = SimCluster::new(16);
    let l0 = sim.elect_leader(0).expect("elect 0");
    sim.nodes[l0].propose(11, 1, 1).unwrap();
    sim.replicate_and_apply(l0);

    // Crash old leader 0; elect node 1; commit entry 2.
    sim.nodes[0].crash();
    let l1 = sim.elect_leader(1).expect("elect 1");
    sim.nodes[l1].propose(22, 2, 2).unwrap();
    sim.replicate_and_apply(l1);

    // Restart 0, crash 1; elect node 2; commit entry 3.
    sim.nodes[0].restart();
    sim.replicate_and_apply(l1);
    sim.nodes[1].crash();
    let l2 = sim.elect_leader(2).expect("elect 2");
    sim.nodes[l2].propose(33, 3, 3).unwrap();
    sim.replicate_and_apply(l2);

    sim.nodes[1].restart();
    sim.replicate_and_apply(l2);

    let ok = (0..NUM_VOTERS).all(|i| {
        sim.nodes[i].applied_index == 3
            && sim.nodes[i].state_machine.get(&1) == Some(&11)
            && sim.nodes[i].state_machine.get(&2) == Some(&22)
            && sim.nodes[i].state_machine.get(&3) == Some(&33)
    });

    SimScenarioResult {
        name: "S6_rolling_crashes_preserve_acknowledged_commits",
        passed: ok,
        detail: format!(
            "all_nodes_applied_idx=[{},{},{}]",
            sim.nodes[0].applied_index, sim.nodes[1].applied_index, sim.nodes[2].applied_index
        ),
    }
}

fn scenario_7_atomic_snapshot_install_and_corruption_rejection() -> SimScenarioResult {
    let mut sim = SimCluster::new(16);
    let leader = sim.elect_leader(0).expect("elect 0");

    // Isolate node 2 while leader commits & compacts 3 entries into a snapshot.
    sim.isolate_node(2);
    for k in 1..=3u64 {
        sim.nodes[leader]
            .propose((k * 10) as u8, k as u32, k)
            .unwrap();
    }
    sim.replicate_and_apply(leader);
    sim.nodes[leader].take_snapshot();

    // First send a corrupted snapshot to node 2 -> must reject without mutating state.
    sim.heal_partitions();
    let bad_msg = Message {
        from: leader,
        to: 2,
        term: sim.nodes[leader].current_term,
        payload: RpcPayload::SnapshotInstallReq {
            last_included_idx: sim.nodes[leader].snapshot_idx,
            last_included_term: sim.nodes[leader].snapshot_term,
            state_kv: sim.nodes[leader].state_machine.clone(),
            checksum: compute_snapshot_checksum(999, 999, &sim.nodes[leader].state_machine),
        },
    };
    let bad_resp = sim.nodes[2].handle_message(bad_msg);
    assert_eq!(
        sim.nodes[2].applied_index, 0,
        "corrupt snapshot must be rejected"
    );
    assert!(matches!(
        bad_resp.first().map(|m| &m.payload),
        Some(RpcPayload::SnapshotInstallResp { success: false, .. })
    ));

    // Now replicate valid snapshot from leader to node 2.
    sim.replicate_and_apply(leader);

    let ok = sim.nodes[2].snapshot_idx == 3
        && sim.nodes[2].applied_index == 3
        && sim.nodes[2].state_machine == sim.nodes[leader].state_machine;

    SimScenarioResult {
        name: "S7_atomic_snapshot_install_and_corruption_rejection",
        passed: ok,
        detail: format!(
            "node2_snapshot_idx={} node2_applied_idx={} kv_len={}",
            sim.nodes[2].snapshot_idx,
            sim.nodes[2].applied_index,
            sim.nodes[2].state_machine.len()
        ),
    }
}

fn scenario_8_overload_backpressure_budget_enforcement() -> SimScenarioResult {
    let mut sim = SimCluster::new(2);
    let leader = sim.elect_leader(0).expect("elect 0");
    assert!(sim.nodes[leader].propose(1, 1, 1).is_ok());
    assert!(sim.nodes[leader].propose(2, 1, 2).is_ok());
    let third = sim.nodes[leader].propose(3, 1, 3);
    sim.replicate_and_apply(leader);
    // After apply, inflight budget frees up.
    let after_apply = sim.nodes[leader].propose(3, 1, 3);

    let ok = third == Err(ProposeError::Overloaded) && after_apply.is_ok();
    SimScenarioResult {
        name: "S8_overload_backpressure_budget_enforcement",
        passed: ok,
        detail: format!("third={:?} after_apply={:?}", third, after_apply),
    }
}
