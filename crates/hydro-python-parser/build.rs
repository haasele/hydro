use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use tiny_keccak::{Hasher, Sha3};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(
        std::env::var_os("OUT_DIR").ok_or("OUT_DIR environment variable is not set")?,
    );
    gen_phf(&out_dir)?;

    const SOURCE: &str = "src/python.lalrpop";
    println!("cargo:rerun-if-changed={SOURCE}");
    println!("cargo:rerun-if-changed=src/python.rs");

    // The fork never regenerates the LALR tables at build time: `src/python.rs`
    // is the pre-generated parser from rustpython-parser 0.4.0 and must stay in
    // sync with `src/python.lalrpop`. Regenerate manually with `lalrpop` if the
    // grammar is ever edited.
    let target = PathBuf::from("src/python.rs");
    if let Some(message) = requires_lalrpop(SOURCE, &target)? {
        return Err(format!(
            "vendored src/python.rs does not match src/python.lalrpop ({message}). \
             Regenerate it from the same lalrpop version as rustpython-parser 0.4.0."
        )
        .into());
    }
    Ok(())
}

fn requires_lalrpop(
    source: &str,
    target: &Path,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let target = match File::open(target) {
        Ok(target) => target,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Some("python.rs doesn't exist. regenerate.".to_owned()));
        }
        Err(err) => return Err(format!("failed to open python.rs: {err}").into()),
    };

    let sha_prefix = "// sha3: ";
    let mut lines = BufReader::with_capacity(128, target).lines();
    let expected_sha3_str = loop {
        let Some(line) = lines.next() else {
            // no sha3 line - maybe old version of lalrpop installed
            return Ok(Some(
                "python.rs doesn't include sha3 hash. regenerate.".to_owned(),
            ));
        };
        let line = line?;
        if let Some(sha3) = line.strip_prefix(sha_prefix) {
            break sha3.to_owned();
        }
    };

    let actual_sha3 = {
        let mut hasher = Sha3::v256();
        let mut f = BufReader::new(File::open(source)?);
        let mut line = String::new();
        while f.read_line(&mut line)? != 0 {
            if line.ends_with('\n') {
                line.pop();
                if line.ends_with('\r') {
                    line.pop();
                }
            }
            hasher.update(line.as_bytes());
            hasher.update(b"\n");
            line.clear();
        }
        let mut hash = [0u8; 32];
        hasher.finalize(&mut hash);
        hash
    };
    let eq = sha_equal(&expected_sha3_str, &actual_sha3)?;
    if !eq {
        let mut actual_sha3_str = String::new();
        for byte in actual_sha3 {
            write!(actual_sha3_str, "{byte:02x}")?;
        }
        return Ok(Some(format!(
            "python.rs hash expected: {expected_sha3_str} but actual: {actual_sha3_str}"
        )));
    }
    Ok(None)
}

fn sha_equal(
    expected_sha3_str: &str,
    actual_sha3: &[u8; 32],
) -> Result<bool, Box<dyn std::error::Error>> {
    if expected_sha3_str.len() != 64 {
        return Err("lalrpop version? hash bug is fixed in 0.19.8".into());
    }

    let mut expected_sha3 = [0u8; 32];
    for (i, b) in expected_sha3.iter_mut().enumerate() {
        *b = u8::from_str_radix(&expected_sha3_str[i * 2..][..2], 16)
            .map_err(|err| format!("invalid sha3 hash in python.rs: {err}"))?;
    }
    Ok(*actual_sha3 == expected_sha3)
}

fn gen_phf(out_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut kwds = phf_codegen::Map::new();
    let kwds = kwds
        // Alphabetical keywords:
        .entry("...", "Tok::Ellipsis")
        .entry("False", "Tok::False")
        .entry("None", "Tok::None")
        .entry("True", "Tok::True")
        // more so "standard" keywords
        .entry("and", "Tok::And")
        .entry("as", "Tok::As")
        .entry("assert", "Tok::Assert")
        .entry("async", "Tok::Async")
        .entry("await", "Tok::Await")
        .entry("break", "Tok::Break")
        .entry("case", "Tok::Case")
        .entry("class", "Tok::Class")
        .entry("continue", "Tok::Continue")
        .entry("def", "Tok::Def")
        .entry("del", "Tok::Del")
        .entry("elif", "Tok::Elif")
        .entry("else", "Tok::Else")
        .entry("except", "Tok::Except")
        .entry("finally", "Tok::Finally")
        .entry("for", "Tok::For")
        .entry("from", "Tok::From")
        .entry("global", "Tok::Global")
        .entry("if", "Tok::If")
        .entry("import", "Tok::Import")
        .entry("in", "Tok::In")
        .entry("is", "Tok::Is")
        .entry("lambda", "Tok::Lambda")
        .entry("match", "Tok::Match")
        .entry("nonlocal", "Tok::Nonlocal")
        .entry("not", "Tok::Not")
        .entry("or", "Tok::Or")
        .entry("pass", "Tok::Pass")
        .entry("raise", "Tok::Raise")
        .entry("return", "Tok::Return")
        .entry("try", "Tok::Try")
        .entry("type", "Tok::Type")
        .entry("while", "Tok::While")
        .entry("with", "Tok::With")
        .entry("yield", "Tok::Yield")
        .build();
    writeln!(
        BufWriter::new(File::create(out_dir.join("keywords.rs"))?),
        "{kwds}",
    )?;
    Ok(())
}
