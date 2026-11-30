//! A JSON writer that prints what Python's `json.dumps` prints: `", "` and
//! `": "` as separators, and an optional `ensure_ascii`. The committed
//! vector files came from `json.dumps`, so output in the same format makes a
//! line-by-line comparison with them meaningful.

#[derive(Clone)]
pub enum J {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<J>),
    /// Keys in insertion order. Use `J::sorted_obj` for `sort_keys=True`.
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn s(v: &str) -> J {
        J::Str(v.to_string())
    }

    pub fn opt(v: Option<&str>) -> J {
        v.map_or(J::Null, J::s)
    }

    /// An object whose keys are sorted by code point (`sort_keys=True`).
    pub fn sorted_obj(mut pairs: Vec<(String, J)>) -> J {
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        J::Obj(pairs)
    }

    pub fn dumps(&self, ensure_ascii: bool) -> String {
        let mut out = String::new();
        self.write(&mut out, ensure_ascii);
        out
    }

    fn write(&self, out: &mut String, ensure_ascii: bool) {
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Int(n) => out.push_str(&n.to_string()),
            J::Str(s) => write_str(out, s, ensure_ascii),
            J::Arr(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    v.write(out, ensure_ascii);
                }
                out.push(']');
            }
            J::Obj(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_str(out, k, ensure_ascii);
                    out.push_str(": ");
                    v.write(out, ensure_ascii);
                }
                out.push('}');
            }
        }
    }
}

fn write_str(out: &mut String, s: &str, ensure_ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            // DEL is the one ASCII character that Python leaves alone.
            c if (c as u32) <= 0x7f => out.push(c),
            c if !ensure_ascii => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", unit));
                }
            }
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_python_json_dumps() {
        let v = J::Arr(vec![
            J::s("a\"b\\c\n\u{1}"),
            J::Int(3),
            J::Null,
            J::Obj(vec![("k".into(), J::Bool(true))]),
        ]);
        assert_eq!(
            v.dumps(true),
            r#"["a\"b\\c\n\u0001", 3, null, {"k": true}]"#
        );
        // `ensure_ascii` escapes non-BMP characters as surrogate pairs.
        assert_eq!(J::s("é😀").dumps(true), "\"\\u00e9\\ud83d\\ude00\"");
        assert_eq!(J::s("é😀").dumps(false), "\"é😀\"");
    }
}
