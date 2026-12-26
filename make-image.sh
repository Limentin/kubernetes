#!/bin/sh
# Builds the image with the gateway and the controller in it.
#   ./make-image.sh [name:tag] [folder of the engine]
set -eu
cd "$(dirname "$0")"
name=${1:-limentin:dev}
engine=${2:-../engine}
if [ "$(uname -s)" = Linux ]; then
  cargo build --release --manifest-path "$engine/Cargo.toml"
  cargo build --release
  mkdir -p image
  cp "$engine/target/release/limentin" target/release/limentin-kubernetes image/
else
  # Elsewhere the programs for Linux are built in a container. Its caches stay in volumes.
  docker run --rm -v "$(cd "$engine" && pwd):/engine:ro" -v "$PWD:/kubernetes" \
    -v limentin-cargo:/usr/local/cargo/registry -v limentin-target:/target \
    rust:1.100-trixie sh -euc '
      apt-get update -q && apt-get install -qy cmake >/dev/null
      CARGO_TARGET_DIR=/target/engine cargo build --release --manifest-path /engine/Cargo.toml
      CARGO_TARGET_DIR=/target/kubernetes cargo build --release --manifest-path /kubernetes/Cargo.toml
      mkdir -p /kubernetes/image
      cp /target/engine/release/limentin /target/kubernetes/release/limentin-kubernetes \
        /kubernetes/image/'
fi
docker build -q -t "$name" .
