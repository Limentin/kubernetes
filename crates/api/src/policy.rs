//! Our own objects, for what the Gateway API has no words for. `limentin-kubernetes crds` prints
//! their definitions, and the limits in them keep out every value that the gateway would refuse.

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How a gateway runs: named by `infrastructure.parametersRef` of a `Gateway`, or by
/// `parametersRef` of a `GatewayClass` for all of its gateways.
#[derive(CustomResource, Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[kube(
  group = "limentin.io",
  version = "v1alpha1",
  kind = "GatewayParameters",
  plural = "gatewayparameters",
  namespaced,
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct GatewayParametersSpec {
  /// How many copies run. Leave it out when a HorizontalPodAutoscaler decides.
  #[schemars(range(min = 0, max = 1000))]
  pub replicas: Option<i32>,
  /// The kind of the service in front of the copies.
  pub service_type: Option<ServiceType>,
  /// Requests and limits of the gateway itself, as in a container.
  #[schemars(schema_with = "any_object")]
  pub resources: Option<Value>,
  /// Answers over HTTP/3 too, on the UDP port with the same number.
  pub http3: bool,
  /// Writes one line of JSON for each request to the output of the container.
  pub access_log: bool,
  /// How long open requests may still take when a copy stops.
  #[schemars(range(min = 1, max = 3600))]
  pub drain_seconds: Option<u32>,
  /// Lets the media of WebRTC calls in, for the routes whose policy has `webRtc`.
  pub web_rtc: Option<WebRtcPort>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub enum ServiceType {
  LoadBalancer,
  NodePort,
  ClusterIP,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebRtcPort {
  /// The UDP port for the media of all calls.
  #[schemars(range(min = 1))]
  pub port: u16,
  /// The addresses at which clients reach that port.
  #[schemars(length(min = 1, max = 4))]
  pub public: Vec<String>,
}

/// How the gateway talks to the pods of some services.
#[derive(CustomResource, Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[kube(
  group = "limentin.io",
  version = "v1alpha1",
  kind = "BackendPolicy",
  plural = "backendpolicies",
  namespaced,
  status = "OwnPolicyStatus",
  derive = "Default"
)]
#[serde(rename_all = "camelCase")]
pub struct BackendPolicySpec {
  /// The services in the same namespace. An older policy for the same service wins.
  #[schemars(length(min = 1, max = 16))]
  pub target_refs: Vec<Target>,
  pub balance: Option<Balance>,
  /// Sends a visitor to the same pod again, by a cookie of the gateway.
  pub sticky: Option<Sticky>,
  /// Asks the pods itself, besides the readiness that Kubernetes knows.
  pub health: Option<Health>,
  /// The most requests for one pod at the same time.
  #[schemars(range(min = 1, max = 1_000_000))]
  pub connections: Option<u32>,
  /// Where requests wait when every pod has as many as it may.
  pub queue: Option<Queue>,
  /// A new pod gets its full share only after this time.
  #[schemars(range(min = 1, max = 3600))]
  pub slow_start_seconds: Option<u32>,
  /// A pod with this many failures in a row gets nothing for a while.
  pub passive: Option<Passive>,
}

/// A service of the same namespace.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
  #[serde(default)]
  pub group: String,
  pub kind: String,
  #[schemars(length(min = 1, max = 253))]
  pub name: String,
  /// One rule of a route, by its name.
  pub section_name: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub enum Balance {
  RoundRobin,
  LeastConnections,
  Fastest,
  Random,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct Sticky {
  #[schemars(regex(pattern = r"^[A-Za-z0-9_-]{1,64}$"))]
  pub cookie: String,
  #[schemars(range(min = 1, max = 31_536_000))]
  pub seconds: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Health {
  /// Without it, a pod is healthy when it accepts a connection.
  #[schemars(regex(pattern = r"^/[A-Za-z0-9/_.~-]*$"))]
  pub path: Option<String>,
  #[schemars(range(min = 1, max = 3600))]
  pub interval_seconds: Option<u32>,
  #[schemars(range(min = 1, max = 3600))]
  pub timeout_seconds: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Queue {
  #[schemars(range(min = 1, max = 100_000))]
  pub length: u32,
  #[schemars(range(min = 1, max = 3600))]
  pub timeout_seconds: u32,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Passive {
  #[schemars(range(min = 1, max = 1000))]
  pub failures: u32,
  #[schemars(range(min = 1, max = 3600))]
  pub pause_seconds: u32,
}

/// What the gateway does with the requests of some routes.
#[derive(CustomResource, Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[kube(
  group = "limentin.io",
  version = "v1alpha1",
  kind = "RoutePolicy",
  plural = "routepolicies",
  namespaced,
  status = "OwnPolicyStatus",
  derive = "Default"
)]
#[serde(rename_all = "camelCase")]
pub struct RoutePolicySpec {
  /// `HTTPRoute` or `GRPCRoute` objects of the same namespace, or one rule of them by
  /// `sectionName`. A policy for a rule wins over one for its route, then the older one.
  #[schemars(length(min = 1, max = 16))]
  pub target_refs: Vec<Target>,
  /// All of them count, and the first that is used up refuses the request.
  #[serde(default)]
  #[schemars(length(max = 8))]
  pub limits: Vec<Limit>,
  /// Longer bodies are refused with 413.
  #[schemars(range(min = 1))]
  pub max_request_bytes: Option<u64>,
  /// How long a backend or a client may be silent.
  #[schemars(range(min = 1, max = 86_400))]
  pub idle_seconds: Option<u32>,
  /// Packs answers for clients that ask for it.
  #[serde(default)]
  pub compression: bool,
  /// Lets WebTransport sessions through. The gateway needs `http3` in its parameters.
  pub web_transport: Option<WebTransport>,
  /// Announces the calls that this route sets up. The gateway needs `webRtc` in its parameters.
  #[serde(default)]
  pub web_rtc: bool,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
  /// Whom a limit is for: every address, or everybody with the same value of this header.
  #[schemars(regex(pattern = r"^[A-Za-z0-9-]{1,64}$"))]
  pub header: Option<String>,
  /// In `seconds`.
  #[schemars(range(min = 1, max = 1_000_000))]
  pub requests: Option<u32>,
  #[serde(default = "one")]
  #[schemars(range(min = 1, max = 86_400))]
  pub seconds: u32,
  /// So many more may come at once.
  #[serde(default)]
  #[schemars(range(max = 1_000_000))]
  pub burst: u32,
  /// At the same time.
  #[schemars(range(min = 1, max = 1_000_000))]
  pub concurrent: Option<u32>,
}

fn one() -> u32 {
  1
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WebTransport {
  /// The most streams of one session at the same time.
  #[schemars(range(min = 1, max = 10_000))]
  pub streams: Option<u32>,
  #[schemars(range(min = 1, max = 1_000_000))]
  pub datagrams_per_second: Option<u32>,
  #[schemars(range(min = 1, max = 86_400))]
  pub idle_seconds: Option<u32>,
}

/// As for the policies of the Gateway API: one entry for each gateway that it changes.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(default)]
pub struct OwnPolicyStatus {
  #[schemars(schema_with = "any_objects")]
  pub ancestors: Vec<Value>,
}

fn any_object(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
  schemars::json_schema!({
    "type": "object",
    "nullable": true,
    "x-kubernetes-preserve-unknown-fields": true
  })
}

fn any_objects(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
  schemars::json_schema!({
    "type": "array",
    "maxItems": 16,
    "items": { "type": "object", "x-kubernetes-preserve-unknown-fields": true }
  })
}
