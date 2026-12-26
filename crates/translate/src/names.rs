//! The names of the objects that belong to a gateway.

use crate::files::hash;

const LONGEST: usize = 63;

/// The name of nearly everything that belongs to a gateway.
pub fn name_of(gateway: &str) -> String {
  with_end(gateway, "-limentin")
}

/// The service by which its copies find each other.
pub fn peers_of(gateway: &str) -> String {
  with_end(gateway, "-limentin-peers")
}

/// A gateway can have a longer name than a service may have.
fn with_end(gateway: &str, end: &str) -> String {
  // The name of a service begins with a letter and has no dots.
  let is_name = !gateway.contains('.') && gateway.starts_with(|c: char| c.is_ascii_lowercase());
  if gateway.len() + end.len() <= LONGEST && is_name {
    return format!("{gateway}{end}");
  }
  let start: String = gateway.chars().take(35).collect();
  let start = start.replace('.', "-");
  let hash = short_hash(gateway);
  format!("g-{}-{hash}{end}", start.trim_end_matches('-'))
}

pub fn short_hash(text: &str) -> String {
  hash(text.as_bytes()).chars().take(10).collect()
}
