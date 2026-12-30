#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

use crate::modules::helpers::test_support::{
    attribute, call as test_call, ensure_site_packages, method, string, IMPORTLIB_TEST_LOCK,
};
use crate::value::{FALSE, TRUE};

#[test]
fn resources_files_reads_real_files() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    let _guard = IMPORTLIB_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(site) = ensure_site_packages() else {
        return;
    };
    if !site.join("pydantic/version.py").is_file() {
        return;
    }
    globals::reset();
    exc::init();
    let root = test_call("importlib.resources", "files", &[string("pydantic")]);
    assert!(!exc::pending());
    assert_eq!(
        value::class_display_name(value::instance_class_value(root).expect("instance")),
        Some("Traversable")
    );
    assert_eq!(value::as_str(attribute(root, "name")), Some("pydantic"));
    let root_path = method(root, "__fspath__", &[]);
    let root_path = value::as_str(root_path).expect("__fspath__");
    assert!(Path::new(root_path).is_dir(), "{root_path}");
    assert_eq!(
        Path::new(root_path)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("pydantic")
    );
    assert_eq!(method(root, "is_dir", &[]), TRUE);
    assert_eq!(method(root, "is_file", &[]), FALSE);

    let file = method(root, "joinpath", &[string("version.py")]);
    assert_eq!(value::as_str(attribute(file, "name")), Some("version.py"));
    assert_eq!(method(file, "is_file", &[]), TRUE);
    assert_eq!(method(file, "is_dir", &[]), FALSE);
    let text = method(file, "read_text", &[]);
    assert!(
        value::as_str(text).is_some_and(|text| text.contains("VERSION = '2.14.1'")),
        "read_text must return the real file contents"
    );
    let bytes = method(file, "read_bytes", &[]);
    assert_eq!(
        value::as_bytes(bytes).map(|bytes| &bytes[..3]),
        Some(b"\"\"\"" as &[u8])
    );

    let children = method(root, "iterdir", &[]);
    let children = value::as_list(children).expect("list of children");
    assert!(children
        .iter()
        .any(|child| value::as_str(attribute(*child, "name")) == Some("version.py")));
    let missing = method(root, "joinpath", &[string("missing.py")]);
    assert_eq!(
        value::as_str(attribute(missing, "name")),
        Some("missing.py")
    );
}
