use jiff::Timestamp;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use limentin_kube_api::{CONTROLLER, GatewayStatus, ListenerSetStatus, ObjectRef};
use serde_json::{Value, json};

use crate::Key;

/// Why something doesn't work, in the word of the API and in a sentence for people.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Problem {
  pub reason: &'static str,
  pub message: String,
}

impl Problem {
  pub fn new(reason: &'static str, message: impl Into<String>) -> Self {
    Self {
      reason,
      message: message.into(),
    }
  }
}

/// A new status for an object. The times in it are only set when it is written, because that
/// depends on what is there.
#[derive(Clone, Debug)]
pub enum StatusChange {
  Class {
    name: String,
    conditions: Vec<Condition>,
    features: Vec<&'static str>,
  },
  Gateway {
    key: Key,
    status: Box<GatewayStatus>,
  },
  ListenerSet {
    key: Key,
    status: ListenerSetStatus,
  },
  /// Our entries among the `parents` of a route.
  Route {
    kind: &'static str,
    key: Key,
    parents: Vec<Value>,
  },
  /// Our entries among the `ancestors` of a policy.
  Policy {
    kind: &'static str,
    key: Key,
    ancestors: Vec<Value>,
  },
}

pub(crate) fn condition(
  kind: &str,
  result: &Result<(), Problem>,
  good: &str,
  generation: Option<i64>,
) -> Condition {
  let (is_good, reason, message) = match result {
    Ok(()) => (true, good, ""),
    Err(problem) => (false, problem.reason, problem.message.as_str()),
  };
  stated(kind, is_good, reason, message, generation)
}

pub(crate) fn stated(
  kind: &str,
  status: bool,
  reason: &str,
  message: &str,
  generation: Option<i64>,
) -> Condition {
  Condition {
    type_: kind.to_owned(),
    status: if status { "True" } else { "False" }.to_owned(),
    reason: reason.to_owned(),
    // The API refuses longer ones.
    message: message.chars().take(1000).collect(),
    observed_generation: generation,
    last_transition_time: Time(Timestamp::UNIX_EPOCH),
  }
}

/// One entry of a route's `parents`.
pub(crate) fn parent(parent: &ObjectRef, conditions: &[Condition]) -> Value {
  json!({ "parentRef": parent, "controllerName": CONTROLLER, "conditions": conditions })
}

/// One entry of a policy's `ancestors`.
pub(crate) fn ancestor(gateway: &Key, conditions: &[Condition]) -> Value {
  let gateway = ObjectRef {
    group: Some(limentin_kube_api::GROUP.to_owned()),
    kind: Some("Gateway".to_owned()),
    namespace: Some(gateway.0.clone()),
    name: gateway.1.clone(),
    ..ObjectRef::default()
  };
  json!({ "ancestorRef": gateway, "controllerName": CONTROLLER, "conditions": conditions })
}
