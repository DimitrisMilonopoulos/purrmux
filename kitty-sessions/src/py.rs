//! The handful of Python semantics the scripts lean on when they read `ls`.
//!
//! The Python reads kitty's JSON defensively, an `isinstance` at every level,
//! and leans on truthiness and `str()` for the leaves. These helpers reproduce
//! exactly those rules on a `serde_json::Value`, so a field kitty sends in an
//! unexpected shape is handled the way the Python handles it.

use serde_json::{Map, Value};

/// Python's `bool(value)`.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python's `str(value)` for the leaves kitty sends: strings, ints, bools.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `a or b or c`: the first truthy value, else the last one.
pub fn or_chain<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    for value in values {
        if truthy(*value) {
            return *value;
        }
    }
    values.last().copied().flatten()
}

/// agents.py's `clean_text`: `str(value or "")`, tabs and newlines to spaces,
/// stripped.
pub fn clean_text(value: Option<&Value>) -> String {
    if !truthy(value) {
        return String::new();
    }
    py_str(value.unwrap_or(&Value::Null))
        .replace(['\t', '\n'], " ")
        .trim()
        .to_string()
}

/// `isinstance(value, int)`, which is what every id check in the scripts is.
/// (Python's bool is an int too; kitty never sends one for an id.)
pub fn as_int(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_i64)
}

pub fn as_object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

pub fn as_array(value: Option<&Value>) -> Option<&Vec<Value>> {
    value.and_then(Value::as_array)
}

/// `obj.get(key) or []` iterated, keeping only dicts: the loop shape most of
/// the scripts use to walk the `ls` tree.
pub fn dicts<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = &'a Map<String, Value>> {
    as_array(obj.get(key))
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

/// The top of an `ls` tree: OS windows, keeping only dicts.
pub fn os_windows(state: &Value) -> impl Iterator<Item = &Map<String, Value>> {
    state
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

/// Python's `str.strip()` whitespace set is wider than ASCII, but Rust's
/// `trim` covers the same Unicode White_Space characters, which is close
/// enough for titles and paths.
pub fn strip(s: &str) -> &str {
    s.trim()
}

/// `text[:n]` in characters.
pub fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `len(text)` in code points.
pub fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// `f"{text:<width}"`: left-aligned, padded with spaces, never truncated.
pub fn ljust(s: &str, width: usize) -> String {
    let len = char_len(s);
    if len >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - len))
    }
}

/// `f"{text:>width}"`.
pub fn rjust(s: &str, width: usize) -> String {
    let len = char_len(s);
    if len >= width {
        s.to_string()
    } else {
        format!("{}{s}", " ".repeat(width - len))
    }
}

/// `str.splitlines()` for the cases that matter here: `\n`, `\r\n` and `\r`,
/// with no empty final element after a trailing break.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' | b'\x0b' | b'\x0c' | b'\x1c' | b'\x1d' | b'\x1e' => {
                lines.push(&s[start..i]);
                i += 1;
                start = i;
            }
            b'\r' => {
                lines.push(&s[start..i]);
                i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
                start = i;
            }
            _ => {
                // U+0085, U+2028, U+2029 also break lines in Python.
                let rest = &s[i..];
                let ch = rest.chars().next().unwrap_or('\0');
                if matches!(ch, '\u{85}' | '\u{2028}' | '\u{2029}') {
                    lines.push(&s[start..i]);
                    i += ch.len_utf8();
                    start = i;
                } else {
                    i += ch.len_utf8().max(1);
                }
            }
        }
    }
    if start < bytes.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// `str.isdigit()` for the env vars the scripts check with it.
pub fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clean_text_matches_python() {
        assert_eq!(clean_text(Some(&json!(" a\tb\nc "))), "a b c");
        assert_eq!(clean_text(Some(&json!(0))), "");
        assert_eq!(clean_text(Some(&json!(12))), "12");
        assert_eq!(clean_text(None), "");
    }

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(splitlines("a\nb\n"), vec!["a", "b"]);
        assert_eq!(splitlines("a\r\nb"), vec!["a", "b"]);
        assert_eq!(splitlines("\n\n"), vec!["", ""]);
        assert_eq!(splitlines(""), Vec::<&str>::new());
    }

    #[test]
    fn padding() {
        assert_eq!(ljust("ab", 4), "ab  ");
        assert_eq!(rjust("ab", 4), "  ab");
        assert_eq!(ljust("abcdef", 4), "abcdef");
    }
}
