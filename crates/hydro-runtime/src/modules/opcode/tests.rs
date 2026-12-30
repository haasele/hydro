#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::{exc, value};

pub(crate) const OPMAP: &[(&str, u16)] = &[
    ("CACHE", 0),
    ("BINARY_SLICE", 1),
    ("BUILD_TEMPLATE", 2),
    ("CALL_FUNCTION_EX", 4),
    ("CHECK_EG_MATCH", 5),
    ("CHECK_EXC_MATCH", 6),
    ("CLEANUP_THROW", 7),
    ("DELETE_SUBSCR", 8),
    ("END_FOR", 9),
    ("END_SEND", 10),
    ("EXIT_INIT_CHECK", 11),
    ("FORMAT_SIMPLE", 12),
    ("FORMAT_WITH_SPEC", 13),
    ("GET_AITER", 14),
    ("GET_ANEXT", 15),
    ("GET_ITER", 16),
    ("RESERVED", 17),
    ("GET_LEN", 18),
    ("GET_YIELD_FROM_ITER", 19),
    ("INTERPRETER_EXIT", 20),
    ("LOAD_BUILD_CLASS", 21),
    ("LOAD_LOCALS", 22),
    ("MAKE_FUNCTION", 23),
    ("MATCH_KEYS", 24),
    ("MATCH_MAPPING", 25),
    ("MATCH_SEQUENCE", 26),
    ("NOP", 27),
    ("NOT_TAKEN", 28),
    ("POP_EXCEPT", 29),
    ("POP_ITER", 30),
    ("POP_TOP", 31),
    ("PUSH_EXC_INFO", 32),
    ("PUSH_NULL", 33),
    ("RETURN_GENERATOR", 34),
    ("RETURN_VALUE", 35),
    ("SETUP_ANNOTATIONS", 36),
    ("STORE_SLICE", 37),
    ("STORE_SUBSCR", 38),
    ("TO_BOOL", 39),
    ("UNARY_INVERT", 40),
    ("UNARY_NEGATIVE", 41),
    ("UNARY_NOT", 42),
    ("WITH_EXCEPT_START", 43),
    ("BINARY_OP", 44),
    ("BUILD_INTERPOLATION", 45),
    ("BUILD_LIST", 46),
    ("BUILD_MAP", 47),
    ("BUILD_SET", 48),
    ("BUILD_SLICE", 49),
    ("BUILD_STRING", 50),
    ("BUILD_TUPLE", 51),
    ("CALL", 52),
    ("CALL_INTRINSIC_1", 53),
    ("CALL_INTRINSIC_2", 54),
    ("CALL_KW", 55),
    ("COMPARE_OP", 56),
    ("CONTAINS_OP", 57),
    ("CONVERT_VALUE", 58),
    ("COPY", 59),
    ("COPY_FREE_VARS", 60),
    ("DELETE_ATTR", 61),
    ("DELETE_DEREF", 62),
    ("DELETE_FAST", 63),
    ("DELETE_GLOBAL", 64),
    ("DELETE_NAME", 65),
    ("DICT_MERGE", 66),
    ("DICT_UPDATE", 67),
    ("END_ASYNC_FOR", 68),
    ("EXTENDED_ARG", 69),
    ("FOR_ITER", 70),
    ("GET_AWAITABLE", 71),
    ("IMPORT_FROM", 72),
    ("IMPORT_NAME", 73),
    ("IS_OP", 74),
    ("JUMP_BACKWARD", 75),
    ("JUMP_BACKWARD_NO_INTERRUPT", 76),
    ("JUMP_FORWARD", 77),
    ("LIST_APPEND", 78),
    ("LIST_EXTEND", 79),
    ("LOAD_ATTR", 80),
    ("LOAD_COMMON_CONSTANT", 81),
    ("LOAD_CONST", 82),
    ("LOAD_DEREF", 83),
    ("LOAD_FAST", 84),
    ("LOAD_FAST_AND_CLEAR", 85),
    ("LOAD_FAST_BORROW", 86),
    ("LOAD_FAST_BORROW_LOAD_FAST_BORROW", 87),
    ("LOAD_FAST_CHECK", 88),
    ("LOAD_FAST_LOAD_FAST", 89),
    ("LOAD_FROM_DICT_OR_DEREF", 90),
    ("LOAD_FROM_DICT_OR_GLOBALS", 91),
    ("LOAD_GLOBAL", 92),
    ("LOAD_NAME", 93),
    ("LOAD_SMALL_INT", 94),
    ("LOAD_SPECIAL", 95),
    ("LOAD_SUPER_ATTR", 96),
    ("MAKE_CELL", 97),
    ("MAP_ADD", 98),
    ("MATCH_CLASS", 99),
    ("POP_JUMP_IF_FALSE", 100),
    ("POP_JUMP_IF_NONE", 101),
    ("POP_JUMP_IF_NOT_NONE", 102),
    ("POP_JUMP_IF_TRUE", 103),
    ("RAISE_VARARGS", 104),
    ("RERAISE", 105),
    ("SEND", 106),
    ("SET_ADD", 107),
    ("SET_FUNCTION_ATTRIBUTE", 108),
    ("SET_UPDATE", 109),
    ("STORE_ATTR", 110),
    ("STORE_DEREF", 111),
    ("STORE_FAST", 112),
    ("STORE_FAST_LOAD_FAST", 113),
    ("STORE_FAST_STORE_FAST", 114),
    ("STORE_GLOBAL", 115),
    ("STORE_NAME", 116),
    ("SWAP", 117),
    ("UNPACK_EX", 118),
    ("UNPACK_SEQUENCE", 119),
    ("YIELD_VALUE", 120),
    ("RESUME", 128),
    ("INSTRUMENTED_END_FOR", 234),
    ("INSTRUMENTED_POP_ITER", 235),
    ("INSTRUMENTED_END_SEND", 236),
    ("INSTRUMENTED_FOR_ITER", 237),
    ("INSTRUMENTED_INSTRUCTION", 238),
    ("INSTRUMENTED_JUMP_FORWARD", 239),
    ("INSTRUMENTED_NOT_TAKEN", 240),
    ("INSTRUMENTED_POP_JUMP_IF_TRUE", 241),
    ("INSTRUMENTED_POP_JUMP_IF_FALSE", 242),
    ("INSTRUMENTED_POP_JUMP_IF_NONE", 243),
    ("INSTRUMENTED_POP_JUMP_IF_NOT_NONE", 244),
    ("INSTRUMENTED_RESUME", 245),
    ("INSTRUMENTED_RETURN_VALUE", 246),
    ("INSTRUMENTED_YIELD_VALUE", 247),
    ("INSTRUMENTED_END_ASYNC_FOR", 248),
    ("INSTRUMENTED_LOAD_SUPER_ATTR", 249),
    ("INSTRUMENTED_CALL", 250),
    ("INSTRUMENTED_CALL_KW", 251),
    ("INSTRUMENTED_CALL_FUNCTION_EX", 252),
    ("INSTRUMENTED_JUMP_BACKWARD", 253),
    ("INSTRUMENTED_LINE", 254),
    ("ENTER_EXECUTOR", 255),
    ("ANNOTATIONS_PLACEHOLDER", 256),
    ("JUMP", 257),
    ("JUMP_IF_FALSE", 258),
    ("JUMP_IF_TRUE", 259),
    ("JUMP_NO_INTERRUPT", 260),
    ("LOAD_CLOSURE", 261),
    ("POP_BLOCK", 262),
    ("SETUP_CLEANUP", 263),
    ("SETUP_FINALLY", 264),
    ("SETUP_WITH", 265),
    ("STORE_FAST_MAYBE_NULL", 266),
];

    fn int(number: i64) -> i64 {
        ops::int_result(number)
    }

    fn code(name: &str) -> i64 {
        OPMAP
            .iter()
            .find(|(entry, _)| *entry == name)
            .map(|(_, code)| *code as i64)
            .unwrap_or_else(|| panic!("{name} is not an opcode"))
    }

    #[test]
    fn specialization_flags_match_the_reference_build() {
        exc::init();
        assert_eq!(constant("ENABLE_SPECIALIZATION"), int(1));
        assert_eq!(constant("ENABLE_SPECIALIZATION_FT"), int(1));
        assert!(!exc::pending());
    }

    #[test]
    fn predicates_report_the_reference_classification() {
        exc::init();
        assert_eq!(call("is_valid", &[int(code("CACHE"))]), value::TRUE);
        assert_eq!(
            call("is_valid", &[int(code("INSTRUMENTED_RETURN_VALUE"))]),
            value::TRUE
        );
        assert_eq!(call("is_valid", &[int(520)]), value::FALSE);
        assert_eq!(call("has_arg", &[int(code("LOAD_CONST"))]), value::TRUE);
        assert_eq!(call("has_const", &[int(code("LOAD_CONST"))]), value::TRUE);
        assert_eq!(call("has_name", &[int(code("IMPORT_NAME"))]), value::TRUE);
        assert_eq!(call("has_jump", &[int(code("JUMP"))]), value::TRUE);
        assert_eq!(call("has_arg", &[int(code("POP_TOP"))]), value::FALSE);
        assert!(!exc::pending());
    }

    #[test]
    fn stack_effect_matches_the_reference_values() {
        exc::init();
        assert_eq!(call("stack_effect", &[int(code("POP_TOP"))]), int(-1));
        assert_eq!(
            call("stack_effect", &[int(code("BUILD_SLICE")), int(2)]),
            int(-1)
        );
        assert_eq!(
            call("stack_effect", &[int(code("BUILD_SLICE")), int(3)]),
            int(-2)
        );
        assert_eq!(
            call("stack_effect", &[int(code("FOR_ITER")), int(0)]),
            int(1)
        );
        assert_eq!(
            call("stack_effect", &[int(code("JUMP_FORWARD")), int(0)]),
            int(0)
        );
        // Specialized and undefined opcodes are rejected.
        call("stack_effect", &[int(30000)]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();
        call("stack_effect", &[int(129)]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();
        assert!(!exc::pending());
    }

    #[test]
    fn metadata_helpers_report_the_reference_tables() {
        exc::init();
        let intrinsics = call("get_intrinsic1_descs", &[]);
        assert_eq!(
            value::as_list(intrinsics).map(<[i64]>::len),
            Some(INTRINSIC_1_DESCS.len())
        );
        let special = call("get_special_method_names", &[]);
        assert_eq!(
            value::as_list(special).map(<[i64]>::len),
            Some(SPECIAL_METHOD_NAMES.len())
        );
        let ops = call("get_nb_ops", &[]);
        assert_eq!(value::as_list(ops).map(<[i64]>::len), Some(NB_OPS.len()));
        assert_eq!(call("get_specialization_stats", &[]), NONE);
        assert!(!exc::pending());
    }

    #[test]
    fn unknown_names_raise_attribute_error() {
        exc::init();
        call("missing", &[]);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        exc::clear();
        constant("missing");
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        exc::clear();
    }
