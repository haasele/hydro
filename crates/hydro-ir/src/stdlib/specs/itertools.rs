//! `itertools` stdlib module spec.

use super::super::prelude::*;

/// `itertools`: combinators materialised as lists (see the runtime module for
/// the documented limitations).
pub static ITERTOOLS: ModuleSpec = ModuleSpec {
    name: "itertools",
    functions: &[
        f("islice", 2, 4, Type::List),
        // Python-2 compatibility aliases (`six.moves`).
        f("imap", 2, usize::MAX, Type::List),
        f("izip", 0, usize::MAX, Type::List),
        f("izip_longest", 0, usize::MAX, Type::List),
        f("ifilter", 2, 2, Type::List),
        f("ifilterfalse", 2, 2, Type::List),
        f("filterfalse", 2, 2, Type::List),
        f("chain", 0, usize::MAX, Type::List),
        kw_dynamic("zip_longest", 0, usize::MAX, Type::List, &[]),
        f("pairwise", 1, 1, Type::List),
        f("count", 0, 2, Type::Any),
        f("repeat", 1, 2, Type::List),
        f("cycle", 1, 1, Type::List),
        f("accumulate", 1, 3, Type::List),
        f("tee", 1, 2, Type::Any),
        f("permutations", 1, 2, Type::List),
        f("combinations", 2, 2, Type::List),
        f("combinations_with_replacement", 2, 2, Type::List),
        // `product(*iterables, repeat=1)`: every positional argument is an
        // iterable and `repeat` is keyword-only, so the runtime binds the
        // keyword itself (`dynamic_keywords`).
        kw_dynamic("product", 0, usize::MAX, Type::List, &[]),
        f("takewhile", 2, 2, Type::List),
        f("dropwhile", 2, 2, Type::List),
        // `groupby(iterable, key=None)`: consecutive keys. `key` may be
        // passed by name.
        kw("groupby", 1, 2, Type::Any, &["iterable", "key"]),
        // `starmap(function, iterable)`: calls `function(*item)` per item.
        f("starmap", 2, 2, Type::List),
        // `batched(iterable, n)`: fixed-size tuples (3.12+).
        kw_dynamic("batched", 2, 2, Type::List, &[]),
        // `compress(data, selectors)`: items whose selector is true.
        f("compress", 2, 2, Type::List),
    ],
    constants: &[
        // Internal iterator types `test_itertools` imports directly.
        c("_grouper", Type::Any),
        c("_tee", Type::Any),
        c("_tee_dataobject", Type::Any),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;
#[test]
    fn itertools_surface_is_registered() {
        let islice = function("itertools", "islice").unwrap();
        assert_eq!((islice.min_args, islice.max_args), (2, 4));
        assert_eq!(function("itertools", "filterfalse").unwrap().min_args, 2);
        assert_eq!(function("itertools", "chain").unwrap().max_args, usize::MAX);
        assert_eq!(
            function("itertools", "zip_longest").unwrap().max_args,
            usize::MAX
        );
        let pairwise = function("itertools", "pairwise").unwrap();
        assert_eq!((pairwise.min_args, pairwise.max_args), (1, 1));
        assert_eq!(pairwise.ret, Type::List);
        assert_eq!(function("itertools", "count").unwrap().max_args, 2);
        assert_eq!(function("itertools", "repeat").unwrap().max_args, 2);
        assert_eq!(function("itertools", "cycle").unwrap().max_args, 1);
        assert_eq!(function("itertools", "accumulate").unwrap().max_args, 3);
        assert_eq!(function("itertools", "tee").unwrap().max_args, 2);
        assert_eq!(
            (
                function("itertools", "permutations").unwrap().min_args,
                function("itertools", "permutations").unwrap().max_args
            ),
            (1, 2)
        );
        let product = function("itertools", "product").unwrap();
        assert_eq!(product.min_args, 0);
        assert_eq!(product.max_args, usize::MAX);
        assert!(product.dynamic_keywords);
        for name in ["combinations", "combinations_with_replacement"] {
            let combinator = function("itertools", name).unwrap();
            assert_eq!((combinator.min_args, combinator.max_args), (2, 2));
            assert_eq!(combinator.ret, Type::List);
            assert!(!combinator.dynamic_keywords);
        }
        for name in ["takewhile", "dropwhile"] {
            let predicate_combinator = function("itertools", name).unwrap();
            assert_eq!(
                (predicate_combinator.min_args, predicate_combinator.max_args),
                (2, 2)
            );
            assert_eq!(predicate_combinator.ret, Type::List);
            assert!(!predicate_combinator.dynamic_keywords);
        }
    }
}
