//! Locks the public stdlib spec table so splitting it into one file per
//! module stays provably behavior-neutral.
//!
//! The snapshot is generated from the table as it existed before the split
//! (T010) and must keep passing without regeneration afterwards. Regenerate
//! it deliberately with:
//!
//! ```text
//! UPDATE_SNAPSHOT=1 cargo test -p hydro-ir --test stdlib_snapshot
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt::Write as _;
use std::path::PathBuf;

use hydro_ir::stdlib::MODULES;

/// One deterministic line per module, function and constant, in `MODULES`
/// order.
fn render() -> String {
    let mut out = String::new();
    for module in MODULES {
        writeln!(out, "module {}", module.name).unwrap();
        for function in module.functions {
            writeln!(
                out,
                "  fn {} min={} max={} ret={:?} params={:?} dynamic_keywords={}",
                function.name,
                function.min_args,
                function.max_args,
                function.ret,
                function.params,
                function.dynamic_keywords,
            )
            .unwrap();
        }
        for constant in module.constants {
            writeln!(out, "  const {} ty={:?}", constant.name, constant.ty).unwrap();
        }
    }
    out
}

fn snapshot_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/stdlib_specs.txt")
}

#[test]
fn stdlib_specs_snapshot_matches() {
    let path = snapshot_path();
    let rendered = render();

    if std::env::var_os("UPDATE_SNAPSHOT").is_some() {
        std::fs::create_dir_all(path.parent().expect("snapshot directory")).unwrap();
        std::fs::write(&path, &rendered).unwrap();
        return;
    }

    let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "read {}: {error}; regenerate with \
             `UPDATE_SNAPSHOT=1 cargo test -p hydro-ir --test stdlib_snapshot`",
            path.display(),
        )
    });
    assert_eq!(
        rendered,
        expected,
        "stdlib spec snapshot differs from {}",
        path.display(),
    );
}

#[test]
fn module_names_are_unique() {
    let mut seen = std::collections::HashSet::new();
    for module in MODULES {
        assert!(
            seen.insert(module.name),
            "duplicate stdlib module name {:?}",
            module.name,
        );
    }
}
