//! Function/arity table for the native `_collections_abc` mixin bodies.
//!
//! The central `_collections_abc` spec only models `register` and `Buffer`'s
//! methods; the concrete mixin bodies installed on `Mapping`, `MutableMapping`,
//! `Set`, `MutableSet`, `Sequence` and the mapping views are resolved through
//! this table instead. Optional parameters keep CPython's arity, so
//! `D.get(k)`, `D.get(k, d)`, `S.index(v, start, stop)` and `D.pop(k, d)` all
//! reach the same body with the omitted slots simply absent from the argument
//! vector.
//!
//! Declaring the parameter names also makes the runtime's keyword binder put
//! `D.get(k, default=1)`, `D.setdefault(k, default=1)`,
//! `S.index(v, start=1, stop=2)` and `D.update(**kwds)` into the positional
//! layout the bodies read. `update` is the one body with a `**kwds`; its spec
//! leaves those names to [`super::call_kw`], which inserts them after the
//! positional source exactly like CPython's `for key, value in kwds.items()`.

use hydro_ir::stdlib;

/// A Python method spec whose named parameters bind positionally or by name.
const fn p(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    params: &'static [&'static str],
) -> stdlib::FunctionSpec {
    stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret: hydro_ir::Type::Any,
        params,
        dynamic_keywords: false,
    }
}

/// A spec that also accepts unlisted keyword names (`**kwds`).
const fn kw(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    params: &'static [&'static str],
) -> stdlib::FunctionSpec {
    stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret: hydro_ir::Type::Any,
        params,
        dynamic_keywords: true,
    }
}

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    // `Iterable.__class_getitem__`/`Container.__class_getitem__`, the
    // `classmethod(types.GenericAlias)` slots CPython's `_collections_abc`
    // installs on those two ABCs (every other ABC inherits the hook).
    (
        "_abc_class_getitem",
        p("_abc_class_getitem", 2, 2, &["cls", "item"]),
    ),
    // Mapping
    ("_abc_mapping_get", p("_abc_mapping_get", 2, 3, &["self", "key", "default"])),
    ("_abc_mapping_contains", p("_abc_mapping_contains", 2, 2, &["self", "key"])),
    ("_abc_mapping_keys", p("_abc_mapping_keys", 1, 1, &["self"])),
    ("_abc_mapping_items", p("_abc_mapping_items", 1, 1, &["self"])),
    ("_abc_mapping_values", p("_abc_mapping_values", 1, 1, &["self"])),
    ("_abc_mapping_eq", p("_abc_mapping_eq", 2, 2, &["self", "other"])),
    ("_abc_mapping_ne", p("_abc_mapping_ne", 2, 2, &["self", "other"])),
    // MutableMapping
    (
        "_abc_mutablemapping_pop",
        p("_abc_mutablemapping_pop", 2, 3, &["self", "key", "default"]),
    ),
    (
        "_abc_mutablemapping_popitem",
        p("_abc_mutablemapping_popitem", 1, 1, &["self"]),
    ),
    (
        "_abc_mutablemapping_clear",
        p("_abc_mutablemapping_clear", 1, 1, &["self"]),
    ),
    (
        "_abc_mutablemapping_update",
        kw("_abc_mutablemapping_update", 1, 2, &["self"]),
    ),
    (
        "_abc_mutablemapping_setdefault",
        p("_abc_mutablemapping_setdefault", 2, 3, &["self", "key", "default"]),
    ),
    // Set
    ("_abc_set_le", p("_abc_set_le", 2, 2, &["self", "other"])),
    ("_abc_set_lt", p("_abc_set_lt", 2, 2, &["self", "other"])),
    ("_abc_set_gt", p("_abc_set_gt", 2, 2, &["self", "other"])),
    ("_abc_set_ge", p("_abc_set_ge", 2, 2, &["self", "other"])),
    ("_abc_set_eq", p("_abc_set_eq", 2, 2, &["self", "other"])),
    ("_abc_set_ne", p("_abc_set_ne", 2, 2, &["self", "other"])),
    (
        "_abc_set_from_iterable",
        p("_abc_set_from_iterable", 2, 2, &["cls", "iterable"]),
    ),
    ("_abc_set_and", p("_abc_set_and", 2, 2, &["self", "other"])),
    ("_abc_set_or", p("_abc_set_or", 2, 2, &["self", "other"])),
    ("_abc_set_sub", p("_abc_set_sub", 2, 2, &["self", "other"])),
    ("_abc_set_rsub", p("_abc_set_rsub", 2, 2, &["self", "other"])),
    ("_abc_set_xor", p("_abc_set_xor", 2, 2, &["self", "other"])),
    (
        "_abc_set_isdisjoint",
        p("_abc_set_isdisjoint", 2, 2, &["self", "other"]),
    ),
    // MutableSet
    (
        "_abc_mutableset_remove",
        p("_abc_mutableset_remove", 2, 2, &["self", "value"]),
    ),
    ("_abc_mutableset_pop", p("_abc_mutableset_pop", 1, 1, &["self"])),
    ("_abc_mutableset_clear", p("_abc_mutableset_clear", 1, 1, &["self"])),
    ("_abc_mutableset_ior", p("_abc_mutableset_ior", 2, 2, &["self", "other"])),
    ("_abc_mutableset_iand", p("_abc_mutableset_iand", 2, 2, &["self", "other"])),
    ("_abc_mutableset_ixor", p("_abc_mutableset_ixor", 2, 2, &["self", "other"])),
    ("_abc_mutableset_isub", p("_abc_mutableset_isub", 2, 2, &["self", "other"])),
    // Sequence
    ("_abc_sequence_iter", p("_abc_sequence_iter", 1, 1, &["self"])),
    (
        "_abc_sequence_contains",
        p("_abc_sequence_contains", 2, 2, &["self", "value"]),
    ),
    (
        "_abc_sequence_reversed",
        p("_abc_sequence_reversed", 1, 1, &["self"]),
    ),
    (
        "_abc_sequence_index",
        p(
            "_abc_sequence_index",
            2,
            4,
            &["self", "value", "start", "stop"],
        ),
    ),
    (
        "_abc_sequence_count",
        p("_abc_sequence_count", 2, 2, &["self", "value"]),
    ),
    // MutableSequence
    (
        "_abc_mutablesequence_append",
        p("_abc_mutablesequence_append", 2, 2, &["self", "value"]),
    ),
    (
        "_abc_mutablesequence_clear",
        p("_abc_mutablesequence_clear", 1, 1, &["self"]),
    ),
    (
        "_abc_mutablesequence_reverse",
        p("_abc_mutablesequence_reverse", 1, 1, &["self"]),
    ),
    (
        "_abc_mutablesequence_extend",
        p("_abc_mutablesequence_extend", 2, 2, &["self", "values"]),
    ),
    (
        "_abc_mutablesequence_pop",
        p("_abc_mutablesequence_pop", 1, 2, &["self", "index"]),
    ),
    (
        "_abc_mutablesequence_remove",
        p("_abc_mutablesequence_remove", 2, 2, &["self", "value"]),
    ),
    (
        "_abc_mutablesequence_iadd",
        p("_abc_mutablesequence_iadd", 2, 2, &["self", "values"]),
    ),
    // MappingView
    (
        "_abc_mappingview_init",
        p("_abc_mappingview_init", 2, 2, &["self", "mapping"]),
    ),
    ("_abc_mappingview_len", p("_abc_mappingview_len", 1, 1, &["self"])),
    ("_abc_mappingview_repr", p("_abc_mappingview_repr", 1, 1, &["self"])),
    // KeysView / ItemsView / ValuesView
    (
        "_abc_keysview_contains",
        p("_abc_keysview_contains", 2, 2, &["self", "key"]),
    ),
    ("_abc_keysview_iter", p("_abc_keysview_iter", 1, 1, &["self"])),
    (
        "_abc_keysview_from_iterable",
        p("_abc_keysview_from_iterable", 2, 2, &["cls", "it"]),
    ),
    (
        "_abc_itemsview_contains",
        p("_abc_itemsview_contains", 2, 2, &["self", "item"]),
    ),
    ("_abc_itemsview_iter", p("_abc_itemsview_iter", 1, 1, &["self"])),
    (
        "_abc_itemsview_from_iterable",
        p("_abc_itemsview_from_iterable", 2, 2, &["cls", "it"]),
    ),
    (
        "_abc_valuesview_contains",
        p("_abc_valuesview_contains", 2, 2, &["self", "value"]),
    ),
    (
        "_abc_valuesview_iter",
        p("_abc_valuesview_iter", 1, 1, &["self"]),
    ),
];

#[cfg(test)]
static TEST_SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    ("_test_probe_getitem", p("_test_probe_getitem", 2, 2, &["self", "key"])),
    (
        "_test_probe_setitem",
        p("_test_probe_setitem", 3, 3, &["self", "key", "value"]),
    ),
    ("_test_probe_delitem", p("_test_probe_delitem", 2, 2, &["self", "key"])),
    ("_test_probe_iter", p("_test_probe_iter", 1, 1, &["self"])),
    ("_test_probe_len", p("_test_probe_len", 1, 1, &["self"])),
    (
        "_test_probe_contains",
        p("_test_probe_contains", 2, 2, &["self", "value"]),
    ),
    (
        "_test_probe_add",
        p("_test_probe_add", 2, 2, &["self", "value"]),
    ),
    (
        "_test_probe_discard",
        p("_test_probe_discard", 2, 2, &["self", "value"]),
    ),
    (
        "_test_probe_init_set",
        p("_test_probe_init_set", 2, 2, &["self", "iterable"]),
    ),
];

#[cfg(not(test))]
static TEST_SPECS: &[(&str, stdlib::FunctionSpec)] = &[];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS
        .iter()
        .chain(TEST_SPECS.iter())
        .find(|(n, _)| *n == name)
        .map(|(_, s)| s)
}

/// The minimum argument count of a native mixin body, used as the function
/// value's arity.
pub(crate) fn min_args(name: &str) -> usize {
    function_spec(name).map_or(1, |spec| spec.min_args)
}
