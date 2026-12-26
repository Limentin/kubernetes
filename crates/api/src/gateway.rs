use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, LabelSelector};
use kube::CustomResource;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "GatewayClass",
  status = "GatewayClassStatus",
  schema = "disabled",
  derive = "Default"
)]
#[serde(rename_all = "camelCase")]
pub struct GatewayClassSpec {
  pub controller_name: String,
  pub parameters_ref: Option<ObjectRef>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GatewayClassStatus {
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub conditions: Vec<Condition>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub supported_features: Vec<Value>,
}

/// Another object. What is missing has a usual value, which depends on the field.
#[derive(Clone, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ObjectRef {
  #[serde(skip_serializing_if = "Option::is_none")]
  pub group: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub kind: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub namespace: Option<String>,
  pub name: String,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub section_name: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub port: Option<u16>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "Gateway",
  namespaced,
  status = "GatewayStatus",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct GatewaySpec {
  pub gateway_class_name: String,
  pub listeners: Vec<Listener>,
  pub addresses: Vec<Address>,
  pub infrastructure: Option<Infrastructure>,
  pub allowed_listeners: Option<Allowed>,
  pub tls: Option<GatewayTls>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GatewayStatus {
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub addresses: Vec<Address>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub conditions: Vec<Condition>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub listeners: Vec<ListenerStatus>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub attached_listener_sets: Option<i32>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Address {
  #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
  pub kind: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub value: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Infrastructure {
  pub labels: BTreeMap<String, String>,
  pub annotations: BTreeMap<String, String>,
  pub parameters_ref: Option<ObjectRef>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Allowed {
  pub namespaces: Option<Namespaces>,
  pub kinds: Vec<RouteKind>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Namespaces {
  pub from: Option<String>,
  pub selector: Option<LabelSelector>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RouteKind {
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub group: Option<String>,
  pub kind: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Listener {
  pub name: String,
  pub hostname: Option<String>,
  pub port: u16,
  pub protocol: String,
  pub allowed_routes: Option<Allowed>,
  pub tls: Option<ListenerTls>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ListenerTls {
  pub mode: Option<String>,
  pub certificate_refs: Vec<ObjectRef>,
  pub options: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ListenerStatus {
  pub name: String,
  pub supported_kinds: Vec<RouteKind>,
  pub attached_routes: i32,
  pub conditions: Vec<Condition>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GatewayTls {
  pub frontend: Option<Frontend>,
  pub backend: Option<GatewayBackendTls>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GatewayBackendTls {
  pub client_certificate_ref: Option<ObjectRef>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Frontend {
  pub default: FrontendTls,
  pub per_port: Vec<PortTls>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PortTls {
  pub port: u16,
  pub tls: FrontendTls,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct FrontendTls {
  pub validation: Option<FrontendValidation>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FrontendValidation {
  pub ca_certificate_refs: Vec<ObjectRef>,
  pub mode: Option<String>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "ListenerSet",
  namespaced,
  status = "ListenerSetStatus",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct ListenerSetSpec {
  pub parent_ref: ObjectRef,
  pub listeners: Vec<Listener>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ListenerSetStatus {
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub conditions: Vec<Condition>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub listeners: Vec<ListenerStatus>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "ReferenceGrant",
  namespaced,
  schema = "disabled",
  derive = "Default"
)]
#[serde(default)]
pub struct ReferenceGrantSpec {
  pub from: Vec<GrantFrom>,
  pub to: Vec<GrantTo>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct GrantFrom {
  #[serde(default)]
  pub group: String,
  pub kind: String,
  pub namespace: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct GrantTo {
  #[serde(default)]
  pub group: String,
  pub kind: String,
  pub name: Option<String>,
}

#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "gateway.networking.k8s.io",
  version = "v1",
  kind = "BackendTLSPolicy",
  plural = "backendtlspolicies",
  namespaced,
  status = "PolicyStatus",
  root = "BackendTlsPolicy",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct BackendTlsPolicySpec {
  pub target_refs: Vec<ObjectRef>,
  pub validation: BackendValidation,
  pub options: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BackendValidation {
  pub ca_certificate_refs: Vec<ObjectRef>,
  #[serde(rename = "wellKnownCACertificates")]
  pub well_known: Option<String>,
  pub hostname: String,
  pub subject_alt_names: Vec<SubjectAltName>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SubjectAltName {
  #[serde(rename = "type")]
  pub kind: String,
  pub hostname: Option<String>,
  pub uri: Option<String>,
}

/// The status of a policy: one entry for each gateway that it changes. Those of other controllers
/// are kept as they are.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PolicyStatus {
  pub ancestors: Vec<Value>,
}
