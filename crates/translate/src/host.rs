//! Hostnames such as `a.example.com` and `*.example.com`. `None` is every host. A `*` stands for
//! any number of labels, but at least one.

/// Whether the gateway takes this as a host. Names in a certificate can be anything, and one that it
/// doesn't take would refuse the whole config.
#[must_use]
pub(crate) fn is_host(text: &str) -> bool {
  let is_fine = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
  let mut labels = text.strip_prefix("*.").unwrap_or(text).split('.');
  labels.all(|label| !label.is_empty() && label.bytes().all(is_fine))
}

/// Whether every host of `inner` belongs to `outer` too.
#[must_use]
pub(crate) fn covers(outer: Option<&str>, inner: Option<&str>) -> bool {
  match (outer, inner) {
    (None, _) => true,
    (Some(_), None) => false,
    (Some(outer), Some(inner)) => {
      outer == inner
        || outer.strip_prefix('*').is_some_and(|end| {
          inner.trim_start_matches('*').len() > end.len() && inner.ends_with(end)
        })
    }
  }
}

/// More for a closer match: an exact host wins over every `*`, and a longer `*` over a shorter one.
#[must_use]
pub(crate) fn precision(host: Option<&str>) -> usize {
  match host {
    None => 0,
    Some(host) if host.starts_with('*') => host.len(),
    Some(_) => usize::MAX,
  }
}

/// The hosts that a listener and a route have in common. Empty when there are none.
#[must_use]
pub(crate) fn shared(listener: Option<&str>, route: &[String]) -> Vec<Option<String>> {
  if route.is_empty() {
    return vec![listener.map(str::to_owned)];
  }
  let mut hosts = Vec::new();
  for host in route.iter().map(|host| host.to_ascii_lowercase()) {
    let host = if covers(listener, Some(&host)) {
      Some(host)
    } else if covers(Some(&host), listener) {
      listener.map(str::to_owned)
    } else {
      continue;
    };
    if !hosts.contains(&host) {
      hosts.push(host);
    }
  }
  hosts
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_star_covers_everything_below_but_not_the_host_itself() {
    let star = Some("*.b.c");
    for (inner, fits) in [
      (Some("a.b.c"), true),
      (Some("x.a.b.c"), true),
      (Some("*.a.b.c"), true),
      (Some("*.b.c"), true),
      (Some("b.c"), false),
      (Some("*.c"), false),
      (Some("ab.c"), false),
      (None, false),
    ] {
      assert_eq!(covers(star, inner), fits, "{inner:?}");
      assert!(covers(None, inner));
    }
    assert!(!covers(Some("a.b.c"), star));
  }

  #[test]
  fn listeners_and_routes_share_the_narrower_host() {
    let shared = |listener, route: &[&str]| {
      let route: Vec<String> = route.iter().map(|&host| host.to_owned()).collect();
      super::shared(listener, &route)
    };
    let some = |host: &str| Some(host.to_owned());
    assert_eq!(shared(None, &[]), [None]);
    assert_eq!(shared(Some("a.b"), &[]), [some("a.b")]);
    assert_eq!(shared(Some("*.b"), &["A.b", "b", "x.c"]), [some("a.b")]);
    assert_eq!(shared(Some("a.b"), &["*.b", "a.b"]), [some("a.b")]);
    assert_eq!(shared(Some("*.a.b"), &["*.b"]), [some("*.a.b")]);
    assert!(shared(Some("a.b"), &["c.b"]).is_empty());
  }
}
