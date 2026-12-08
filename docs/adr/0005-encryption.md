# ADR-0005: At-Rest Encryption and Nonce Strategy

- **Status:** Accepted
- **Date:** 2026-12-08
- **Covers:** SEC-05, SEC-06, M3

## Context
VartaDB's disk profile requires at-rest encryption enabled by default for WAL segments, checkpoints, manifests (sensitive metadata), and backups, while surviving crashes without nonce reuse and failing closed on tampering or wrong keys.

## Decision
1. **AEAD Algorithm:** Use **XChaCha20-Poly1305** (`chacha20poly1305` crate, 256-bit key, 192-bit / 24-byte nonce, 128-bit Poly1305 tag).
2. **Nonce Uniqueness Strategy:**
   - Generate a fresh 192-bit (24-byte) nonce per encrypted frame/artifact using the OS CSPRNG (`rand::rngs::OsRng`).
   - A 192-bit random nonce eliminates the need for a crash-vulnerable monotonic nonce counter on disk while keeping collision probability negligible across restarts, failovers, and backup/restore operations.
3. **Authenticated Associated Data (AAD):**
   - Bind unencrypted frame header metadata (`magic`, `format_version`, `frame_kind`, `seq`, `payload_len`) as AAD into every AEAD seal/open operation.
   - Any tampering with sequence numbers, frame types, or ciphertext causes AEAD tag verification to fail closed with `ErrorCode::Corruption`.
4. **Key Management (SEC-06):**
   - Encryption keys (32 bytes) are wrapped in `ZeroizeOnDrop` types and never stored raw beside data files by default.
   - Key files must be regular files (no symlinks) with restrictive OS permissions (`0o600` on Unix) verified at startup; missing or incompatible keys fail startup closed.
   - Backup encryption keys are managed separately from live database keys.
5. **Plaintext Opt-Out:**
   - Unencrypted disk storage is disabled by default and permitted only via explicit configuration opt-in for local development/testing. Opening an encrypted directory without a key (or vice versa) fails closed.

## Consequences
- No custom cryptographic primitives; vetted `XChaCha20-Poly1305` + OS CSPRNG.
- Crash recovery never risks nonce reuse even if a crash occurs mid-write.
