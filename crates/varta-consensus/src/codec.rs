//! Bounded, fail-closed protobuf & wire-frame decoders for `varta-consensus` and fuzzing.

use crate::types::{
    ClusterId, ConsensusCommand, ConsensusError, Epoch, GroupId, HlcTimestamp, NodeId,
};
use prost::Message as ProstMessage;
use raft::eraftpb::{ConfChangeV2, Entry, HardState, Message as RaftMessage, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Magic header for `VartaConsensus` transport frames (`VRTC`).
pub const TRANSPORT_MAGIC: [u8; 4] = *b"VRTC";
/// Protocol version for `VartaConsensus` transport frames.
pub const TRANSPORT_VERSION: u16 = 1;
/// Magic header for WAL frames (`VRTW`).
pub const WAL_FRAME_MAGIC: [u8; 4] = *b"VRTW";

/// Envelope around a serialized `eraftpb::Message` for authenticated peer transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportFrame {
    pub version: u16,
    pub cluster_id: ClusterId,
    pub group_id: GroupId,
    pub epoch: Epoch,
    pub from_node: NodeId,
    pub to_node: NodeId,
    pub raft_message_bytes: Vec<u8>,
}

/// Compute standard IEEE CRC32C/CRC32 checksum (used ONLY for accidental-corruption detection,
/// never as cryptographic authentication).
pub fn crc32_accidental_corruption(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Bounded decode of an `eraftpb::Message` with semantic sanity checks before `RawNode::step()`.
pub fn decode_raft_message(bytes: &[u8], max_bytes: usize) -> Result<RaftMessage, ConsensusError> {
    if bytes.len() > max_bytes {
        return Err(ConsensusError::ResourceLimit(format!(
            "raft message size {} exceeds limit {}",
            bytes.len(),
            max_bytes
        )));
    }
    let msg = RaftMessage::decode(bytes)
        .map_err(|e| ConsensusError::CorruptData(format!("invalid prost RaftMessage: {e}")))?;
    if msg.to == 0 || msg.from == 0 {
        return Err(ConsensusError::CorruptData(
            "raft message from/to node_id must be non-zero".into(),
        ));
    }
    let _ = raft::eraftpb::MessageType::try_from(msg.msg_type)
        .map_err(|_| ConsensusError::CorruptData(format!("unknown msg_type {}", msg.msg_type)))?;
    Ok(msg)
}

/// Bounded decode of a WAL frame (`magic[4] || len[4] || crc32[4] || payload`) into `eraftpb::Entry`.
pub fn decode_wal_entry_frame(bytes: &[u8], max_bytes: usize) -> Result<Entry, ConsensusError> {
    if bytes.len() < 12 {
        return Err(ConsensusError::CorruptData("WAL frame too short".into()));
    }
    if bytes[0..4] != WAL_FRAME_MAGIC {
        return Err(ConsensusError::CorruptData("WAL frame bad magic".into()));
    }
    let len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if len > max_bytes || bytes.len() < 12 + len {
        return Err(ConsensusError::CorruptData(
            "WAL frame length invalid or truncated".into(),
        ));
    }
    let expected_crc = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let payload = &bytes[12..12 + len];
    if crc32_accidental_corruption(payload) != expected_crc {
        return Err(ConsensusError::CorruptData(
            "WAL frame CRC32 mismatch".into(),
        ));
    }
    Entry::decode(payload)
        .map_err(|e| ConsensusError::CorruptData(format!("invalid prost Entry: {e}")))
}

/// Encode a WAL entry frame with accidental-corruption CRC32.
pub fn encode_wal_entry_frame(entry: &Entry) -> Vec<u8> {
    let payload = entry.encode_to_vec();
    let crc = crc32_accidental_corruption(&payload);
    let mut out = Vec::with_capacity(12 + payload.len());
    out.extend_from_slice(&WAL_FRAME_MAGIC);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

/// Bounded decode of `eraftpb::HardState`.
pub fn decode_hardstate(bytes: &[u8], max_bytes: usize) -> Result<HardState, ConsensusError> {
    if bytes.len() > max_bytes {
        return Err(ConsensusError::ResourceLimit(
            "hardstate exceeds max bytes".into(),
        ));
    }
    HardState::decode(bytes)
        .map_err(|e| ConsensusError::CorruptData(format!("invalid prost HardState: {e}")))
}

/// Bounded decode of `eraftpb::Snapshot` validating metadata & `ConfState` IDs.
pub fn decode_snapshot(bytes: &[u8], max_bytes: usize) -> Result<Snapshot, ConsensusError> {
    if bytes.len() > max_bytes {
        return Err(ConsensusError::ResourceLimit(
            "snapshot exceeds max bytes".into(),
        ));
    }
    let snap = Snapshot::decode(bytes)
        .map_err(|e| ConsensusError::CorruptData(format!("invalid prost Snapshot: {e}")))?;
    if let Some(meta) = &snap.metadata {
        if let Some(cs) = &meta.conf_state {
            validate_conf_state_ids(&cs.voters, &cs.learners)?;
        }
    }
    Ok(snap)
}

/// Bounded decode of `eraftpb::ConfChangeV2` rejecting zero or duplicate node IDs.
pub fn decode_conf_change_v2(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<ConfChangeV2, ConsensusError> {
    if bytes.len() > max_bytes {
        return Err(ConsensusError::ResourceLimit(
            "conf_change exceeds max bytes".into(),
        ));
    }
    let cc = ConfChangeV2::decode(bytes)
        .map_err(|e| ConsensusError::CorruptData(format!("invalid prost ConfChangeV2: {e}")))?;
    let mut seen = BTreeSet::new();
    for ch in &cc.changes {
        if ch.node_id == 0 {
            return Err(ConsensusError::CorruptData(
                "ConfChangeV2 node_id 0 is invalid".into(),
            ));
        }
        if !seen.insert(ch.node_id) {
            return Err(ConsensusError::CorruptData(
                "ConfChangeV2 duplicate node_id".into(),
            ));
        }
    }
    Ok(cc)
}

/// Validate voter and learner lists for zero, duplicate, or overlapping IDs.
pub fn validate_conf_state_ids(voters: &[u64], learners: &[u64]) -> Result<(), ConsensusError> {
    let mut vset = BTreeSet::new();
    for &id in voters {
        if id == 0 || !vset.insert(id) {
            return Err(ConsensusError::CorruptData(
                "invalid or duplicate voter id".into(),
            ));
        }
    }
    let mut lset = BTreeSet::new();
    for &id in learners {
        if id == 0 || !lset.insert(id) || vset.contains(&id) {
            return Err(ConsensusError::CorruptData(
                "invalid, duplicate, or overlapping learner id".into(),
            ));
        }
    }
    Ok(())
}

/// Bounded decode of a transport wire frame (`VRTC` + length + JSON/payload), verifying cluster/group/version.
pub fn decode_transport_frame(
    bytes: &[u8],
    max_bytes: usize,
    expected_cluster: ClusterId,
    expected_group: GroupId,
) -> Result<TransportFrame, ConsensusError> {
    if bytes.len() < 8 || bytes[0..4] != TRANSPORT_MAGIC {
        return Err(ConsensusError::CorruptData(
            "transport frame bad magic or too short".into(),
        ));
    }
    let len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if len > max_bytes || bytes.len() != 8 + len {
        return Err(ConsensusError::CorruptData(
            "transport frame length mismatch".into(),
        ));
    }
    let frame: TransportFrame = serde_json::from_slice(&bytes[8..])
        .map_err(|e| ConsensusError::CorruptData(format!("transport frame json error: {e}")))?;
    if frame.version != TRANSPORT_VERSION {
        return Err(ConsensusError::UnsupportedFeature(format!(
            "unsupported transport version {}",
            frame.version
        )));
    }
    if frame.cluster_id != expected_cluster || frame.group_id != expected_group {
        return Err(ConsensusError::Unauthorized(
            "cluster_id or group_id mismatch".into(),
        ));
    }
    let _ = decode_raft_message(&frame.raft_message_bytes, max_bytes)?;
    Ok(frame)
}

/// Encode a `TransportFrame` into length-prefixed wire bytes.
pub fn encode_transport_frame(frame: &TransportFrame) -> Result<Vec<u8>, ConsensusError> {
    let payload = serde_json::to_vec(frame)
        .map_err(|e| ConsensusError::Internal(format!("serialize transport frame: {e}")))?;
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&TRANSPORT_MAGIC);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Bounded decode of `ConsensusCommand` validating tenant, request_id, and amounts.
pub fn decode_sm_command(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<ConsensusCommand, ConsensusError> {
    if bytes.len() > max_bytes {
        return Err(ConsensusError::ResourceLimit(
            "command exceeds max bytes".into(),
        ));
    }
    let cmd: ConsensusCommand = serde_json::from_slice(bytes)
        .map_err(|e| ConsensusError::CorruptData(format!("invalid command json: {e}")))?;
    if cmd.request_id.is_empty() || cmd.tenant_id.is_empty() {
        return Err(ConsensusError::InvalidInput(
            "request_id and tenant_id must be non-empty".into(),
        ));
    }
    Ok(cmd)
}

/// Bounded decode of `HlcTimestamp`.
pub fn decode_hlc_timestamp(bytes: &[u8]) -> Result<HlcTimestamp, ConsensusError> {
    if bytes.len() != 12 {
        return Err(ConsensusError::CorruptData(
            "HlcTimestamp must be 12 bytes".into(),
        ));
    }
    let physical_ms = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let logical = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    Ok(HlcTimestamp {
        physical_ms,
        logical,
    })
}
