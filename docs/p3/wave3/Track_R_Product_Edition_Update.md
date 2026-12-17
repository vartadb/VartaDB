# Track R — Product Edition & Architecture Diagram Update

**Document ID:** `WAVE3-TRACK-R-001`  
**Status:** `PROPOSED_NON_DESTRUCTIVE` (`GO` — `Apache-2.0` preserved; **NO** license mutations or canonical PRD edits)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Six-Category Product & Maturity Taxonomy

Wave 3 refines the edition and maturity classification across [VartaDB_Product_Architecture_Diagram.svg](../wave1/VartaDB_Product_Architecture_Diagram.svg) into **6 explicit categories**:

| Category | Color / Badge | Included Modules & Capabilities |
|---|---|---|
| **1. Existing OSS (`Apache-2.0`, Implemented)** | Green (`OSS`) | `varta-core`, `varta-ir`, `varta-catalog`, `varta-query`, `varta-types`, `varta-vql` (v0.4), `varta-sql` (S1/S2), `varta-server` (HTTP/TLS 1.3), `varta-txn` (MVCC + `M15` SSI + `M14` CoW + `TD02`), `varta-storage` (`VDBS` v2, WAL `fsync`, `XChaCha20-Poly1305` AEAD), `varta-security` (RBAC, `RowFieldPolicy`, `ChainedAuditLog`, `CdcStore`), `varta-cli`, `VARF` (`S-1G`). |
| **2. Proposed OSS Extensions (Qualified / Planned)** | Blue/Slate (`OSS-EXT`) | `varta-script` (`EP03-B` qualified PR #5; `EP03-C/D` at gate), `SQLC08`/`EP01`/`EP02` (Advanced SQL), Track E CBO, `varta-pgwire` (`M17`), `varta-mysqlwire` (Track G), 6-SDK live E2E (`VartaDB-Connector`). |
| **3. Experimental Modules (Isolated)** | Amber (`EXP`) | `varta-consensus` (`M16-A` single-group `raft-rs@b0ab5ee`, isolated worktrees). |
| **4. Proposed Hybrid (OSS Core + Optional Ent)** | Indigo (`HYBRID`) | `VartaDB-Studio`, `VartaMigrate`, `VartaLab` (`>=10 GB` cloud farm), `VartaCache` (`RESP2`/`RESP3` strictly decoupled from DB storage/WAL). |
| **5. Proposed Commercial Enterprise (`ADR-0026`)** | Purple (`ENT`) | `M16-B` Multi-Raft (`ADR-0025`), `VartaLifecycle`, `VartaLicense` (offline Ed25519, non-destructive expiry), `VartaShield` (OIDC/SSO, SBOM/Cosign), `VartaVault` (WORM cyber-recovery), `VartaSentinel` (external audit anchoring), `VartaKey` (`PKCS#11`/KMIP HSM, dual-control). |
| **6. Sovereign Extensions (`ADR-0026 §5`)** | Red (`SOVEREIGN`) | Strict air-gap (zero outbound egress), offline PKI/CRL, on-prem HSM, Mandatory Access Control (`SecurityDomain` dominance rules). |

---

## 2. Diagram Update Verification

Updated [VartaDB_Product_Architecture_Diagram.svg](../wave1/VartaDB_Product_Architecture_Diagram.svg) for Wave 3:
- Updated header & legend to reflect all **6** product/maturity categories.
- Preserved all Wave 3 governance & host boundaries (`2.3–2.4 GiB` free disk, `M16-A` untouched, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`, `raft-rs` sole backend, `Apache-2.0`).
- Verified XML well-formedness via `xml.etree.ElementTree`.
