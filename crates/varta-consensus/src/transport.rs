//! Mutual-TLS (`rustls` + `tokio-rustls`) bounded peer transport for `VartaConsensus`.

use crate::codec::{
    decode_transport_frame, encode_transport_frame, TransportFrame, TRANSPORT_VERSION,
};
use crate::types::{ClusterId, ConsensusError, Epoch, GroupId, NodeId};
use prost::Message as ProstMessage;
use raft::eraftpb::Message as RaftMessage;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, SanType,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::{TlsAcceptor, TlsConnector};

const ED25519_PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

fn deterministic_ed25519_keypair(seed: &[u8; 32]) -> Result<KeyPair, ConsensusError> {
    let mut pkcs8 = Vec::with_capacity(48);
    pkcs8.extend_from_slice(&ED25519_PKCS8_PREFIX);
    pkcs8.extend_from_slice(seed);
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8));
    KeyPair::from_der_and_sign_algo(&der, &rcgen::PKCS_ED25519)
        .map_err(|e| ConsensusError::Internal(format!("rcgen keypair: {e}")))
}

/// Build cluster-scoped mTLS `ServerConfig` and `ClientConfig`.
pub fn build_mtls_configs(
    encryption_key: &[u8; 32],
    cluster_id: ClusterId,
    group_id: GroupId,
    node_id: NodeId,
) -> Result<(Arc<ServerConfig>, Arc<ClientConfig>), ConsensusError> {
    let ca_key = deterministic_ed25519_keypair(encryption_key)?;
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let mut ca_dn = DistinguishedName::new();
    ca_dn.push(DnType::CommonName, format!("varta-cluster-{cluster_id}-ca"));
    ca_params.distinguished_name = ca_dn;
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|e| ConsensusError::Internal(format!("ca self_signed: {e}")))?;

    let mut node_seed = *encryption_key;
    for (i, b) in node_id.to_le_bytes().iter().enumerate() {
        node_seed[i] ^= *b;
    }
    for (i, b) in group_id.to_le_bytes().iter().enumerate() {
        node_seed[8 + i] ^= *b;
    }
    let node_key = deterministic_ed25519_keypair(&node_seed)?;
    let mut node_params = CertificateParams::default();
    let mut node_dn = DistinguishedName::new();
    node_dn.push(DnType::CommonName, format!("varta-node-{node_id}"));
    node_params.distinguished_name = node_dn;
    node_params.subject_alt_names = vec![
        SanType::DnsName(
            "localhost"
                .try_into()
                .map_err(|_| ConsensusError::Internal("invalid san dns".into()))?,
        ),
        SanType::IpAddress(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
    ];
    let node_cert = node_params
        .signed_by(&node_key, &ca_cert, &ca_key)
        .map_err(|e| ConsensusError::Internal(format!("node cert sign: {e}")))?;

    let ca_der = CertificateDer::from(ca_cert.der().to_vec());
    let node_der = CertificateDer::from(node_cert.der().to_vec());
    let mut node_pkcs8 = Vec::with_capacity(48);
    node_pkcs8.extend_from_slice(&ED25519_PKCS8_PREFIX);
    node_pkcs8.extend_from_slice(&node_seed);

    let mut root_store = RootCertStore::empty();
    root_store
        .add(ca_der)
        .map_err(|e| ConsensusError::Internal(format!("add ca root: {e}")))?;
    let roots = Arc::new(root_store);

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let client_verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::clone(&roots), Arc::clone(&provider))
            .build()
            .map_err(|e| ConsensusError::Internal(format!("client verifier: {e}")))?;

    let server_cfg = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| ConsensusError::Internal(format!("tls versions: {e}")))?
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(
            vec![node_der.clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(node_pkcs8.clone())),
        )
        .map_err(|e| ConsensusError::Internal(format!("server cert: {e}")))?;

    let client_cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ConsensusError::Internal(format!("tls versions: {e}")))?
        .with_root_certificates(roots)
        .with_client_auth_cert(
            vec![node_der],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(node_pkcs8)),
        )
        .map_err(|e| ConsensusError::Internal(format!("client cert: {e}")))?;

    Ok((Arc::new(server_cfg), Arc::new(client_cfg)))
}

/// Outbound mTLS message packet.
#[derive(Debug, Clone)]
pub struct OutboundPacket {
    pub to_node: NodeId,
    pub msg: RaftMessage,
}

/// Spawn mTLS listener and outbound peer dispatch tasks.
#[allow(clippy::too_many_arguments)]
pub async fn start_mtls_transport(
    listen_addr: String,
    cluster_id: ClusterId,
    group_id: GroupId,
    node_id: NodeId,
    epoch: Epoch,
    peer_addrs: BTreeMap<NodeId, String>,
    encryption_key: [u8; 32],
    max_frame_bytes: usize,
    inbound_tx: mpsc::Sender<RaftMessage>,
    mut outbound_rx: mpsc::Receiver<OutboundPacket>,
) -> Result<(tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>), ConsensusError> {
    let (server_cfg, client_cfg) =
        build_mtls_configs(&encryption_key, cluster_id, group_id, node_id)?;
    let listener = TcpListener::bind(&listen_addr)
        .await
        .map_err(|e| ConsensusError::StorageIo(format!("bind {listen_addr}: {e}")))?;
    let acceptor = TlsAcceptor::from(server_cfg);
    let connector = TlsConnector::from(client_cfg);

    let accept_handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acc = acceptor.clone();
            let tx = inbound_tx.clone();
            tokio::spawn(async move {
                if let Ok(mut tls) = acc.accept(stream).await {
                    let peer_cert_der: Vec<u8> = tls
                        .get_ref()
                        .1
                        .peer_certificates()
                        .and_then(|c| c.first())
                        .map(|c| c.as_ref().to_vec())
                        .unwrap_or_default();
                    loop {
                        let mut len_buf = [0u8; 4];
                        if tls.read_exact(&mut len_buf).await.is_err() {
                            break;
                        }
                        let frame_len = u32::from_le_bytes(len_buf) as usize;
                        if frame_len == 0 || frame_len > max_frame_bytes {
                            break;
                        }
                        let mut buf = vec![0u8; frame_len];
                        if tls.read_exact(&mut buf).await.is_err() {
                            break;
                        }
                        if let Ok(frame) =
                            decode_transport_frame(&buf, max_frame_bytes, cluster_id, group_id)
                        {
                            // DEF-05(a): Bind exact DER-length-prefixed peer cert CN (varta-node-{from_node})
                            // so e.g. varta-node-10 cannot impersonate varta-node-1, plus check to_node & epoch.
                            let expected_cn = format!("varta-node-{}", frame.from_node);
                            let expected_bytes = expected_cn.as_bytes();
                            let cn_matches = expected_bytes.len() <= 127 && {
                                let mut utf8_tlv = Vec::with_capacity(2 + expected_bytes.len());
                                utf8_tlv.push(0x0c);
                                utf8_tlv.push(expected_bytes.len() as u8);
                                utf8_tlv.extend_from_slice(expected_bytes);
                                let mut print_tlv = Vec::with_capacity(2 + expected_bytes.len());
                                print_tlv.push(0x13);
                                print_tlv.push(expected_bytes.len() as u8);
                                print_tlv.extend_from_slice(expected_bytes);
                                peer_cert_der
                                    .windows(utf8_tlv.len())
                                    .any(|w| w == utf8_tlv.as_slice())
                                    || peer_cert_der
                                        .windows(print_tlv.len())
                                        .any(|w| w == print_tlv.as_slice())
                            };
                            if !cn_matches || frame.to_node != node_id || frame.epoch != epoch {
                                continue;
                            }
                            if let Ok(msg) =
                                RaftMessage::decode(frame.raft_message_bytes.as_slice())
                            {
                                if msg.from != frame.from_node || msg.to != node_id {
                                    continue;
                                }
                                if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) =
                                    tx.try_send(msg)
                                {
                                    break;
                                }
                            }
                        }
                    }
                }
            });
        }
    });

    // Outbound dispatcher task: route per-peer so a slow/dead peer (e.g., Windows ECONNREFUSED
    // SYN-retry delay) never head-of-line blocks Raft messages to live peers.
    let outbound_handle = tokio::spawn(async move {
        let mut peer_txs: BTreeMap<NodeId, mpsc::Sender<OutboundPacket>> = BTreeMap::new();
        for (&peer_id, addr) in &peer_addrs {
            let (tx, mut rx) = mpsc::channel::<OutboundPacket>(256);
            peer_txs.insert(peer_id, tx);
            let addr = addr.clone();
            let connector = connector.clone();
            tokio::spawn(async move {
                let mut conn: Option<tokio_rustls::client::TlsStream<TcpStream>> = None;
                while let Some(pkt) = rx.recv().await {
                    let frame = TransportFrame {
                        version: TRANSPORT_VERSION,
                        cluster_id,
                        group_id,
                        epoch,
                        from_node: node_id,
                        to_node: pkt.to_node,
                        raft_message_bytes: pkt.msg.encode_to_vec(),
                    };
                    let Ok(encoded) = encode_transport_frame(&frame) else {
                        continue;
                    };
                    if encoded.len() > max_frame_bytes {
                        continue;
                    }
                    let len_prefix = (encoded.len() as u32).to_le_bytes();

                    let mut sent = false;
                    if let Some(stream) = conn.as_mut() {
                        if stream.write_all(&len_prefix).await.is_ok()
                            && stream.write_all(&encoded).await.is_ok()
                            && stream.flush().await.is_ok()
                        {
                            sent = true;
                        } else {
                            conn = None;
                        }
                    }
                    if !sent {
                        if let Ok(Ok(tcp)) = tokio::time::timeout(
                            std::time::Duration::from_millis(250),
                            TcpStream::connect(&addr),
                        )
                        .await
                        {
                            if let Ok(sni) = ServerName::try_from("localhost") {
                                if let Ok(Ok(mut tls)) = tokio::time::timeout(
                                    std::time::Duration::from_millis(500),
                                    connector.connect(sni, tcp),
                                )
                                .await
                                {
                                    if tls.write_all(&len_prefix).await.is_ok()
                                        && tls.write_all(&encoded).await.is_ok()
                                        && tls.flush().await.is_ok()
                                    {
                                        conn = Some(tls);
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
        while let Some(pkt) = outbound_rx.recv().await {
            if let Some(tx) = peer_txs.get(&pkt.to_node) {
                let _ = tx.try_send(pkt);
            }
        }
    });

    Ok((accept_handle, outbound_handle))
}
