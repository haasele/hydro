//! Runtime execution graph and static/runtime graph linking (HS3).
//!
//! The runtime writes one flat JSON object per line to
//! `.hydro/graphs/execution.ndjson` (start/end of every instrumented `run`).
//! This module reads that stream, exports the call graph as Mermaid, and links
//! it to the static dependency graph from [`crate::layers`]. Node ids in the
//! linked graph are the same project-relative file paths used by
//! `dependencies.json`.
//!
//! Nothing here runs as part of a normal program: the file is only produced
//! when a compilation opts into [`crate::CompileOptions::graph`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use crate::layers::{DependencyGraph, GraphNode};

/// One runtime execution-graph event (a flat NDJSON object).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExecutionEvent {
    /// `start` or `end`.
    pub event: String,
    /// Per-file monotonically increasing sequence number.
    pub seq: u64,
    /// Stable call-site id, shared with `provenance.json`.
    pub id: String,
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
    pub depth: u32,
    /// `ok` or `failed` on an `end` event.
    pub status: String,
    /// Exception type name on a failed `end` event.
    pub error: String,
}

/// Reads an execution stream written by the runtime sink.
pub fn read_execution(path: &Path) -> io::Result<Vec<ExecutionEvent>> {
    let source = fs::read_to_string(path)?;
    let mut events = Vec::new();
    for (index, line) in source.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let event = parse_flat_object(line).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}:{}: malformed execution record",
                    path.display(),
                    index + 1
                ),
            )
        })?;
        events.push(ExecutionEvent {
            event: event.string("event").unwrap_or_default(),
            seq: event.number("seq").unwrap_or_default(),
            id: event.string("id").unwrap_or_default(),
            address: event.string("address").unwrap_or_default(),
            caller_file: event.string("caller_file").unwrap_or_default(),
            caller_line: event.number32("caller_line").unwrap_or_default(),
            caller_col: event.number32("caller_col").unwrap_or_default(),
            caller_end_line: event.number32("caller_end_line").unwrap_or_default(),
            caller_end_col: event.number32("caller_end_col").unwrap_or_default(),
            callee_file: event.string("callee_file").unwrap_or_default(),
            callee_line: event.number32("callee_line").unwrap_or_default(),
            callee_col: event.number32("callee_col").unwrap_or_default(),
            callee_end_line: event.number32("callee_end_line").unwrap_or_default(),
            callee_end_col: event.number32("callee_end_col").unwrap_or_default(),
            depth: event.number32("depth").unwrap_or_default(),
            status: event.string("status").unwrap_or_default(),
            error: event.string("error").unwrap_or_default(),
        });
    }
    Ok(events)
}

/// Exports the runtime call graph as deterministic Mermaid.
///
/// Nodes are call sites (the stable ids also used by `provenance.json`);
/// edges are the runtime nesting relation recorded by the depth field.
pub fn execution_to_mermaid(events: &[ExecutionEvent]) -> String {
    let mut sites: BTreeMap<&str, &ExecutionEvent> = BTreeMap::new();
    let mut edges: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut stack: Vec<(&str, u32)> = Vec::new();
    for event in events {
        match event.event.as_str() {
            "start" => {
                sites.entry(event.id.as_str()).or_insert(event);
                if let Some((parent, _)) = stack.last() {
                    edges.insert((parent, event.id.as_str()));
                }
                stack.push((event.id.as_str(), event.depth));
            }
            "end" => {
                // Pop the matching frame; a malformed/aborted stream must not
                // corrupt later nesting.
                while let Some((site, depth)) = stack.pop() {
                    if site == event.id && depth == event.depth {
                        break;
                    }
                }
            }
            _ => {}
        }
    }

    let mut out = String::from("graph TD\n");
    let mut ids: BTreeMap<&str, String> = BTreeMap::new();
    for (index, (site, event)) in sites.iter().enumerate() {
        let node = format!("n{index}");
        out.push_str(&format!(
            "  {node}[\"{}\\n{}:{}\"]\n",
            mermaid_escape(&event.address),
            mermaid_escape(&event.caller_file),
            event.caller_line
        ));
        ids.insert(site, node);
    }
    for (from, to) in edges {
        if let (Some(from), Some(to)) = (ids.get(from), ids.get(to)) {
            out.push_str(&format!("  {from} --> {to}\n"));
        }
    }
    out
}

/// One aggregated runtime edge between two static file nodes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LinkedEdge {
    pub from: String,
    pub to: String,
    /// Number of observed runtime calls on this edge.
    pub calls: u64,
}

/// The runtime graph linked onto the static dependency graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkedGraph {
    /// The static graph nodes (`project-relative file path` ids).
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<LinkedEdge>,
}

impl LinkedGraph {
    /// Aggregates the runtime calls of `events` onto `static_graph`'s node ids.
    pub fn build(static_graph: &DependencyGraph, events: &[ExecutionEvent]) -> LinkedGraph {
        let known: BTreeSet<&str> = static_graph
            .nodes
            .iter()
            .map(|node| node.path.as_str())
            .collect();
        let mut counts: BTreeMap<(String, String), u64> = BTreeMap::new();
        for event in events.iter().filter(|event| event.event == "start") {
            if !known.contains(event.caller_file.as_str())
                || !known.contains(event.callee_file.as_str())
            {
                continue;
            }
            *counts
                .entry((event.caller_file.clone(), event.callee_file.clone()))
                .or_default() += 1;
        }
        let edges = counts
            .into_iter()
            .map(|((from, to), calls)| LinkedEdge { from, to, calls })
            .collect();
        LinkedGraph {
            nodes: static_graph.nodes.clone(),
            edges,
        }
    }

    /// Stable JSON; node ids are the static dependency-graph ids.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n  \"version\": 1,\n  \"nodes\": [\n");
        for (index, node) in self.nodes.iter().enumerate() {
            out.push_str(&format!(
                "    {{\"id\": \"{}\", \"role\": \"{}\"}}{}\n",
                crate::layers::json_escape(&node.path),
                crate::layers::json_escape(node.role),
                if index + 1 == self.nodes.len() {
                    ""
                } else {
                    ","
                }
            ));
        }
        out.push_str("  ],\n  \"edges\": [\n");
        for (index, edge) in self.edges.iter().enumerate() {
            out.push_str(&format!(
                "    {{\"from\": \"{}\", \"to\": \"{}\", \"calls\": {}}}{}\n",
                crate::layers::json_escape(&edge.from),
                crate::layers::json_escape(&edge.to),
                edge.calls,
                if index + 1 == self.edges.len() {
                    ""
                } else {
                    ","
                }
            ));
        }
        out.push_str("  ]\n}\n");
        out
    }

    /// Deterministic Mermaid for the linked graph.
    pub fn to_mermaid(&self) -> String {
        let mut out = String::from("graph LR\n");
        let mut ids: BTreeMap<&str, String> = BTreeMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            let id = format!("n{index}");
            out.push_str(&format!(
                "  {id}[\"{}\"]:::{}\n",
                mermaid_escape(&node.path),
                node.role
            ));
            ids.insert(node.path.as_str(), id);
        }
        for edge in &self.edges {
            if let (Some(from), Some(to)) = (ids.get(edge.from.as_str()), ids.get(edge.to.as_str()))
            {
                out.push_str(&format!("  {from} -->|{}| {to}\n", edge.calls));
            }
        }
        for role in ["composables", "models", "executors", "connectors", "api"] {
            out.push_str(&format!("  classDef {role} fill:#eef,stroke:#446;\n"));
        }
        out
    }

    /// Writes `linked.json` and `linked.mmd` below `root/.hydro/graphs`.
    pub fn write(&self, root: &Path) -> io::Result<()> {
        let directory = root.join(".hydro").join("graphs");
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("linked.json"), self.to_json())?;
        fs::write(directory.join("linked.mmd"), self.to_mermaid())
    }
}

/// Writes the runtime Mermaid and the linked static/runtime reports.
pub fn write_reports(
    root: &Path,
    static_graph: &DependencyGraph,
    events: &[ExecutionEvent],
) -> io::Result<LinkedGraph> {
    let directory = root.join(".hydro").join("graphs");
    fs::create_dir_all(&directory)?;
    fs::write(
        directory.join("execution.mmd"),
        execution_to_mermaid(events),
    )?;
    let linked = LinkedGraph::build(static_graph, events);
    linked.write(root)?;
    Ok(linked)
}

fn mermaid_escape(value: &str) -> String {
    value.replace('"', "'")
}

struct FlatObject {
    entries: Vec<(String, FlatValue)>,
}

enum FlatValue {
    Str(String),
    Number(u64),
}

impl FlatObject {
    fn string(&self, key: &str) -> Option<String> {
        self.entries.iter().find_map(|(name, value)| match value {
            FlatValue::Str(value) if name == key => Some(value.clone()),
            _ => None,
        })
    }

    fn number(&self, key: &str) -> Option<u64> {
        self.entries.iter().find_map(|(name, value)| match value {
            FlatValue::Number(value) if name == key => Some(*value),
            _ => None,
        })
    }

    fn number32(&self, key: &str) -> Option<u32> {
        self.number(key).and_then(|value| u32::try_from(value).ok())
    }
}

/// Parses the flat objects written by the runtime sink. Supports only the
/// shapes the sink emits (strings and unsigned integers), which keeps the
/// reader dependency-free and deterministic.
fn parse_flat_object(line: &str) -> Option<FlatObject> {
    let mut parser = FlatParser {
        bytes: line.as_bytes(),
        at: 0,
    };
    parser.expect(b'{')?;
    let mut entries = Vec::new();
    parser.skip_whitespace();
    if parser.peek() == Some(b'}') {
        return Some(FlatObject { entries });
    }
    loop {
        parser.skip_whitespace();
        let key = parser.string()?;
        parser.skip_whitespace();
        parser.expect(b':')?;
        parser.skip_whitespace();
        let value = match parser.peek()? {
            b'"' => FlatValue::Str(parser.string()?),
            byte if byte.is_ascii_digit() => FlatValue::Number(parser.number()?),
            _ => return None,
        };
        entries.push((key, value));
        parser.skip_whitespace();
        match parser.peek()? {
            b',' => parser.at += 1,
            b'}' => {
                parser.at += 1;
                break;
            }
            _ => return None,
        }
    }
    parser.skip_whitespace();
    if parser.at != parser.bytes.len() {
        return None;
    }
    Some(FlatObject { entries })
}

struct FlatParser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl FlatParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        if self.peek()? == byte {
            self.at += 1;
            Some(())
        } else {
            None
        }
    }

    fn string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = self.peek()?;
            self.at += 1;
            match byte {
                b'"' => return Some(out),
                b'\\' => {
                    let escaped = self.peek()?;
                    self.at += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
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

    fn number(&mut self) -> Option<u64> {
        let start = self.at;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.at += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.at])
            .ok()?
            .parse()
            .ok()
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
            self.at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::{GraphEdge, GraphNode};

    fn event(event: &str, id: &str, depth: u32, seq: u64) -> ExecutionEvent {
        event_between(
            event,
            id,
            "executors/main.py",
            "composables/network/reuse_tcp.py",
            depth,
            seq,
        )
    }

    fn event_between(
        event: &str,
        id: &str,
        caller: &str,
        callee: &str,
        depth: u32,
        seq: u64,
    ) -> ExecutionEvent {
        ExecutionEvent {
            event: event.to_string(),
            seq,
            id: id.to_string(),
            address: id.to_string(),
            caller_file: caller.to_string(),
            caller_line: 1,
            caller_col: 1,
            caller_end_line: 1,
            caller_end_col: 10,
            callee_file: callee.to_string(),
            callee_line: 1,
            callee_col: 1,
            callee_end_line: 2,
            callee_end_col: 10,
            depth,
            status: "ok".to_string(),
            error: String::new(),
        }
    }

    #[test]
    fn execution_reader_round_trips_flat_records() {
        let root = std::env::temp_dir().join(format!(
            "hydro-graph-reader-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("dir");
        let path = root.join("execution.ndjson");
        fs::write(
            &path,
            "{\"event\":\"start\",\"seq\":1,\"id\":\"a\",\"depth\":0,\"caller_file\":\"executors/main.py\"}\n\
             {\"event\":\"end\",\"seq\":2,\"id\":\"a\",\"depth\":0,\"status\":\"ok\"}\n",
        )
        .expect("write");
        let events = read_execution(&path).expect("read");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, "a");
        assert_eq!(events[1].status, "ok");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn runtime_mermaid_and_linking_are_deterministic() {
        let events = vec![
            event("start", "executors/main.py:1:1:auth.login", 0, 1),
            event_between(
                "start",
                "composables/auth.py:2:1:greeting.greeting",
                "composables/auth.py",
                "composables/greeting.py",
                1,
                2,
            ),
            event_between(
                "end",
                "composables/auth.py:2:1:greeting.greeting",
                "composables/auth.py",
                "composables/greeting.py",
                1,
                3,
            ),
            event("end", "executors/main.py:1:1:auth.login", 0, 4),
        ];
        let mermaid = execution_to_mermaid(&events);
        assert!(mermaid.contains("executors/main.py:1"));
        assert!(mermaid.contains("-->"));
        assert_eq!(mermaid, execution_to_mermaid(&events));

        let static_graph = DependencyGraph {
            nodes: vec![
                GraphNode {
                    path: "composables/network/reuse_tcp.py".to_string(),
                    role: "composables",
                },
                GraphNode {
                    path: "executors/main.py".to_string(),
                    role: "executors",
                },
            ],
            edges: vec![GraphEdge {
                from: "executors/main.py".to_string(),
                to: "composables/network/reuse_tcp.py".to_string(),
                line: 1,
            }],
        };
        let linked = LinkedGraph::build(&static_graph, &events);
        assert_eq!(linked.nodes, static_graph.nodes);
        assert_eq!(linked.edges.len(), 1);
        assert_eq!(linked.edges[0].calls, 1);
        assert!(linked.to_mermaid().contains("-->|1|"));
    }

    #[test]
    fn linked_edges_aggregate_repeated_runtime_calls() {
        let events = vec![
            event("start", "executors/main.py:1:1:auth.login", 0, 1),
            event("end", "executors/main.py:1:1:auth.login", 0, 2),
            event("start", "executors/main.py:1:1:auth.login", 0, 3),
            event("end", "executors/main.py:1:1:auth.login", 0, 4),
        ];
        let static_graph = DependencyGraph {
            nodes: vec![
                GraphNode {
                    path: "composables/network/reuse_tcp.py".to_string(),
                    role: "composables",
                },
                GraphNode {
                    path: "executors/main.py".to_string(),
                    role: "executors",
                },
            ],
            edges: vec![],
        };
        let linked = LinkedGraph::build(&static_graph, &events);
        assert_eq!(linked.edges.len(), 1);
        assert_eq!(linked.edges[0].calls, 2);
        assert!(linked.to_mermaid().contains("-->|2|"));
    }
}
