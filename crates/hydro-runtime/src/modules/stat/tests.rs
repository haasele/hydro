#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn mode(v: i64) -> i64 {
    value::encode_int(v).expect("tagged int")
}

fn run(name: &str, v: i64) -> i64 {
    call(name, &[mode(v)])
}

#[test]
fn type_predicates_match_linux_values() {
    exc::init();
    assert_eq!(run("S_ISDIR", 0o040755), TRUE);
    assert_eq!(run("S_ISREG", 0o100644), TRUE);
    assert_eq!(run("S_ISLNK", 0o120777), TRUE);
    assert_eq!(run("S_ISSOCK", 0o140777), TRUE);
    assert_eq!(run("S_ISBLK", 0o060644), TRUE);
    assert_eq!(run("S_ISCHR", 0o020644), TRUE);
    assert_eq!(run("S_ISFIFO", 0o010644), TRUE);
    assert_eq!(run("S_ISDIR", 0o100644), FALSE);
    assert_eq!(run("S_ISREG", 0o040755), FALSE);
    assert!(!exc::pending());
}

#[test]
fn portable_predicates_are_false_on_linux() {
    exc::init();
    assert_eq!(run("S_ISDOOR", 0o040755), FALSE);
    assert_eq!(run("S_ISPORT", 0o040755), FALSE);
    assert_eq!(run("S_ISWHT", 0o040755), FALSE);
    assert!(!exc::pending());
}

#[test]
fn imode_and_ifmt_mask_the_mode_word() {
    exc::init();
    assert_eq!(run("S_IMODE", 0o104755), mode(0o4755));
    assert_eq!(run("S_IMODE", 0o100644), mode(0o644));
    assert_eq!(run("S_IFMT", 0o104755), mode(0o100000));
    assert_eq!(run("S_IFMT", 0o120777), mode(0o120000));
    assert!(!exc::pending());
}

#[test]
fn filemode_matches_cpython() {
    exc::init();
    let render = |m: i64| value::as_str(run("filemode", m)).map(str::to_owned);
    assert_eq!(render(0o100644).as_deref(), Some("-rw-r--r--"));
    assert_eq!(render(0o040755).as_deref(), Some("drwxr-xr-x"));
    assert_eq!(render(0o120777).as_deref(), Some("lrwxrwxrwx"));
    assert_eq!(render(0o140000).as_deref(), Some("s---------"));
    assert_eq!(render(0o010000).as_deref(), Some("p---------"));
    assert_eq!(render(0o020000).as_deref(), Some("c---------"));
    assert_eq!(render(0o060000).as_deref(), Some("b---------"));
    assert_eq!(render(0).as_deref(), Some("?---------"));
    assert_eq!(render(0o160000).as_deref(), Some("?---------"));
    assert!(!exc::pending());
}

#[test]
fn filemode_renders_special_bits() {
    exc::init();
    let render = |m: i64| value::as_str(run("filemode", m)).map(str::to_owned);
    assert_eq!(render(0o104755).as_deref(), Some("-rwsr-xr-x"));
    assert_eq!(render(0o102755).as_deref(), Some("-rwxr-sr-x"));
    assert_eq!(render(0o101777).as_deref(), Some("-rwxrwxrwt"));
    // Special bit without the matching execute bit is uppercase.
    assert_eq!(render(0o104644).as_deref(), Some("-rwSr--r--"));
    assert_eq!(render(0o102644).as_deref(), Some("-rw-r-Sr--"));
    assert_eq!(render(0o101776).as_deref(), Some("-rwxrwxrwT"));
    assert_eq!(render(0o106000).as_deref(), Some("---S--S---"));
    assert!(!exc::pending());
}

#[test]
fn constants_match_linux_stat() {
    exc::init();
    assert_eq!(constant("ST_MODE"), mode(0));
    assert_eq!(constant("ST_CTIME"), mode(9));
    assert_eq!(constant("S_IFDIR"), mode(0o040000));
    assert_eq!(constant("S_IFSOCK"), mode(0o140000));
    assert_eq!(constant("S_IFDOOR"), mode(0));
    assert_eq!(constant("S_ISUID"), mode(0o4000));
    assert_eq!(constant("S_ISVTX"), mode(0o1000));
    assert_eq!(constant("S_IRWXU"), mode(0o700));
    assert_eq!(constant("S_IROTH"), mode(0o004));
    assert_eq!(constant("S_IREAD"), mode(0o400));
    assert_eq!(constant("S_ENFMT"), mode(0o2000));
    assert_eq!(constant("UF_HIDDEN"), mode(0o100000));
    assert_eq!(constant("SF_SETTABLE"), mode(0xffff_0000));
    assert!(!exc::pending());
}

#[test]
fn unknown_constant_raises_attribute_error() {
    exc::init();
    assert_eq!(constant("NOT_A_CONSTANT"), NONE);
    assert!(exc::pending());
    exc::clear();
    assert!(!exc::pending());
}

#[test]
fn non_integer_mode_reports_type_error() {
    exc::init();
    let text = value::str_from_bytes(b"dir");
    assert_eq!(call("S_ISDIR", &[text]), NONE);
    assert!(exc::pending());
    exc::clear();
    assert!(!exc::pending());
}
