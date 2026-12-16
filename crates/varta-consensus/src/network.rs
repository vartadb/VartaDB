#![forbid(unsafe_code)]

//! In-process OpenRaft network router with deterministic fault injection (`A02` / `A04`).

use crate::types::{NodeId, TypeConfig};
use openraft::error::{InstallSnapshotError, NetworkError, RPCError, RaftError, Unreachable};
use openraft::network::{RPCOption, RaftNetwork, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendEntriesResponse, InstallSnapshotRequest, InstallSnapshotResponse,
    VoteRequest, VoteResponse,
};
use openraft::{BasicNode, Raft};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct RouterState {
    nodes: BTreeMap<NodeId, Raft<TypeConfig>>,
    blocked_links: BTreeSet<(NodeId, NodeId)>,
    duplicate_links: BTreeSet<(NodeId, NodeId)>,
    link_delays_ms: BTreeMap<(NodeId, NodeId), u64>,
    drop_counts: BTreeMap<(NodeId, NodeId), usize>,
}

/// Fault-injectable in-process Raft network router for 3-voter consensus groups.
#[derive(Default, Clone)]
pub struct SimulatedNetworkRouter {
    state: Arc<Mutex<RouterState>>,
}

impl std::fmt::Debug for SimulatedNetworkRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimulatedNetworkRouter").finish()
    }
}

impl SimulatedNetworkRouter {
    /// Creates a new empty network router.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a Raft node handle for RPC delivery.
    pub fn register_node(&self, id: NodeId, raft: Raft<TypeConfig>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.nodes.insert(id, raft);
        }
    }

    /// Unregisters a Raft node handle (e.g., on simulated crash/shutdown).
    pub fn unregister_node(&self, id: NodeId) {
        if let Ok(mut guard) = self.state.lock() {
            guard.nodes.remove(&id);
        }
    }

    /// Blocks or unblocks a directed link `(from -> to)`.
    pub fn set_link_blocked(&self, from: NodeId, to: NodeId, blocked: bool) {
        if let Ok(mut guard) = self.state.lock() {
            if blocked {
                guard.blocked_links.insert((from, to));
            } else {
                guard.blocked_links.remove(&(from, to));
            }
        }
    }

    /// Partitions `isolated` node from all other nodes in `all_nodes` bidirectionally.
    pub fn isolate_node(&self, isolated: NodeId, all_nodes: &[NodeId]) {
        for &other in all_nodes {
            if other != isolated {
                self.set_link_blocked(isolated, other, true);
                self.set_link_blocked(other, isolated, true);
            }
        }
    }

    /// Clears all network partitions, delays, duplicates, and drop counters.
    pub fn heal_all(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.blocked_links.clear();
            guard.duplicate_links.clear();
            guard.link_delays_ms.clear();
            guard.drop_counts.clear();
        }
    }

    /// Enables or disables duplicate RPC delivery on `(from -> to)`.
    pub fn set_duplicate_link(&self, from: NodeId, to: NodeId, duplicate: bool) {
        if let Ok(mut guard) = self.state.lock() {
            if duplicate {
                guard.duplicate_links.insert((from, to));
            } else {
                guard.duplicate_links.remove(&(from, to));
            }
        }
    }

    /// Sets an artificial delivery delay in milliseconds on `(from -> to)`.
    pub fn set_link_delay_ms(&self, from: NodeId, to: NodeId, delay_ms: u64) {
        if let Ok(mut guard) = self.state.lock() {
            if delay_ms == 0 {
                guard.link_delays_ms.remove(&(from, to));
            } else {
                guard.link_delays_ms.insert((from, to), delay_ms);
            }
        }
    }

    /// Configures the next `count` RPCs on `(from -> to)` to be dropped.
    pub fn drop_next(&self, from: NodeId, to: NodeId, count: usize) {
        if let Ok(mut guard) = self.state.lock() {
            if count == 0 {
                guard.drop_counts.remove(&(from, to));
            } else {
                guard.drop_counts.insert((from, to), count);
            }
        }
    }

    fn resolve_route(
        &self,
        from: NodeId,
        to: NodeId,
    ) -> Result<(Raft<TypeConfig>, bool, u64), io::Error> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("router mutex poisoned"))?;

        if guard.blocked_links.contains(&(from, to)) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("link {from} -> {to} is partitioned"),
            ));
        }

        if let Some(remaining) = guard.drop_counts.get_mut(&(from, to)) {
            if *remaining > 0 {
                *remaining -= 1;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("injected packet drop on {from} -> {to}"),
                ));
            }
        }

        let raft = guard.nodes.get(&to).cloned().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                format!("target node {to} is offline"),
            )
        })?;

        let dup = guard.duplicate_links.contains(&(from, to));
        let delay = guard.link_delays_ms.get(&(from, to)).copied().unwrap_or(0);
        Ok((raft, dup, delay))
    }

    /// Returns a [`RaftNetworkFactory`] bound to `source_node`.
    pub fn factory_for(&self, source_node: NodeId) -> NodeNetworkFactory {
        NodeNetworkFactory {
            source_node,
            router: self.clone(),
        }
    }
}

/// [`RaftNetworkFactory`] bound to a specific source [`NodeId`].
#[derive(Debug, Clone)]
pub struct NodeNetworkFactory {
    source_node: NodeId,
    router: SimulatedNetworkRouter,
}

impl RaftNetworkFactory<TypeConfig> for NodeNetworkFactory {
    type Network = NodeNetworkClient;

    async fn new_client(&mut self, target: NodeId, _node: &BasicNode) -> Self::Network {
        NodeNetworkClient {
            source_node: self.source_node,
            target_node: target,
            router: self.router.clone(),
        }
    }
}

/// [`RaftNetwork`] client for a `(source_node -> target_node)` pair.
#[derive(Debug, Clone)]
pub struct NodeNetworkClient {
    source_node: NodeId,
    target_node: NodeId,
    router: SimulatedNetworkRouter,
}

impl RaftNetwork<TypeConfig> for NodeNetworkClient {
    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendEntriesResponse<NodeId>, RPCError<NodeId, BasicNode, RaftError<NodeId>>> {
        let (raft, dup, delay) = self
            .router
            .resolve_route(self.source_node, self.target_node)
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))?;

        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }

        if dup {
            let _ = raft.append_entries(rpc.clone()).await;
        }

        raft.append_entries(rpc)
            .await
            .map_err(|e| RPCError::Network(NetworkError::new(&e)))
    }

    async fn install_snapshot(
        &mut self,
        rpc: InstallSnapshotRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<
        InstallSnapshotResponse<NodeId>,
        RPCError<NodeId, BasicNode, RaftError<NodeId, InstallSnapshotError>>,
    > {
        let (raft, _dup, delay) = self
            .router
            .resolve_route(self.source_node, self.target_node)
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))?;

        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }

        raft.install_snapshot(rpc)
            .await
            .map_err(|e| RPCError::Network(NetworkError::new(&e)))
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<NodeId>,
        _option: RPCOption,
    ) -> Result<VoteResponse<NodeId>, RPCError<NodeId, BasicNode, RaftError<NodeId>>> {
        let (raft, dup, delay) = self
            .router
            .resolve_route(self.source_node, self.target_node)
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))?;

        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }

        if dup {
            let _ = raft.vote(rpc.clone()).await;
        }

        raft.vote(rpc)
            .await
            .map_err(|e| RPCError::Network(NetworkError::new(&e)))
    }
}
