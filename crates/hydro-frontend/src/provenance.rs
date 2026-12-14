//! Static provenance for composable `run` calls (`docs/HYDRO_SEMANTICS.md`, HS3).
//!
//! The origin of every composable call is resolved through the registry at
//! compile time and written to `.hydro/graphs/provenance.json`. The original
//! source files are never rewritten: an annotated view is rendered on demand
//! by [`annotate`].
//!
//! The format is deliberately flat and stable so Tea, IDEs and scripts can
//! consume it without depending on Hydro's Rust types:
//!
//! ```json
//! {
//!   "version": 1,
//!   "calls": [
//!     {"id": "executors/main.py:4:1:auth.login", "kind": "composable",
//!      "address": "auth.login", "caller_file": "executors/main.py",
//!      "caller_line": 4, "caller_col": 1, "caller_end_line": 4,
//!      "caller_end_col": 20, "callee_file": "composables/auth.py",
//!      "callee_line": 1, "callee_col": 1, "callee_end_line": 2,
//!      "callee_end_col": 30}
//!   ]
//! }
//! ```
//!
//! `caller_*` and `callee_*` are 1-based and `*_end_col` is exclusive, exactly
//! like diagnostics. Files are project-relative with `/` separators whenever
//! they live below the project root.

use std::fs;
use std::io;
use std::path::Path;

/// One statically resolved `run` call.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProvenanceCall {
    /// Stable call-site id shared with the runtime execution graph.
    pub id: String,
    /// `composable` for a registry call, `local` for `run name():`.
    pub kind: String,
    /// Composable address, or the file-local name for `kind = "local"`.
    pub address: String,
    pub caller_file: String,
    pub caller_line: u32,
    pub caller_col: u32,
    pub caller_end_line: u32,
    pub caller_end_col: u32,
    pub callee_file: String,
    pub callee_line: u32,
    pub callee_col: u32,
    pub callee_end_line: u32,
    pub callee_end_col: u32,
}

/// Byte offset plus source used to render a stable call-site id.
pub fn call_id(file: &str, line: u32, col: u32, address: &str) -> String {
    format!("{file}:{line}:{col}:{address}")
}

/// Serializes the calls as deterministic JSON (sorted by caller position).
pub fn to_json(calls: &[ProvenanceCall]) -> String {
    let mut sorted = calls.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut out = String::from("{\n  \"version\": 1,\n  \"calls\": [\n");
    for (index, call) in sorted.iter().enumerate() {
        out.push_str(&format!(
            "    {{\"id\": \"{}\", \"kind\": \"{}\", \"address\": \"{}\", \
             \"caller_file\": \"{}\", \"caller_line\": {}, \"caller_col\": {}, \
             \"caller_end_line\": {}, \"caller_end_col\": {}, \
             \"callee_file\": \"{}\", \"callee_line\": {}, \"callee_col\": {}, \
             \"callee_end_line\": {}, \"callee_end_col\": {}}}{}\n",
            json_escape(&call.id),
            json_escape(&call.kind),
            json_escape(&call.address),
            json_escape(&call.caller_file),
            call.caller_line,
            call.caller_col,
            call.caller_end_line,
            call.caller_end_col,
            json_escape(&call.callee_file),
            call.callee_line,
            call.callee_col,
            call.callee_end_line,
            call.callee_end_col,
            if index + 1 == sorted.len() { "" } else { "," }
        ));
    }
    out.push_str("  ]\n}\n");
    out
}

/// Writes `.hydro/graphs/provenance.json` below `root`.
pub fn write(root: &Path, calls: &[ProvenanceCall]) -> io::Result<()> {
    let directory = root.join(".hydro").join("graphs");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("provenance.json"), to_json(calls))
}

/// Reads a provenance document written by [`write`].
pub fn read(path: &Path) -> io::Result<Vec<ProvenanceCall>> {
    let source = fs::read_to_string(path)?;
    parse_json(&source).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a valid provenance document", path.display()),
        )
    })
}

/// Renders a copy of `source` with `# SOURCE: <file>` above every call.
///
/// The original file is not touched; this is the on-demand annotated view.
/// Comments follow the call's indentation. Calls on the same line are emitted
/// in deterministic (id) order and duplicate comments are collapsed.
pub fn annotate(source: &str, file: &str, calls: &[ProvenanceCall]) -> String {
    let mut by_line: std::collections::BTreeMap<u32, Vec<&ProvenanceCall>> =
        std::collections::BTreeMap::new();
    for call in calls.iter().filter(|call| call.caller_file == file) {
        by_line.entry(call.caller_line).or_default().push(call);
    }
    for entries in by_line.values_mut() {
        entries.sort_by(|left, right| left.id.cmp(&right.id));
    }

    let mut out = String::with_capacity(source.len() + by_line.len() * 32);
    for (index, line) in source.split_inclusive('\n').enumerate() {
        let line_number = index as u32 + 1;
        if let Some(entries) = by_line.get(&line_number) {
            let mut last_source: Option<&str> = None;
            for call in entries {
                if last_source == Some(call.callee_file.as_str()) {
                    continue;
                }
                let indent = " ".repeat(call.caller_col.saturating_sub(1) as usize);
                out.push_str(&indent);
                out.push_str("# SOURCE: ");
                out.push_str(&call.callee_file);
                out.push('\n');
                last_source = Some(call.callee_file.as_str());
            }
        }
        out.push_str(line);
    }
    out
}

fn json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if (character as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => out.push(character),
        }
    }
    out
}

/// Minimal JSON reader for the flat provenance document above.
fn parse_json(source: &str) -> Option<Vec<ProvenanceCall>> {
    let mut parser = JsonParser {
        bytes: source.as_bytes(),
        at: 0,
    };
    let value = parser.value()?;
    let calls = value.get("calls")?.as_array()?;
    let mut out = Vec::with_capacity(calls.len());
    for call in calls {
        out.push(ProvenanceCall {
            id: call.get("id")?.as_str()?.to_string(),
            kind: call.get("kind")?.as_str()?.to_string(),
            address: call.get("address")?.as_str()?.to_string(),
            caller_file: call.get("caller_file")?.as_str()?.to_string(),
            caller_line: call.get("caller_line")?.as_u32()?,
            caller_col: call.get("caller_col")?.as_u32()?,
            caller_end_line: call.get("caller_end_line")?.as_u32()?,
            caller_end_col: call.get("caller_end_col")?.as_u32()?,
            callee_file: call.get("callee_file")?.as_str()?.to_string(),
            callee_line: call.get("callee_line")?.as_u32()?,
            callee_col: call.get("callee_col")?.as_u32()?,
            callee_end_line: call.get("callee_end_line")?.as_u32()?,
            callee_end_col: call.get("callee_end_col")?.as_u32()?,
        });
    }
    out.sort();
    out.dedup();
    Some(out)
}

enum JsonValue {
    Null,
    Bool,
    Number(u64),
    Str(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            JsonValue::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::Str(value) => Some(value),
            _ => None,
        }
    }

    fn as_u32(&self) -> Option<u32> {
        match self {
            JsonValue::Number(value) => u32::try_from(*value).ok(),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Array(values) => Some(values),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl JsonParser<'_> {
    fn value(&mut self) -> Option<JsonValue> {
        self.skip_whitespace();
        match *self.bytes.get(self.at)? {
            b'n' => {
                self.literal(b"null")?;
                Some(JsonValue::Null)
            }
            b't' => {
                self.literal(b"true")?;
                Some(JsonValue::Bool)
            }
            b'f' => {
                self.literal(b"false")?;
                Some(JsonValue::Bool)
            }
            b'"' => Some(JsonValue::Str(self.string()?)),
            b'[' => {
                self.at += 1;
                let mut values = Vec::new();
                self.skip_whitespace();
                if self.bytes.get(self.at) == Some(&b']') {
                    self.at += 1;
                    return Some(JsonValue::Array(values));
                }
                loop {
                    values.push(self.value()?);
                    self.skip_whitespace();
                    match self.bytes.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            break;
                        }
                        _ => return None,
                    }
                }
                Some(JsonValue::Array(values))
            }
            b'{' => {
                self.at += 1;
                let mut entries = Vec::new();
                self.skip_whitespace();
                if self.bytes.get(self.at) == Some(&b'}') {
                    self.at += 1;
                    return Some(JsonValue::Object(entries));
                }
                loop {
                    self.skip_whitespace();
                    let key = self.string()?;
                    self.skip_whitespace();
                    if self.bytes.get(self.at) != Some(&b':') {
                        return None;
                    }
                    self.at += 1;
                    let value = self.value()?;
                    entries.push((key, value));
                    self.skip_whitespace();
                    match self.bytes.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {
                            self.at += 1;
                            break;
                        }
                        _ => return None,
                    }
                }
                Some(JsonValue::Object(entries))
            }
            byte if byte.is_ascii_digit() => {
                let start = self.at;
                while self
                    .bytes
                    .get(self.at)
                    .is_some_and(|byte| byte.is_ascii_digit())
                {
                    self.at += 1;
                }
                let text = std::str::from_utf8(&self.bytes[start..self.at]).ok()?;
                Some(JsonValue::Number(text.parse().ok()?))
            }
            _ => None,
        }
    }

    fn string(&mut self) -> Option<String> {
        if self.bytes.get(self.at) != Some(&b'"') {
            return None;
        }
        self.at += 1;
        let mut out = String::new();
        loop {
            let byte = *self.bytes.get(self.at)?;
            self.at += 1;
            match byte {
                b'"' => return Some(out),
                b'\\' => {
                    let escaped = *self.bytes.get(self.at)?;
                    self.at += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self.bytes.get(self.at..self.at + 4)?;
                            self.at += 4;
                            let text = std::str::from_utf8(hex).ok()?;
                            let code = u32::from_str_radix(text, 16).ok()?;
                            out.push(char::from_u32(code)?);
                        }
                        _ => return None,
                    }
                }
                _ => out.push(char::from(byte)),
            }
        }
    }

    fn literal(&mut self, text: &[u8]) -> Option<()> {
        if self.bytes.get(self.at..self.at + text.len())? == text {
            self.at += text.len();
            Some(())
        } else {
            None
        }
    }

    fn skip_whitespace(&mut self) {
        while self
            .bytes
            .get(self.at)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            self.at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, caller_line: u32, callee: &str) -> ProvenanceCall {
        ProvenanceCall {
            id: id.to_string(),
            kind: "composable".to_string(),
            address: "network.reuse_tcp.connect".to_string(),
            caller_file: "executors/main.py".to_string(),
            caller_line,
            caller_col: 1,
            caller_end_line: caller_line,
            caller_end_col: 20,
            callee_file: callee.to_string(),
            callee_line: 1,
            callee_col: 1,
            callee_end_line: 2,
            callee_end_col: 30,
        }
    }

    #[test]
    fn json_round_trips_and_is_sorted() {
        let calls = vec![
            call("b", 2, "composables/b.py"),
            call("a", 1, "composables/a.py"),
        ];
        let json = to_json(&calls);
        let path = std::env::temp_dir().join(format!(
            "hydro-provenance-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::write(&path, &json).expect("write");
        let parsed = read(&path).expect("read");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "a");
        assert_eq!(parsed[1].id, "b");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn annotated_view_never_changes_the_source_and_marks_each_call() {
        let source = "x = run network.reuse_tcp.connect(host)\nprint(x)\n";
        let calls = vec![call("c", 1, "composables/network/reuse_tcp.py")];
        let annotated = annotate(source, "executors/main.py", &calls);
        assert!(annotated.starts_with("# SOURCE: composables/network/reuse_tcp.py\n"));
        assert!(annotated.ends_with(source));
        assert_eq!(
            source,
            "x = run network.reuse_tcp.connect(host)\nprint(x)\n"
        );
    }
}
