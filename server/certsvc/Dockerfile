# HOSTED ONLY (owner licence decision 2026-11-28): this image may run only on
# NexusAI's own infrastructure; never push it to a public registry or hand it
# to a customer while it links Apache-2.0-only crates.  The DEFAULT image
# links aws-lc-sys (the TLS provider, partly Apache-2.0-only; src/tls.rs), so
# the rule is in force for it.  The ring-free image, for when certsvc must be shipped:
#   docker build --build-arg CERTSVC_CARGO_FLAGS="--no-default-features --features tls-rustcrypto" ...
# (rustls-rustcrypto 0.1.0-pre.0, "DO NOT USE THIS IN PRODUCTION" by its own
# README -- see README "Known limitations"; CI checks that build stays
# ring-free with scripts/ring-free-check.sh).
# Both base images are pinned as name:tag@sha256:<multi-arch INDEX digest> (index
# lists linux/arm64 and linux/amd64; checked 2026-11-27 with `docker buildx
# imagetools inspect`).  Change tag and digest together.  SOC 2 CC8.1,
# ISO 27001 A.8.30, IEC 81001-5-1 §5.4.4 (supply chain).
FROM rust:1.95.0-bookworm@sha256:6258907abe69656e41cd992e0b705cdcfabcbbe3db374f92ed2d47121282d4a1 AS builder
WORKDIR /workspace/server/certsvc
COPY Cargo.toml Cargo.lock askama.toml ./
COPY .cargo .cargo
# [patch.crates-io] sources (2026-11-28): our clean-room sync_wrapper and the
# vendored sqlx-core with the provider-less rustls feature.
COPY third_party third_party
COPY src src
COPY migrations migrations
COPY --from=nxcert_bundle . /workspace/crates/nxcert-bundle
COPY --from=nxmdm . /workspace/crates/nxmdm
# Empty = the default (aws-lc-rs) build; see the header for the ring-free flags.
ARG CERTSVC_CARGO_FLAGS=""
RUN cargo build --locked --release $CERTSVC_CARGO_FLAGS \
    && cp "target/$(rustc -vV | sed -n 's/^host: //p')/release/certsvc" /certsvc

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
COPY --from=builder /etc/ssl/certs /etc/ssl/certs
COPY --from=builder /certsvc /usr/local/bin/certsvc
USER 65532:65532
EXPOSE 8080 8443
ENTRYPOINT ["/usr/local/bin/certsvc"]
