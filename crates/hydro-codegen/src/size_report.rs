//! Measured AOT object size attribution (HS5b).
//!
//! The frontend writes `.hydro/graphs/.pruned-map.tsv` with one line per IR
//! function and the deterministic `.hydro/graphs/size.json` estimate. After
//! the object is emitted this module reads the ELF symbol table, maps
//! `__hydro_fn_<index>` (plus its wrappers) to the function row, and rewrites
//! `size.json` with the real machine-code byte counts per module and reason.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use hydro_ir::{Program, SemanticsMode};

#[derive(Clone)]
struct Row {
    index: i64,
    file: String,
    reason: String,
    kept: bool,
    ir_bytes: u64,
}

fn project_root(source_name: &str) -> Option<PathBuf> {
    let mut current = Path::new(source_name).parent()?;
    loop {
        if current.join("hydro.toml").is_file() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

fn read_map(path: &Path) -> Option<Vec<Row>> {
    let source = fs::read_to_string(path).ok()?;
    let mut rows = Vec::new();
    for line in source.lines() {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 6 {
            return None;
        }
        rows.push(Row {
            index: fields[0].parse().ok()?,
            file: fields[2].to_string(),
            reason: fields[3].to_string(),
            kept: fields[4] == "kept",
            ir_bytes: fields[5].parse().ok()?,
        });
    }
    Some(rows)
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn c_string(bytes: &[u8], offset: usize) -> String {
    let Some(rest) = bytes.get(offset..) else {
        return String::new();
    };
    let end = rest
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(rest.len());
    String::from_utf8_lossy(&rest[..end]).into_owned()
}

/// Reads `__hydro_fn_<index>` / wrapper symbol sizes from an ELF64 object.
fn elf_symbol_sizes(bytes: &[u8]) -> HashMap<u32, u64> {
    let mut sizes = HashMap::new();
    if bytes.len() < 64 || &bytes[..4] != b"\x7fELF" || bytes[4] != 2 || bytes[5] != 1 {
        return sizes;
    }
    let Some(section_offset) = read_u64(bytes, 0x28) else {
        return sizes;
    };
    let Some(section_entry_size) = read_u16(bytes, 0x3a).map(usize::from) else {
        return sizes;
    };
    let Some(section_count) = read_u16(bytes, 0x3c).map(usize::from) else {
        return sizes;
    };
    if section_entry_size < 64 {
        return sizes;
    }
    let mut sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let base = section_offset as usize + index * section_entry_size;
        let Some(kind) = read_u32(bytes, base + 4) else {
            return sizes;
        };
        let Some(offset) = read_u64(bytes, base + 0x18) else {
            return sizes;
        };
        let Some(size) = read_u64(bytes, base + 0x20) else {
            return sizes;
        };
        let Some(link) = read_u32(bytes, base + 0x28) else {
            return sizes;
        };
        let Some(entry_size) = read_u64(bytes, base + 0x38) else {
            return sizes;
        };
        sections.push((
            kind,
            offset as usize,
            size as usize,
            link as usize,
            entry_size as usize,
        ));
    }
    for &(kind, offset, size, link, entry_size) in &sections {
        if kind != 2 || entry_size < 24 || link >= sections.len() {
            continue;
        }
        let (_, string_offset, string_size, _, _) = sections[link];
        let Some(strings) = bytes.get(string_offset..string_offset + string_size) else {
            continue;
        };
        let Some(table) = bytes.get(offset..offset + size) else {
            continue;
        };
        let mut cursor = 0;
        while cursor + entry_size <= table.len() {
            let name_offset = read_u32(table, cursor).unwrap_or(0) as usize;
            let symbol_size = read_u64(table, cursor + 0x10).unwrap_or(0);
            let name = c_string(strings, name_offset);
            for prefix in ["__hydro_fn_", "__hydro_wrap_", "__hydro_full_"] {
                if let Some(index) = name
                    .strip_prefix(prefix)
                    .and_then(|text| text.parse::<u32>().ok())
                {
                    *sizes.entry(index).or_insert(0) += symbol_size;
                    break;
                }
            }
            cursor += entry_size;
        }
    }
    sizes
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

struct ModuleTotals {
    kept_functions: u64,
    removed_functions: u64,
    code_bytes: u64,
    removed_code_bytes: u64,
    reasons: BTreeMap<String, (u64, u64)>,
}

/// Rewrites `.hydro/graphs/size.json` with measured ELF symbol sizes.
///
/// Does nothing unless the frontend wrote the prune map (pruning ran in
/// Hydro-native mode) and the object is an ELF with function symbols.
pub fn update_object_size_report(program: &Program, object: &[u8], semantics: SemanticsMode) {
    if semantics != SemanticsMode::HydroNative {
        return;
    }
    let Some(root) = project_root(&program.source_name) else {
        return;
    };
    let graphs = root.join(".hydro").join("graphs");
    let map_path = graphs.join(".pruned-map.tsv");
    let Some(rows) = read_map(&map_path) else {
        return;
    };
    let mut kept_indices: Vec<i64> = rows
        .iter()
        .filter(|row| row.kept && row.index >= 0)
        .map(|row| row.index)
        .collect();
    kept_indices.sort_unstable();
    if kept_indices.len() != program.functions.len()
        || kept_indices
            .iter()
            .enumerate()
            .any(|(position, index)| *index != position as i64)
    {
        // The map belongs to a different (for example a previously pruned)
        // program; never attribute unrelated symbol sizes to it.
        return;
    }
    let sizes = elf_symbol_sizes(object);
    let mut modules: BTreeMap<String, ModuleTotals> = BTreeMap::new();
    let mut reasons: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut total_kept = 0u64;
    let mut total_removed = 0u64;
    let mut total_code = 0u64;
    let mut removed_code = 0u64;
    for row in &rows {
        let module = modules.entry(row.file.clone()).or_insert(ModuleTotals {
            kept_functions: 0,
            removed_functions: 0,
            code_bytes: 0,
            removed_code_bytes: 0,
            reasons: BTreeMap::new(),
        });
        if row.kept {
            let measured = sizes.get(&(row.index as u32)).copied().unwrap_or(0);
            total_kept += 1;
            total_code += measured;
            module.kept_functions += 1;
            module.code_bytes += measured;
            let reason = reasons.entry(row.reason.clone()).or_insert((0, 0));
            reason.0 += 1;
            reason.1 += measured;
            let module_reason = module.reasons.entry(row.reason.clone()).or_insert((0, 0));
            module_reason.0 += 1;
            module_reason.1 += measured;
        } else {
            total_removed += 1;
            removed_code += row.ir_bytes;
            module.removed_functions += 1;
            module.removed_code_bytes += row.ir_bytes;
        }
    }
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"version\": 1,\n");
    out.push_str("  \"kind\": \"elf-symbols\",\n");
    out.push_str("  \"measured\": true,\n");
    out.push_str(&format!("  \"object_bytes\": {},\n", object.len()));
    out.push_str(&format!("  \"kept_functions\": {total_kept},\n"));
    out.push_str(&format!("  \"removed_functions\": {total_removed},\n"));
    out.push_str(&format!("  \"code_bytes\": {total_code},\n"));
    out.push_str(&format!("  \"removed_code_bytes\": {removed_code},\n"));
    out.push_str("  \"by_reason\": [\n");
    let reason_len = reasons.len();
    for (index, (reason, (count, bytes))) in reasons.iter().enumerate() {
        out.push_str(&format!(
            "    {{\"reason\": \"{}\", \"functions\": {}, \"code_bytes\": {}}}{}\n",
            json_escape(reason),
            count,
            bytes,
            if index + 1 == reason_len { "" } else { "," }
        ));
    }
    out.push_str("  ],\n");
    out.push_str("  \"modules\": [\n");
    let module_len = modules.len();
    for (index, (file, totals)) in modules.iter().enumerate() {
        let mut reasons_text = String::from("{");
        for (reason_index, (reason, (count, bytes))) in totals.reasons.iter().enumerate() {
            if reason_index > 0 {
                reasons_text.push(',');
            }
            reasons_text.push_str(&format!(
                "\"{}\": {{\"functions\": {}, \"code_bytes\": {}}}",
                json_escape(reason),
                count,
                bytes
            ));
        }
        reasons_text.push('}');
        out.push_str(&format!(
            "    {{\"file\": \"{}\", \"kept_functions\": {}, \"removed_functions\": {}, \"code_bytes\": {}, \"removed_code_bytes\": {}, \"kept_reasons\": {}}}{}\n",
            json_escape(file),
            totals.kept_functions,
            totals.removed_functions,
            totals.code_bytes,
            totals.removed_code_bytes,
            reasons_text,
            if index + 1 == module_len { "" } else { "," }
        ));
    }
    out.push_str("  ]\n}\n");
    let _ = fs::write(graphs.join("size.json"), out);
}
