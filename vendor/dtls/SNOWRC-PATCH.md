# SnowRC DTLS patch

Upstream: `dtls` 0.13.0, webrtc-rs, MIT OR Apache-2.0. Original licenses and
`.cargo_vcs_info.json` are included. Runtime dependencies are unchanged.
Only `src/crypto/crypto_gcm.rs` and `src/cipher_suite/mod.rs` are modified.
Cargo's root `[patch.crates-io]` applies this copy to WebRTC, including tests.
Upstream unit-test fixtures include publicly published example private keys;
they are not SnowRC device identities or production credentials.

Changes:

- Default negotiation offers ECDHE AES-128-GCM and ChaCha20-Poly1305 only, both
  with full authentication tags. x86 AES + PCLMUL acceleration prefers AES;
  other CPUs prefer ChaCha. No forced `target-cpu=native` build is required.
- AES-GCM encryption and decryption use one output buffer, stack nonce/AAD,
  and detached authentication tags instead of several temporary heap buffers.
- The explicit 64-bit nonce uses a checked atomic counter shared by clones,
  with the DTLS epoch/sequence as a floor. No per-record RNG. Counter/sequence
  exhaustion fails closed. Every new connection must still derive fresh keys;
  this does not permit manually constructing multiple states with reused keys.
- Truncated ciphertext/tag and inconsistent record lengths are rejected before
  subtraction or authentication. Record framing and the 16-byte tag are unchanged.

WebRTC certificate fingerprint checking, ECDHE handshakes, session secrets,
replay protection, ICE/TURN and the signalling trust model are unchanged.
The library's fingerprint validation (not public CA validation) authenticates
WebRTC's self-signed certificates. There is no custom encryption envelope.

Validation lives in `tests/transport_crypto.rs`: independent AEAD interop,
old-format random explicit nonces, tampering/truncation, counter concurrency,
CPU profiles and a real negative WebRTC fingerprint handshake. An ignored
release microbenchmark compares the prior encryption allocation/RNG strategy.
This is a locally maintained cryptographic dependency patch, not a claim of an
independent security audit. Rebase and rerun the tests when upgrading webrtc-rs.

References: RFC 5288 §3 (explicit nonce uniqueness), RFC 8261 (SCTP/DTLS).
