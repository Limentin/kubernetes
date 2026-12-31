# Limentin for Kubernetes

A controller for the [Kubernetes Gateway API](https://gateway-api.sigs.k8s.io/) in Rust. For each `Gateway` it runs its own copies of the [engine](https://github.com/Limentin/engine), sends requests straight to the pods, and changes nothing by a restart.

| Folder | Holds |
|---|---|
| `crates/api` | The objects of the Gateway API as far as they are used, our own objects, and the messages between controller and agent |
| `crates/translate` | From all objects of a cluster to configs and statuses, without any I/O |
| `crates/controller` | Watches the cluster, writes deployments, services and statuses, hands out configs |
| `crates/agent` | Runs next to each gateway and brings it its configs |
| `limentin-kubernetes` | The command line: `controller`, `agent`, `crds` |
| `chart` | The Helm chart |
| `test` | A cluster on your machine, the official tests, updates under load |
| `docs` | [Coming from Ingress NGINX](docs/from-ingress-nginx.md) |

## Install

It needs Kubernetes 1.33 or newer, and the Gateway API 1.7 in its standard channel.

```bash
kubectl apply --server-side -f https://github.com/kubernetes-sigs/gateway-api/releases/download/v1.7.1/standard-install.yaml
helm install limentin chart --namespace limentin --create-namespace --set image.repository=<registry>/limentin
```

There is no public image yet: `./make-image.sh <registry>/limentin:0.1.0` builds one, with the engine in the folder next to this one. For AI models, install [the object `InferencePool`](https://github.com/kubernetes-sigs/gateway-api-inference-extension/releases/tag/v1.6.2) too, before or after. Then `examples/shop.yaml` shows a gateway with HTTPS, a limit and sticky visitors.

## What works

Everything in the standard channel of the Gateway API: `Gateway`, `ListenerSet`, `ReferenceGrant`, `HTTPRoute`, `GRPCRoute`, `TLSRoute`, `TCPRoute`, `UDPRoute` and `BackendTLSPolicy`. `test/conformance.sh` runs its official tests.

An `HTTPRoute` can also name an `InferencePool`, for pods that run AI models. The gateway then asks the endpoint picker of that pool for each request. `examples/models.yaml` shows one, and `test/conformance.sh models` runs the official tests for it.

For the rest there are three objects of our own, in the group `limentin.io/v1alpha1`. `kubectl explain` describes every field.

| Object | For | Says |
|---|---|---|
| `GatewayParameters` | A `Gateway` or a `GatewayClass`, by `parametersRef` | How many copies, which kind of service, resources, HTTP/3, access logs, how long open requests may take when a copy stops, the port of WebRTC |
| `BackendPolicy` | Services | How to balance, sticky visitors, health checks, the most requests for a pod, a queue, slow start |
| `RoutePolicy` | Routes, or one rule of them | Limits, the size of requests, silence, compression, WebTransport, WebRTC |

## Good to know

- **When something is wrong,** the status of the object says what: `kubectl describe httproute shop`. One wrong rule is left out and the others keep working. A config that a gateway refuses is never used, and the last good one stays.
- **The controller may be gone** for as long as it likes. The gateways go on. Changes wait, and so do new copies, which need their first config from it.
- **Limits count for all copies together,** except requests at the same time. The copies talk to each other over port 19148, TCP and UDP: a `NetworkPolicy` has to allow that.
- **WebRTC with more than one copy** hasn't been tried in a cluster yet. The copies know each other's calls.
- **Addresses of clients** are right, because the service has `externalTrafficPolicy: Local`. Behind a load balancer that hides them, they are its own.
- **Only IPv4** to clients so far. Pods may have IPv6.

## Licence

[Apache 2.0](LICENSE)
