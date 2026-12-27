//! Values that others wrote, made safe for the conditions and texts of a config.

use regex::RegexBuilder;

use crate::status::Problem;

/// As large as the gateway takes them.
const LARGEST_REGEX: usize = 1 << 20;

/// A text between quotes. `\'` stands for the quote, and every other `\` for itself. So a text
/// must not end with one, and the callers see to that.
fn quoted(text: &str) -> String {
  format!("'{}'", text.replace('\'', "\\'"))
}

/// The condition that a value is exactly this text.
pub(crate) fn equals(field: &str, text: &str) -> String {
  if text.ends_with('\\') {
    return format!(
      "{field} ~ {}",
      quoted(&format!("^{}$", regex::escape(text)))
    );
  }
  format!("{field} == {}", quoted(text))
}

/// The condition that a whole value fits a regular expression.
pub(crate) fn fits(field: &str, expression: &str) -> Result<String, Problem> {
  let whole = format!("^(?:{expression})$");
  // Alone too: `a)|(.*` closes the group and opens another, so only alone it is wrong.
  for text in [expression, &whole] {
    RegexBuilder::new(text)
      .size_limit(LARGEST_REGEX)
      .build()
      .map_err(|error| Problem::new("UnsupportedValue", format!("{expression:?}: {error}")))?;
  }
  Ok(format!("{field} ~ {}", quoted(&whole)))
}

/// Text in a template, where `$` begins a value.
pub(crate) fn plain(text: &str) -> String {
  text.replace('$', "$$")
}

/// The name of a header or of a value in the query, as a part of a condition.
pub(crate) fn field(kind: &str, name: &str) -> Result<String, Problem> {
  let is_fine = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
  if name.is_empty() || !name.chars().all(is_fine) {
    let text = format!("the {kind} name {name:?} has letters that the gateway can't compare");
    return Err(Problem::new("UnsupportedValue", text));
  }
  Ok(format!("{kind}.{name}"))
}

/// Whether a new path, which can bring its own query, can stand in a request and in a header.
pub(crate) fn check_new_path(text: &str) -> Result<(), Problem> {
  let (path_of, query) = text.split_once('?').unwrap_or((text, ""));
  if !query.bytes().all(|b| b.is_ascii_graphic() && b != b'#') {
    let text = format!("{text:?} has something in its query that has to be encoded");
    return Err(Problem::new("UnsupportedValue", text));
  }
  path(path_of).map(drop)
}

/// A path as the gateway compares it: only those letters encoded that need it.
pub(crate) fn path(text: &str) -> Result<String, Problem> {
  let wrong = || Problem::new("UnsupportedValue", format!("{text:?} is not a path"));
  let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b);
  let mut clean = String::new();
  let mut pieces = text.split('%');
  clean.push_str(pieces.next().unwrap_or_default());
  for piece in pieces {
    let code = piece.get(..2).ok_or_else(wrong)?;
    // `from_str_radix` would take `+5` too.
    if !code.bytes().all(|b| b.is_ascii_hexdigit()) {
      return Err(wrong());
    }
    let byte = u8::from_str_radix(code, 16).map_err(|_| wrong())?;
    if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
      clean.push(char::from(byte));
    } else {
      clean.push('%');
      clean.push_str(&code.to_ascii_uppercase());
    }
    clean.push_str(piece.get(2..).unwrap_or_default());
  }
  let climbs = clean
    .split('/')
    .any(|segment| segment == "." || segment == "..");
  let bytes_fine = clean.bytes().all(|b| is_plain(b) || b == b'%');
  if !clean.starts_with('/') || clean.contains("//") || climbs || !bytes_fine {
    return Err(wrong());
  }
  if clean.contains("%00") {
    return Err(wrong());
  }
  Ok(clean)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn nobody_gets_out_of_the_quotes() {
    assert_eq!(equals("host", "a'b"), r"host == 'a\'b'");
    assert_eq!(equals("host", r"a\' || true"), r"host == 'a\\' || true'");
    assert_eq!(equals("host", r"a\"), r"host ~ '^a\\$'");
    assert_eq!(fits("path", "a'"), Ok(r"path ~ '^(?:a\')$'".to_owned()));
    // Closing the group early would let the rest match anything.
    assert!(fits("path", "a)|(.*").is_err());
    assert!(field("header", "a == 'b' || path").is_err());
    assert_eq!(plain("${path}"), "$${path}");
  }

  #[test]
  fn paths_get_the_form_that_the_gateway_compares() {
    assert!(check_new_path("/a?b=c%20d&e").is_ok());
    for wrong in ["/a?b c", "/a?b\r\nx: y", "/a?é", "/a?b#c", "?a"] {
      assert!(check_new_path(wrong).is_err(), "{wrong}");
    }
    assert_eq!(path("/%61%2fb%20"), Ok("/a%2Fb%20".to_owned()));
    for wrong in [
      "", "a", "//a", "/a/../b", "/%2", "/%zz", "/%+5", "/a?b", "/%00", "/%2e%2e/",
    ] {
      assert!(path(wrong).is_err(), "{wrong}");
    }
  }
}
