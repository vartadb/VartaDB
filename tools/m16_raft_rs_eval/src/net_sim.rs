#![forbid(unsafe_code)]

use raft::eraftpb::Message as RaftMessage;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use varta_consensus::NodeId;

#[derive(Default)]
struct RaftRsRouterState {
    nodes: BTreeMap<NodeId, mpsc::UnboundedSender<RaftMessage>>,
    blocked_links: BTreeSet<(NodeId, NodeId)>,
    duplicate_links: BTreeSet<(NodeId, NodeId)>,
    link_delays_ms: BTreeMap<(NodeId, NodeId), u64>,
    drop_counts: BTreeMap<(NodeId, NodeId), usize>,
}

/// Fault-injectable in-process message router for `RaftRsAdapter` (`CBE-03` / `CBE-04`).
#[derive(Default, Clone)]
pub struct RaftRsNetworkRouter {
    state: Arc<Mutex<RaftRsRouterState>>,
}

impl std::fmt::Debug for RaftRsNetworkRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RaftRsNetworkRouter").finish()
    }
}

impl RaftRsNetworkRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_node(&self, id: NodeId, tx: mpsc::UnboundedSender<RaftMessage>) {
        if let Ok(mut g) = self.state.lock() {
            g.nodes.insert(id, tx);
        }
    }

    pub fn unregister_node(&self, id: NodeId) {
        if let Ok(mut g) = self.state.lock() {
            g.nodes.remove(&id);
        }
    }

    pub fn set_link_blocked(&self, from: NodeId, to: NodeId, blocked: bool) {
        if let Ok(mut g) = self.state.lock() {
            if blocked {
                g.blocked_links.insert((from, to));
            } else {
                g.blocked_links.remove(&(from, to));
            }
        }
    }

    pub fn isolate_node(&self, isolated: NodeId, all_nodes: &[NodeId]) {
        for &other in all_nodes {
            if other != isolated {
                self.set_link_blocked(isolated, other, true);
                self.set_link_blocked(other, isolated, true);
            }
        }
    }

    pub fn heal_all(&self) {
        if let Ok(mut g) = self.state.lock() {
            g.blocked_links.clear();
            g.duplicate_links.clear();
            g.link_delays_ms.clear();
            g.drop_counts.clear();
        }
    }

    pub fn set_duplicate_link(&self, from: NodeId, to: NodeId, duplicate: bool) {
        if let Ok(mut g) = self.state.lock() {
            if duplicate {
                g.duplicate_links.insert((from, to));
            } else {
                g.duplicate_links.remove(&(from, to));
            }
        }
    }

    pub fn set_link_delay_ms(&self, from: NodeId, to: NodeId, delay_ms: u64) {
        if let Ok(mut g) = self.state.lock() {
            if delay_ms == 0 {
                g.link_delays_ms.remove(&(from, to));
            } else {
                g.link_delays_ms.insert((from, to), delay_ms);
            }
        }
    }

    pub fn drop_next(&self, from: NodeId, to: NodeId, count: usize) {
        if let Ok(mut g) = self.state.lock() {
            if count == 0 {
                g.drop_counts.remove(&(from, to));
            } else {
                g.drop_counts.insert((from, to), count);
            }
        }
    }

    /// Sends a Raft message from `msg.from` to `msg.to`, honoring faults.
    pub fn send(&self, msg: RaftMessage) {
        let from = msg.from;
        let to = msg.to;
        let route = {
            let Ok(mut g) = self.state.lock() else {
                return;
            };
            if g.blocked_links.contains(&(from, to)) {
                return;
            }
            if let Some(rem) = g.drop_counts.get_mut(&(from, to)) {
                if *rem > 0 {
                    *rem -= 1;
                    return;
                }
            }
            let Some(tx) = g.nodes.get(&to).cloned() else {
                return;
            };
            let dup = g.duplicate_links.contains(&(from, to));
            let delay = g.link_delays_ms.get(&(from, to)).copied().unwrap_or(0);
            (tx, dup, delay)
        };

        let (tx, dup, delay) = route;
        if delay > 0 {
            let m = msg.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                if dup {
                    let _ = tx.send(m.clone());
                }
                let _ = tx.send(m);
            });
        } else {
            if dup {
                let _ = tx.send(msg.clone());
            }
            let _ = tx.send(msg);
        }
    }
}
