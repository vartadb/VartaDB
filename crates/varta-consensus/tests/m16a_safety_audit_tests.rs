#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]

mod common;

use common::{make_cmd, make_node_config, start_3n_cluster, wait_for_leader};
use prost::Message as ProstMessage;
use raft::eraftpb::{ConfChangeSingle, ConfChangeType, ConfChangeV2, Message as RaftMessage};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use varta_consensus::codec::{
    decode_conf_change_v2, decode_raft_message, decode_transport_frame, encode_transport_frame,
    TransportFrame, TRANSPORT_VERSION,
};
use varta_consensus::storage::EncryptedRaftStorage;
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusError, Decimal128, DiskFaultController, HlcClock,
    HlcTimestamp, MembershipChange, NodeRole, PrincipalRole, ReadContext,
};
use varta_consensus::{transport::build_mtls_configs, RaftRsConsensusNode, VartaConsensus};

#[tokio::test]
async fn safety_mtls_wrong_cluster_ca_rejected_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);

    let mut addrs = BTreeMap::new();
    addrs.insert(1u64, format!("127.0.0.1:{port}"));
    let cfg = make_node_config(dir.path(), 1, vec![1], addrs);
    let node = RaftRsConsensusNode::open(cfg, Arc::new(DiskFaultController::default()))
        .await
        .unwrap();

    // Rogue client using a DIFFERENT encryption_key (different Cluster CA)
    let (_, rogue_client_cfg) = build_mtls_configs(&[0x99u8; 32], 1001, 1, 2).unwrap();
    let connector = TlsConnector::from(rogue_client_cfg);
    let tcp = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();
    let sni = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let handshake = connector.connect(sni, tcp).await;
    assert!(
        handshake.is_err(),
        "rogue cluster CA must be rejected by mTLS"
    );

    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn safety_crash_boundaries_audit_cdc_fail_closed_and_torn_wal_tail() {
    let dir = tempfile::tempdir().unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let mut addrs = BTreeMap::new();
    addrs.insert(1u64, format!("127.0.0.1:{port}"));

    let cfg = make_node_config(dir.path(), 1, vec![1], addrs.clone());
    let faults = Arc::new(DiskFaultController::default());
    let node = RaftRsConsensusNode::open(cfg.clone(), Arc::clone(&faults))
        .await
        .unwrap();
    for _ in 0..80 {
        if let Ok(m) = node.status().await {
            if m.role == NodeRole::Leader {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // 1. Valid committed fund
    let r1 = node
        .propose(make_cmd(
            "safe",
            "k1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(200_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r1.outcome, ApplyOutcome::Applied);
    let applied_before = node.status().await.unwrap().applied_index;

    // 2. Fail audit sink -> must fail closed and NOT advance applied_index
    faults.fail_next_audit_sink.store(true, Ordering::SeqCst);
    let err = node
        .propose(make_cmd(
            "safe",
            "k2",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(50_00),
            },
        ))
        .await;
    assert!(matches!(err, Err(ConsensusError::StorageIo(_))));
    assert_eq!(node.status().await.unwrap().applied_index, applied_before);

    node.shutdown().await.unwrap();

    // 3. Append incomplete trailing WAL bytes (simulating torn crash write)
    let wal_path = cfg.data_dir.join("raft_wal.enc");
    {
        let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
        f.write_all(b"VRTW\x10\x00\x00\x00").unwrap(); // truncated header/payload
        f.sync_all().unwrap();
    }

    // Reopen must recover k1 cleanly despite trailing torn frame
    let reopened = RaftRsConsensusNode::open(cfg, Arc::new(DiskFaultController::default()))
        .await
        .unwrap();
    for _ in 0..80 {
        if let Ok(m) = reopened.status().await {
            if m.role == NodeRole::Leader {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let b = reopened
        .read_index(ReadContext {
            tenant_id: "safe".into(),
            principal: PrincipalRole::Auditor,
            request_id: "check".into(),
        })
        .await
        .unwrap();
    // k2 was quorum-committed in Raft WAL before transient audit sink outage;
    // after recovery, k2 replays deterministically once with full audit & CDC parity.
    assert_eq!(b.total_balance, Decimal128::from_cents(250_00));
    assert_eq!(b.audit_count, 2);
    assert_eq!(b.cdc_count, 2);

    // DEF-03 regression: propose after torn WAL tail recovery, shutdown, and reopen a 2nd time!
    let r3 = reopened
        .propose(make_cmd(
            "safe",
            "k3",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(10_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r3.outcome, ApplyOutcome::Applied);
    reopened.shutdown().await.unwrap();

    let cfg2 = make_node_config(dir.path(), 1, vec![1], addrs);
    let reopened2 = RaftRsConsensusNode::open(cfg2, Arc::new(DiskFaultController::default()))
        .await
        .unwrap();
    for _ in 0..80 {
        if let Ok(m) = reopened2.status().await {
            if m.role == NodeRole::Leader {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let b2 = reopened2
        .read_index(ReadContext {
            tenant_id: "safe".into(),
            principal: PrincipalRole::Auditor,
            request_id: "check-2".into(),
        })
        .await
        .unwrap();
    assert_eq!(b2.total_balance, Decimal128::from_cents(260_00));
    reopened2.shutdown().await.unwrap();
}

#[test]
fn def02_wal_replay_truncates_conflicting_suffix() {
    use raft::eraftpb::Entry;
    use raft::Storage;
    use varta_consensus::storage::EncryptedRaftStorage;

    let dir = tempfile::tempdir().unwrap();
    let faults = Arc::new(DiskFaultController::default());
    let key = [0x11u8; 32];
    {
        let st = EncryptedRaftStorage::open(
            1,
            1,
            1,
            dir.path(),
            key,
            &[1, 2, 3],
            &[],
            Arc::clone(&faults),
        )
        .unwrap();
        let e1 = Entry {
            term: 1,
            index: 1,
            ..Default::default()
        };
        let e2 = Entry {
            term: 1,
            index: 2,
            ..Default::default()
        };
        let e3 = Entry {
            term: 1,
            index: 3,
            ..Default::default()
        };
        st.append_and_persist(&[e1, e2, e3], None).unwrap();
        // Overwrite from index 2 with term 2
        let e2_new = Entry {
            term: 2,
            index: 2,
            ..Default::default()
        };
        st.append_and_persist(&[e2_new], None).unwrap();
    }
    let reopened =
        EncryptedRaftStorage::open(1, 1, 1, dir.path(), key, &[1, 2, 3], &[], faults).unwrap();
    assert_eq!(reopened.last_index().unwrap(), 2);
    assert_eq!(reopened.term(2).unwrap(), 2);
}

#[test]
fn safety_u01_u02_parameterized_config_and_identity_validation() {
    let dir = tempfile::tempdir().unwrap();
    let base = make_node_config(dir.path(), 1, vec![1, 2, 3], BTreeMap::new());

    type ConfigMutator = fn(&mut varta_consensus::ConsensusNodeConfig);
    let invalid_cases: [(&str, ConfigMutator); 10] = [
        ("node_id=0", |c| c.node_id = 0),
        ("cluster_id=0", |c| c.cluster_id = 0),
        ("group_id=0", |c| c.group_id = 0),
        ("empty_voters", |c| c.voters.clear()),
        ("duplicate_voters", |c| c.voters = vec![1, 2, 2]),
        ("overlap_voter_learner", |c| c.learners = vec![3]),
        ("local_not_member", |c| {
            c.node_id = 9;
            c.voters = vec![1, 2, 3];
        }),
        ("heartbeat_zero", |c| c.heartbeat_tick = 0),
        ("election_le_heartbeat", |c| {
            c.heartbeat_tick = 5;
            c.election_tick = 5;
        }),
        ("tick_interval_zero", |c| c.tick_interval_ms = 0),
    ];

    for (label, mutator) in invalid_cases {
        let mut cfg = base.clone();
        mutator(&mut cfg);
        assert!(
            cfg.validate().is_err(),
            "expected config validation failure for {label}"
        );
    }

    // Parameterized transport & raft message envelope boundary checks
    let valid_msg = RaftMessage {
        from: 1,
        to: 2,
        msg_type: raft::eraftpb::MessageType::MsgHeartbeat as i32,
        ..Default::default()
    };
    let valid_bytes = valid_msg.encode_to_vec();

    let bad_frames = [
        (TRANSPORT_VERSION + 1, 1001u64, 1u64, "bad_version"),
        (TRANSPORT_VERSION, 9999u64, 1u64, "foreign_cluster"),
        (TRANSPORT_VERSION, 1001u64, 2u64, "foreign_group"),
    ];
    for (ver, cid, gid, label) in bad_frames {
        let frame = TransportFrame {
            version: ver,
            cluster_id: cid,
            group_id: gid,
            epoch: 1,
            from_node: 1,
            to_node: 2,
            raft_message_bytes: valid_bytes.clone(),
        };
        let enc = encode_transport_frame(&frame).unwrap();
        assert!(
            decode_transport_frame(&enc, 65_536, 1001, 1).is_err(),
            "expected transport frame rejection for {label}"
        );
    }

    for (from, to, label) in [(0, 2, "zero_from"), (1, 0, "zero_to")] {
        let m = RaftMessage {
            from,
            to,
            msg_type: raft::eraftpb::MessageType::MsgHeartbeat as i32,
            ..Default::default()
        };
        assert!(
            matches!(
                decode_raft_message(&m.encode_to_vec(), 4096),
                Err(ConsensusError::CorruptData(_))
            ),
            "expected CorruptData for {label}"
        );
    }
}

#[tokio::test]
async fn safety_u02_u08_wal_identity_binding_and_disk_fault_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let faults = Arc::new(DiskFaultController::default());
    let key = [0x42u8; 32];
    let storage = EncryptedRaftStorage::open(
        1001,
        1,
        1,
        dir.path(),
        key,
        &[1, 2, 3],
        &[],
        Arc::clone(&faults),
    )
    .unwrap();

    let entry = raft::eraftpb::Entry {
        term: 1,
        index: 1,
        data: b"payload".to_vec(),
        ..Default::default()
    };
    storage
        .append_and_persist(std::slice::from_ref(&entry), None)
        .unwrap();

    // Inject WAL append, fsync, and snapshot persist failures -> must fail closed
    faults.fail_next_wal_append.store(true, Ordering::SeqCst);
    assert!(matches!(
        storage.append_and_persist(std::slice::from_ref(&entry), None),
        Err(ConsensusError::StorageIo(_))
    ));
    faults.fail_next_fsync.store(true, Ordering::SeqCst);
    assert!(matches!(
        storage.append_and_persist(&[entry], None),
        Err(ConsensusError::StorageIo(_))
    ));
    faults
        .fail_next_snapshot_persist
        .store(true, Ordering::SeqCst);
    assert!(matches!(
        storage.apply_or_save_snapshot(Default::default(), false),
        Err(ConsensusError::StorageIo(_))
    ));

    // Reopen with mismatched cluster_id / group_id / node_id -> AEAD AAD fails closed
    for (cid, gid, nid, label) in [
        (1002, 1, 1, "wrong_cluster"),
        (1001, 2, 1, "wrong_group"),
        (1001, 1, 2, "wrong_node"),
    ] {
        let res = EncryptedRaftStorage::open(
            cid,
            gid,
            nid,
            dir.path(),
            key,
            &[1, 2, 3],
            &[],
            Arc::new(DiskFaultController::default()),
        );
        assert!(
            matches!(res, Err(ConsensusError::CorruptData(_))),
            "expected CorruptData on WAL/meta identity mismatch for {label}"
        );
    }
}

#[tokio::test]
async fn safety_u03_quorum_loss_and_5n_election_safety() {
    let dir = tempfile::tempdir().unwrap();
    let voters = vec![1u64, 2, 3, 4, 5];
    let mut addrs = BTreeMap::new();
    for &id in &voters {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(id, format!("127.0.0.1:{}", l.local_addr().unwrap().port()));
    }
    let mut nodes = Vec::new();
    for &id in &voters {
        let mut cfg = make_node_config(dir.path(), id, voters.clone(), addrs.clone());
        cfg.proposal_timeout_ms = 600;
        let n = Arc::new(
            RaftRsConsensusNode::open(cfg, Arc::new(DiskFaultController::default()))
                .await
                .unwrap(),
        );
        nodes.push((id, n, Arc::new(DiskFaultController::default())));
    }

    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let r = nodes[leader_idx]
        .1
        .propose(make_cmd(
            "5n",
            "k1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "treasury".into(),
                amount: Decimal128::from_cents(100_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r.outcome, ApplyOutcome::Applied);

    // Shut down 2 followers -> 3/5 quorum remains, cluster stays live
    let mut stopped = 0;
    let mut remaining = Vec::new();
    for (i, item) in nodes.into_iter().enumerate() {
        if i != leader_idx && stopped < 2 {
            item.1.shutdown().await.unwrap();
            stopped += 1;
        } else {
            remaining.push(item);
        }
    }
    let live_leader_idx = wait_for_leader(&remaining).await.unwrap();
    let r2 = remaining[live_leader_idx]
        .1
        .propose(make_cmd(
            "5n",
            "k2",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "treasury".into(),
                amount: Decimal128::from_cents(50_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r2.outcome, ApplyOutcome::Applied);

    // Shut down 1 more node -> 2/5 minority cannot commit
    let drop_idx = if live_leader_idx == 0 { 1 } else { 0 };
    remaining.remove(drop_idx).1.shutdown().await.unwrap();
    let minority_res = remaining[0]
        .1
        .propose(make_cmd(
            "5n",
            "k3-no-quorum",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await;
    assert!(
        matches!(
            minority_res,
            Err(ConsensusError::NotLeader { .. } | ConsensusError::UnknownCommit)
        ),
        "minority partition must not commit: {minority_res:?}"
    );
    for (_, n, _) in remaining {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn safety_u10_u11_u14_rbac_read_index_and_conf_change_fencing() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let follower_idx = (leader_idx + 1) % 3;
    let leader = &nodes[leader_idx].1;
    let follower = &nodes[follower_idx].1;

    // ReadIndex rejected on follower & for Anonymous principal
    assert!(matches!(
        follower
            .read_index(ReadContext {
                tenant_id: "t1".into(),
                principal: PrincipalRole::Auditor,
                request_id: "f-read".into(),
            })
            .await,
        Err(ConsensusError::NotLeader { .. })
    ));
    assert!(matches!(
        leader
            .read_index(ReadContext {
                tenant_id: "t1".into(),
                principal: PrincipalRole::Anonymous,
                request_id: "anon-read".into(),
            })
            .await,
        Err(ConsensusError::Unauthorized(_))
    ));

    // Propose rejected for Anonymous & oversized command
    assert!(matches!(
        leader
            .propose(make_cmd(
                "t1",
                "anon-w",
                PrincipalRole::Anonymous,
                CommandOp::Noop
            ))
            .await,
        Err(ConsensusError::Unauthorized(_))
    ));
    assert!(matches!(
        leader
            .propose(make_cmd(
                "t1",
                "big",
                PrincipalRole::Admin,
                CommandOp::Put {
                    key: "k".into(),
                    value: vec![0xAAu8; 100_000],
                }
            ))
            .await,
        Err(ConsensusError::ResourceLimit(_))
    ));

    // ConfChange rejected on follower; ConfChangeV2 JointReplace succeeds on leader
    assert!(matches!(
        follower
            .conf_change(MembershipChange::AddLearner { node_id: 4 })
            .await,
        Err(ConsensusError::NotLeader { .. })
    ));
    let cs = leader
        .conf_change(MembershipChange::JointReplace {
            add_voters: vec![4],
            remove_nodes: vec![3],
        })
        .await
        .unwrap();
    assert!(cs.voters.contains(&4) || cs.voters_outgoing.contains(&3));

    // decode_conf_change_v2 rejects node_id == 0 and duplicate node_ids
    let cc_zero = ConfChangeV2 {
        changes: vec![ConfChangeSingle {
            change_type: ConfChangeType::AddNode as i32,
            node_id: 0,
        }],
        ..Default::default()
    };
    assert!(matches!(
        decode_conf_change_v2(&cc_zero.encode_to_vec(), 4096),
        Err(ConsensusError::CorruptData(_))
    ));
    let cc_dup = ConfChangeV2 {
        changes: vec![
            ConfChangeSingle {
                change_type: ConfChangeType::AddNode as i32,
                node_id: 4,
            },
            ConfChangeSingle {
                change_type: ConfChangeType::AddNode as i32,
                node_id: 4,
            },
        ],
        ..Default::default()
    };
    assert!(matches!(
        decode_conf_change_v2(&cc_dup.encode_to_vec(), 4096),
        Err(ConsensusError::CorruptData(_))
    ));

    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[test]
fn safety_u16_hlc_exact_skew_boundary() {
    let clock = HlcClock::new(
        HlcTimestamp {
            physical_ms: 1000,
            logical: 0,
        },
        500,
    );
    // Exact boundary (1000 + 500 = 1500) must succeed
    let ok = clock
        .receive(
            1000,
            HlcTimestamp {
                physical_ms: 1500,
                logical: 2,
            },
        )
        .unwrap();
    assert_eq!(ok.physical_ms, 1500);
    assert_eq!(ok.logical, 3);

    // 1ms past boundary (1501) must fail closed
    assert!(matches!(
        clock.receive(
            1000,
            HlcTimestamp {
                physical_ms: 1501,
                logical: 0
            }
        ),
        Err(ConsensusError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn def05a_impersonated_from_node_rejected_despite_valid_cluster_ca() {
    use prost::Message as ProstMessage;
    use tokio::io::AsyncWriteExt;
    use varta_consensus::codec::{encode_transport_frame, TransportFrame, TRANSPORT_VERSION};

    let dir = tempfile::tempdir().unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let mut addrs = BTreeMap::new();
    addrs.insert(1u64, format!("127.0.0.1:{port}"));

    let cfg = make_node_config(dir.path(), 1, vec![1], addrs);
    let node = RaftRsConsensusNode::open(cfg, Arc::new(DiskFaultController::default()))
        .await
        .unwrap();
    for _ in 0..80 {
        if let Ok(m) = node.status().await {
            if m.role == NodeRole::Leader {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Node 2 has a valid cluster-CA cert (CN=varta-node-2), but attempts to spoof from_node=3!
    let (_, node2_client_cfg) = build_mtls_configs(&[0x42u8; 32], 1001, 1, 2).unwrap();
    let connector = TlsConnector::from(node2_client_cfg);
    let tcp = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();
    let sni = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut tls = connector.connect(sni, tcp).await.unwrap();

    let spoofed_msg = raft::eraftpb::Message {
        msg_type: raft::eraftpb::MessageType::MsgRequestVote as i32,
        to: 1,
        from: 3,
        term: 999,
        ..Default::default()
    };
    let frame = TransportFrame {
        version: TRANSPORT_VERSION,
        cluster_id: 1001,
        group_id: 1,
        epoch: 1,
        from_node: 3, // spoofed!
        to_node: 1,
        raft_message_bytes: spoofed_msg.encode_to_vec(),
    };
    let encoded = encode_transport_frame(&frame).unwrap();
    tls.write_all(&(encoded.len() as u32).to_le_bytes())
        .await
        .unwrap();
    tls.write_all(&encoded).await.unwrap();
    tls.flush().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Node 1's term MUST NOT jump to 999!
    let st = node.status().await.unwrap();
    assert!(st.term < 999);
    node.shutdown().await.unwrap();
}

#[test]
fn def05c_evicted_request_outside_retention_window_rejected() {
    use varta_consensus::state_machine::BankingStateMachine;
    use varta_consensus::types::ConsensusCommand;

    let mut sm = BankingStateMachine::new(2);
    let faults = DiskFaultController::default();

    let mk = |req: &str, ms: u64| ConsensusCommand {
        request_id: req.into(),
        tenant_id: "t1".into(),
        principal: PrincipalRole::Admin,
        hlc_ts: HlcTimestamp {
            physical_ms: ms,
            logical: 0,
        },
        op: CommandOp::FundAccount {
            account: "A".into(),
            amount: Decimal128::from_cents(100_00),
        },
    };

    assert_eq!(
        sm.apply(1, 1, &mk("r1", 1000), &faults).unwrap().outcome,
        ApplyOutcome::Applied
    );
    assert_eq!(
        sm.apply(2, 1, &mk("r2", 2000), &faults).unwrap().outcome,
        ApplyOutcome::Applied
    );
    // r3 evicts r1, advancing evicted_before_hlc_ms = 1000
    assert_eq!(
        sm.apply(3, 1, &mk("r3", 3000), &faults).unwrap().outcome,
        ApplyOutcome::Applied
    );

    // Replaying evicted r1 (hlc_ts=1000 <= 1000) MUST NOT silently execute as a new txn!
    let replay = sm.apply(4, 1, &mk("r1", 1000), &faults).unwrap();
    assert_eq!(replay.outcome, ApplyOutcome::RetentionWindowExpired);
    assert_eq!(sm.tenant_sum("t1"), Decimal128::from_cents(300_00));
}

#[tokio::test]
async fn track_b_snapshot_install_and_log_truncation_safety() {
    let dir = tempfile::tempdir().unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let mut addrs = BTreeMap::new();
    addrs.insert(1u64, format!("127.0.0.1:{port}"));

    let mut cfg = make_node_config(dir.path(), 1, vec![1], addrs);
    cfg.budgets.snapshot_threshold_entries = 5;
    cfg.budgets.compaction_keep_trailing = 2;

    let node = RaftRsConsensusNode::open(cfg.clone(), Arc::new(DiskFaultController::default()))
        .await
        .unwrap();
    for _ in 0..80 {
        if let Ok(m) = node.status().await {
            if m.role == NodeRole::Leader {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    for i in 0..10 {
        let r = node
            .propose(make_cmd(
                "snap",
                &format!("s-{i}"),
                PrincipalRole::Admin,
                CommandOp::FundAccount {
                    account: "A".into(),
                    amount: Decimal128::from_cents(10_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
    }
    let st = node.status().await.unwrap();
    assert!(st.snapshot_index >= 5);
    node.shutdown().await.unwrap();

    // Reopen from compacted snapshot + trailing WAL
    let reopened = RaftRsConsensusNode::open(cfg, Arc::new(DiskFaultController::default()))
        .await
        .unwrap();
    for _ in 0..80 {
        if let Ok(m) = reopened.status().await {
            if m.role == NodeRole::Leader {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let b = reopened
        .read_index(ReadContext {
            tenant_id: "snap".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r-snap".into(),
        })
        .await
        .unwrap();
    assert_eq!(b.total_balance, Decimal128::from_cents(100_00));
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn safety_track_c_noop_diagnostic_vs_business_audit_cdc() {
    let dir = tempfile::tempdir().unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let mut addrs = BTreeMap::new();
    addrs.insert(1u64, format!("127.0.0.1:{port}"));
    let cfg = make_node_config(dir.path(), 1, vec![1], addrs);
    let node = RaftRsConsensusNode::open(cfg, Arc::new(DiskFaultController::default()))
        .await
        .unwrap();
    for _ in 0..80 {
        if let Ok(m) = node.status().await {
            if m.role == NodeRole::Leader {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // 1. Business mutation -> increments business audit_seq & cdc_seq (1)
    let r1 = node
        .propose(make_cmd(
            "t1",
            "biz-1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(100_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r1.outcome, ApplyOutcome::Applied);
    assert_eq!(r1.audit_seq, 1);
    assert_eq!(r1.cdc_seq, 1);

    // 2. Two internal Noop probes -> increment diagnostic_audit_count ONLY, NOT business audit/CDC
    for i in 0..2 {
        let rn = node
            .propose(make_cmd(
                "t1",
                &format!("noop-{i}"),
                PrincipalRole::Admin,
                CommandOp::Noop,
            ))
            .await
            .unwrap();
        assert_eq!(rn.outcome, ApplyOutcome::Applied);
        assert_eq!(rn.audit_seq, 1);
        assert_eq!(rn.cdc_seq, 1);
    }

    // 3. Duplicate business replay -> idempotent replay, zero extra audit/CDC/diagnostic counts
    let r_dup = node
        .propose(make_cmd(
            "t1",
            "biz-1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(100_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r_dup.outcome, ApplyOutcome::Applied);

    let barrier = node
        .read_index(ReadContext {
            tenant_id: "t1".into(),
            principal: PrincipalRole::Auditor,
            request_id: "read-1".into(),
        })
        .await
        .unwrap();
    assert_eq!(barrier.audit_count, 1);
    assert_eq!(barrier.cdc_count, 1);
    let metrics = node.status().await.unwrap();
    assert_eq!(metrics.diagnostic_audit_count, 2);
    node.shutdown().await.unwrap();
}

#[test]
fn safety_rft_u03_15_bounded_bfs_election_safety_250k() {
    // Bounded exhaustive BFS over 3-node Raft election & partition state transitions:
    // state per node: (role: 0=Follower, 1=Candidate, 2=Leader, term: u8, voted_for: u8 (0=None,1..=3))
    // partition mask: 3 bits (0=connected, 1=isolated)
    use std::collections::{HashSet, VecDeque};

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    struct ModelState {
        roles: [u8; 3],
        terms: [u8; 3],
        voted: [u8; 3],
        isolated: u8,
    }

    let init = ModelState {
        roles: [0, 0, 0],
        terms: [0, 0, 0],
        voted: [0, 0, 0],
        isolated: 0,
    };
    let mut visited: HashSet<ModelState> = HashSet::with_capacity(260_000);
    let mut queue: VecDeque<ModelState> = VecDeque::new();
    visited.insert(init);
    queue.push_back(init);

    let max_term = 16u8;
    let target_states = 250_000usize;

    while let Some(st) = queue.pop_front() {
        // Invariant: ElectionSafety — at most one leader per term
        for t in 0..=max_term {
            let leaders_in_term = (0..3)
                .filter(|&i| st.roles[i] == 2 && st.terms[i] == t)
                .count();
            assert!(
                leaders_in_term <= 1,
                "ElectionSafety violated at term {t}: {leaders_in_term} leaders"
            );
        }
        if visited.len() >= target_states {
            break;
        }

        // Transitions:
        // 1) Node i starts election (if term < max_term)
        for i in 0..3 {
            if st.terms[i] < max_term {
                let mut nxt = st;
                nxt.terms[i] += 1;
                nxt.roles[i] = 1;
                nxt.voted[i] = (i as u8) + 1;
                if visited.insert(nxt) {
                    queue.push_back(nxt);
                }
            }
            // 2) Toggle partition isolation bit for node i
            let mut p = st;
            p.isolated ^= 1 << i;
            if visited.insert(p) {
                queue.push_back(p);
            }
        }
        // 3) Connected follower j grants vote to candidate i in higher or equal term if unvoted
        for i in 0..3 {
            if st.roles[i] == 1 && (st.isolated & (1 << i)) == 0 {
                for j in 0..3 {
                    if i != j
                        && (st.isolated & (1 << j)) == 0
                        && (st.terms[j] < st.terms[i]
                            || (st.terms[j] == st.terms[i] && st.voted[j] == 0))
                    {
                        let mut nxt = st;
                        nxt.terms[j] = st.terms[i];
                        nxt.roles[j] = 0;
                        nxt.voted[j] = (i as u8) + 1;
                        if visited.insert(nxt) {
                            queue.push_back(nxt);
                        }
                    }
                }
                // 4) Candidate i wins quorum if >= 2 nodes voted for i in i's term
                let votes = (0..3)
                    .filter(|&k| st.terms[k] == st.terms[i] && st.voted[k] == (i as u8) + 1)
                    .count();
                if votes >= 2 {
                    let mut nxt = st;
                    nxt.roles[i] = 2;
                    if visited.insert(nxt) {
                        queue.push_back(nxt);
                    }
                }
            }
        }
    }

    assert!(
        visited.len() >= target_states,
        "expected >= {target_states} explored states, got {}",
        visited.len()
    );
}
