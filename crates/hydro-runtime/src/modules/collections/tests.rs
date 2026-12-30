#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

#[cfg(test)]
mod ordereddict_tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn text(s: &str) -> i64 {
        value::str_alloc(s.to_string())
    }

    fn number(v: i64) -> i64 {
        value::as_integer(v).expect("integer")
    }

    fn string(v: i64) -> String {
        value::as_str(v).expect("string").to_string()
    }

    /// `OrderedDict([(key, value), ...])`.
    fn ordered(items: &[(&str, i64)]) -> i64 {
        let pairs: Vec<i64> = items
            .iter()
            .map(|(key, value)| value::tuple_new(vec![text(key), int(*value)]))
            .collect();
        call("OrderedDict", &[value::list_new(pairs)])
    }

    fn method(instance: i64, name: &str, args: &[i64]) -> i64 {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(instance);
        argv.extend_from_slice(args);
        let function = format!("OrderedDict.{name}");
        call(&function, &argv)
    }

    fn view_elements(view: i64) -> Vec<i64> {
        let state = value::as_dict_view(view).expect("dict view");
        crate::core::container::dict_view_elements(state).expect("set-like dict view")
    }

    fn keys(instance: i64) -> Vec<String> {
        view_elements(method(instance, "keys", &[]))
            .into_iter()
            .map(string)
            .collect()
    }

    fn pairs(instance: i64) -> Vec<(String, i64)> {
        view_elements(method(instance, "items", &[]))
            .into_iter()
            .map(|pair| {
                let tuple = value::as_tuple(pair).expect("pair tuple");
                (string(tuple[0]), number(tuple[1]))
            })
            .collect()
    }

    #[test]
    fn constructor_preserves_insertion_order() {
        exc::init();
        let od = ordered(&[("b", 2), ("a", 1), ("c", 3)]);
        assert!(!exc::pending());
        assert_eq!(keys(od), vec!["b", "a", "c"]);
        assert_eq!(
            pairs(od),
            vec![
                ("b".to_string(), 2),
                ("a".to_string(), 1),
                ("c".to_string(), 3)
            ]
        );
        assert_eq!(number(method(od, "__len__", &[])), 3);
        assert_eq!(number(method(od, "__getitem__", &[text("a")])), 1);
        assert_eq!(method(od, "__contains__", &[text("c")]), value::TRUE);
        assert_eq!(
            method(od, "__contains__", &[text("z")]),
            value::bool_value(false)
        );
    }

    #[test]
    fn move_to_end_and_popitem_follow_insertion_order() {
        exc::init();
        let od = ordered(&[("a", 1), ("b", 2), ("c", 3)]);
        method(od, "move_to_end", &[text("a")]);
        assert_eq!(keys(od), vec!["b", "c", "a"]);
        method(od, "move_to_end", &[text("a"), value::bool_value(false)]);
        assert_eq!(keys(od), vec!["a", "b", "c"]);

        let last = method(od, "popitem", &[]);
        let last = value::as_tuple(last).expect("popitem tuple");
        assert_eq!(string(last[0]), "c");
        assert_eq!(number(last[1]), 3);
        assert_eq!(keys(od), vec!["a", "b"]);

        let first = method(od, "popitem", &[value::bool_value(false)]);
        let first = value::as_tuple(first).expect("popitem tuple");
        assert_eq!(string(first[0]), "a");
        assert_eq!(keys(od), vec!["b"]);
    }

    #[test]
    fn update_setdefault_copy_clear_and_equality() {
        exc::init();
        let od = ordered(&[("a", 1), ("b", 2)]);
        method(od, "update", &[ordered(&[("b", 20), ("c", 3)])]);
        assert_eq!(
            pairs(od),
            vec![
                ("a".to_string(), 1),
                ("b".to_string(), 20),
                ("c".to_string(), 3)
            ]
        );
        assert_eq!(number(method(od, "setdefault", &[text("d"), int(4)])), 4);
        assert_eq!(number(method(od, "setdefault", &[text("a"), int(99)])), 1);
        assert_eq!(keys(od), vec!["a", "b", "c", "d"]);

        let copied = method(od, "copy", &[]);
        assert_eq!(pairs(copied), pairs(od));
        // OrderedDict equality is order-sensitive between two OrderedDicts.
        assert_eq!(method(od, "__eq__", &[copied]), value::TRUE);
        let reversed = ordered(&[("d", 4), ("c", 3), ("b", 20), ("a", 1)]);
        assert_eq!(method(od, "__eq__", &[reversed]), value::bool_value(false));
        // ... but order-insensitive against a plain dict with the same items.
        let plain = value::dict_new(vec![
            (text("d"), int(4)),
            (text("c"), int(3)),
            (text("b"), int(20)),
            (text("a"), int(1)),
        ]);
        assert_eq!(method(od, "__eq__", &[plain]), value::TRUE);

        method(od, "clear", &[]);
        assert!(keys(od).is_empty());

        let seeded = call(
            "OrderedDict.fromkeys",
            &[
                ordereddict_class(),
                value::list_new(vec![text("x"), text("y")]),
                int(7),
            ],
        );
        assert_eq!(
            pairs(seeded),
            vec![("x".to_string(), 7), ("y".to_string(), 7)]
        );
    }
}

#[cfg(test)]
mod counter_tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn text(s: &str) -> i64 {
        value::str_alloc(s.to_string())
    }

    fn number(v: i64) -> i64 {
        value::as_integer(v).expect("integer")
    }

    fn string(v: i64) -> String {
        value::as_str(v).expect("string").to_string()
    }

    fn words(items: &[&str]) -> i64 {
        value::list_new(items.iter().map(|item| text(item)).collect())
    }

    fn counter(items: &[&str]) -> i64 {
        call("Counter", &[words(items)])
    }

    fn method(instance: i64, name: &str, args: &[i64]) -> i64 {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(instance);
        argv.extend_from_slice(args);
        call(&format!("Counter.{name}"), &argv)
    }

    fn pairs(instance: i64) -> Vec<(String, i64)> {
        let result = method(instance, "items", &[]);
        value::as_list(result)
            .expect("items list")
            .iter()
            .map(|&pair| {
                let tuple = value::as_tuple(pair).expect("pair tuple");
                (string(tuple[0]), number(tuple[1]))
            })
            .collect()
    }

    fn drain(iterator: i64) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let mut item = NONE;
            if iter::iter_next(iterator, &mut item) == 0 {
                break;
            }
            assert!(!exc::pending());
            out.push(string(item));
        }
        out
    }

    #[test]
    fn constructor_counts_iterables_and_preserves_order() {
        exc::init();
        let c = counter(&["b", "a", "b", "c", "b"]);
        assert!(!exc::pending());
        assert_eq!(
            pairs(c),
            vec![
                ("b".to_string(), 3),
                ("a".to_string(), 1),
                ("c".to_string(), 1)
            ]
        );
        assert_eq!(number(method(c, "__len__", &[])), 3);
        assert_eq!(number(method(c, "__getitem__", &[text("b")])), 3);
        // A missing key reads as zero and is not inserted.
        assert_eq!(number(method(c, "__getitem__", &[text("z")])), 0);
        assert_eq!(pairs(c).len(), 3);
        assert_eq!(method(c, "__contains__", &[text("a")]), value::TRUE);
        assert_eq!(
            method(c, "__contains__", &[text("z")]),
            value::bool_value(false)
        );
        assert_eq!(method(c, "__missing__", &[text("z")]), int(0));
        assert_eq!(drain(method(c, "__iter__", &[])), vec!["b", "a", "c"]);
    }

    #[test]
    fn mapping_constructor_and_keywords_add_counts() {
        exc::init();
        let seed = value::dict_new(vec![(text("a"), int(2)), (text("b"), int(-1))]);
        let c = counter_new(&[seed], &[]);
        assert_eq!(pairs(c), vec![("a".to_string(), 2), ("b".to_string(), -1)]);

        let keywords = [("a".to_string(), int(1)), ("c".to_string(), int(4))];
        let combined = counter_new(&[words(&["a", "a"])], &keywords);
        assert!(!exc::pending());
        assert_eq!(
            pairs(combined),
            vec![("a".to_string(), 3), ("c".to_string(), 4)]
        );
    }

    #[test]
    fn item_assignment_update_subtract_and_total() {
        exc::init();
        let c = counter(&["a", "a", "b"]);
        method(c, "__setitem__", &[text("d"), int(5)]);
        assert_eq!(
            pairs(c),
            vec![
                ("a".to_string(), 2),
                ("b".to_string(), 1),
                ("d".to_string(), 5)
            ]
        );
        method(c, "__delitem__", &[text("d")]);
        assert_eq!(pairs(c).len(), 2);
        method(c, "__delitem__", &[text("missing")]);
        assert!(exc::pending());
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        exc::clear();

        method(c, "update", &[words(&["a", "c"])]);
        assert_eq!(
            pairs(c),
            vec![
                ("a".to_string(), 3),
                ("b".to_string(), 1),
                ("c".to_string(), 1)
            ]
        );
        method(c, "subtract", &[words(&["b", "b"])]);
        assert_eq!(
            pairs(c),
            vec![
                ("a".to_string(), 3),
                ("b".to_string(), -1),
                ("c".to_string(), 1)
            ]
        );
        assert_eq!(number(method(c, "total", &[])), 3);

        let empty = counter(&[]);
        assert_eq!(number(method(empty, "total", &[])), 0);
    }

    #[test]
    fn elements_and_most_common_follow_counts_and_insertion_order() {
        exc::init();
        let c = counter(&["b", "a", "b", "c", "b"]);
        assert_eq!(
            drain(method(c, "elements", &[])),
            vec!["b", "b", "b", "a", "c"]
        );

        let all = method(c, "most_common", &[]);
        let rendered: Vec<(String, i64)> = value::as_list(all)
            .expect("most_common list")
            .iter()
            .map(|&pair| {
                let tuple = value::as_tuple(pair).expect("pair tuple");
                (string(tuple[0]), number(tuple[1]))
            })
            .collect();
        assert_eq!(
            rendered,
            vec![
                ("b".to_string(), 3),
                ("a".to_string(), 1),
                ("c".to_string(), 1)
            ]
        );

        let top = method(c, "most_common", &[int(1)]);
        let top = value::as_list(top).expect("most_common list");
        assert_eq!(top.len(), 1);
        let pair = value::as_tuple(top[0]).expect("pair tuple");
        assert_eq!(string(pair[0]), "b");

        let zero = method(c, "most_common", &[int(0)]);
        assert!(value::as_list(zero).expect("list").is_empty());
        let negative = method(c, "most_common", &[int(-3)]);
        assert!(value::as_list(negative).expect("list").is_empty());
    }

    #[test]
    fn addition_and_subtraction_keep_positive_counts() {
        exc::init();
        let left = counter(&["a", "a", "b"]);
        let right = counter(&["a", "c"]);

        let sum = method(left, "__add__", &[right]);
        assert_eq!(
            pairs(sum),
            vec![
                ("a".to_string(), 3),
                ("b".to_string(), 1),
                ("c".to_string(), 1)
            ]
        );

        let difference = method(left, "__sub__", &[right]);
        assert_eq!(
            pairs(difference),
            vec![("a".to_string(), 1), ("b".to_string(), 1)]
        );

        let cancelled = method(left, "__sub__", &[counter(&["a", "a"])]);
        assert_eq!(pairs(cancelled), vec![("b".to_string(), 1)]);

        // Negative counts on the right become positive counts.
        let negative = counter_new(&[value::dict_new(vec![(text("z"), int(-2))])], &[]);
        let combined = method(counter(&["y"]), "__sub__", &[negative]);
        assert_eq!(
            pairs(combined),
            vec![("y".to_string(), 1), ("z".to_string(), 2)]
        );

        // A non-counter operand reports `NotImplemented`.
        assert_eq!(
            method(left, "__add__", &[value::list_new(Vec::new())]),
            value::NOT_IMPLEMENTED
        );
    }

    #[test]
    fn equality_uses_multiset_semantics_and_dict_fallback() {
        exc::init();
        let c = counter(&["a", "a", "b"]);
        assert_eq!(
            method(c, "__eq__", &[counter(&["b", "a", "a"])]),
            value::TRUE
        );
        assert_eq!(
            method(c, "__eq__", &[counter(&["a", "b"])]),
            value::bool_value(false)
        );
        // A zero count equals a missing key against another counter...
        let zeroed = counter_new(&[value::dict_new(vec![(text("a"), int(0))])], &[]);
        assert_eq!(method(zeroed, "__eq__", &[counter(&[])]), value::TRUE);
        // ... but not against a plain dict, which compares item for item.
        assert_eq!(
            method(zeroed, "__eq__", &[value::dict_new(Vec::new())]),
            value::bool_value(false)
        );
        assert_eq!(
            method(
                c,
                "__eq__",
                &[value::dict_new(vec![
                    (text("a"), int(2)),
                    (text("b"), int(1))
                ])]
            ),
            value::TRUE
        );
        assert_eq!(
            method(c, "__ne__", &[counter(&["a", "a", "b"])]),
            value::bool_value(false)
        );
        assert_eq!(method(c, "__eq__", &[int(1)]), value::NOT_IMPLEMENTED);
    }

    #[test]
    fn copy_repr_and_dict_membership() {
        exc::init();
        let c = counter(&["a", "a", "b"]);
        assert_eq!(
            value::repr(c),
            "Counter({'a': 2, 'b': 1})",
            "repr uses the counter representation"
        );
        assert_eq!(value::to_string(c), "Counter({'a': 2, 'b': 1})");
        assert_eq!(
            value::repr(counter(&[])),
            "Counter()",
            "empty counters render like dicts"
        );

        let copied = method(c, "copy", &[]);
        assert_eq!(pairs(copied), pairs(c));
        method(copied, "__setitem__", &[text("c"), int(9)]);
        assert_eq!(pairs(c).len(), 2, "copy must not share counts");

        method(copied, "clear", &[]);
        assert!(pairs(copied).is_empty());

        let key = text("a");
        assert_eq!(number(method(c, "get", &[key])), 2);
        assert_eq!(method(c, "get", &[text("z")]), NONE);
        assert_eq!(method(c, "get", &[text("z"), int(7)]), int(7));
        assert_eq!(method(c, "setdefault", &[text("z"), int(4)]), int(4));
        assert_eq!(number(method(c, "get", &[text("z")])), 4);
        let popped = method(c, "pop", &[text("z")]);
        assert_eq!(number(popped), 4);
        let popped_default = method(c, "pop", &[text("z"), int(0)]);
        assert_eq!(number(popped_default), 0);

        // `Counter` is a `dict` subclass.
        let dict_function = value::builtin_function_new(hydro_ir::Builtin::Dict);
        assert_eq!(
            crate::core::builtins::isinstance(c, dict_function),
            value::TRUE
        );
        assert!(value::is_subclass_of(
            counter_class(),
            value::type_class(value::dict_new(Vec::new()))
        ));
        assert_eq!(value::type_name_of(c), "Counter");
    }
}

#[cfg(test)]
mod userdict_tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn text(s: &str) -> i64 {
        value::str_alloc(s.to_string())
    }

    fn number(v: i64) -> i64 {
        value::as_integer(v).expect("integer")
    }

    fn string(v: i64) -> String {
        value::as_str(v).expect("string").to_string()
    }

    fn construct(source: Option<i64>) -> i64 {
        match source {
            Some(source) => crate::core::builtins::call(userdict_class(), 1, [source].as_ptr()),
            None => crate::core::builtins::call(userdict_class(), 0, std::ptr::null()),
        }
    }

    fn method(instance: i64, name: &str, args: &[i64]) -> i64 {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(instance);
        argv.extend_from_slice(args);
        call(&format!("UserDict.{name}"), &argv)
    }

    #[test]
    fn userdict_is_a_cached_class_with_mapping_methods() {
        exc::init();
        let class = userdict_class();
        assert_eq!(class, userdict_class(), "class identity is cached");
        assert_eq!(
            value::as_class(class)
                .map(|state| state.name.clone())
                .as_deref(),
            Some("UserDict")
        );
        for name in [
            "__init__",
            "__getitem__",
            "__setitem__",
            "__delitem__",
            "__iter__",
            "__len__",
            "__contains__",
            "__repr__",
            "get",
            "keys",
            "values",
            "items",
            "update",
            "pop",
            "popitem",
            "setdefault",
            "copy",
            "clear",
        ] {
            assert!(
                value::class_lookup(class, name).is_some(),
                "UserDict.{name} missing"
            );
        }
        assert!(!exc::pending());
    }

    #[test]
    fn userdict_initialises_from_a_mapping_and_keywords() {
        exc::init();
        let source = value::dict_new(vec![(text("a"), int(1))]);
        let instance = construct(Some(source));
        assert!(!exc::pending());
        assert_eq!(value::type_name_of(instance), "UserDict");
        assert_eq!(number(method(instance, "__len__", &[])), 1);
        assert_eq!(number(method(instance, "__getitem__", &[text("a")])), 1);
        assert_eq!(string(method(instance, "__repr__", &[])), "{'a': 1}");

        // `data` is the public backing dict (`pprint` formats through it).
        let data = value::instance_attr(instance, "data").expect("data attribute");
        assert_eq!(
            value::as_dict(data).expect("data is a dict").len(),
            1,
            "data holds the mapping entries"
        );

        // Keyword entries are data keys: `UserDict(**{'k': 3})`.
        let keyword = [text("k"), int(3)];
        let with_keyword = crate::core::builtins::call_kw(
            userdict_class(),
            0,
            std::ptr::null(),
            1,
            keyword.as_ptr(),
        );
        assert!(!exc::pending());
        assert_eq!(number(method(with_keyword, "__getitem__", &[text("k")])), 3);
    }

    #[test]
    fn userdict_mutation_and_views_match_a_mapping() {
        exc::init();
        let instance = construct(None);
        assert_eq!(string(method(instance, "__repr__", &[])), "{}");

        method(instance, "__setitem__", &[text("b"), int(2)]);
        method(instance, "__setitem__", &[text("a"), int(1)]);
        assert_eq!(number(method(instance, "__len__", &[])), 2);
        assert_eq!(method(instance, "__contains__", &[text("a")]), value::TRUE);
        assert_eq!(method(instance, "__contains__", &[text("z")]), value::FALSE);
        assert_eq!(number(method(instance, "get", &[text("z"), int(9)])), 9);

        // Insertion order is the backing dict's order.
        let keys = method(instance, "keys", &[]);
        let keys: Vec<String> = value::as_list(keys)
            .expect("keys list")
            .iter()
            .map(|key| string(*key))
            .collect();
        assert_eq!(keys, vec!["b".to_string(), "a".to_string()]);

        let items = method(instance, "items", &[]);
        let first = value::as_list(items).expect("items list")[0];
        let pair = value::as_tuple(first).expect("pair");
        assert_eq!(string(pair[0]), "b");
        assert_eq!(number(pair[1]), 2);

        // `setdefault` inserts once, then answers the stored value.
        assert_eq!(
            number(method(instance, "setdefault", &[text("c"), int(3)])),
            3
        );
        assert_eq!(
            number(method(instance, "setdefault", &[text("c"), int(4)])),
            3
        );
        // `update` merges a mapping and keeps existing keys.
        let incoming = value::dict_new(vec![(text("a"), int(10)), (text("d"), int(4))]);
        method(instance, "update", &[incoming]);
        assert_eq!(number(method(instance, "__getitem__", &[text("a")])), 10);
        assert_eq!(number(method(instance, "__getitem__", &[text("d")])), 4);

        // `pop` honours a default, `popitem` pops the first key.
        assert_eq!(number(method(instance, "pop", &[text("nope"), int(7)])), 7);
        let popped = method(instance, "popitem", &[]);
        let pair = value::as_tuple(popped).expect("popitem pair");
        assert_eq!(string(pair[0]), "b");
        assert_eq!(number(pair[1]), 2);

        // A copy is an independent UserDict with equal contents.
        let copy = method(instance, "copy", &[]);
        assert_eq!(value::type_name_of(copy), "UserDict");
        assert_eq!(method(copy, "__eq__", &[instance]), value::TRUE);
        method(copy, "clear", &[]);
        assert_eq!(number(method(copy, "__len__", &[])), 0);
        assert_eq!(number(method(instance, "__len__", &[])), 3);
        assert!(!exc::pending());
    }

    #[test]
    fn userdict_popitem_rejects_extra_arguments() {
        exc::init();
        let instance = construct(None);
        method(instance, "__setitem__", &[text("a"), int(1)]);
        method(instance, "popitem", &[int(42)]);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();

        // The rejected call did not mutate the mapping.
        assert_eq!(number(method(instance, "__len__", &[])), 1);
        let popped = method(instance, "popitem", &[]);
        let pair = value::as_tuple(popped).expect("popitem pair");
        assert_eq!(string(pair[0]), "a");
        assert_eq!(number(pair[1]), 1);
        assert!(!exc::pending());
    }

    #[test]
    fn userdict_missing_keys_raise_key_error() {
        exc::init();
        let instance = construct(None);
        method(instance, "__getitem__", &[text("missing")]);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        exc::clear();

        exc::init();
        let instance = construct(None);
        method(instance, "pop", &[text("missing")]);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        exc::clear();

        exc::init();
        let instance = construct(None);
        method(instance, "popitem", &[]);
        assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
        exc::clear();
    }
}

#[cfg(test)]
mod user_sequence_tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn text(s: &str) -> i64 {
        value::str_alloc(s.to_string())
    }

    fn number(v: i64) -> i64 {
        value::as_integer(v).expect("integer")
    }

    fn string(v: i64) -> String {
        value::as_str(v).expect("string").to_string()
    }

    fn make_list(items: &[i64]) -> i64 {
        let source = value::list_new(items.to_vec());
        crate::core::builtins::call(userlist_class(), 1, [source].as_ptr())
    }

    fn lmethod(instance: i64, name: &str, args: &[i64]) -> i64 {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(instance);
        argv.extend_from_slice(args);
        call(&format!("UserList.{name}"), &argv)
    }

    fn make_string(content: i64) -> i64 {
        crate::core::builtins::call(userstring_class(), 1, [content].as_ptr())
    }

    fn smethod(instance: i64, name: &str, args: &[i64]) -> i64 {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(instance);
        argv.extend_from_slice(args);
        call(&format!("UserString.{name}"), &argv)
    }

    #[test]
    fn userlist_wraps_a_real_list_with_identity_repr() {
        exc::init();
        let class = userlist_class();
        assert_eq!(class, userlist_class());
        assert_eq!(
            value::as_class(class)
                .map(|state| state.name.clone())
                .as_deref(),
            Some("UserList")
        );
        // The `pprint` dispatch key exists and is a class member value.
        assert!(value::class_lookup(class, "__repr__").is_some());

        let instance = make_list(&[int(1), int(2), int(3)]);
        assert!(!exc::pending());
        assert_eq!(value::type_name_of(instance), "UserList");
        assert_eq!(string(lmethod(instance, "__repr__", &[])), "[1, 2, 3]");
        assert_eq!(number(lmethod(instance, "__len__", &[])), 3);
        assert_eq!(number(lmethod(instance, "__getitem__", &[int(1)])), 2);
        assert_eq!(lmethod(instance, "__contains__", &[int(2)]), value::TRUE);
        assert_eq!(lmethod(instance, "__contains__", &[int(9)]), value::FALSE);
        // `data` is the public backing list, mutated in place.
        let data = value::instance_attr(instance, "data").expect("data");
        assert_eq!(value::as_list(data).expect("list data").len(), 3);
        lmethod(instance, "append", &[int(4)]);
        assert_eq!(value::as_list(data).expect("list data").len(), 4);
    }

    #[test]
    fn userlist_mutation_methods_work_and_keep_data_in_sync() {
        exc::init();
        let instance = make_list(&[int(1), int(2), int(3)]);
        lmethod(instance, "__setitem__", &[int(0), int(9)]);
        assert_eq!(number(lmethod(instance, "__getitem__", &[int(0)])), 9);
        lmethod(instance, "__delitem__", &[int(2)]);
        assert_eq!(string(lmethod(instance, "__repr__", &[])), "[9, 2]");

        lmethod(instance, "insert", &[int(1), int(5)]);
        assert_eq!(string(lmethod(instance, "__repr__", &[])), "[9, 5, 2]");
        assert_eq!(number(lmethod(instance, "pop", &[])), 2);
        lmethod(instance, "remove", &[int(5)]);
        assert_eq!(string(lmethod(instance, "__repr__", &[])), "[9]");

        let other = make_list(&[int(7), int(8)]);
        lmethod(instance, "extend", &[other]);
        assert_eq!(number(lmethod(instance, "__len__", &[])), 3);
        assert_eq!(number(lmethod(instance, "count", &[int(8)])), 1);
        assert_eq!(number(lmethod(instance, "index", &[int(8)])), 2);
        lmethod(instance, "reverse", &[]);
        assert_eq!(string(lmethod(instance, "__repr__", &[])), "[8, 7, 9]");
        lmethod(instance, "clear", &[]);
        assert_eq!(string(lmethod(instance, "__repr__", &[])), "[]");

        // `sort` delegates to the runtime's real list sort.
        let sortable = make_list(&[int(3), int(1), int(2)]);
        lmethod(sortable, "sort", &[]);
        assert!(!exc::pending(), "sort delegation raised");
        assert_eq!(string(lmethod(sortable, "__repr__", &[])), "[1, 2, 3]");

        // Equality, copy independence and the operator forms.
        let left = make_list(&[int(1), int(2)]);
        let right = make_list(&[int(1), int(2)]);
        assert_eq!(lmethod(left, "__eq__", &[right]), value::TRUE);
        let copy = lmethod(left, "copy", &[]);
        lmethod(copy, "append", &[int(3)]);
        assert_eq!(number(lmethod(left, "__len__", &[])), 2);
        assert_eq!(number(lmethod(copy, "__len__", &[])), 3);
        let sum = lmethod(left, "__add__", &[right]);
        assert_eq!(number(lmethod(sum, "__len__", &[])), 4);
        let repeated = lmethod(left, "__mul__", &[int(2)]);
        assert_eq!(string(lmethod(repeated, "__repr__", &[])), "[1, 2, 1, 2]");
        lmethod(left, "__iadd__", &[right]);
        assert_eq!(number(lmethod(left, "__len__", &[])), 4);
        assert!(!exc::pending());
    }

    /// `UserList` compares like its backing list, and a wrapper whose data
    /// contain the other wrapper raises `RecursionError` for every operator
    /// instead of descending forever (CPython's `test_richcmp.test_recursion`).
    #[test]
    fn userlist_rich_comparisons_delegate_to_the_backing_list() {
        exc::init();
        let left = make_list(&[int(1), int(2)]);
        let right = make_list(&[int(1), int(3)]);
        assert_eq!(ops::binop(ops::OP_LT, left, right), value::TRUE);
        assert_eq!(ops::binop(ops::OP_LE, left, right), value::TRUE);
        assert_eq!(ops::binop(ops::OP_EQ, left, right), value::FALSE);
        assert_eq!(ops::binop(ops::OP_NE, left, right), value::TRUE);
        assert_eq!(ops::binop(ops::OP_GT, left, right), value::FALSE);
        assert_eq!(ops::binop(ops::OP_GE, left, right), value::FALSE);
        assert_eq!(ops::binop(ops::OP_GT, right, left), value::TRUE);
        assert_eq!(lmethod(left, "__lt__", &[right]), value::TRUE);
        assert_eq!(lmethod(right, "__lt__", &[left]), value::FALSE);
        assert_eq!(
            ops::binop(ops::OP_EQ, left, make_list(&[int(1), int(2)])),
            value::TRUE
        );

        // A plain list is the `__cast` operand on either side, exactly like
        // CPython's `self.data < other`.
        let plain = value::list_new(vec![int(1), int(2)]);
        assert_eq!(ops::binop(ops::OP_EQ, left, plain), value::TRUE);
        assert_eq!(ops::binop(ops::OP_EQ, plain, left), value::TRUE);
        assert_eq!(ops::binop(ops::OP_LE, plain, left), value::TRUE);
        assert_eq!(ops::binop(ops::OP_LT, plain, right), value::TRUE);

        // Ordering against a non-sequence reports the backing list's type
        // error, not a `UserList` one.
        ops::binop(ops::OP_LT, left, int(1));
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'<' not supported between instances of 'list' and 'int'"
        );
        exc::clear();
    }

    #[test]
    fn userlist_ordering_of_recursive_wrappers_raises_recursion_error() {
        exc::init();
        let first = make_list(&[]);
        let second = make_list(&[]);
        lmethod(first, "append", &[second]);
        lmethod(second, "append", &[first]);
        for op in [
            ops::OP_EQ,
            ops::OP_NE,
            ops::OP_LT,
            ops::OP_LE,
            ops::OP_GT,
            ops::OP_GE,
        ] {
            ops::binop(op, first, second);
            assert_eq!(
                exc::pending_tag(),
                crate::exc::RECURSION_ERROR as i64,
                "operator {op} did not report recursion"
            );
            exc::clear();
        }
        // The recursion guards unwind, so ordinary comparisons keep working
        // after the aborted ones.
        let small = make_list(&[int(1)]);
        let large = make_list(&[int(2)]);
        assert_eq!(ops::binop(ops::OP_LT, small, large), value::TRUE);
        assert_eq!(ops::binop(ops::OP_EQ, small, small), value::TRUE);
    }

    #[test]
    fn userstring_wraps_text_and_delegates_string_methods() {
        exc::init();
        let class = userstring_class();
        assert_eq!(class, userstring_class());
        assert_eq!(
            value::as_class(class)
                .map(|state| state.name.clone())
                .as_deref(),
            Some("UserString")
        );
        assert!(value::class_lookup(class, "__repr__").is_some());

        let instance = make_string(text("abc"));
        assert!(!exc::pending());
        assert_eq!(value::type_name_of(instance), "UserString");
        assert_eq!(string(smethod(instance, "__repr__", &[])), "'abc'");
        assert_eq!(number(smethod(instance, "__len__", &[])), 3);

        let part = smethod(instance, "__getitem__", &[int(1)]);
        assert_eq!(value::type_name_of(part), "UserString");
        assert_eq!(string(smethod(part, "__repr__", &[])), "'b'");
        assert_eq!(smethod(instance, "__contains__", &[text("b")]), value::TRUE);
        assert_eq!(smethod(instance, "__eq__", &[text("abc")]), value::TRUE);
        assert_eq!(smethod(instance, "__eq__", &[text("abd")]), value::FALSE);

        let joined = smethod(instance, "__add__", &[text("d")]);
        assert_eq!(string(smethod(joined, "__repr__", &[])), "'abcd'");
        let repeated = smethod(instance, "__mul__", &[int(2)]);
        assert_eq!(string(smethod(repeated, "__repr__", &[])), "'abcabc'");

        // Delegated pure-`str` methods re-wrap their `str` result...
        let upper = smethod(instance, "upper", &[]);
        assert_eq!(value::type_name_of(upper), "UserString");
        assert_eq!(string(smethod(upper, "__repr__", &[])), "'ABC'");
        assert_eq!(number(smethod(instance, "find", &[text("c")])), 2);
        assert_eq!(smethod(instance, "startswith", &[text("ab")]), value::TRUE);
        // ...while `join`/`encode`/`split` keep CPython's plain result types.
        let joined_text = smethod(
            instance,
            "join",
            &[value::list_new(vec![text("x"), text("y")])],
        );
        assert_eq!(value::as_str(joined_text), Some("xabcy"));
        let encoded = smethod(instance, "encode", &[]);
        assert_eq!(value::as_bytes(encoded), Some(b"abc".as_slice()));
        let parts = smethod(instance, "split", &[text("b")]);
        let parts = value::as_list(parts).expect("split list");
        assert_eq!(string(parts[0]), "a");
        assert_eq!(string(parts[1]), "c");
        assert!(!exc::pending());
    }

    /// CPython's `UserString.__hash__` hashes the backing `str`; the class
    /// must define it explicitly so `__eq__` does not leave it unhashable.
    #[test]
    fn userstring_hashing_follows_the_backing_text() {
        exc::init();
        let left = make_string(text("abc"));
        let right = make_string(text("abc"));
        let other = make_string(text("abd"));
        assert!(!exc::pending());
        let hash = crate::core::builtins::hash(left);
        assert!(!exc::pending(), "hash(UserString) raised");
        // A string hash is a full SipHash value beyond the tagged range, so the
        // results are distinct `BigInt` objects that compare by number.
        let hash_number = value::as_integer(hash).expect("hash is an integer");
        assert_eq!(
            value::as_integer(smethod(left, "__hash__", &[])),
            Some(hash_number)
        );
        assert_eq!(
            value::as_integer(crate::core::builtins::hash(right)),
            Some(hash_number)
        );
        assert_ne!(
            value::as_integer(crate::core::builtins::hash(other)),
            Some(hash_number)
        );
        // The class owns a real method, not the implicit `__hash__ = None`.
        let entry = value::class_lookup(userstring_class(), "__hash__");
        let Some(value::ClassEntry::Method(_, function)) = entry else {
            panic!("UserString.__hash__ is not a method");
        };
        // An unbound call takes the module dispatcher, which needs the
        // supplemental spec.
        let unbound = crate::core::builtins::call(function, 1, [left].as_ptr());
        assert!(!exc::pending());
        assert_eq!(value::as_integer(unbound), Some(hash_number));
    }

    #[test]
    fn collections_constant_hook_materialises_every_container_class() {
        exc::init();
        for name in [
            "UserDict",
            "UserList",
            "UserString",
            "OrderedDict",
            "Counter",
        ] {
            let class = constant(name);
            assert!(!exc::pending(), "collections.{name} raised");
            assert!(
                value::as_class(class).is_some(),
                "collections.{name} not a class"
            );
        }
        assert_eq!(constant("UserDict"), userdict_class());
        assert_eq!(constant("UserList"), userlist_class());
        assert_eq!(constant("UserString"), userstring_class());
        exc::init();
        let _ = constant("NoSuchName");
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        exc::clear();
    }
}

#[cfg(test)]
mod pprint_dispatch_tests {
    use super::*;

    /// `Lib/pprint.py` resolves `collections.UserDict`, `UserList` and
    /// `UserString` through its `import collections as _collections` alias and
    /// registers `_dispatch[cls.__repr__] = handler` for each. A native
    /// constructor function in that slot raises
    /// `AttributeError: 'function' object has no attribute '__repr__'`, so both
    /// spellings must hand out the one cached class and the class must carry a
    /// real `__repr__` member.
    fn attr(obj: i64, name: &str) -> i64 {
        methods::getattr(obj, name.as_ptr(), name.len())
    }

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn text(s: &str) -> i64 {
        value::str_alloc(s.to_string())
    }

    #[test]
    fn wrapper_classes_are_the_cached_class_on_both_module_spellings() {
        exc::init();
        for (name, cached) in [
            ("UserDict", userdict_class as fn() -> i64),
            ("UserList", userlist_class as fn() -> i64),
            ("UserString", userstring_class as fn() -> i64),
        ] {
            let class = crate::modules::module_get_by_name("collections", name);
            assert!(!exc::pending(), "collections.{name} raised");
            assert!(
                value::as_class(class).is_some(),
                "collections.{name} is a {} rather than a class",
                value::type_name(class)
            );
            assert_eq!(class, cached(), "collections.{name} identity");
            assert_eq!(
                crate::modules::module_get_by_name("collections", name),
                class,
                "repeated reads must share the cached class"
            );
            // `pprint` reads the names off its `_collections` alias; the
            // accelerator spelling must be the same object.
            let accelerator = crate::modules::module_get_by_name("_collections", name);
            assert!(!exc::pending(), "_collections.{name} raised");
            assert_eq!(accelerator, class, "_collections.{name} identity");
            assert_eq!(constant(name), class, "constant hook identity");
        }
        assert!(!exc::pending());
    }

    #[test]
    fn wrapper_classes_expose_the_pprint_repr_dispatch_key() {
        exc::init();
        // `pprint.PrettyPrinter._dispatch` is a plain dict keyed by the class
        // descriptor: `_dispatch[cls.__repr__] = handler`.
        let dispatch = value::dict_new(Vec::new());
        let handler = value::native_function_new("pprint", "_pprint_wrapper", 0);
        for name in ["UserDict", "UserList", "UserString"] {
            let class = crate::modules::module_get_by_name("_collections", name);
            // `pprint` keys its dispatch table by `type(obj).__repr__`; the
            // class stores a callable entry (a method, or a function
            // attribute when the wrapper needs a Rust trampoline) that
            // supports stable identity for the dispatch key.
            let entry = value::class_lookup(class, "__repr__");
            let callable = match entry {
                Some(value::ClassEntry::Method(MethodKind::Normal, function)) => {
                    value::as_function(function).is_some()
                }
                Some(value::ClassEntry::Attr(item)) => value::as_function(item).is_some(),
                _ => false,
            };
            assert!(
                callable,
                "_collections.{name}.__repr__ must be a callable class entry"
            );
            let key = attr(class, "__repr__");
            assert!(!exc::pending(), "_collections.{name}.__repr__ raised");
            assert!(
                value::as_function(key).is_some(),
                "_collections.{name}.__repr__ is not callable"
            );
            container::dict_set(dispatch, key, handler);
            assert!(!exc::pending(), "_dispatch[{name}.__repr__] raised");
            let pairs = value::as_dict(dispatch).expect("dispatch dict");
            assert!(
                container::dict_find(pairs, key).is_some(),
                "_dispatch[{name}.__repr__] lost its key"
            );
        }
        assert!(!exc::pending());
    }

    #[test]
    fn wrapper_instances_survive_the_pprint_type_repr_lookup() {
        exc::init();
        let cases = [
            ("UserDict", value::dict_new(vec![(text("a"), int(1))])),
            ("UserList", value::list_new(vec![int(1), int(2)])),
            ("UserString", text("abc")),
        ];
        for (name, argument) in cases {
            let class = crate::modules::module_get_by_name("collections", name);
            let instance = crate::core::builtins::call(class, 1, [argument].as_ptr());
            assert!(!exc::pending(), "{name}() raised");
            assert_eq!(value::type_class(instance), class, "type({name}())");
            // `pprint` probes `type(object).__repr__` for every value; the
            // probe must not raise and must stay reachable on the class.
            let probe = attr(value::type_class(instance), "__repr__");
            assert!(!exc::pending(), "type({name}()).__repr__ raised");
            assert!(value::as_function(probe).is_some());
            // The generic fallback renders through the same member.
            assert!(!value::repr(instance).is_empty());
        }
        assert!(!exc::pending());
    }
}

#[cfg(test)]
mod namedtuple_tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn text(s: &str) -> i64 {
        value::str_alloc(s.to_string())
    }

    fn namedtuple_class() -> i64 {
        call("namedtuple", &[text("T"), text("a b")])
    }

    fn point(class: i64) -> i64 {
        crate::core::builtins::call(class, 2, [int(1), int(2)].as_ptr())
    }

    fn invoke(instance: i64, name: &str, args: &[i64]) -> i64 {
        crate::core::methods::call(
            instance,
            name.as_ptr(),
            name.len(),
            args.len(),
            args.as_ptr(),
        )
    }

    #[test]
    fn namedtuple_str_and_repr_use_the_generated_repr() {
        exc::init();
        let class = namedtuple_class();
        assert!(!exc::pending(), "namedtuple() raised");
        let tuple = point(class);
        assert!(!exc::pending(), "T(1, 2) raised");

        // `print(T(1, 2))` / `str(T(1, 2))`: the class inherits
        // `object.__str__` through the native `tuple` base. Calling that slot
        // re-entered `to_string` and overflowed the stack; CPython's slot
        // delegates to the generated `__repr__` instead.
        assert_eq!(value::to_string(tuple), "T(a=1, b=2)");
        assert!(!exc::pending(), "str() raised");
        assert_eq!(value::repr(tuple), "T(a=1, b=2)");
        assert!(!exc::pending(), "repr() raised");

        // Field values are rendered with `repr`, so strings stay quoted.
        let labeled =
            crate::core::builtins::call(namedtuple_class(), 2, [text("x"), text("y")].as_ptr());
        assert_eq!(value::to_string(labeled), "T(a='x', b='y')");
        assert!(!exc::pending());
    }

    #[test]
    fn namedtuple_sequence_surface_survives() {
        exc::init();
        let class = namedtuple_class();
        let tuple = point(class);

        assert_eq!(
            value::as_integer(invoke(tuple, "__getitem__", &[int(0)])),
            Some(1)
        );
        assert_eq!(value::as_integer(invoke(tuple, "__len__", &[])), Some(2));

        let fields = crate::core::methods::getattr(class, b"_fields".as_ptr(), 7);
        let fields: Vec<String> = value::as_tuple(fields)
            .expect("_fields tuple")
            .iter()
            .map(|&name| value::as_str(name).expect("field name").to_string())
            .collect();
        assert_eq!(fields, vec!["a".to_string(), "b".to_string()]);

        // `_asdict` keeps declaration order.
        let mapping = invoke(tuple, "_asdict", &[]);
        let pairs = value::as_dict(mapping).expect("_asdict dict");
        assert_eq!(pairs.len(), 2);
        assert_eq!(value::as_str(pairs[0].0), Some("a"));
        assert_eq!(value::as_integer(pairs[0].1), Some(1));

        // `_replace(a=9)` builds a copy with the named field changed.
        let Some(value::ClassEntry::Method(_, replace)) = value::class_lookup(class, "_replace")
        else {
            panic!("_replace is not a class method");
        };
        let keyword = [text("a"), int(9)];
        let replaced =
            crate::core::builtins::call_kw(replace, 1, [tuple].as_ptr(), 1, keyword.as_ptr());
        assert!(!exc::pending(), "_replace raised");
        assert_eq!(value::to_string(replaced), "T(a=9, b=2)");

        // Equality against another instance of the same shape.
        let same = point(class);
        assert_eq!(invoke(tuple, "__eq__", &[same]), value::TRUE);
        assert_eq!(invoke(tuple, "__eq__", &[replaced]), value::FALSE);
        assert!(!exc::pending());
    }

    #[test]
    fn namedtuple_new_is_an_implicit_static_method_for_subclasses() {
        exc::init();
        let base = namedtuple_class();
        assert!(!exc::pending(), "namedtuple() raised");
        let base_roots = heap::root_values(std::slice::from_ref(&base));

        // The generated class owns `__new__`; it is a static method, so a
        // class read hands back the function itself, unbound.
        let Some(value::ClassEntry::Method(kind, new)) = value::class_lookup(base, "__new__")
        else {
            panic!("namedtuple class has no __new__ entry");
        };
        assert_eq!(kind, MethodKind::Staticmethod);
        assert_eq!(
            crate::core::methods::getattr(base, b"__new__".as_ptr(), 7),
            new
        );
        // `super().__new__` must resolve the generated constructor, not the
        // native `tuple.__new__` allocator.
        assert_eq!(value::class_lookup_owner(base, "__new__"), Some(base));

        // The explicit-class call `super().__new__(cls, a, b)` lowers to a
        // call of the static function value with the subclass as `cls`.
        let subclass = value::class_new_full("T".to_string(), base, Vec::new(), Vec::new());
        let roots = heap::root_values(&[subclass]);
        let args = [subclass, int(1), int(2)];
        let instance = crate::core::builtins::call(new, args.len(), args.as_ptr());
        assert!(!exc::pending(), "super().__new__ equivalent raised");
        let instance_roots = heap::root_values(std::slice::from_ref(&instance));
        assert_eq!(value::type_class(instance), subclass);
        // Field values live in the tuple payload and are read through the
        // `_tuplegetter` descriptors, so read them with a normal attribute load.
        let field_a = crate::core::methods::getattr(instance, b"a".as_ptr(), 1);
        assert_eq!(value::as_integer(field_a), Some(1));
        let field_b = crate::core::methods::getattr(instance, b"b".as_ptr(), 1);
        assert_eq!(value::as_integer(field_b), Some(2));
        heap::release_roots(instance_roots);

        // A short buffer is rejected by the module guard before it is read.
        let short = [subclass, int(3)];
        let rejected = crate::core::builtins::call(new, short.len(), short.as_ptr());
        assert_eq!(rejected, NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();

        // Plain construction still routes through the generated class.
        let plain_args = [int(3), int(4)];
        let plain = crate::core::builtins::call(base, plain_args.len(), plain_args.as_ptr());
        assert!(!exc::pending(), "NT(3, 4) raised");
        let plain_roots = heap::root_values(std::slice::from_ref(&plain));
        assert_eq!(value::type_class(plain), base);
        let plain_a = crate::core::methods::getattr(plain, b"a".as_ptr(), 1);
        assert_eq!(value::as_integer(plain_a), Some(3));
        let plain_b = crate::core::methods::getattr(plain, b"b".as_ptr(), 1);
        assert_eq!(value::as_integer(plain_b), Some(4));
        heap::release_roots(plain_roots);
        heap::release_roots(roots);
        heap::release_roots(base_roots);
    }
}

#[cfg(test)]
mod count_elements_tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn text(s: &str) -> i64 {
        value::str_alloc(s.to_string())
    }

    fn count_of(pairs: &[(i64, i64)], key: i64) -> Option<i64> {
        pairs
            .iter()
            .find(|(existing, _)| *existing == key)
            .and_then(|(_, count)| value::as_integer(*count))
    }

    #[test]
    fn counts_into_a_plain_dict() {
        exc::init();
        let mapping = value::dict_new(Vec::new());
        let iterable = value::list_new(vec![int(1), int(1), int(2)]);
        let result = call("_count_elements", &[mapping, iterable]);
        assert_eq!(result, NONE);
        assert!(!exc::pending(), "_count_elements raised");

        let pairs = value::as_dict(mapping).expect("dict").to_vec();
        assert_eq!(count_of(&pairs, int(1)), Some(2));
        assert_eq!(count_of(&pairs, int(2)), Some(1));

        // A second pass accumulates on top of the existing counts.
        let iterable = value::list_new(vec![int(2)]);
        call("_count_elements", &[mapping, iterable]);
        let pairs = value::as_dict(mapping).expect("dict").to_vec();
        assert_eq!(count_of(&pairs, int(1)), Some(2));
        assert_eq!(count_of(&pairs, int(2)), Some(2));
        assert!(!exc::pending());
    }

    #[test]
    fn counts_into_a_counter() {
        exc::init();
        let counter = call("Counter", &[]);
        assert!(!exc::pending(), "Counter() raised");
        let iterable = value::list_new(vec![text("a"), text("a"), text("b")]);
        let result = call("_count_elements", &[counter, iterable]);
        assert_eq!(result, NONE);
        assert!(!exc::pending(), "_count_elements raised");
        assert_eq!(
            value::as_integer(counter_count(counter, text("a"))),
            Some(2)
        );
        assert_eq!(
            value::as_integer(counter_count(counter, text("b"))),
            Some(1)
        );
        assert_eq!(
            value::as_integer(counter_count(counter, text("missing"))),
            Some(0)
        );
    }

    #[test]
    fn rejects_non_mappings() {
        exc::init();
        call(
            "_count_elements",
            &[value::list_new(Vec::new()), value::list_new(Vec::new())],
        );
        assert!(exc::pending());
        exc::clear();
    }

    #[test]
    fn function_value_is_cached() {
        exc::init();
        let function = count_elements_function();
        assert_eq!(function, count_elements_function());
        assert!(value::as_function(function).is_some());
    }
}

#[cfg(test)]
mod pprint_dispatch_moved_tests {
    use super::*;
    use crate::modules::helpers::test_support::{
        as_int, attribute, call, call_value, get, int, method, string,
    };

    #[test]
    fn collections_pprint_dispatch_classes_expose_stable_reprs() {
        exc::init();
        // `defaultdict` is a class value, not the bare constructor function.
        let class = get("collections", "defaultdict");
        assert!(value::as_class(class).is_some());
        assert_eq!(get("_collections", "defaultdict"), class);
        let repr_function = attribute(class, "__repr__");
        assert!(value::as_function(repr_function).is_some());
        // The attribute is stored as plain data, so repeated reads share
        // identity (pprint keys its dispatch table by this value).
        assert_eq!(attribute(class, "__repr__"), repr_function);
        // `type(defaultdict_value).__repr__` is the same object.
        let mapping = call("collections", "defaultdict", &[NONE]);
        assert!(value::as_defaultdict(mapping).is_some());
        let runtime_class = value::type_class(mapping);
        assert_eq!(attribute(runtime_class, "__repr__"), repr_function);
        assert_eq!(value::repr(mapping), "defaultdict(None, {})");
        // Calling the class value still constructs a real defaultdict.
        let constructed = call_value(class, &[NONE]);
        assert!(value::as_defaultdict(constructed).is_some());
        let constructed = call_value(class, &[NONE, value::dict_new(vec![(string("a"), int(1))])]);
        assert!(value::as_defaultdict(constructed).is_some());

        // The real `deque`/`ChainMap` classes are exposed by both module
        // spellings (and by the central spec constants).
        let deque = get("collections", "deque");
        assert!(value::as_class(deque).is_some());
        assert_eq!(get("_collections", "deque"), deque);
        assert_eq!(constant("deque"), deque);
        let deque_repr = attribute(deque, "__repr__");
        assert!(value::as_function(deque_repr).is_some());
        assert_eq!(attribute(deque, "__repr__"), deque_repr);
        let empty = call_value(deque, &[]);
        assert!(deque_instance(empty));
        let items = value::list_new(vec![int(1), int(2)]);
        let instance = call_value(deque, &[items]);
        assert!(deque_instance(instance));
        assert_eq!(attribute(value::type_class(instance), "__repr__"), deque_repr);
        let elements = deque_items(instance);
        assert_eq!(elements.len(), 2);
        assert_eq!(as_int(elements[0]), 1);
        assert_eq!(as_int(elements[1]), 2);
        let limited = call_value(
            deque,
            &[value::list_new(vec![int(1), int(2), int(3)]), int(2)],
        );
        assert!(deque_instance(limited));
        let trimmed = deque_items(limited);
        assert_eq!(trimmed.len(), 2);
        assert_eq!(as_int(trimmed[0]), 2);
        assert_eq!(as_int(trimmed[1]), 3);
        assert_eq!(as_int(deque_maxlen(limited)), 2);

        let chainmap = get("collections", "ChainMap");
        assert!(value::as_class(chainmap).is_some());
        assert_eq!(get("_collections", "ChainMap"), chainmap);
        assert_eq!(constant("ChainMap"), chainmap);
        let chainmap_repr = attribute(chainmap, "__repr__");
        assert!(value::as_function(chainmap_repr).is_some());
        assert_eq!(attribute(chainmap, "__repr__"), chainmap_repr);
        let mapping = value::dict_new(vec![(string("a"), int(1))]);
        let chain = call_value(chainmap, &[mapping]);
        assert!(chainmap_instance(chain));
        assert_eq!(
            attribute(value::type_class(chain), "__repr__"),
            chainmap_repr
        );
        assert_eq!(chainmap_maps(chain).len(), 1);
        assert_eq!(
            chainmap_lookup(chain, string("a")).map(as_int),
            Some(1)
        );
    }

    #[test]
    fn collections_userdict_is_a_class_with_native_methods() {
        exc::init();
        let class = get("collections", "UserDict");
        assert!(value::as_class(class).is_some());
        assert_eq!(class, get("_collections", "UserDict"));
        let source = value::dict_new(vec![(string("a"), int(1))]);
        let instance = call_value(class, &[source]);
        assert!(value::as_instance(instance).is_some());
        let stored = method(instance, "get", &[string("a")]);
        assert_eq!(as_int(stored), 1);
        let length = method(instance, "__len__", &[]);
        assert_eq!(as_int(length), 1);
    }
}

#[cfg(test)]
mod deque_tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn deque(values: &[i64]) -> i64 {
        deque_new(deque_class(), values.to_vec(), NONE)
    }

    /// Next item of `iterator`, failing the test if the iterator raised.
    fn next_item(iterator: i64) -> Option<i64> {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        assert!(!exc::pending(), "unexpected exception");
        (status != 0).then_some(item)
    }

    fn drain(iterator: i64) -> Vec<i64> {
        let mut items = Vec::new();
        while let Some(item) = next_item(iterator) {
            items.push(value::as_integer(item).expect("integer"));
        }
        items
    }

    /// `in` is the core membership operator: it calls the native
    /// `__contains__` function value through the module dispatcher, not the
    /// method binder, so the supplemental spec must resolve it by name.
    #[test]
    fn membership_operator_scans_items() {
        exc::init();
        let d = deque(&[int(1), int(2)]);
        assert_eq!(ops::binop(ops::OP_IN, int(1), d), value::TRUE);
        assert_eq!(ops::binop(ops::OP_IN, int(2), d), value::TRUE);
        assert_eq!(ops::binop(ops::OP_IN, int(9), d), value::FALSE);
        assert_eq!(ops::binop(ops::OP_IN, int(1), deque(&[])), value::FALSE);
        assert!(!exc::pending());
        assert_eq!(deque_call(DequeOp::Contains, &[d, int(2)]), value::TRUE);
        // The same module dispatch covers the other slots core code calls
        // directly rather than through a bound method.
        assert_eq!(value::as_integer(crate::core::builtins::len(d)), Some(2));
        assert!(!exc::pending());
    }

    #[test]
    fn forward_iterator_yields_all_and_shrinks_length_hint() {
        exc::init();
        let d = deque(&[int(1), int(2), int(3)]);
        let it = deque_call(DequeOp::Iter, &[d]);
        assert_eq!(iter::length_hint(it), Some(3));
        assert_eq!(
            value::as_integer(next_item(it).expect("first item")),
            Some(1)
        );
        assert_eq!(iter::length_hint(it), Some(2));
        assert_eq!(drain(it), vec![2, 3]);
        assert_eq!(iter::length_hint(it), Some(0));
    }

    #[test]
    fn reversed_iterator_yields_all_and_shrinks_length_hint() {
        exc::init();
        let d = deque(&[int(1), int(2), int(3)]);
        let it = deque_call(DequeOp::Reversed, &[d]);
        assert_eq!(iter::length_hint(it), Some(3));
        assert_eq!(
            value::as_integer(next_item(it).expect("first item")),
            Some(3)
        );
        assert_eq!(iter::length_hint(it), Some(2));
        assert_eq!(drain(it), vec![2, 1]);
        assert_eq!(iter::length_hint(it), Some(0));
    }

    /// CPython invalidates both deque iterators on a mutation after creation:
    /// `next` raises `RuntimeError` and the remaining hint drops to zero.
    #[test]
    fn mutation_after_iteration_begins_raises_runtime_error() {
        exc::init();
        for (op, label) in [(DequeOp::Iter, "forward"), (DequeOp::Reversed, "reversed")] {
            let d = deque(&[int(1), int(2), int(3)]);
            let it = deque_call(op, &[d]);
            assert!(next_item(it).is_some(), "{label}");
            if matches!(op, DequeOp::Iter) {
                deque_call(DequeOp::Append, &[d, int(4)]);
            } else {
                deque_call(DequeOp::Pop, &[d, NONE]);
            }
            assert!(!exc::pending(), "{label} mutation raised");
            let mut item = NONE;
            assert_eq!(iter::iter_next(it, &mut item), 0, "{label}");
            assert_eq!(
                exc::pending_tag(),
                crate::exc::RUNTIME_ERROR as i64,
                "{label}"
            );
            exc::clear();
            assert_eq!(iter::length_hint(it), Some(0), "{label}");
        }
    }

    /// A mutation that restores the original length still invalidates the
    /// iterator: the version counter, not the length, is compared.
    #[test]
    fn same_length_mutation_still_invalidates() {
        exc::init();
        let d = deque(&[int(1), int(2), int(3)]);
        let it = deque_call(DequeOp::Iter, &[d]);
        assert!(next_item(it).is_some());
        deque_call(DequeOp::Pop, &[d, NONE]);
        deque_call(DequeOp::Append, &[d, int(9)]);
        assert!(!exc::pending(), "setup raised");
        assert_eq!(deque_len(d), 3);
        let mut item = NONE;
        assert_eq!(iter::iter_next(it, &mut item), 0);
        assert_eq!(exc::pending_tag(), crate::exc::RUNTIME_ERROR as i64);
        exc::clear();
        assert_eq!(iter::length_hint(it), Some(0));
    }

    /// A deque mutated before the iterator exists starts from the new state.
    #[test]
    fn mutation_before_iteration_is_ignored() {
        exc::init();
        let d = deque(&[int(1), int(2)]);
        deque_call(DequeOp::Append, &[d, int(3)]);
        deque_call(DequeOp::Pop, &[d, NONE]);
        assert!(!exc::pending(), "setup raised");
        assert_eq!(drain(deque_call(DequeOp::Iter, &[d])), vec![1, 2]);
        assert_eq!(drain(deque_call(DequeOp::Reversed, &[d])), vec![2, 1]);
    }
}
