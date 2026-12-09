//! `_opcode` stdlib module spec.

use super::super::prelude::*;

/// `_opcode`: truthful introspection for a bytecode-less runtime.
///
/// The predicates answer `False` for every opcode (this runtime has none) and
/// the operations that would need CPython bytecode (`stack_effect`,
/// `get_executor`, `get_specialization_stats`) raise `NotImplementedError`.
/// The intrinsic/specialization metadata helpers return empty collections.
/// `opmap`/`opname` are not part of `_opcode` (CPython 3.14 keeps them in
/// `_opcode_metadata`).
pub static _OPCODE: ModuleSpec = ModuleSpec {
    name: "_opcode",
    functions: &[
        kw(
            "stack_effect",
            1,
            3,
            Type::Int,
            &["opcode", "oparg", "jump"],
        ),
        f("has_arg", 1, 1, Type::Bool),
        f("has_const", 1, 1, Type::Bool),
        f("has_name", 1, 1, Type::Bool),
        f("has_jump", 1, 1, Type::Bool),
        f("has_free", 1, 1, Type::Bool),
        f("has_local", 1, 1, Type::Bool),
        f("has_exc", 1, 1, Type::Bool),
        f("is_valid", 1, 1, Type::Bool),
        f("get_executor", 2, 2, Type::Any),
        f("get_specialization_stats", 0, 0, Type::Dict),
        f("get_intrinsic1_descs", 0, 0, Type::List),
        f("get_intrinsic2_descs", 0, 0, Type::List),
        f("get_special_method_names", 0, 0, Type::Dict),
        f("get_nb_ops", 0, 0, Type::List),
    ],
    constants: &[
        c("ENABLE_SPECIALIZATION", Type::Int),
        c("ENABLE_SPECIALIZATION_FT", Type::Int),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn opcode_surface_is_truthful_for_a_bytecode_less_runtime() {
        // The predicates exist and answer `False` at runtime; the operations
        // that need CPython bytecode exist and raise `NotImplementedError`.
        for name in [
            "has_arg",
            "has_const",
            "has_name",
            "has_jump",
            "has_free",
            "has_local",
            "has_exc",
            "is_valid",
        ] {
            let spec = function("_opcode", name).unwrap();
            assert_eq!((spec.min_args, spec.max_args), (1, 1), "{name}");
            assert_eq!(spec.ret, Type::Bool, "{name}");
        }
        assert_eq!(function("_opcode", "stack_effect").unwrap().max_args, 3);
        assert_eq!(function("_opcode", "get_executor").unwrap().min_args, 2);
        assert_eq!(
            function("_opcode", "get_intrinsic1_descs").unwrap().ret,
            Type::List
        );
        assert_eq!(
            function("_opcode", "get_special_method_names").unwrap().ret,
            Type::Dict
        );
        // `opmap`/`opname` are not `_opcode` members in CPython 3.14 either.
        assert!(constant("_opcode", "opmap").is_none());
        assert!(constant("_opcode", "opname").is_none());
        assert_eq!(
            constant("_opcode", "ENABLE_SPECIALIZATION").unwrap().ty,
            Type::Int
        );
    }
}
