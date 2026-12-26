#!/bin/sh
# Makes a cluster on this machine with kind, and installs the Gateway API, its extension for
# AI models and Limentin in it.
# Run it again after a change: it keeps the cluster and brings the new program.
#   test/cluster.sh           needs docker, kind, kubectl and helm
#   test/cluster.sh --delete  removes the cluster
set -eu
cd "$(dirname "$0")/.."
name=limentin
# A file of its own, so that your other clusters stay as they are.
export KUBECONFIG="$PWD/target/kubeconfig"
api=https://github.com/kubernetes-sigs/gateway-api/releases/download/v1.7.1/standard-install.yaml
# For routes to AI models.
inference=https://github.com/kubernetes-sigs/gateway-api-inference-extension
inference=$inference/releases/download/v1.6.2/manifests.yaml
if [ "${1:-}" = --delete ]; then
  kind delete cluster --name "$name"
  exit
fi
mkdir -p target
if ! kind get clusters 2>/dev/null | grep -qx "$name"; then
  kind create cluster --name "$name" --config test/kind.yaml --wait 120s
  kubectl apply --server-side -f "$api" -f "$inference"
fi
kind export kubeconfig --name "$name"
tag=dev$(date +%s)
./make-image.sh "limentin:$tag"
kind load docker-image --name "$name" "limentin:$tag"
helm upgrade --install limentin chart --namespace limentin --create-namespace \
  --set image.tag="$tag" --wait --timeout 120s
echo "export KUBECONFIG=$KUBECONFIG"
