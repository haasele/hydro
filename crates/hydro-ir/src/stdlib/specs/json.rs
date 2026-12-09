//! `json` stdlib module spec.

use super::super::prelude::*;

pub(crate) static JSON_FUNCTIONS: [FunctionSpec; 4] = [
        kw(
            "dumps",
            1,
            10,
            Type::Str,
            &[
                "obj",
                "indent",
                "ensure_ascii",
                "separators",
                "sort_keys",
                "skipkeys",
                "check_circular",
                "allow_nan",
                "default",
                "cls",
            ],
        ),
        // `loads(s, *, object_hook=None, parse_float=None, parse_int=None,
        // parse_constant=None, object_pairs_hook=None, cls=None)`: every
        // decoder hook is keyword-only in CPython. The slots keep the order
        // the runtime dispatcher reads, and `None` selects the built-in
        // decoder behaviour for that hook.
        kw(
            "loads",
            1,
            7,
            Type::Any,
            &[
                "s",
                "object_hook",
                "parse_float",
                "parse_int",
                "parse_constant",
                "object_pairs_hook",
                "cls",
            ],
        ),
        kw(
            "dump",
            2,
            6,
            Type::None,
            &[
                "obj",
                "file",
                "indent",
                "ensure_ascii",
                "separators",
                "sort_keys",
            ],
        ),
        kw("load", 1, 1, Type::Any, &["file"]),
];

pub(crate) static JSON_CONSTANTS: [ConstantSpec; 1] = [c("JSONDecodeError", Type::Any)];

pub static JSON: ModuleSpec = ModuleSpec {
    name: "json",
    functions: &JSON_FUNCTIONS,
    constants: &JSON_CONSTANTS,
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;
#[test]
    fn json_keyword_defaults_are_declared() {
        let dumps = function("json", "dumps").expect("json.dumps");
        assert_eq!(dumps.max_args, 10);
        assert_eq!(
            &dumps.params[..5],
            &["obj", "indent", "ensure_ascii", "separators", "sort_keys"][..]
        );
        assert_eq!(dumps.params.last().copied(), Some("cls"));
        let dump = function("json", "dump").expect("json.dump");
        assert_eq!(dump.max_args, 6);
        assert_eq!(dump.params.last().copied(), Some("sort_keys"));
        // `loads` exposes the keyword-only decoder hooks; the slot order is
        // the positional layout the runtime dispatcher decodes.
        let loads = function("json", "loads").expect("json.loads");
        assert_eq!((loads.min_args, loads.max_args), (1, 7));
        assert_eq!(
            loads.params,
            &[
                "s",
                "object_hook",
                "parse_float",
                "parse_int",
                "parse_constant",
                "object_pairs_hook",
                "cls",
            ][..]
        );
    }
}
