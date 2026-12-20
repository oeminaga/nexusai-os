# SOUP Register

> Auto-generated from Cargo.lock + `docs/compliance/SOUP_ANNOTATIONS.yaml`. **Do not edit by hand.**

**Standard:** IEC 62304:2006+A1:2015 §5.3.3 + §7.1.2 + §7.1.3 (SOUP — Software Of Unknown Provenance).

**Packages tracked:** 429

| Name | Version | Source | Intended use | Requirements satisfied | Known anomalies | Evaluation |
|---|---|---|---|---|---|---|
| `aead` | 0.5.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `aes` | 0.8.4 | registry+https://github.com/rust-lang/crates.io-index | AES-256 block cipher for the USB export package (WinZip AE-2, src/kernel/zip_aes.rs; feature usb-mtp, 2026-11-16); also the block cipher under aes-gcm | REQ-CRYPTO-001 (AES-256); spec docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md §6 | none known; tracked via cargo-audit | RustCrypto; constant-time software implementation; no FIPS validation (see CRYPTO_MODULE_STATEMENT.md) |
| `aes-gcm` | 0.10.3 | registry+https://github.com/rust-lang/crates.io-index | AES-256-GCM authenticated encryption for data-at-rest (medimg, cloud_storage) and webhook payloads | REQ-CRYPTO-001 (AES-256-GCM at rest); REQ-CRYPTO-002 (authenticated encryption) | none known; tracked via cargo-audit | RustCrypto, widely reviewed, no FIPS validation (see CRYPTO_MODULE_STATEMENT.md). Pure Rust; no FFI attack surface. |
| `annotate-snippets` | 0.12.18 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `anstream` | 1.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `anstyle` | 1.0.15 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `anstyle` | 1.0.14 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `anstyle-parse` | 1.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `anstyle-query` | 1.1.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `anstyle-wincon` | 3.0.11 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `anyhow` | 1.0.102 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `arraydeque` | 0.5.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ascii` | 1.1.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `asn1-rs` | 0.5.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `asn1-rs-derive` | 0.4.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `asn1-rs-impl` | 0.1.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `autocfg` | 1.5.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `base16ct` | 1.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `base16ct` | 0.2.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `base64` | 0.21.7 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `base64` | 0.22.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `base64ct` | 1.8.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `bitflags` | 2.13.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `bitflags` | 1.3.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `bitflags` | 2.11.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `block-buffer` | 0.10.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `block-buffer` | 0.12.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `bumpalo` | 3.20.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `byteorder` | 1.5.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `bytes` | 1.11.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `cc` | 1.2.57 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `cfg-if` | 1.0.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `chacha20` | 0.9.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `chacha20` | 0.10.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `chacha20poly1305` | 0.10.1 | registry+https://github.com/rust-lang/crates.io-index | AEAD for TLS-adjacent code paths and cloud-storage transport | REQ-CRYPTO-005 (alternative AEAD) | none known | RustCrypto; AEAD; constant-time |
| `cipher` | 0.4.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `clap` | 4.6.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `clap_builder` | 4.6.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `clap_derive` | 4.6.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `clap_lex` | 1.1.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `cmov` | 0.5.4 | registry+https://github.com/rust-lang/crates.io-index | constant-time conditional-move primitives used by ctutils; no direct kernel call | supports ml-dsa (CRYPTO_MODULE_STATEMENT.md §8 phase 4) | tracked via cargo-audit; see RUSTSEC-* if any | pure Rust; constant-time by construction |
| `colorchoice` | 1.0.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `const-oid` | 0.10.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `const-oid` | 0.9.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `core-foundation` | 0.9.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `core-foundation` | 0.10.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `core-foundation-sys` | 0.8.7 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `core_detect` | 1.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `cpubits` | 0.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `cpufeatures` | 0.2.17 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `cpufeatures` | 0.3.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `crypto-bigint` | 0.7.11 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `crypto-bigint` | 0.5.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `crypto-common` | 0.1.7 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `crypto-common` | 0.2.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `crypto-primes` | 0.7.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ctr` | 0.9.2 | registry+https://github.com/rust-lang/crates.io-index | AES-CTR mode with the little-endian counter WinZip AE-2 requires (src/kernel/zip_aes.rs) | WinZip AES specification (AE-2); seekable keystream for MTP GetPartialObject | none known | RustCrypto; byte-exact against the aes crate in tests/zip_aes_tests.rs and decoded by pyzipper |
| `ctutils` | 0.4.8 | registry+https://github.com/rust-lang/crates.io-index | constant-time helpers used by ml-dsa / module-lattice; no direct kernel call | supports ml-dsa (CRYPTO_MODULE_STATEMENT.md §8 phase 4) | tracked via cargo-audit; see RUSTSEC-* if any | RustCrypto; pure Rust |
| `curve25519-dalek` | 5.1.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `curve25519-dalek` | 4.1.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `curve25519-dalek-derive` | 0.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `data-encoding` | 2.11.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `der` | 0.8.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `der` | 0.7.10 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `der-parser` | 8.2.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `deranged` | 0.5.8 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `des` | 0.8.1 | registry+https://github.com/rust-lang/crates.io-index | Single DES with the three 7-octet slices of the NT hash (ChallengeResponse) inside EAP-MSCHAPv2 for PEAPv0 Wi-Fi (src/drivers/wifi_mschapv2.rs; feature wifi-rtl8852be). Fixed by RFC 2759; no encryption of data. | RFC 2759 section 8.5 vector pinned in tests/wifi_eap_tests.rs | DES is disallowed for confidentiality by SP 800-131A; here it is the protocol's response function only, inside the TLS tunnel (CRYPTO_MODULE_STATEMENT.md section 2.2 exception) | RustCrypto; pure Rust; protocol-mandated, scoped to one feature |
| `digest` | 0.10.7 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `digest` | 0.11.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `displaydoc` | 0.2.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ecdsa` | 0.17.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ecdsa` | 0.16.9 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ed25519` | 3.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ed25519` | 2.2.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ed25519-dalek` | 3.0.0 | registry+https://github.com/rust-lang/crates.io-index | EdDSA signatures for security tokens (planned, see security.rs) | REQ-SIG-001 (Ed25519 per FIPS 186-5) | none known; verify against current advisory db at SOUP review | RustCrypto / dalek-cryptography; widely reviewed; constant-time |
| `ed25519-dalek` | 2.2.0 | registry+https://github.com/rust-lang/crates.io-index | EdDSA signatures for security tokens (planned, see security.rs) | REQ-SIG-001 (Ed25519 per FIPS 186-5) | none known; verify against current advisory db at SOUP review | RustCrypto / dalek-cryptography; widely reviewed; constant-time |
| `elliptic-curve` | 0.14.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `elliptic-curve` | 0.13.8 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `encoding_rs` | 0.8.44 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `encoding_rs` | 0.8.35 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `encoding_rs_io` | 0.1.8 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `equivalent` | 1.0.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `errno` | 0.3.14 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `fastrand` | 2.3.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ff` | 0.14.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ff` | 0.13.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `fiat-crypto` | 0.3.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `fiat-crypto` | 0.2.9 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `find-msvc-tools` | 0.1.9 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `fnv` | 1.0.7 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `foldhash` | 0.1.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `foreign-types` | 0.3.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `foreign-types-shared` | 0.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `form_urlencoded` | 1.2.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `futures-channel` | 0.3.32 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `futures-core` | 0.3.32 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `futures-io` | 0.3.32 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `futures-sink` | 0.3.32 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `futures-task` | 0.3.32 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `futures-util` | 0.3.32 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `generic-array` | 0.14.7 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `getrandom` | 0.2.17 | registry+https://github.com/rust-lang/crates.io-index | getrandom-crate entropy for RustCrypto/sunset (x25519/ed25519 keygen, SSH kex); routed to kernel::rng via the custom backend __getrandom_custom in src/main.rs | REQ-RNG-001 (NIST SP 800-90A DRBG) | custom backend registered (src/main.rs __getrandom_custom) and fail-closed via rng::try_getrandom since 2026-09-29 | Direct dependency with features=['custom']; all draws go through kernel::rng |
| `getrandom` | 0.4.3 | registry+https://github.com/rust-lang/crates.io-index | getrandom-crate entropy for RustCrypto/sunset (x25519/ed25519 keygen, SSH kex); routed to kernel::rng via the custom backend __getrandom_custom in src/main.rs | REQ-RNG-001 (NIST SP 800-90A DRBG) | custom backend registered (src/main.rs __getrandom_custom) and fail-closed via rng::try_getrandom since 2026-09-29 | Direct dependency with features=['custom']; all draws go through kernel::rng |
| `getrandom` | 0.4.2 | registry+https://github.com/rust-lang/crates.io-index | getrandom-crate entropy for RustCrypto/sunset (x25519/ed25519 keygen, SSH kex); routed to kernel::rng via the custom backend __getrandom_custom in src/main.rs | REQ-RNG-001 (NIST SP 800-90A DRBG) | custom backend registered (src/main.rs __getrandom_custom) and fail-closed via rng::try_getrandom since 2026-09-29 | Direct dependency with features=['custom']; all draws go through kernel::rng |
| `ghash` | 0.5.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `granit-parser` | 2.2.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `group` | 0.14.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `group` | 0.13.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `h2` | 0.3.27 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hash32` | 0.3.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hashbrown` | 0.15.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hashbrown` | 0.16.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `heapless` | 0.9.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `heck` | 0.5.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hex` | 0.4.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hkdf` | 0.12.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hkdf` | 0.13.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hmac` | 0.12.1 | registry+https://github.com/rust-lang/crates.io-index | HMAC-SHA256 for webhook signing, audit-log integrity, key derivation | REQ-CRYPTO-003 (RFC 2104 HMAC); REQ-AUDIT-INTEG | none known | RustCrypto; constant-time verify via `subtle` crate |
| `hmac` | 0.13.0 | registry+https://github.com/rust-lang/crates.io-index | HMAC-SHA256 for webhook signing, audit-log integrity, key derivation | REQ-CRYPTO-003 (RFC 2104 HMAC); REQ-AUDIT-INTEG | none known | RustCrypto; constant-time verify via `subtle` crate |
| `http` | 0.2.12 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `http-body` | 0.4.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `httparse` | 1.10.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `httpdate` | 1.0.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hybrid-array` | 0.2.3 | registry+https://github.com/rust-lang/crates.io-index | Fixed-size array abstraction used by ml-kem for key and ciphertext encodings; no direct kernel call | supports ml-kem (hybrid post-quantum SSH key exchange, CRYPTO_MODULE_STATEMENT.md §8) | tracked via cargo-audit; see RUSTSEC-* if any | RustCrypto utility crate; pure Rust |
| `hybrid-array` | 0.4.15 | registry+https://github.com/rust-lang/crates.io-index | Fixed-size array abstraction used by ml-kem for key and ciphertext encodings; no direct kernel call | supports ml-kem (hybrid post-quantum SSH key exchange, CRYPTO_MODULE_STATEMENT.md §8) | tracked via cargo-audit; see RUSTSEC-* if any | RustCrypto utility crate; pure Rust |
| `hyper` | 0.14.32 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hyper-rustls` | 0.24.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `hyper-tls` | 0.5.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `icu_collections` | 2.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `icu_locale_core` | 2.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `icu_normalizer` | 2.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `icu_normalizer_data` | 2.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `icu_properties` | 2.1.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `icu_properties_data` | 2.1.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `icu_provider` | 2.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `id-arena` | 2.3.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `idna` | 1.1.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `idna_adapter` | 1.2.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `indexmap` | 2.13.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `inout` | 0.1.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ipnet` | 2.12.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `is_terminal_polyfill` | 1.70.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `itoa` | 1.0.18 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `js-sys` | 0.3.91 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `keccak` | 0.1.6 | registry+https://github.com/rust-lang/crates.io-index | Keccak-f[1600] permutation backing sha3; no direct kernel call | supports sha3 / ml-kem (hybrid post-quantum SSH key exchange, CRYPTO_MODULE_STATEMENT.md §8) | none known; tracked via cargo-audit | RustCrypto; pure Rust; constant-time permutation |
| `keccak` | 0.2.2 | registry+https://github.com/rust-lang/crates.io-index | Keccak-f[1600] permutation backing sha3; no direct kernel call | supports sha3 / ml-kem (hybrid post-quantum SSH key exchange, CRYPTO_MODULE_STATEMENT.md §8) | none known; tracked via cargo-audit | RustCrypto; pure Rust; constant-time permutation |
| `kem` | 0.3.0-pre.0 | registry+https://github.com/rust-lang/crates.io-index | KEM trait surface (Encapsulate / Decapsulate) consumed by ml-kem; no direct kernel call | supports ml-kem (hybrid post-quantum SSH key exchange, CRYPTO_MODULE_STATEMENT.md §8) | pre-release version (0.3.0-pre.0) required by ml-kem 0.2.x; tracked via cargo-audit | RustCrypto trait definitions only; no cryptographic computation |
| `lazy_static` | 1.5.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `leb128fmt` | 0.1.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `libc` | 0.2.182 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `libc` | 0.2.183 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `libm` | 0.2.16 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `linux-raw-sys` | 0.12.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `litemap` | 0.8.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `log` | 0.4.29 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `md4` | 0.10.2 | registry+https://github.com/rust-lang/crates.io-index | MD4 of the UTF-16LE password (NtPasswordHash) inside EAP-MSCHAPv2, the inner method of PEAPv0 for WPA2/3-Enterprise Wi-Fi (src/drivers/wifi_mschapv2.rs; feature wifi-rtl8852be, Orange Pi 5 Plus only; 2026-12-17 owner decision). Fixed by RFC 2759; no other use. | RFC 2759 / RFC 3079 vectors pinned in tests/wifi_eap_tests.rs | MD4 is broken as a hash; here it only derives the password-equivalent NT hash the protocol defines, and runs only inside the server-authenticated TLS tunnel (CRYPTO_MODULE_STATEMENT.md section 2.2 exception) | RustCrypto; pure Rust; protocol-mandated, scoped to one feature |
| `memchr` | 2.8.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `memchr` | 2.8.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `mime` | 0.3.17 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `minimal-lexical` | 0.2.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `mio` | 1.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `miot-provision` | 0.1.0 | vendored | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ml-dsa` | 0.1.1 | registry+https://github.com/rust-lang/crates.io-index | ML-DSA-65 (FIPS 204) signature VERIFICATION of the post-quantum half of hybrid NXOTAMF2 OTA artifacts (PQC-4a, 2026-10-11; Cargo feature ota-pqc, default-on; src/kernel/pqc_sig.rs). Devices never sign. | CRYPTO_MODULE_STATEMENT.md §8 phase 4 (hybrid post-quantum signatures, CNSA 2.0 / NIST IR 8547) | none known (RustSec: no advisories at 2026-10-11 SOUP review); pre-1.0 crate pinned by Cargo.lock — re-evaluate at every SOUP review | RustCrypto; pure Rust, no_std, no FFI; not CMVP-validated (CR-007 §3). Cross-implementation evidence: OpenSSL 3.6-signed vectors in tests/fixtures/pqc verified by the crate. |
| `ml-kem` | 0.2.3 | registry+https://github.com/rust-lang/crates.io-index | ML-KEM-768 (FIPS 203) encapsulation inside the sunset SSH server's mlkem768x25519-sha256 hybrid key exchange (PQC-1, 2026-10-10; Cargo feature ssh-pqc, default-on). Server side only encapsulates; no long-term ML-KEM keys exist on the device. | CRYPTO_MODULE_STATEMENT.md §8 step 2 (hybrid post-quantum key agreement, CNSA 2.0 / NIST IR 8547 transition); draft-ietf-sshm-mlkem-hybrid-kex | none known (RustSec: no advisories at 2026-10-10 SOUP review); pre-1.0 crate pinned by Cargo.lock — re-evaluate API/security status at every SOUP review | RustCrypto; pure Rust, no_std, no FFI; not CMVP-validated (same posture as every other RustCrypto module, CR-007 §3). Negotiation evidence: make test-sshd-pqc against a host OpenSSH >= 9.9 client. |
| `module-lattice` | 0.2.3 | registry+https://github.com/rust-lang/crates.io-index | Module-lattice arithmetic (NTT, sampling) used by ml-dsa; no direct kernel call | supports ml-dsa (CRYPTO_MODULE_STATEMENT.md §8 phase 4) | tracked via cargo-audit; see RUSTSEC-* if any | RustCrypto; pure Rust |
| `multiversion_no_op` | 1.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `native-tls` | 0.2.18 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `nexusai` | 0.7.0 | vendored | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `nom` | 7.1.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `num-bigint` | 0.4.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `num-conv` | 0.2.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `num-integer` | 0.1.46 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `num-traits` | 0.2.19 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `nxcert-bundle` | 0.1.0 | vendored | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `nxgroup` | 0.1.0 | vendored | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `nxsafe-core` | 0.1.0 | vendored | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `nxsafe-link` | 0.1.0 | vendored | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `oid-registry` | 0.6.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `once_cell` | 1.21.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `once_cell_polyfill` | 1.70.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `opaque-debug` | 0.3.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `openssl` | 0.10.76 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `openssl-macros` | 0.1.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `openssl-probe` | 0.2.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `openssl-sys` | 0.9.112 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `p256` | 0.14.0 | registry+https://github.com/rust-lang/crates.io-index | ECDSA P-256 signatures for SMART-on-FHIR client-assertion JWTs | REQ-AUTH-002 (SMART-on-FHIR ES256) | none known | RustCrypto; FIPS 186-4/-5 approved curve; library not CMVP-certified |
| `p256` | 0.13.2 | registry+https://github.com/rust-lang/crates.io-index | ECDSA P-256 signatures for SMART-on-FHIR client-assertion JWTs | REQ-AUTH-002 (SMART-on-FHIR ES256) | none known | RustCrypto; FIPS 186-4/-5 approved curve; library not CMVP-certified |
| `p384` | 0.14.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `pbkdf2` | 0.12.2 | registry+https://github.com/rust-lang/crates.io-index | Password-based key derivation per RFC 8018; ≥600,000 iterations per OWASP 2023 | REQ-AUTH-001 (password storage) | none known | RustCrypto; minimum-iteration count enforced at module level (see crypto.rs) |
| `pem` | 3.0.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `pem-rfc7468` | 0.7.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `percent-encoding` | 2.3.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `pin-project-lite` | 0.2.17 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `pkcs8` | 0.11.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `pkcs8` | 0.10.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `pkg-config` | 0.3.32 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `poly1305` | 0.8.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `polyval` | 0.6.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `potential_utf` | 0.1.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `powerfmt` | 0.2.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ppv-lite86` | 0.2.21 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `pretty-hex` | 0.4.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `prettyplease` | 0.2.37 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `primefield` | 0.14.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `primeorder` | 0.14.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `primeorder` | 0.13.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `proc-macro2` | 1.0.106 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `quote` | 1.0.44 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `quote` | 1.0.45 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `r-efi` | 6.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rand` | 0.10.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rand` | 0.8.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rand_chacha` | 0.3.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rand_core` | 0.6.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rand_core` | 0.10.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rcgen` | 0.12.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `reqwest` | 0.11.27 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rfc6979` | 0.6.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rfc6979` | 0.4.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ring` | 0.16.20 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ring` | 0.17.14 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rsa` | 0.10.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rustc_version` | 0.4.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rusticata-macros` | 4.1.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rustix` | 1.1.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rustls` | 0.21.12 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rustls-pemfile` | 1.0.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rustls-webpki` | 0.101.7 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rustversion` | 1.0.23 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `rustversion` | 1.0.22 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `ryu` | 1.0.23 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `schannel` | 0.1.29 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `scopeguard` | 1.2.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `sct` | 0.7.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `sec1` | 0.8.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `sec1` | 0.7.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `security-framework` | 3.7.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `security-framework-sys` | 2.17.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `semver` | 1.0.27 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serde` | 1.0.228 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serde-saphyr` | 2.2.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serde_core` | 1.0.228 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serde_derive` | 1.0.228 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serde_json` | 1.0.154 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serde_json` | 1.0.149 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serde_urlencoded` | 0.7.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serde_yaml` | 0.9.34+deprecated | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `serdect` | 0.4.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `sha1` | 0.10.7 | registry+https://github.com/rust-lang/crates.io-index | HMAC-SHA1 authentication code and PBKDF2-HMAC-SHA1 key derivation fixed by the WinZip AE-2 format (src/kernel/zip_aes.rs); the Wi-Fi formats that fix SHA-1 (WPA2 PBKDF2/PRF/EAPOL MIC, PEAPv0 PRF+ and crypto binding, MSCHAPv2 hashes; src/drivers/wifi_*.rs, feature wifi-rtl8852be). Never used for signatures or integrity hashes elsewhere. | WinZip AES specification (AE-2); RFC 6070 vector pinned in tests/zip_aes_tests.rs | SHA-1 collisions are not relevant to HMAC/PBKDF2 use; the passphrase is 150-bit random. Open compliance item in the spec (PBKDF2-SHA1 acceptability). | RustCrypto; pure Rust |
| `sha2` | 0.10.9 | registry+https://github.com/rust-lang/crates.io-index | SHA-256 / SHA-512 for HMAC, PBKDF2, audit hash chain, integrity | REQ-CRYPTO-004 (FIPS 180-4 SHA-2) | none known | RustCrypto; pure Rust; widely reviewed |
| `sha2` | 0.11.3 | registry+https://github.com/rust-lang/crates.io-index | SHA-256 / SHA-512 for HMAC, PBKDF2, audit hash chain, integrity | REQ-CRYPTO-004 (FIPS 180-4 SHA-2) | none known | RustCrypto; pure Rust; widely reviewed |
| `sha3` | 0.10.9 | registry+https://github.com/rust-lang/crates.io-index | SHA3-256/512 and SHAKE-128/256 (FIPS 202) as used inside ML-KEM-768; no direct kernel call | supports ml-kem (hybrid post-quantum SSH key exchange, CRYPTO_MODULE_STATEMENT.md §8); FIPS 202 approved hash / XOF | none known; tracked via cargo-audit | RustCrypto; pure Rust; widely reviewed |
| `shake` | 0.1.0 | registry+https://github.com/rust-lang/crates.io-index | SHAKE-128/256 XOF (FIPS 202) used by ml-dsa; no direct kernel call | supports ml-dsa (CRYPTO_MODULE_STATEMENT.md §8 phase 4); FIPS 202 approved XOF | none known; tracked via cargo-audit | RustCrypto; pure Rust |
| `shlex` | 1.3.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `signature` | 2.2.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `signature` | 3.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `simdutf8` | 0.1.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `slab` | 0.4.12 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `smallvec` | 1.15.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `snafu` | 0.8.9 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `snafu-derive` | 0.8.9 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `socket2` | 0.5.10 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `socket2` | 0.6.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `spin` | 0.9.9 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `spin` | 0.5.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `spki` | 0.8.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `spki` | 0.7.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `sponge-cursor` | 0.1.0 | registry+https://github.com/rust-lang/crates.io-index | sponge-state cursor used by the shake XOF; no direct kernel call | supports ml-dsa (CRYPTO_MODULE_STATEMENT.md §8 phase 4) | tracked via cargo-audit; see RUSTSEC-* if any | RustCrypto; pure Rust |
| `stable_deref_trait` | 1.2.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `strsim` | 0.11.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `subtle` | 2.6.1 | registry+https://github.com/rust-lang/crates.io-index | Constant-time comparison primitives used by HMAC verify and password compare | REQ-AUTH-003 (timing-side-channel resistance) | none known | RustCrypto; explicitly designed for side-channel resistance |
| `sunset` | 0.4.0 | vendored | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `sunset-sshwire-derive` | 0.2.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `syn` | 2.0.117 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `syn` | 1.0.109 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `sync_wrapper` | 0.1.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `synstructure` | 0.12.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `synstructure` | 0.13.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `system-configuration` | 0.5.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `system-configuration-sys` | 0.5.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tempfile` | 3.27.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `thiserror` | 1.0.69 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `thiserror-impl` | 1.0.69 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `time` | 0.3.47 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `time-core` | 0.1.8 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `time-macros` | 0.2.27 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tinystr` | 0.8.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tokio` | 1.50.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tokio-native-tls` | 0.3.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tokio-rustls` | 0.24.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tokio-util` | 0.7.18 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tower-service` | 0.3.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tracing` | 0.1.44 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `tracing-core` | 0.1.36 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `try-lock` | 0.2.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `typenum` | 1.20.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `typenum` | 1.19.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `unicode-ident` | 1.0.24 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `unicode-width` | 0.2.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `unicode-xid` | 0.2.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `universal-hash` | 0.5.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `unsafe-libyaml` | 0.2.11 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `untrusted` | 0.7.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `untrusted` | 0.9.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `url` | 2.5.8 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `utf8_iter` | 1.0.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `utf8parse` | 0.2.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `uuid` | 1.22.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `vcpkg` | 0.2.15 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `version_check` | 0.9.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `virtue` | 0.0.17 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `want` | 0.3.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasi` | 0.11.1+wasi-snapshot-preview1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasip2` | 1.0.2+wasi-0.2.9 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasip3` | 0.4.0+wasi-0.3.0-rc-2026-01-06 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasm-bindgen` | 0.2.114 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasm-bindgen-futures` | 0.4.64 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasm-bindgen-macro` | 0.2.114 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasm-bindgen-macro-support` | 0.2.114 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasm-bindgen-shared` | 0.2.114 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasm-encoder` | 0.244.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasm-metadata` | 0.244.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasmi` | 2.0.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasmi_collections` | 2.0.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasmi_core` | 2.0.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasmi_ir` | 2.0.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasmparser` | 0.228.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wasmparser` | 0.244.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `web-sys` | 0.3.91 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `webpki-roots` | 0.25.4 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `winapi` | 0.3.9 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `winapi-i686-pc-windows-gnu` | 0.4.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `winapi-x86_64-pc-windows-gnu` | 0.4.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows-link` | 0.2.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows-sys` | 0.48.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows-sys` | 0.52.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows-sys` | 0.61.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows-targets` | 0.48.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows-targets` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_aarch64_gnullvm` | 0.48.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_aarch64_gnullvm` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_aarch64_msvc` | 0.48.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_aarch64_msvc` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_i686_gnu` | 0.48.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_i686_gnu` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_i686_gnullvm` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_i686_msvc` | 0.48.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_i686_msvc` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_x86_64_gnu` | 0.48.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_x86_64_gnu` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_x86_64_gnullvm` | 0.48.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_x86_64_gnullvm` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_x86_64_msvc` | 0.48.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `windows_x86_64_msvc` | 0.52.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `winreg` | 0.50.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wit-bindgen` | 0.51.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wit-bindgen-core` | 0.51.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wit-bindgen-rust` | 0.51.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wit-bindgen-rust-macro` | 0.51.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wit-component` | 0.244.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wit-parser` | 0.244.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `wnaf` | 0.14.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `writeable` | 0.6.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `x25519-dalek` | 3.0.0 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `x25519-dalek` | 2.0.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `x509-parser` | 0.15.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `yasna` | 0.5.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `yoke` | 0.8.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `yoke-derive` | 0.8.1 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zerocopy` | 0.8.47 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zerocopy-derive` | 0.8.47 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zerofrom` | 0.1.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zerofrom-derive` | 0.1.6 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zeroize` | 1.8.2 | registry+https://github.com/rust-lang/crates.io-index | Secure-erase key material on drop (Group H requirement) | REQ-CRYPTO-006 (key zeroization) | none known | RustCrypto trait; relied upon by SecureVault and key-handling code |
| `zeroize_derive` | 1.4.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zerotrie` | 0.2.3 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zerovec` | 0.11.5 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zerovec-derive` | 0.11.2 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zmij` | 1.0.23 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |
| `zmij` | 1.0.21 | registry+https://github.com/rust-lang/crates.io-index | transitive dependency, no direct call from kernel code | no functional requirement satisfied directly; supports upstream crate | tracked via cargo-audit; see RUSTSEC-* if any | trusted at upstream review level; license verified via cargo-deny |

## Unannotated packages

These rely on the `default` annotation. Promote to explicit `packages.<name>` in `SOUP_ANNOTATIONS.yaml` if intended use, requirements, or evaluation differ from the default.

- `aead`
- `annotate-snippets`
- `anstream`
- `anstyle`
- `anstyle-parse`
- `anstyle-query`
- `anstyle-wincon`
- `anyhow`
- `arraydeque`
- `ascii`
- `asn1-rs`
- `asn1-rs-derive`
- `asn1-rs-impl`
- `autocfg`
- `base16ct`
- `base64`
- `base64ct`
- `bitflags`
- `block-buffer`
- `bumpalo`
- `byteorder`
- `bytes`
- `cc`
- `cfg-if`
- `chacha20`
- `cipher`
- `clap`
- `clap_builder`
- `clap_derive`
- `clap_lex`
- `colorchoice`
- `const-oid`
- `core-foundation`
- `core-foundation-sys`
- `core_detect`
- `cpubits`
- `cpufeatures`
- `crypto-bigint`
- `crypto-common`
- `crypto-primes`
- `curve25519-dalek`
- `curve25519-dalek-derive`
- `data-encoding`
- `der`
- `der-parser`
- `deranged`
- `digest`
- `displaydoc`
- `ecdsa`
- `ed25519`
- `elliptic-curve`
- `encoding_rs`
- `encoding_rs_io`
- `equivalent`
- `errno`
- `fastrand`
- `ff`
- `fiat-crypto`
- `find-msvc-tools`
- `fnv`
- `foldhash`
- `foreign-types`
- `foreign-types-shared`
- `form_urlencoded`
- `futures-channel`
- `futures-core`
- `futures-io`
- `futures-sink`
- `futures-task`
- `futures-util`
- `generic-array`
- `ghash`
- `granit-parser`
- `group`
- `h2`
- `hash32`
- `hashbrown`
- `heapless`
- `heck`
- `hex`
- `hkdf`
- `http`
- `http-body`
- `httparse`
- `httpdate`
- `hyper`
- `hyper-rustls`
- `hyper-tls`
- `icu_collections`
- `icu_locale_core`
- `icu_normalizer`
- `icu_normalizer_data`
- `icu_properties`
- `icu_properties_data`
- `icu_provider`
- `id-arena`
- `idna`
- `idna_adapter`
- `indexmap`
- `inout`
- `ipnet`
- `is_terminal_polyfill`
- `itoa`
- `js-sys`
- `lazy_static`
- `leb128fmt`
- `libc`
- `libm`
- `linux-raw-sys`
- `litemap`
- `log`
- `memchr`
- `mime`
- `minimal-lexical`
- `mio`
- `miot-provision`
- `multiversion_no_op`
- `native-tls`
- `nexusai`
- `nom`
- `num-bigint`
- `num-conv`
- `num-integer`
- `num-traits`
- `nxcert-bundle`
- `nxgroup`
- `nxsafe-core`
- `nxsafe-link`
- `oid-registry`
- `once_cell`
- `once_cell_polyfill`
- `opaque-debug`
- `openssl`
- `openssl-macros`
- `openssl-probe`
- `openssl-sys`
- `p384`
- `pem`
- `pem-rfc7468`
- `percent-encoding`
- `pin-project-lite`
- `pkcs8`
- `pkg-config`
- `poly1305`
- `polyval`
- `potential_utf`
- `powerfmt`
- `ppv-lite86`
- `pretty-hex`
- `prettyplease`
- `primefield`
- `primeorder`
- `proc-macro2`
- `quote`
- `r-efi`
- `rand`
- `rand_chacha`
- `rand_core`
- `rcgen`
- `reqwest`
- `rfc6979`
- `ring`
- `rsa`
- `rustc_version`
- `rusticata-macros`
- `rustix`
- `rustls`
- `rustls-pemfile`
- `rustls-webpki`
- `rustversion`
- `ryu`
- `schannel`
- `scopeguard`
- `sct`
- `sec1`
- `security-framework`
- `security-framework-sys`
- `semver`
- `serde`
- `serde-saphyr`
- `serde_core`
- `serde_derive`
- `serde_json`
- `serde_urlencoded`
- `serde_yaml`
- `serdect`
- `shlex`
- `signature`
- `simdutf8`
- `slab`
- `smallvec`
- `snafu`
- `snafu-derive`
- `socket2`
- `spin`
- `spki`
- `stable_deref_trait`
- `strsim`
- `sunset`
- `sunset-sshwire-derive`
- `syn`
- `sync_wrapper`
- `synstructure`
- `system-configuration`
- `system-configuration-sys`
- `tempfile`
- `thiserror`
- `thiserror-impl`
- `time`
- `time-core`
- `time-macros`
- `tinystr`
- `tokio`
- `tokio-native-tls`
- `tokio-rustls`
- `tokio-util`
- `tower-service`
- `tracing`
- `tracing-core`
- `try-lock`
- `typenum`
- `unicode-ident`
- `unicode-width`
- `unicode-xid`
- `universal-hash`
- `unsafe-libyaml`
- `untrusted`
- `url`
- `utf8_iter`
- `utf8parse`
- `uuid`
- `vcpkg`
- `version_check`
- `virtue`
- `want`
- `wasi`
- `wasip2`
- `wasip3`
- `wasm-bindgen`
- `wasm-bindgen-futures`
- `wasm-bindgen-macro`
- `wasm-bindgen-macro-support`
- `wasm-bindgen-shared`
- `wasm-encoder`
- `wasm-metadata`
- `wasmi`
- `wasmi_collections`
- `wasmi_core`
- `wasmi_ir`
- `wasmparser`
- `web-sys`
- `webpki-roots`
- `winapi`
- `winapi-i686-pc-windows-gnu`
- `winapi-x86_64-pc-windows-gnu`
- `windows-link`
- `windows-sys`
- `windows-targets`
- `windows_aarch64_gnullvm`
- `windows_aarch64_msvc`
- `windows_i686_gnu`
- `windows_i686_gnullvm`
- `windows_i686_msvc`
- `windows_x86_64_gnu`
- `windows_x86_64_gnullvm`
- `windows_x86_64_msvc`
- `winreg`
- `wit-bindgen`
- `wit-bindgen-core`
- `wit-bindgen-rust`
- `wit-bindgen-rust-macro`
- `wit-component`
- `wit-parser`
- `wnaf`
- `writeable`
- `x25519-dalek`
- `x509-parser`
- `yasna`
- `yoke`
- `yoke-derive`
- `zerocopy`
- `zerocopy-derive`
- `zerofrom`
- `zerofrom-derive`
- `zeroize_derive`
- `zerotrie`
- `zerovec`
- `zerovec-derive`
- `zmij`
