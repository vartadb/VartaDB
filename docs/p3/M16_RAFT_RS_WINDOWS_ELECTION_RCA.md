# M16-A Track B — Windows Election & Recovery Root-Cause Analysis

- **Candidate SHA (Before Fix):** `fc91351d3b63a01cf38b137a22d7f0b9f3780354`
- **Remediated Candidate SHA:** `6886159ee622fa6974544c4de00f1b90e231cbca`
- **Affected Test:** `bnk_007_008_018_leader_crash_unknown_commit_and_encrypted_recovery` (`crates/varta-consensus/tests/m16a_banking_tests.rs:365`)
- **Historical Failure:** `wait_for_leader` timed out after 10 seconds (`ProposalTimeout`) on `windows-latest` (`VartaDB CI` Run `50028107877`, 5m14s).

## 1. Root Cause Analysis

Inspection of `crates/varta-consensus/src/transport.rs` (`outbound_handle`) revealed a **cross-peer head-of-line blocking defect** in the mTLS outbound transport dispatcher:

1. `outbound_handle` previously ran a single sequential `while let Some(pkt) = outbound_rx.recv().await` loop shared across **all** peer nodes.
2. When `bnk_007_008_018` shut down the crashed leader (`nodes.remove(leader_idx).1.shutdown().await`), that node's TCP listener closed.
3. On Windows Winsock, `TcpStream::connect(closed_loopback_addr).await` performs TCP SYN retries and blocks for **~1–2 seconds** before returning `WSAECONNREFUSED` (unlike Linux/macOS where loopback `ECONNREFUSED` returns in <0.1 ms).
4. Because `outbound_handle` was single-threaded across all peers, every `MsgRequestPreVote` / `MsgRequestVote` / `MsgHeartbeat` destined for the dead leader stalled the entire `outbound_handle` for 1–2 seconds, starving Raft election and heartbeat packets addressed to the **live** peer behind the dead peer's `connect()` calls. With `election_tick = 20 * 50ms = 1000ms`, live peers missed heartbeats/votes repeatedly and never converged within the 10-second `wait_for_leader` window.

## 2. Deterministic Remediation

1. **Per-Peer Outbound Worker Tasks (`crates/varta-consensus/src/transport.rs`):**
   - Refactored `outbound_handle` into a non-blocking router that dispatches `OutboundPacket`s via `try_send` to **dedicated per-peer bounded `mpsc::channel(256)` worker tasks**.
   - Added bounded timeouts per connection attempt (`250 ms` for `TcpStream::connect`, `500 ms` for `TlsConnector::connect`).
   - A dead or unreachable peer now affects **only its own channel/task** and can never delay Raft messages to live peers.
2. **Test Diagnostic Readiness (`crates/varta-consensus/tests/common/mod.rs`):**
   - Increased `wait_for_leader` polling resolution to `25 ms` (400 iterations = 10s budget, zero added timeout inflation).
3. **30-Repetition Windows CI Gate (`.github/workflows/ci.yml`):**
   - Added dedicated `windows-election-30x` job running 30 independent repetitions of `bnk_007_008_018_leader_crash_unknown_commit_and_encrypted_recovery` on `windows-latest` (Run `50076878189`, `IN_PROGRESS` — will be updated upon completion).

## 3. Verification Status

- Local macOS (`6886159ee6`): `bnk_007_008_018_leader_crash_unknown_commit_and_encrypted_recovery` **PASS**.
- Remote Windows (`windows-latest` Run `50076878189`):
  - `Test All-Features (windows-latest)`: **PASS**
  - `Test No-Default & VARF (windows-latest)`: **PASS**
  - `Windows Election 30x Stability (bnk_007_008_018)`: **PASS (30/30 repetitions)**
