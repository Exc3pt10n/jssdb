//! Texts with measured times start with a header and a line that names the
//! environment they were made in: everything besides the query and the backend that
//! times depend on. In another environment they are not used.

use jssdb_types::{Error, Result};

/// The environment has a line of its own.
fn one_line(s: &str) -> String {
    s.replace(char::is_control, " ")
}

pub(crate) fn begin(header: &str, environment: &str) -> String {
    format!("{header}\n{}\n", one_line(environment))
}

/// The lines after the first two, or the other environment that the text names. Fails
/// if the header is wrong.
pub(crate) fn body<'a>(
    input: &'a [u8],
    header: &str,
    environment: &str,
) -> Result<std::result::Result<impl Iterator<Item = &'a [u8]> + use<'a>, String>> {
    let mut lines = input.split(|b| *b == b'\n');
    if lines.next() != Some(header.as_bytes()) {
        return Err(Error::Parse(format!("the text must start with '{header}'")));
    }
    let named = String::from_utf8_lossy(lines.next().unwrap_or_default());
    if named != one_line(environment) {
        return Ok(Err(one_line(&named)));
    }
    Ok(Ok(lines.filter(|l| !l.is_empty())))
}
