//! Puts new statuses next to what others wrote, and finds out whether anything changed.

use jiff::Timestamp;
use limentin_kube_api::CONTROLLER;
use serde_json::{Map, Value, json};

/// The conditions that are ours. Other controllers may add their own to the same object.
const OURS: [&str; 7] = [
  "Accepted",
  "Programmed",
  "ResolvedRefs",
  "Conflicted",
  "OverlappingTLSConfig",
  "InsecureFrontendValidationMode",
  "PartiallyInvalid",
];

/// The new conditions, with the time since when each says the same.
fn conditions(old: Option<&Value>, new: &Value, now: &str) -> Value {
  let old = old.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
  let same = |one: &&Value, other: &Value, field: &str| one.get(field) == other.get(field);
  let mut all: Vec<Value> = Vec::new();
  for condition in new.as_array().into_iter().flatten() {
    let before = old.iter().find(|one| same(one, condition, "type"));
    let since = before
      .filter(|before| same(before, condition, "status"))
      .and_then(|before| before.get("lastTransitionTime").cloned());
    let mut condition = condition.clone();
    if let Some(condition) = condition.as_object_mut() {
      let time = since.unwrap_or_else(|| json!(now));
      condition.insert("lastTransitionTime".to_owned(), time);
    }
    all.push(condition);
  }
  let foreign = old.iter().filter(|one| {
    let kind = one.get("type").and_then(Value::as_str).unwrap_or_default();
    !OURS.contains(&kind)
  });
  all.extend(foreign.cloned());
  Value::Array(all)
}

/// Everything in `new` with the times of `old`. `listeners` are told apart by their names.
fn with_times(old: &Value, new: Value, now: &str) -> Value {
  let Value::Object(mut new) = new else {
    return new;
  };
  if let Some(fresh) = new.get("conditions") {
    let fresh = conditions(old.get("conditions"), fresh, now);
    new.insert("conditions".to_owned(), fresh);
  }
  if let Some(Value::Array(listeners)) = new.get("listeners") {
    let before = old.get("listeners").and_then(Value::as_array);
    let listeners = listeners.iter().map(|listener| {
      let mut before = before.into_iter().flatten();
      let before = before.find(|one| one.get("name") == listener.get("name"));
      with_times(before.unwrap_or(&Value::Null), listener.clone(), now)
    });
    let listeners = listeners.collect();
    new.insert("listeners".to_owned(), listeners);
  }
  Value::Object(new)
}

/// The status of an object that belongs to this controller alone. `None` when it is there already.
pub(crate) fn whole(old: &Value, new: Value) -> Option<Value> {
  let now = Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
  let new = with_times(old, new, &now);
  (new != *old).then_some(new)
}

/// The status of an object that several controllers write to: a list `field` with one entry for
/// each of `reference`. `None` when it is there already.
pub(crate) fn shared(old: &Value, field: &str, reference: &str, ours: &[Value]) -> Option<Value> {
  let now = Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
  let before = old
    .get(field)
    .and_then(Value::as_array)
    .map_or(&[][..], Vec::as_slice);
  let is_ours =
    |entry: &&Value| entry.get("controllerName").and_then(Value::as_str) == Some(CONTROLLER);
  let mut all: Vec<Value> = before
    .iter()
    .filter(|entry| !is_ours(entry))
    .cloned()
    .collect();
  for entry in ours {
    let same = |one: &&Value| one.get(reference) == entry.get(reference);
    let old = before.iter().filter(is_ours).find(same);
    all.push(with_times(old.unwrap_or(&Value::Null), entry.clone(), &now));
  }
  if all == before {
    return None;
  }
  let mut status = Map::new();
  status.insert(field.to_owned(), Value::Array(all));
  Some(Value::Object(status))
}

#[cfg(test)]
mod tests {
  use super::*;

  const BEFORE: &str = "2020-01-01T00:00:00Z";

  fn condition(kind: &str, status: &str, time: &str) -> Value {
    json!({ "type": kind, "status": status, "lastTransitionTime": time })
  }

  #[test]
  fn a_time_only_changes_with_the_answer() {
    let old = json!({ "conditions": [
      condition("Accepted", "True", BEFORE),
      condition("Programmed", "False", BEFORE),
      condition("SomebodyElses", "True", BEFORE),
    ]});
    let new = |programmed| {
      json!({ "conditions": [
        condition("Accepted", "True", "1970-01-01T00:00:00Z"),
        condition("Programmed", programmed, "1970-01-01T00:00:00Z"),
      ]})
    };
    assert_eq!(whole(&old, new("False")), None);
    let status = whole(&old, new("True")).expect("a change");
    let times: Vec<&Value> = status["conditions"]
      .as_array()
      .expect("a list")
      .iter()
      .map(|one| &one["lastTransitionTime"])
      .collect();
    assert_eq!(times[0], BEFORE);
    assert_ne!(times[1], BEFORE);
    assert_eq!(times[2], BEFORE, "what others wrote stays");
  }

  #[test]
  fn entries_of_other_controllers_stay() {
    let entry = |controller: &str, parent: &str| {
      json!({
        "parentRef": { "name": parent },
        "controllerName": controller,
        "conditions": [condition("Accepted", "True", BEFORE)],
      })
    };
    let old = json!({ "parents": [entry("else/where", "a"), entry(CONTROLLER, "b")] });
    let merge = |ours: &[Value]| shared(&old, "parents", "parentRef", ours);
    assert_eq!(merge(&[entry(CONTROLLER, "b")]), None);
    let without = merge(&[]).expect("a change");
    assert_eq!(without, json!({ "parents": [entry("else/where", "a")] }));
    let more = merge(&[entry(CONTROLLER, "b"), entry(CONTROLLER, "c")]).expect("a change");
    assert_eq!(more["parents"].as_array().expect("a list").len(), 3);
  }
}
