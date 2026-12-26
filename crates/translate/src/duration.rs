//! Times as the Gateway API writes them (GEP-2257), such as `1h30m` or `500ms`.

const LONGEST: u64 = u32::MAX as u64;

/// `None` for something else.
#[must_use]
pub(crate) fn milliseconds(text: &str) -> Option<u32> {
  let mut sum: u64 = 0;
  let mut rest = text;
  if rest.is_empty() {
    return None;
  }
  while !rest.is_empty() {
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    let (number, after) = rest.split_at(end);
    let number: u64 = number.parse().ok()?;
    let (unit, after) = if let Some(after) = after.strip_prefix("ms") {
      (1, after)
    } else if let Some(after) = after.strip_prefix('s') {
      (1000, after)
    } else if let Some(after) = after.strip_prefix('m') {
      (60_000, after)
    } else {
      (3_600_000, after.strip_prefix('h')?)
    };
    sum = sum.saturating_add(number.saturating_mul(unit));
    rest = after;
  }
  u32::try_from(sum.min(LONGEST)).ok()
}

#[cfg(test)]
mod tests {

  #[test]
  fn reads_what_the_gateway_api_writes() {
    for (text, milliseconds) in [
      ("0s", Some(0)),
      ("500ms", Some(500)),
      ("1h2m3s4ms", Some(3_723_004)),
      ("99999h", Some(u32::MAX)),
      ("", None),
      ("5", None),
      ("s", None),
      ("1.5s", None),
      ("5d", None),
    ] {
      assert_eq!(super::milliseconds(text), milliseconds, "{text}");
    }
  }
}
