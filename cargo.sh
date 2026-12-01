#!/usr/bin/env bash
# Run cargo for the Rust workspace (core/, app/) inside podman: SteamOS has no C linker, so bare `cargo` fails.
#   ./cargo.sh build --release      ./cargo.sh test
# Builds are niced and leave three threads free, so the desktop stays responsive.
# DICTATE_BUILD_CPUS overrides how many threads it may use.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
img=localhost/dictate-build:2
if ! podman image exists "$img"; then  # (the first time: about 1.5 GB to download)
  podman build -q -t "$img" -f "$here/build/Containerfile" "$here/build" >/dev/null
fi
cache=${DICTATE_CARGO_CACHE:-$HOME/.cache/dictate-cargo}
threads=$(nproc)
cpus=${DICTATE_BUILD_CPUS:-$(( threads > 4 ? threads - 3 : threads ))}
mkdir -p "$here/target" "$cache"
exec nice -n 15 ionice -c 3 \
  podman run --rm --network host --userns keep-id -u "$(id -u):$(id -g)" --cpus "$cpus" \
  -v "$here:/work:Z" -v "$cache:/cargo-home:Z" \
  -e CARGO_HOME=/cargo-home -e CARGO_TARGET_DIR=/work/target -e CARGO_BUILD_JOBS="$cpus" \
  -w /work "$img" cargo "$@"
