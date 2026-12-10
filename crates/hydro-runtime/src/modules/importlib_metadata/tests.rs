use super::*;

#[test]
fn metadata_path_finder_exposes_the_discovery_hooks() {
    exc::init();
    let class = constant("MetadataPathFinder");
    assert!(!exc::pending());
    // Cached class identity, so `is` comparisons are stable.
    assert_eq!(class, constant("MetadataPathFinder"));
    assert_eq!(
        value::as_class(class)
            .map(|state| state.name.clone())
            .as_deref(),
        Some("MetadataPathFinder")
    );
    // Both hooks `importlib._bootstrap_external` uses are real members.
    assert!(value::class_lookup(class, "find_distributions").is_some());
    assert!(value::class_lookup(class, "invalidate_caches").is_some());

    // `invalidate_caches()` takes only the bound class and returns None.
    assert_eq!(call(METADATA_FINDER_INVALIDATE, &[class]), NONE);
    assert!(!exc::pending());

    // `find_distributions(context=None)` answers an iterable (a list here)
    // of `Distribution` instances; an empty environment gives an empty
    // list, which is a truthful answer rather than an error.
    let found = call(METADATA_FINDER_FIND, &[class, NONE]);
    assert!(!exc::pending());
    let items = value::as_list(found).expect("find_distributions list");
    for item in items {
        assert_eq!(
            value::type_name_of(*item),
            "Distribution",
            "finder yields Distribution instances"
        );
    }
}
