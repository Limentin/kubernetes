#!/bin/sh
# The official tests of the Gateway API against the cluster of `cluster.sh`.
#   test/conformance.sh          all of them, about 10 minutes, and writes target/conformance.yaml
#   test/conformance.sh <test>   one, such as HTTPRouteWeight
# They run in a container next to the cluster, because not every computer can reach its addresses.
set -eu
cd "$(dirname "$0")/.."
export KUBECONFIG="$PWD/target/kubeconfig"
mkdir -p target
kind get kubeconfig --name limentin --internal > target/kubeconfig.inside
node=$(docker inspect -f '{{.NetworkSettings.Networks.kind.IPAddress}}' limentin-control-plane)
range=${node%.*.*}
python3 test/load-balancer.py "$range.255." &
trap 'kill $!' EXIT
profiles=GATEWAY-HTTP,GATEWAY-GRPC,GATEWAY-TLS,GATEWAY-TCP,GATEWAY-UDP
if [ -n "${1:-}" ]; then
  what="--run-test=$1"
else
  what="--conformance-profiles=$profiles --report-output=/target/conformance.yaml"
  what="$what --organization=Limentin --project=limentin --version=dev"
  what="$what --url=https://github.com/Limentin --contact=none"
fi
docker run --rm --network kind --cap-add NET_ADMIN -v "$PWD/target:/target" \
  -v limentin-go:/go -e KUBECONFIG=/target/kubeconfig.inside golang:1.27 sh -euc "
    apt-get update -q >/dev/null && apt-get install -qy iproute2 >/dev/null
    ip route add $range.255.0/24 via $node
    ip route add $range.254.0/24 via $node
    git clone -q --depth 1 -b v1.7.1 https://github.com/kubernetes-sigs/gateway-api /tmp/api
    cd /tmp/api/conformance
    GOWORK=off GOFLAGS=-mod=mod go test . -count 1 -timeout 60m -run TestConformance -args \
      --gateway-class=limentin --usable-address=$range.255.200 \
      --unusable-address=$range.254.1 $what"
