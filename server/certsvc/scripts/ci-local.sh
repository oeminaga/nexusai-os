#!/usr/bin/env bash
# Local replay of the CI job `certsvc` (.github/workflows/ci.yml) in an arm64
# Linux container.  Frameworks: SOC 2 CC8.1, ISO 27001 A.8.29.
#
# It is NOT a GitHub runner: it runs on whatever Docker host you have (an
# Apple Silicon Mac with Docker Desktop is the case it was written for).  The
# first real runner run stays an owner action.
#
# How it works:
#   - `git clone` of this checkout's HEAD (committed state only, no working
#     tree changes) into a temp directory;
#   - an ubuntu:24.04 container (pinned by index digest) gets the Docker
#     socket and the clone mounted at the SAME absolute path, so the Compose
#     bind mounts and build contexts the test scripts pass to the host daemon
#     resolve on the host;
#   - Compose ports stay on 127.0.0.1 of the Docker host; the scripts reach
#     them through host.docker.internal (CERTSVC_TEST_HOST);
#   - inside: curl, build-essential, python3, the static Docker CLI + Compose
#     plugin (pinned versions, sha256-checked for Compose), rustup with the
#     toolchain pinned by rust-toolchain.toml, cargo-deny and cargo-audit;
#     then the job steps in order: nxcert-bundle host tests, certsvc fmt +
#     clippy correctness (+ the own third_party/sync_wrapper tests),
#     scripts/ring-free-check.sh (both TLS provider variants),
#     scripts/supply-chain.sh, scripts/test.sh,
#     scripts/test-hardened.sh.
#   - every cargo build directory lives INSIDE the container (removed with
#     it); the clone holds only sources and the hardened script's temp files.
#
# Uses Compose projects certsvc-test and certsvc-hardened-test (the test
# scripts' own) and one container named certsvc-ci-local-<pid>.  Needs
# several GB of free space in the Docker VM.
#
# Usage: server/certsvc/scripts/ci-local.sh   (from anywhere in the checkout)
set -euo pipefail

repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
head=$(git -C "$repo" rev-parse HEAD)
ubuntu_image=ubuntu:24.04@sha256:562111b88caa79c71391c0c4d3c2114a7d5c35915c20561fd893cb1e07929e6b
container=certsvc-ci-local-$$

base=$(mktemp -d "${TMPDIR:-/tmp}/certsvc-ci-local.XXXXXX")
base=$(cd "$base" && pwd -P) # /var -> /private/var on macOS: one real path
clone="$base/src"
cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
  rm -rf "$base"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

git clone --quiet --no-hardlinks "$repo" "$clone"
git -C "$clone" checkout --quiet --detach "$head"
echo "ci-local: clone of $head at $clone"

docker run --rm --name "$container" --platform linux/arm64 \
  --add-host=host.docker.internal:host-gateway \
  -v /var/run/docker.sock:/var/run/docker.sock \
  -v "$clone:$clone" -w "$clone" \
  -e CLONE="$clone" \
  "$ubuntu_image" bash -euo pipefail -c '
step() { echo "ci-local: step $*"; }
export DEBIAN_FRONTEND=noninteractive
step "0 install tools"
apt-get update -q >/dev/null
apt-get install -y -q --no-install-recommends \
  ca-certificates curl build-essential pkg-config python3 git >/dev/null
docker_version=27.5.1
compose_version=v2.32.4
curl -fsSL "https://download.docker.com/linux/static/stable/aarch64/docker-${docker_version}.tgz" \
  | tar -xz -C /usr/local/bin --strip-components=1 docker/docker
mkdir -p /usr/local/lib/docker/cli-plugins
compose_url="https://github.com/docker/compose/releases/download/${compose_version}/docker-compose-linux-aarch64"
curl -fsSL -o /usr/local/lib/docker/cli-plugins/docker-compose "$compose_url"
curl -fsSL -o /tmp/compose.sha256 "${compose_url}.sha256"
echo "$(cut -d" " -f1 /tmp/compose.sha256)  /usr/local/lib/docker/cli-plugins/docker-compose" | sha256sum -c --quiet
chmod 755 /usr/local/lib/docker/cli-plugins/docker-compose
docker version --format "ci-local: docker client {{.Client.Version}} server {{.Server.Version}}"
docker compose version

curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs \
  | sh -s -- -y --profile minimal --default-toolchain none >/dev/null
export PATH="$HOME/.cargo/bin:$PATH"
read -r channel comps targets < <(python3 - <<PY
import tomllib
t = tomllib.load(open("rust-toolchain.toml", "rb"))["toolchain"]
print(t["channel"], ",".join(t.get("components", [])), ",".join(t.get("targets", [])))
PY
)
rustup toolchain install "$channel" --profile minimal --component "$comps" --target "$targets" >/dev/null
HOST_TARGET=$(rustc -vV | sed -n "s/^host: //p")
echo "ci-local: rustc $(rustc --version | cut -d" " -f2) host $HOST_TARGET"
# Build directories stay in the container, never in the bind-mounted clone.
export CARGO_TARGET_DIR=/build/target CARGO_INCREMENTAL=0
# Same pinned versions as the CI job (an unpinned cargo-deny 0.22 refused
# `check --config`).
cargo install --locked --quiet cargo-deny@0.19.4 cargo-audit@0.22.1
rm -rf "$CARGO_TARGET_DIR"

step "1 nxcert-bundle host tests"
cargo test --locked -p nxcert-bundle --features alloc --target "$HOST_TARGET"
echo "ci-local: PASS nxcert-bundle"

step "2 certsvc format + clippy correctness"
(cd server/certsvc && cargo fmt --check && cargo clippy --locked -- -D clippy::correctness)
(cd server/certsvc/third_party/sync_wrapper && cargo fmt --check && cargo test --locked --all-features)
echo "ci-local: PASS fmt+clippy (+ third_party/sync_wrapper tests)"

step "2b TLS provider variants (aws-lc-rs default + ring-free check)"
bash server/certsvc/scripts/ring-free-check.sh

step "3 supply chain"
CARGO_AUDIT_DB=/build/cargo-audit-db bash server/certsvc/scripts/supply-chain.sh

export CERTSVC_TEST_HOST=host.docker.internal
step "4 integration matrix"
bash server/certsvc/scripts/test.sh

step "5 hardened OpenBao stack"
# Its temp directory is bind-mounted by Compose: keep it under the clone.
mkdir -p "$CLONE/.ci-tmp"
TMPDIR="$CLONE/.ci-tmp" bash server/certsvc/scripts/test-hardened.sh

echo "ci-local: PASS all steps"
'
