use std::io::Write as _;

/// One line on the error output. If nobody reads it, there is nobody to tell.
pub(crate) fn log(text: &str) {
  let _ = writeln!(std::io::stderr(), "{text}");
}
