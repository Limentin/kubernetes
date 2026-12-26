//! The part of the Gateway API Inference Extension that a gateway needs.

use std::collections::BTreeMap;

use kube::CustomResource;
use serde::{Deserialize, Serialize};

use crate::RouteStatus;

/// The group of the Inference Extension.
pub const INFERENCE_GROUP: &str = "inference.networking.k8s.io";

/// Pods that answer for the same models.
#[derive(CustomResource, Clone, Debug, Default, Deserialize, Serialize)]
#[kube(
  group = "inference.networking.k8s.io",
  version = "v1",
  kind = "InferencePool",
  plural = "inferencepools",
  namespaced,
  status = "RouteStatus",
  schema = "disabled",
  derive = "Default"
)]
#[serde(default, rename_all = "camelCase")]
pub struct InferencePoolSpec {
  pub selector: PodSelector,
  /// Each port of a pod is a server of its own.
  pub target_ports: Vec<TargetPort>,
  pub app_protocol: Option<String>,
  pub endpoint_picker_ref: Option<PickerRef>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PodSelector {
  pub match_labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct TargetPort {
  pub number: u16,
}

/// The program that chooses a pod for each request.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PickerRef {
  pub group: Option<String>,
  pub kind: Option<String>,
  pub name: String,
  pub port: Option<TargetPort>,
  /// `FailOpen` or `FailClose`.
  pub failure_mode: Option<String>,
}
