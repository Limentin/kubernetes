use kube::CustomResource;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ObjectRef;

/// The status of a route: one entry for each parent and controller. Those of other controllers are
/// kept as they are.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RouteStatus {
  pub parents: Vec<Value>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "HTTPRoute",
  plural = "httproutes",
  namespaced,
  status = "RouteStatus",
  root = "HttpRoute",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct HttpRouteSpec {
  pub parent_refs: Vec<ObjectRef>,
  pub hostnames: Vec<String>,
  pub rules: Vec<HttpRule>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HttpRule {
  pub name: Option<String>,
  pub matches: Vec<HttpMatch>,
  pub filters: Vec<Filter>,
  pub backend_refs: Vec<BackendRef>,
  pub timeouts: Option<Timeouts>,
  pub retry: Option<Retry>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HttpMatch {
  pub path: Option<ValueMatch>,
  pub headers: Vec<ValueMatch>,
  pub query_params: Vec<ValueMatch>,
  pub method: Option<String>,
}

/// A path, a header or a value of the query.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ValueMatch {
  #[serde(rename = "type")]
  pub kind: Option<String>,
  pub name: String,
  pub value: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Timeouts {
  pub request: Option<String>,
  pub backend_request: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Retry {
  pub codes: Vec<u16>,
  pub attempts: Option<u32>,
  pub backoff: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct BackendRef {
  #[serde(flatten)]
  pub object: ObjectRef,
  pub weight: Option<u32>,
  pub filters: Vec<Filter>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Filter {
  #[serde(rename = "type")]
  pub kind: String,
  pub request_header_modifier: Option<HeaderModifier>,
  pub response_header_modifier: Option<HeaderModifier>,
  pub request_mirror: Option<Mirror>,
  pub request_redirect: Option<Redirect>,
  pub url_rewrite: Option<Rewrite>,
  pub cors: Option<Cors>,
  pub extension_ref: Option<ObjectRef>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct HeaderModifier {
  pub set: Vec<Header>,
  pub add: Vec<Header>,
  pub remove: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Header {
  pub name: String,
  pub value: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Mirror {
  pub backend_ref: ObjectRef,
  pub percent: Option<u32>,
  pub fraction: Option<Fraction>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Fraction {
  pub numerator: u32,
  pub denominator: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Redirect {
  pub scheme: Option<String>,
  pub hostname: Option<String>,
  pub path: Option<PathChange>,
  pub port: Option<u16>,
  pub status_code: Option<u16>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Rewrite {
  pub hostname: Option<String>,
  pub path: Option<PathChange>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PathChange {
  #[serde(rename = "type")]
  pub kind: String,
  pub replace_full_path: Option<String>,
  pub replace_prefix_match: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Cors {
  pub allow_origins: Vec<String>,
  pub allow_credentials: Option<bool>,
  pub allow_methods: Vec<String>,
  pub allow_headers: Vec<String>,
  pub expose_headers: Vec<String>,
  pub max_age: Option<u32>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "GRPCRoute",
  plural = "grpcroutes",
  namespaced,
  status = "RouteStatus",
  root = "GrpcRoute",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct GrpcRouteSpec {
  pub parent_refs: Vec<ObjectRef>,
  pub hostnames: Vec<String>,
  pub rules: Vec<GrpcRule>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GrpcRule {
  pub name: Option<String>,
  pub matches: Vec<GrpcMatch>,
  pub filters: Vec<Filter>,
  pub backend_refs: Vec<BackendRef>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GrpcMatch {
  pub method: Option<GrpcMethod>,
  pub headers: Vec<ValueMatch>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GrpcMethod {
  #[serde(rename = "type")]
  pub kind: Option<String>,
  pub service: Option<String>,
  pub method: Option<String>,
}

/// A rule of a route that only passes bytes on.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StreamRule {
  pub name: Option<String>,
  pub backend_refs: Vec<BackendRef>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "TLSRoute",
  plural = "tlsroutes",
  namespaced,
  status = "RouteStatus",
  root = "TlsRoute",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct TlsRouteSpec {
  pub parent_refs: Vec<ObjectRef>,
  pub hostnames: Vec<String>,
  pub rules: Vec<StreamRule>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "TCPRoute",
  plural = "tcproutes",
  namespaced,
  status = "RouteStatus",
  root = "TcpRoute",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct TcpRouteSpec {
  pub parent_refs: Vec<ObjectRef>,
  pub rules: Vec<StreamRule>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "UDPRoute",
  plural = "udproutes",
  namespaced,
  status = "RouteStatus",
  root = "UdpRoute",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct UdpRouteSpec {
  pub parent_refs: Vec<ObjectRef>,
  pub rules: Vec<StreamRule>,
}
