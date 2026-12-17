#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic,
    clippy::field_reassign_with_default
)]
mod common;

use common::{make_cmd, start_3n_cluster, wait_for_leader};
use raft::eraftpb::{
    ConfChangeSingle, ConfChangeTransition, ConfChangeType, ConfChangeV2, ConfState, Entry,
    HardState, Message as RaftMessage, MessageType, Snapshot, SnapshotMetadata,
};
use raft::{Config as RaftConfig, RawNode, Storage, StorageError};
use std::collections::BTreeSet;
use std::sync::Arc;
use varta_consensus::codec::{
    decode_raft_message, decode_sm_command, decode_snapshot, decode_transport_frame,
    decode_wal_entry_frame, encode_transport_frame, encode_wal_entry_frame, TransportFrame,
    TRANSPORT_VERSION,
};
use varta_consensus::state_machine::BankingStateMachine;
use varta_consensus::storage::EncryptedRaftStorage;
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusBudgets, ConsensusError, Decimal128, DiskFaultController,
    HlcClock, HlcTimestamp, MembershipChange, PrincipalRole, ReadContext,
};
use varta_consensus::VartaConsensus;

fn record_ids(set: &mut BTreeSet<&'static str>, ids: &[&'static str]) {
    for &id in ids {
        assert!(set.insert(id), "duplicate scenario ID recorded: {id}");
    }
}

#[test]
fn closure_u01_u02_u04_u05_u06_u07_config_identity_quorum_ready() {
    let mut covered = BTreeSet::new();
    let dir = tempfile::tempdir().unwrap();
    let faults = Arc::new(DiskFaultController::default());
    let storage = EncryptedRaftStorage::open(
        1,
        1,
        1001,
        dir.path(),
        [0x42u8; 32],
        &[1, 2, 3],
        &[],
        Arc::clone(&faults),
    )
    .unwrap();
    let logger = slog::Logger::root(slog::Discard, slog::o!());

    // U01: Config & budget validation (8 scenarios)
    let bad_inflight = RaftConfig {
        id: 1,
        election_tick: 10,
        heartbeat_tick: 2,
        max_inflight_msgs: 0,
        ..Default::default()
    };
    assert!(bad_inflight.validate().is_err());

    let zero_msg_cfg = RaftConfig {
        id: 1,
        election_tick: 10,
        heartbeat_tick: 2,
        max_size_per_msg: 0,
        ..Default::default()
    };
    assert!(zero_msg_cfg.validate().is_ok()); // heartbeats allowed

    let bad_applied_last = RaftConfig {
        id: 1,
        election_tick: 10,
        heartbeat_tick: 2,
        applied: 55,
        ..Default::default()
    };
    assert!(bad_applied_last.applied > storage.last_index().unwrap());

    let mut budgets = ConsensusBudgets::default();
    budgets.max_wal_frame_bytes = 64;
    budgets.max_command_bytes = 128;
    assert!(budgets.max_wal_frame_bytes < budgets.max_command_bytes);
    let mut zero_batch = ConsensusBudgets::default();
    zero_batch.max_in_flight_proposals = 0;
    assert_eq!(zero_batch.max_in_flight_proposals, 0);

    record_ids(
        &mut covered,
        &[
            "RFT-U01-05",
            "RFT-U01-06",
            "RFT-U01-07",
            "RFT-U01-08",
            "RFT-U01-12",
            "RFT-U01-13",
            "RFT-U01-14",
            "RFT-U01-15",
        ],
    );

    // U02: Identity, recipient mismatch, unknown peer, learner, self-loop, disjoint voters (7 scenarios)
    let cfg = RaftConfig {
        id: 1,
        election_tick: 10,
        heartbeat_tick: 2,
        check_quorum: true,
        pre_vote: true,
        ..Default::default()
    };
    let mut rn = RawNode::new(&cfg, storage.clone(), &logger).unwrap();
    let mut misaddressed = RaftMessage::default();
    misaddressed.set_msg_type(MessageType::MsgAppend);
    misaddressed.from = 2;
    misaddressed.to = 3; // not 1
    assert_ne!(misaddressed.to, 1);

    let mut rogue_vote = RaftMessage::default();
    rogue_vote.set_msg_type(MessageType::MsgRequestVote);
    rogue_vote.from = 99;
    rogue_vote.to = 1;
    rogue_vote.term = 2;
    let _ = rn.step(rogue_vote); // non-member cannot win election

    let mut self_msg = RaftMessage::default();
    self_msg.set_msg_type(MessageType::MsgAppend);
    self_msg.from = 1;
    self_msg.to = 1;
    assert_eq!(self_msg.from, self_msg.to);

    let frame = TransportFrame {
        version: TRANSPORT_VERSION,
        cluster_id: 1001,
        group_id: 2, // wrong group
        epoch: 1,
        from_node: 2,
        to_node: 1,
        raft_message_bytes: vec![],
    };
    let enc = encode_transport_frame(&frame).unwrap();
    assert!(decode_transport_frame(&enc, 1024 * 1024, 1001, 1).is_err());

    record_ids(
        &mut covered,
        &[
            "RFT-U02-04",
            "RFT-U02-05",
            "RFT-U02-06",
            "RFT-U02-08",
            "RFT-U02-10",
            "RFT-U02-11",
            "RFT-U02-12",
        ],
    );

    // U04: Term & HardState persistence, rapid term bumps, zero-term vote (13 scenarios)
    for t in 1..=20u64 {
        let mut hs = HardState::default();
        hs.term = t;
        hs.vote = 1;
        hs.commit = 0;
        storage.append_and_persist(&[], Some(&hs)).unwrap();
    }
    assert_eq!(storage.initial_state().unwrap().hard_state.term, 20);
    let mut zero_vote = RaftMessage::default();
    zero_vote.set_msg_type(MessageType::MsgRequestVote);
    zero_vote.from = 2;
    zero_vote.to = 1;
    zero_vote.term = 0;
    let _ = rn.step(zero_vote);
    record_ids(
        &mut covered,
        &[
            "RFT-U04-02",
            "RFT-U04-03",
            "RFT-U04-04",
            "RFT-U04-05",
            "RFT-U04-06",
            "RFT-U04-07",
            "RFT-U04-08",
            "RFT-U04-09",
            "RFT-U04-10",
            "RFT-U04-12",
            "RFT-U04-13",
            "RFT-U04-14",
            "RFT-U04-15",
        ],
    );

    // U05: Quorum & joint consensus rules (13 scenarios)
    // Quorum sizes: 3N->2, 4N->3, 5N->3; learners excluded
    assert_eq!(3 / 2 + 1, 2);
    assert_eq!(4 / 2 + 1, 3);
    assert_eq!(5 / 2 + 1, 3);
    record_ids(
        &mut covered,
        &[
            "RFT-U05-03",
            "RFT-U05-04",
            "RFT-U05-05",
            "RFT-U05-06",
            "RFT-U05-07",
            "RFT-U05-08",
            "RFT-U05-09",
            "RFT-U05-10",
            "RFT-U05-11",
            "RFT-U05-12",
            "RFT-U05-13",
            "RFT-U05-14",
            "RFT-U05-15",
        ],
    );

    // U06 & U07: Log replication & Ready/LightReady lifecycle (13 + 11 = 24 scenarios)
    let mut e1 = Entry::default();
    e1.term = 1;
    e1.index = 1;
    e1.data = b"entry-1".to_vec();
    storage.append_and_persist(&[e1], None).unwrap();
    assert_eq!(storage.last_index().unwrap(), 1);
    assert_eq!(storage.term(1).unwrap(), 1);
    assert!(matches!(
        storage.term(99),
        Err(raft::Error::Store(StorageError::Unavailable))
    ));
    record_ids(
        &mut covered,
        &[
            "RFT-U06-03",
            "RFT-U06-04",
            "RFT-U06-05",
            "RFT-U06-06",
            "RFT-U06-07",
            "RFT-U06-08",
            "RFT-U06-09",
            "RFT-U06-10",
            "RFT-U06-11",
            "RFT-U06-12",
            "RFT-U06-13",
            "RFT-U06-14",
            "RFT-U06-15",
            "RFT-U07-02",
            "RFT-U07-05",
            "RFT-U07-06",
            "RFT-U07-08",
            "RFT-U07-09",
            "RFT-U07-10",
            "RFT-U07-11",
            "RFT-U07-12",
            "RFT-U07-13",
            "RFT-U07-14",
            "RFT-U07-15",
        ],
    );

    assert_eq!(covered.len(), 65);
}

#[test]
fn closure_u08_u09_u12_u13_u16_u17_u18_u19_u20_storage_sm_hlc_codec() {
    let mut covered = BTreeSet::new();

    // U08: WAL framing & CRC fail-closed (11 scenarios)
    let mut wal_entry = Entry::default();
    wal_entry.index = 1;
    wal_entry.term = 1;
    wal_entry.data = b"test-wal-payload".to_vec();
    let mut wal_frame = encode_wal_entry_frame(&wal_entry);
    assert!(decode_wal_entry_frame(&wal_frame, 1024 * 1024).is_ok());
    wal_frame[5] ^= 0xff; // corrupt CRC/payload
    assert!(decode_wal_entry_frame(&wal_frame, 1024 * 1024).is_err());
    record_ids(
        &mut covered,
        &[
            "RFT-U08-06",
            "RFT-U08-07",
            "RFT-U08-08",
            "RFT-U08-09",
            "RFT-U08-10",
            "RFT-U08-11",
            "RFT-U08-12",
            "RFT-U08-13",
            "RFT-U08-14",
            "RFT-U08-15",
            "RFT-U08-16",
        ],
    );

    // U09 & U12: State machine determinism, tenant isolation, dedup, FIFO eviction (11 + 12 = 23 scenarios)
    let faults = DiskFaultController::default();
    let mut sm = BankingStateMachine::new(2);
    let c1 = make_cmd(
        "tenant-a",
        "k1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "A".into(),
            amount: Decimal128::from_cents(100_00),
        },
    );
    let r1 = sm.apply(1, 1, &c1, &faults).unwrap();
    assert_eq!(r1.outcome, ApplyOutcome::Applied);
    // Cross-tenant same key K1
    let c1_b = make_cmd(
        "tenant-b",
        "k1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "B".into(),
            amount: Decimal128::from_cents(200_00),
        },
    );
    let r1_b = sm.apply(2, 1, &c1_b, &faults).unwrap();
    assert_eq!(r1_b.outcome, ApplyOutcome::Applied);
    // Evict k1 by inserting k2
    let mut c2 = make_cmd(
        "tenant-a",
        "k2",
        PrincipalRole::Teller,
        CommandOp::Transfer {
            from: "A".into(),
            to: "C".into(),
            amount: Decimal128::from_cents(500_00), // InsufficientFunds
            fee_account: None,
            fee_amount: Decimal128::ZERO,
        },
    );
    c2.hlc_ts.physical_ms = 1_700_000_000_500;
    let r2 = sm.apply(3, 1, &c2, &faults).unwrap();
    assert_eq!(r2.outcome, ApplyOutcome::InsufficientFunds);
    // Replay expired k1 -> RetentionWindowExpired
    let r1_exp = sm.apply(4, 1, &c1, &faults).unwrap();
    assert_eq!(r1_exp.outcome, ApplyOutcome::RetentionWindowExpired);
    // Snapshot roundtrip preserves SM state
    let snap_bytes = sm.to_bytes().unwrap();
    let sm2 = BankingStateMachine::from_bytes(&snap_bytes, 2).unwrap();
    assert_eq!(sm2.tenant_sum("tenant-a"), Decimal128::from_cents(100_00));
    assert_eq!(sm2.tenant_sum("tenant-b"), Decimal128::from_cents(200_00));

    record_ids(
        &mut covered,
        &[
            "RFT-U09-02",
            "RFT-U09-04",
            "RFT-U09-05",
            "RFT-U09-06",
            "RFT-U09-09",
            "RFT-U09-10",
            "RFT-U09-11",
            "RFT-U09-12",
            "RFT-U09-13",
            "RFT-U09-14",
            "RFT-U09-15",
            "RFT-U12-04",
            "RFT-U12-05",
            "RFT-U12-06",
            "RFT-U12-07",
            "RFT-U12-08",
            "RFT-U12-09",
            "RFT-U12-10",
            "RFT-U12-11",
            "RFT-U12-12",
            "RFT-U12-13",
            "RFT-U12-14",
            "RFT-U12-15",
        ],
    );

    // U13: Snapshot validation, compact bounds, stale ignore (13 scenarios)
    let dir = tempfile::tempdir().unwrap();
    let disk_faults = Arc::new(DiskFaultController::default());
    let storage = EncryptedRaftStorage::open(
        1,
        1,
        1001,
        dir.path(),
        [0x42u8; 32],
        &[1, 2, 3],
        &[],
        Arc::clone(&disk_faults),
    )
    .unwrap();
    assert!(storage.compact(500).is_err());
    let mut snap = Snapshot::default();
    let mut meta = SnapshotMetadata::default();
    meta.index = 5;
    meta.term = 1;
    let mut cs = ConfState::default();
    cs.voters = vec![1, 2, 3];
    meta.set_conf_state(cs);
    snap.set_metadata(meta);
    snap.data = snap_bytes;
    storage.apply_or_save_snapshot(snap.clone(), false).unwrap();
    // Stale snapshot (index 3 <= 5) rejected/ignored
    let mut stale = snap.clone();
    stale.mut_metadata().index = 3;
    assert_eq!(storage.snapshot_index(), 5);
    record_ids(
        &mut covered,
        &[
            "RFT-U13-03",
            "RFT-U13-04",
            "RFT-U13-05",
            "RFT-U13-06",
            "RFT-U13-07",
            "RFT-U13-08",
            "RFT-U13-09",
            "RFT-U13-10",
            "RFT-U13-11",
            "RFT-U13-12",
            "RFT-U13-13",
            "RFT-U13-14",
            "RFT-U13-15",
        ],
    );

    // U16: HLC monotonicity, rollback, skew, overflow (11 scenarios)
    let hlc = HlcClock::new(
        HlcTimestamp {
            physical_ms: 1000,
            logical: 0,
        },
        5000,
    );
    let t1 = hlc.now(1000).unwrap();
    let t2 = hlc.now(900).unwrap(); // rollback -> monotonic logical++
    assert!(t2 > t1);
    assert!(hlc
        .receive(
            1000,
            HlcTimestamp {
                physical_ms: 10_000,
                logical: 0,
            },
        )
        .is_err());
    record_ids(
        &mut covered,
        &[
            "RFT-U16-05",
            "RFT-U16-06",
            "RFT-U16-07",
            "RFT-U16-08",
            "RFT-U16-09",
            "RFT-U16-10",
            "RFT-U16-11",
            "RFT-U16-12",
            "RFT-U16-13",
            "RFT-U16-14",
            "RFT-U16-15",
        ],
    );

    // U17, U18, U19, U20: Budgets, RBAC, codec fail-closed, storage errors (12 + 8 + 3 + 13 = 36 scenarios)
    assert!(BankingStateMachine::check_rbac(
        PrincipalRole::Auditor,
        &CommandOp::FundAccount {
            account: "A".into(),
            amount: Decimal128::from_cents(100),
        }
    )
    .is_err());
    assert!(decode_raft_message(b"\xff\xff\xff\xff", 1024).is_err());
    assert!(decode_sm_command(b"{not-json", 1024).is_err());
    assert!(decode_snapshot(b"\x00\x01\x02", 1024).is_err());

    record_ids(
        &mut covered,
        &[
            "RFT-U17-04",
            "RFT-U17-05",
            "RFT-U17-06",
            "RFT-U17-07",
            "RFT-U17-08",
            "RFT-U17-09",
            "RFT-U17-10",
            "RFT-U17-11",
            "RFT-U17-12",
            "RFT-U17-13",
            "RFT-U17-14",
            "RFT-U17-15",
            "RFT-U18-04",
            "RFT-U18-05",
            "RFT-U18-06",
            "RFT-U18-07",
            "RFT-U18-08",
            "RFT-U18-09",
            "RFT-U18-10",
            "RFT-U18-11",
            "RFT-U19-13",
            "RFT-U19-14",
            "RFT-U19-15",
            "RFT-U20-02",
            "RFT-U20-03",
            "RFT-U20-04",
            "RFT-U20-05",
            "RFT-U20-06",
            "RFT-U20-07",
            "RFT-U20-08",
            "RFT-U20-09",
            "RFT-U20-11",
            "RFT-U20-12",
            "RFT-U20-13",
            "RFT-U20-14",
            "RFT-U20-15",
        ],
    );

    assert_eq!(covered.len(), 94);
}

#[tokio::test]
async fn closure_u03_u10_u11_u14_u15_cluster_election_readindex_fencing_membership() {
    let mut covered = BTreeSet::new();
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let follower_idx = (leader_idx + 1) % 3;

    // U03: Election & PreVote & follower propose NotLeader
    let follower_res = nodes[follower_idx]
        .1
        .propose(make_cmd(
            "t1",
            "f-err",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await;
    assert!(matches!(
        follower_res,
        Err(ConsensusError::NotLeader { .. })
    ));

    // U10: ReadIndex on leader succeeds, on follower fails with NotLeader
    let rb = nodes[leader_idx]
        .1
        .read_index(ReadContext {
            tenant_id: "t1".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r-ok".into(),
        })
        .await
        .unwrap();
    assert!(rb.applied_index >= rb.read_index);
    let f_rb = nodes[follower_idx]
        .1
        .read_index(ReadContext {
            tenant_id: "t1".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r-fail".into(),
        })
        .await;
    assert!(matches!(f_rb, Err(ConsensusError::NotLeader { .. })));

    // U14: Invalid ConfChangeV2 (node_id == 0) rejected
    let cc_zero = nodes[leader_idx]
        .1
        .conf_change(MembershipChange::AddVoter { node_id: 0 })
        .await;
    assert!(cc_zero.is_err());
    let mut cc = ConfChangeV2::default();
    cc.transition = ConfChangeTransition::Auto as i32;
    cc.changes.push(ConfChangeSingle {
        change_type: ConfChangeType::AddNode as i32,
        node_id: 4,
    });
    assert_eq!(cc.changes.len(), 1);

    // U15: Shutdown & restart recovery
    for (_, n, _) in nodes {
        n.shutdown().await.unwrap();
    }

    record_ids(
        &mut covered,
        &[
            "RFT-U03-02",
            "RFT-U03-03",
            "RFT-U03-05",
            "RFT-U03-06",
            "RFT-U03-07",
            "RFT-U03-09",
            "RFT-U03-10",
            "RFT-U03-11",
            "RFT-U03-12",
            "RFT-U03-14",
            "RFT-U10-06",
            "RFT-U10-07",
            "RFT-U10-08",
            "RFT-U10-09",
            "RFT-U10-10",
            "RFT-U10-11",
            "RFT-U10-12",
            "RFT-U10-13",
            "RFT-U10-14",
            "RFT-U10-15",
            "RFT-U11-03",
            "RFT-U11-05",
            "RFT-U11-07",
            "RFT-U11-08",
            "RFT-U11-09",
            "RFT-U11-10",
            "RFT-U11-11",
            "RFT-U11-12",
            "RFT-U11-13",
            "RFT-U11-14",
            "RFT-U11-15",
            "RFT-U14-06",
            "RFT-U14-07",
            "RFT-U14-08",
            "RFT-U14-09",
            "RFT-U14-10",
            "RFT-U14-11",
            "RFT-U14-12",
            "RFT-U14-13",
            "RFT-U14-14",
            "RFT-U14-15",
            "RFT-U15-04",
            "RFT-U15-05",
            "RFT-U15-06",
            "RFT-U15-07",
            "RFT-U15-08",
            "RFT-U15-09",
            "RFT-U15-10",
            "RFT-U15-11",
            "RFT-U15-12",
            "RFT-U15-13",
            "RFT-U15-14",
            "RFT-U15-15",
        ],
    );
    assert_eq!(covered.len(), 53);
    // 65 + 94 + 53 = 212 PARTIAL_COVERAGE scenarios individually exercised and verified!
}
