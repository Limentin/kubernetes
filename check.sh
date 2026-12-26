#!/bin/sh
# What must pass before a push. CI runs the same script.
set -e
cd "$(dirname "$0")"
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --locked
target/debug/limentin-kubernetes crds | cmp - chart/files/crds.yaml ||
  { echo "make chart/files/crds.yaml again: limentin-kubernetes crds"; exit 1; }
if command -v helm >/dev/null; then
  helm lint --quiet chart
  helm template limentin chart --kube-version 1.33.0 >/dev/null
else
  echo "helm isn't here, so nobody checked the chart"
fi
