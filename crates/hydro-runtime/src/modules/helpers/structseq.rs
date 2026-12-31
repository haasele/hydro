//! Struct-sequence engine and CPython layouts shared by os, sys and resource.

use super::super::*;

/// Sequence-field labels plus the named extras of one CPython struct
/// sequence (`os.stat_result`, `os.struct_rusage`, `sys.int_info`).
pub(crate) struct StructSeqLayout {
    /// Dotted spelling used by `repr` and the constructor errors.
    pub(crate) name: &'static str,
    /// Native module owning the class (`os`/`sys`).
    pub(crate) module: &'static str,
    /// Python type spelling (`stat_result`).
    pub(crate) type_name: &'static str,
    /// Labels of the sequence fields, in order.
    pub(crate) sequence: &'static [&'static str],
    /// How many of the trailing sequence fields are unnamed (not attributes).
    pub(crate) unnamed: usize,
    /// Named fields that follow the sequence and are exposed as attributes.
    pub(crate) extras: &'static [&'static str],
}

impl StructSeqLayout {
    pub(crate) fn n_sequence(&self) -> usize {
        self.sequence.len()
    }

    pub(crate) fn n_fields(&self) -> usize {
        self.sequence.len() + self.extras.len()
    }

    /// Indexes of the fields that have a Python attribute name.
    ///
    /// The named part of the sequence comes first; the extras follow the
    /// *whole* sequence, including its unnamed trailing fields, because that is
    /// where their values live (the unnamed `st_atime`/`st_mtime`/`st_ctime`
    /// integer slots precede the named float extras).
    pub(crate) fn named_slots(&self) -> impl Iterator<Item = (usize, &'static str)> {
        let named_sequence = self.sequence.len() - self.unnamed;
        let extras_start = self.sequence.len();
        self.sequence
            .iter()
            .take(named_sequence)
            .copied()
            .enumerate()
            .chain(
                self.extras
                    .iter()
                    .copied()
                    .enumerate()
                    .map(move |(index, name)| (extras_start + index, name)),
            )
    }

    pub(crate) fn slot_for(&self, name: &str) -> Option<usize> {
        self.named_slots()
            .find_map(|(index, candidate)| (candidate == name).then_some(index))
    }
}

/// `os.stat_result`: ten sequence fields, three of them unnamed integer time
/// aliases, followed by the float/ns time fields and the block/device extras.
pub(crate) static STAT_RESULT_LAYOUT: StructSeqLayout = StructSeqLayout {
    name: "os.stat_result",
    module: "os",
    type_name: "stat_result",
    sequence: &[
        "st_mode", "st_ino", "st_dev", "st_nlink", "st_uid", "st_gid", "st_size", "st_atime",
        "st_mtime", "st_ctime",
    ],
    unnamed: 3,
    extras: &[
        "st_atime",
        "st_mtime",
        "st_ctime",
        "st_atime_ns",
        "st_mtime_ns",
        "st_ctime_ns",
        "st_blksize",
        "st_blocks",
        "st_rdev",
    ],
};

/// `os.struct_rusage`: the sixteen `getrusage(2)` counters.
pub(crate) static RUSAGE_LAYOUT: StructSeqLayout = StructSeqLayout {
    name: "os.struct_rusage",
    module: "os",
    type_name: "struct_rusage",
    sequence: &[
        "ru_utime",
        "ru_stime",
        "ru_maxrss",
        "ru_ixrss",
        "ru_idrss",
        "ru_isrss",
        "ru_minflt",
        "ru_majflt",
        "ru_nswap",
        "ru_inblock",
        "ru_oublock",
        "ru_msgsnd",
        "ru_msgrcv",
        "ru_nsignals",
        "ru_nvcsw",
        "ru_nivcsw",
    ],
    unnamed: 0,
    extras: &[],
};

/// `sys.int_info`: the four `PyLong` representation parameters.
pub(crate) static INT_INFO_LAYOUT: StructSeqLayout = StructSeqLayout {
    name: "sys.int_info",
    module: "sys",
    type_name: "int_info",
    sequence: &[
        "bits_per_digit",
        "sizeof_digit",
        "default_max_str_digits",
        "str_digits_check_threshold",
    ],
    unnamed: 0,
    extras: &[],
};

/// `sys.version_info`: the interpreter's five-field version tuple.
pub(crate) static VERSION_INFO_LAYOUT: StructSeqLayout = StructSeqLayout {
    name: "sys.version_info",
    module: "sys",
    type_name: "version_info",
    sequence: &["major", "minor", "micro", "releaselevel", "serial"],
    unnamed: 0,
    extras: &[],
};

/// `sys.hydro_version_info`: the Hydro runtime's own version tuple.
pub(crate) static HYDRO_VERSION_INFO_LAYOUT: StructSeqLayout = StructSeqLayout {
    name: "sys.hydro_version_info",
    module: "sys",
    type_name: "hydro_version_info",
    sequence: &["major", "minor", "micro", "releaselevel", "serial"],
    unnamed: 0,
    extras: &[],
};

/// Instance attribute holding a struct sequence's full value tuple (all
/// fields, including the unnamed and extra ones).
pub(crate) const STRUCTSEQ_VALUES: &str = "_hydro_structseq_values";

/// Cached class for one struct-sequence layout.
pub(crate) fn structseq_class(layout: &'static StructSeqLayout) -> i64 {
    let key = format!("structseq.{}", layout.name);
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    let methods = [
        ("__init__", "structseq.__init__"),
        ("__len__", "structseq.__len__"),
        ("__getitem__", "structseq.__getitem__"),
        ("__iter__", "structseq.__iter__"),
        ("__repr__", "structseq.__repr__"),
        ("__eq__", "structseq.__eq__"),
    ];
    let mut entries = Vec::with_capacity(methods.len());
    let mut values = Vec::with_capacity(methods.len());
    for (attribute, method) in methods {
        let function = value::native_function_new("os", method, 2);
        values.push(function);
        entries.push((attribute.to_string(), function));
    }
    let roots = heap::root_values(&values);
    let class = value::class_new(layout.type_name.to_string(), NONE, entries);
    let class_roots = heap::root_values(&[class]);
    value::class_set_attr(
        class,
        "n_fields".to_string(),
        encode_int(layout.n_fields() as i64),
    );
    value::class_set_attr(
        class,
        "n_sequence_fields".to_string(),
        encode_int(layout.n_sequence() as i64),
    );
    value::class_set_attr(
        class,
        "n_unnamed_fields".to_string(),
        encode_int(layout.unnamed as i64),
    );
    // `__match_args__` lists the named sequence fields only.
    let names: Vec<i64> = layout
        .sequence
        .iter()
        .take(layout.n_sequence() - layout.unnamed)
        .map(|name| value::str_from_bytes(name.as_bytes()))
        .collect();
    let match_args = value::tuple_new(names);
    let match_roots = heap::root_values(&[match_args]);
    value::class_set_attr(class, "__match_args__".to_string(), match_args);
    globals::registry_set(&key, class);
    heap::release_roots(match_roots);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// Builds a struct-sequence instance from the full slot vector.
pub(crate) fn structseq_new(layout: &'static StructSeqLayout, values: Vec<i64>) -> i64 {
    let class = structseq_class(layout);
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance]);
    let tuple = value::tuple_new(values.clone());
    // A CPython struct sequence is a tuple subclass, so its sequence fields
    // are also the instance's tuple view (`tuple()`, `len`, C-API consumers).
    let sequence = if layout.n_sequence() == values.len() {
        tuple
    } else {
        value::tuple_new(values[..layout.n_sequence()].to_vec())
    };
    let all_roots = heap::root_values(&[tuple, sequence]);
    value::instance_setattr(instance, STRUCTSEQ_VALUES.to_string(), tuple);
    value::instance_set_container_payload(instance, sequence);
    for (index, name) in layout.named_slots() {
        value::instance_setattr(instance, name.to_string(), values[index]);
    }
    heap::release_roots(all_roots);
    heap::release_roots(roots);
    instance
}

/// Reads the full slot vector of a struct-sequence instance.
pub(crate) fn structseq_values(instance: i64) -> Option<Vec<i64>> {
    value::instance_attr(instance, STRUCTSEQ_VALUES)
        .and_then(value::as_tuple)
        .map(<[i64]>::to_vec)
}

/// Iterates any Python sequence into a vector, honouring a user object's
/// `__len__`/`__getitem__` (CPython's structseq constructor does the same).
pub(crate) fn structseq_sequence(argument: i64) -> Result<Vec<i64>, i64> {
    if let Some(items) = value::as_tuple(argument) {
        return Ok(items.to_vec());
    }
    if let Some(items) = value::as_list(argument) {
        return Ok(items.to_vec());
    }
    let iterator = iter::iter_new(argument);
    if exc::pending() {
        return Err(NONE);
    }
    let roots = heap::root_values(&[iterator]);
    let mut items = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            heap::release_roots(roots);
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        items.push(item);
    }
    heap::release_roots(roots);
    Ok(items)
}

pub(crate) fn structseq_unexpected_fields() -> i64 {
    exc::raise_with_message(TYPE_ERROR, "got duplicate or unexpected field name(s)")
}

/// `structseq.__init__(self, sequence, dict=None)` for the native layouts.
pub(crate) fn structseq_init(layout: &'static StructSeqLayout, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "structseq() missing self");
    };
    let Some(sequence) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{}(...) constructor requires a sequence", layout.name),
        );
    };
    let mut items = match structseq_sequence(sequence) {
        Ok(items) => items,
        Err(raised) => return raised,
    };
    if items.len() < layout.n_sequence() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{}() takes an at least {}-sequence ({}-sequence given)",
                layout.name,
                layout.n_sequence(),
                items.len()
            ),
        );
    }
    if items.len() > layout.n_fields() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{}() takes an at most {}-sequence ({}-sequence given)",
                layout.name,
                layout.n_fields(),
                items.len()
            ),
        );
    }
    let positional = items.len();
    let mut values = items.clone();
    values.resize(layout.n_fields(), NONE);
    if let Some(dictionary) = args.get(2).copied() {
        if dictionary != NONE {
            let Some(pairs) = value::as_dict(dictionary) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "{}(...) argument 'dict' must be a dict, not {}",
                        layout.name,
                        value::type_name(dictionary)
                    ),
                );
            };
            for (key, item) in pairs.iter().copied() {
                let Some(name) = value::as_str(key) else {
                    return structseq_unexpected_fields();
                };
                // `st_atime` etc. appear twice in the field list (unnamed
                // sequence slot plus named extra); the attribute name maps to
                // the named extra, which `slot_for` selects.
                let Some(slot) = layout.slot_for(name) else {
                    return structseq_unexpected_fields();
                };
                if slot < positional {
                    return structseq_unexpected_fields();
                }
                values[slot] = item;
            }
        }
    }
    // `statresult_new`: an unspecified float time is copied from the integer
    // sequence slot it mirrors.
    if std::ptr::eq(layout, &STAT_RESULT_LAYOUT) {
        for (int_slot, float_slot) in [(7usize, 10usize), (8, 11), (9, 12)] {
            if values[float_slot] == NONE {
                values[float_slot] = values[int_slot];
            }
        }
    }
    let roots = heap::root_values(&values);
    let tuple = value::tuple_new(values.clone());
    let sequence = if layout.n_sequence() == values.len() {
        tuple
    } else {
        value::tuple_new(values[..layout.n_sequence()].to_vec())
    };
    let tuple_roots = heap::root_values(&[tuple, sequence, instance]);
    value::instance_setattr(instance, STRUCTSEQ_VALUES.to_string(), tuple);
    value::instance_set_container_payload(instance, sequence);
    for (index, name) in layout.named_slots() {
        value::instance_setattr(instance, name.to_string(), values[index]);
    }
    heap::release_roots(tuple_roots);
    heap::release_roots(roots);
    items.clear();
    NONE
}

/// Struct-sequence layout for `sys.get_asyncgen_hooks()`.
pub(crate) static ASYNCGEN_HOOKS_LAYOUT: StructSeqLayout = StructSeqLayout {
    name: "asyncgen_hooks",
    module: "sys",
    type_name: "asyncgen_hooks",
    sequence: &["firstiter", "finalizer"],
    unnamed: 0,
    extras: &[],
};

/// Maps a struct-sequence instance back to its layout by class name.
pub(crate) fn structseq_layout_for(instance: i64) -> Option<&'static StructSeqLayout> {
    let class = value::instance_class_value(instance)?;
    let name = value::class_display_name(class)?;
    [
        &STAT_RESULT_LAYOUT,
        &RUSAGE_LAYOUT,
        &INT_INFO_LAYOUT,
        &VERSION_INFO_LAYOUT,
        &HYDRO_VERSION_INFO_LAYOUT,
        &ASYNCGEN_HOOKS_LAYOUT,
    ]
    .into_iter()
    .find(|layout| layout.type_name == name)
}

/// Dispatches the native struct-sequence methods (`structseq.__len__`, ...).
///
/// One shared method set serves every layout; the receiver's class selects
/// the field list, so `os.stat_result` and `sys.int_info` need no separate
/// function values.
pub(crate) fn structseq_method_call(module: &str, function: &str, args: &[i64]) -> Option<i64> {
    if module != "os" {
        return None;
    }
    let method = function.strip_prefix("structseq.")?;
    let layout = args.first().copied().and_then(structseq_layout_for)?;
    Some(match method {
        "__init__" => structseq_init(layout, args),
        "__len__" => encode_int(layout.n_sequence() as i64),
        "__getitem__" => {
            let Some(&instance) = args.first() else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__getitem__' requires a struct sequence",
                ));
            };
            let Some(values) = structseq_values(instance) else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__getitem__' requires a struct sequence",
                ));
            };
            let Some(&key) = args.get(1) else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "__getitem__() missing key",
                ));
            };
            let sequence = value::tuple_new(values[..layout.n_sequence()].to_vec());
            container::subscript(sequence, key)
        }
        "__iter__" => {
            let Some(values) = args.first().copied().and_then(structseq_values) else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__iter__' requires a struct sequence",
                ));
            };
            let sequence = value::tuple_new(values[..layout.n_sequence()].to_vec());
            iter::iter_of(sequence)
        }
        "__repr__" => {
            let Some(values) = args.first().copied().and_then(structseq_values) else {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "descriptor '__repr__' requires a struct sequence",
                ));
            };
            let mut text = format!("{}(", layout.name);
            for (index, name) in layout.sequence.iter().enumerate() {
                if index > 0 {
                    text.push_str(", ");
                }
                text.push_str(name);
                text.push('=');
                text.push_str(&value::to_string(values[index]));
            }
            text.push(')');
            value::str_alloc(text)
        }
        "__eq__" => {
            let Some(left) = args.first().copied().and_then(structseq_values) else {
                return Some(value::NOT_IMPLEMENTED);
            };
            let other = args.get(1).copied().unwrap_or(NONE);
            let right = if let Some(right) = structseq_values(other) {
                right
            } else if let Some(items) = value::as_tuple(other) {
                items.to_vec()
            } else if let Some(items) = value::as_list(other) {
                items.to_vec()
            } else {
                return Some(value::NOT_IMPLEMENTED);
            };
            if right.len() != layout.n_sequence() {
                return Some(FALSE);
            }
            for index in 0..layout.n_sequence() {
                let equal = ops::binop(ops::OP_EQ, left[index], right[index]);
                if exc::pending() {
                    return Some(NONE);
                }
                if !value::truthy(equal) {
                    return Some(FALSE);
                }
            }
            TRUE
        }
        _ => return None,
    })
}
