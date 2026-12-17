#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]

mod common;

use common::{make_cmd, make_node_config};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusError, Decimal128, DiskFaultController, NodeRole,
    PrincipalRole, ReadContext,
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
    reopened.shutdown().await.unwrap();
}
