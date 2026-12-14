//! `_hydro_graph`: opt-in runtime execution-graph sink (HS3).
//!
//! A Hydro-native compilation with [`hydro_ir`] `CompileOptions::graph` wraps
//! every `run` call in generated Python-level code that calls [`enter`] before
//! the composable and [`exit`] in a `finally` block. The wrapper is ordinary
//! IR, so this sink is shared by the interpreter, JIT and AOT.
//!
//! Records are flat JSON objects, one per line, appended to the output path
//! baked into the wrapper (`.hydro/graphs/execution.ndjson` below the project
//! root). They contain no wall-clock timestamps, so a single-threaded run is
//! byte-for-byte deterministic.
//!
//! When graph tracing is disabled the generated program contains no call to
//! this module at all; the cost is compiled out. A failure to open or write the
//! output is swallowed: observability must never change program behaviour.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};

use super::ModuleDef;
use crate::exc;
use crate::value::{self, NONE};

/// Per-output writer. The first record truncates the file; later records
/// append. The sequence number is per file and deterministic.
struct GraphFile {
    file: Option<File>,
    seq: u64,
}

fn files() -> &'static Mutex<HashMap<String, GraphFile>> {
    static FILES: OnceLock<Mutex<HashMap<String, GraphFile>>> = OnceLock::new();
    FILES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One open `run` frame on the current thread.
struct Frame {
    output: String,
    id: String,
    depth: u32,
}

thread_local! {
    static STACK: std::cell::RefCell<Vec<Frame>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Records the start of one `run`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enter(
    output: &str,
    id: &str,
    address: &str,
    caller_file: &str,
    caller_line: u32,
    caller_col: u32,
    caller_end_line: u32,
    caller_end_col: u32,
    callee_file: &str,
    callee_line: u32,
    callee_col: u32,
    callee_end_line: u32,
    callee_end_col: u32,
) {
    let depth = STACK.with(|stack| stack.borrow().len() as u32);
    write_record(
        output,
        &format!(
            "{{\"event\": \"start\", \"seq\": {}, \"id\": {}, \"address\": {}, \
             \"caller_file\": {}, \"caller_line\": {}, \"caller_col\": {}, \
             \"caller_end_line\": {}, \"caller_end_col\": {}, \
             \"callee_file\": {}, \"callee_line\": {}, \"callee_col\": {}, \
             \"callee_end_line\": {}, \"callee_end_col\": {}, \"depth\": {}}}",
            next_seq(output),
            json(id),
            json(address),
            json(caller_file),
            caller_line,
            caller_col,
            caller_end_line,
            caller_end_col,
            json(callee_file),
            callee_line,
            callee_col,
            callee_end_line,
            callee_end_col,
            depth
        ),
    );
    STACK.with(|stack| {
        stack.borrow_mut().push(Frame {
            output: output.to_string(),
            id: id.to_string(),
            depth,
        })
    });
}

/// Records the end of one `run`. `ok` is the wrapper's success flag: it is
/// set only after the composable call returned normally, so a raised exception
/// (including one that is being unwound through a `finally`) reports
/// `failed` with its type.
pub(crate) fn exit(output: &str, id: &str, ok: bool) {
    let frame = STACK.with(|stack| {
        let mut stack = stack.borrow_mut();
        if let Some(index) = stack
            .iter()
            .rposition(|frame| frame.id == id && frame.output == output)
        {
            Some(stack.remove(index))
        } else {
            stack.pop()
        }
    });
    let depth = frame.as_ref().map(|frame| frame.depth).unwrap_or(0);
    let (status, error) = if ok {
        ("ok", String::new())
    } else {
        let exception = if exc::pending() {
            exc::pending_value()
        } else {
            exc::handled_value()
        };
        let name = if exception == NONE {
            String::new()
        } else {
            value::type_name_of(exception)
        };
        ("failed", name)
    };
    let error_field = if error.is_empty() {
        String::new()
    } else {
        format!(", \"error\": {}", json(&error))
    };
    write_record(
        output,
        &format!(
            "{{\"event\": \"end\", \"seq\": {}, \"id\": {}, \"depth\": {}, \
             \"status\": {}{}}}",
            next_seq(output),
            json(id),
            depth,
            json(status),
            error_field
        ),
    );
}

fn next_seq(output: &str) -> u64 {
    let Ok(mut files) = files().lock() else {
        return 0;
    };
    let entry = files.entry(output.to_string()).or_insert_with(|| GraphFile {
        file: OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(output)
            .ok(),
        seq: 0,
    });
    entry.seq += 1;
    entry.seq
}

fn write_record(output: &str, line: &str) {
    let Ok(mut files) = files().lock() else {
        return;
    };
    let Some(entry) = files.get_mut(output) else {
        return;
    };
    let Some(file) = entry.file.as_mut() else {
        return;
    };
    let _ = file.write_all(line.as_bytes());
    let _ = file.write_all(b"\n");
    // Flush every record: a hard abort then leaves the preceding records and
    // the unmatched `start` visible instead of losing the whole buffer.
    let _ = file.flush();
}

/// Drops the cached writer for `output`, so the next record truncates the file
/// again. Used by tests that run the same program twice in one process.
pub(crate) fn reset(output: &str) {
    if let Ok(mut files) = files().lock() {
        files.remove(output);
    }
    STACK.with(|stack| stack.borrow_mut().clear());
}

fn json(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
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
    out.push('"');
    out
}

/// Shared dispatcher entry point.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "enter" if args.len() == 13 => {
            let string = |index: usize| value::as_str(args[index]);
            let number = |index: usize| value::as_integer(args[index]).unwrap_or(0) as u32;
            let (Some(output), Some(id), Some(address), Some(caller_file), Some(callee_file)) = (
                string(0),
                string(1),
                string(2),
                string(3),
                string(8),
            ) else {
                return NONE;
            };
            enter(
                output,
                id,
                address,
                caller_file,
                number(4),
                number(5),
                number(6),
                number(7),
                callee_file,
                number(9),
                number(10),
                number(11),
                number(12),
            );
            NONE
        }
        "exit" if args.len() == 3 => {
            let (Some(output), Some(id)) = (value::as_str(args[0]), value::as_str(args[1])) else {
                return NONE;
            };
            exit(output, id, value::truthy(args[2]));
            NONE
        }
        _ => NONE,
    }
}

/// Entry point consumed by the generated registry.
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    ..ModuleDef::EMPTY
};
