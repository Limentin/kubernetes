use std::collections::{BTreeMap, BTreeSet};

use limentin_kube_api::HeaderModifier;
use serde_json::{Value, json};

use crate::status::Problem;
use crate::text::plain;

/// These belong to one connection or to the length of a body, and a gateway takes no rule for them.
const NOT_FOR_RULES: [&str; 9] = [
  "connection",
  "content-length",
  "keep-alive",
  "proxy-connection",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "http2-settings",
];

/// What several filters, one after the other, make of the headers. The gateway removes first, then
/// sets, then adds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Headers {
  remove: BTreeSet<String>,
  set: BTreeMap<String, String>,
  add: BTreeMap<String, String>,
}

impl Headers {
  pub fn set(&mut self, name: &str, value: String) {
    let name = name.to_ascii_lowercase();
    self.add.remove(&name);
    self.remove.remove(&name);
    self.set.insert(name, value);
  }

  pub fn apply(&mut self, change: &HeaderModifier) {
    for header in &change.set {
      self.set(&header.name, plain(&header.value));
    }
    for header in &change.add {
      let value = plain(&header.value);
      self
        .add
        .entry(header.name.to_ascii_lowercase())
        .and_modify(|all| {
          all.push_str(", ");
          all.push_str(&value);
        })
        .or_insert(value);
    }
    for name in &change.remove {
      let name = name.to_ascii_lowercase();
      self.set.remove(&name);
      self.add.remove(&name);
      self.remove.insert(name);
    }
  }

  /// `None` when there is nothing to do.
  pub fn into_config(self) -> Option<Value> {
    if self == Self::default() {
      return None;
    }
    Some(json!({ "remove": self.remove, "set": self.set, "add": self.add }))
  }
}

/// Whether the gateway takes all of it.
pub(crate) fn check(change: &HeaderModifier) -> Result<(), Problem> {
  let names = change.set.iter().chain(&change.add).map(|one| &one.name);
  for name in names.chain(&change.remove) {
    let is_token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    let lower = name.to_ascii_lowercase();
    if name.is_empty() || !name.bytes().all(is_token) {
      let text = format!("{name:?} can't be the name of a header");
      return Err(Problem::new("UnsupportedValue", text));
    }
    if NOT_FOR_RULES.contains(&lower.as_str()) {
      let text = format!("the header {name} belongs to the connection, no route can change it");
      return Err(Problem::new("UnsupportedValue", text));
    }
  }
  for header in change.set.iter().chain(&change.add) {
    if header
      .value
      .bytes()
      .any(|b| (b < b' ' && b != b'\t') || b == 127)
    {
      let text = format!("the value of the header {} is not valid", header.name);
      return Err(Problem::new("UnsupportedValue", text));
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use limentin_kube_api::Header;

  use super::*;

  fn change(set: &[(&str, &str)], add: &[(&str, &str)], remove: &[&str]) -> HeaderModifier {
    let headers = |all: &[(&str, &str)]| {
      let header = |&(name, value): &(&str, &str)| Header {
        name: name.to_owned(),
        value: value.to_owned(),
      };
      all.iter().map(header).collect()
    };
    HeaderModifier {
      set: headers(set),
      add: headers(add),
      remove: remove.iter().map(|&name| name.to_owned()).collect(),
    }
  }

  #[test]
  fn a_later_filter_wins() {
    let mut headers = Headers::default();
    headers.apply(&change(&[("A", "1"), ("b", "$2")], &[("c", "3")], &["d"]));
    headers.apply(&change(&[("d", "4")], &[("C", "5"), ("a", "6")], &["b"]));
    let expected = json!({
      "remove": ["b"],
      "set": { "a": "1", "d": "4" },
      "add": { "c": "3, 5", "a": "6" },
    });
    assert_eq!(headers.into_config(), Some(expected));
    assert_eq!(Headers::default().into_config(), None);
  }

  #[test]
  fn what_the_gateway_would_refuse_is_found_before() {
    assert!(check(&change(&[("a", "b")], &[], &[])).is_ok());
    assert!(check(&change(&[("Connection", "b")], &[], &[])).is_err());
    assert!(check(&change(&[("a", "b\nc: d")], &[], &[])).is_err());
    assert!(check(&change(&[], &[], &["a b"])).is_err());
  }
}
