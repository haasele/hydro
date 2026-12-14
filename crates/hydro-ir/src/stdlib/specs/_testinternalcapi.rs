//! `_testinternalcapi` stdlib module spec.

use super::super::prelude::*;

/// `_testinternalcapi`: the interpreter-internals query surface used by the
/// CPython test suite.
pub static _TESTINTERNALCAPI: ModuleSpec = ModuleSpec {
    name: "_testinternalcapi",
    functions: &[
        f("get_configs", 0, 0, Type::Dict),
        f("set_config", 2, 2, Type::None),
        f("get_hash_seed", 0, 0, Type::Int),
        f("get_recursion_depth", 0, 0, Type::Int),
        f("get_recursion_remaining", 0, 0, Type::Int),
        f("get_recursion_limit", 0, 0, Type::Int),
        f("set_recursion_limit", 1, 1, Type::None),
        f("get_c_recursion_remaining", 0, 0, Type::Int),
        f("normalize_path", 1, 1, Type::Str),
        f("get_rare_event_counters", 0, 0, Type::Dict),
        f("reset_rare_event_counters", 0, 0, Type::None),
        f("set_eval_frame_record", 1, 1, Type::None),
        f("set_eval_frame_default", 0, 0, Type::None),
        f("has_inline_values", 1, 1, Type::Bool),
        f("has_split_table", 1, 1, Type::Bool),
        f("has_deferred_refcount", 1, 1, Type::Bool),
        f("is_static_immortal", 1, 1, Type::Bool),
        f("get_static_builtin_types", 0, 0, Type::List),
        f("identify_type_slot_wrappers", 0, 0, Type::List),
        f("write_perf_map_entry", 3, 3, Type::Int),
        f("perf_map_state_teardown", 0, 0, Type::None),
        f("get_tlbc", 1, 1, Type::Any),
        // Live-object counts the GC tests use to observe allocation and
        // collection of tracked objects.
        f("get_long_lived_total", 0, 0, Type::Int),
        f("get_tracked_heap_size", 0, 0, Type::Int),
        f("get_tlbc_id", 1, 1, Type::Any),
        f("get_stack_pointer", 0, 0, Type::Int),
        f("get_stack_margin", 0, 0, Type::Int),
        f("pymem_getallocatorsname", 0, 0, Type::Str),
        f("py_thread_id", 0, 0, Type::Int),
        f("interpreter_exists", 1, 1, Type::Bool),
        f("next_interpreter_id", 0, 0, Type::Int),
        f("unused_interpreter_id", 0, 0, Type::Int),
        f("normalize_interp_id", 1, 1, Type::Int),
        f("get_interpreter_refcount", 1, 1, Type::Int),
        f("link_interpreter_refcount", 1, 1, Type::None),
        f("unlink_interpreter_refcount", 1, 1, Type::None),
        f("interpreter_refcount_linked", 1, 1, Type::Bool),
        f("get_interp_settings", 1, 1, Type::Dict),
        f("create_interpreter", 0, 2, Type::Any),
        f("destroy_interpreter", 1, 2, Type::Any),
        f("exec_interpreter", 2, 3, Type::Any),
        f("run_in_subinterp_with_config", 1, 2, Type::Any),
        f("pystate_getmodule", 1, 1, Type::Any),
        f("_PyTime_FromSeconds", 1, 1, Type::Int),
        f("_PyTime_FromSecondsObject", 2, 2, Type::Int),
        f("_PyTime_AsTimeval", 2, 2, Type::Tuple),
        f("_PyTime_AsTimeval_clamp", 2, 2, Type::Tuple),
        f("_PyTime_AsTimespec", 1, 1, Type::Tuple),
        f("_PyTime_AsTimespec_clamp", 1, 1, Type::Tuple),
        f("_PyTime_AsMilliseconds", 2, 2, Type::Int),
        f("_PyTime_AsMicroseconds", 2, 2, Type::Int),
        f("_PyTime_ObjectToTime_t", 2, 2, Type::Int),
        f("_PyTime_ObjectToTimespec", 2, 2, Type::Tuple),
        f("_PyTime_ObjectToTimeval", 2, 2, Type::Tuple),
        f(
            "_PyUnicode_TransformDecimalAndSpaceToASCII",
            1,
            1,
            Type::Str,
        ),
        f("EncodeLocaleEx", 1, 3, Type::Bytes),
        f("DecodeLocaleEx", 1, 3, Type::Str),
        f("get_co_framesize", 1, 1, Type::Int),
        f("get_co_localskinds", 1, 1, Type::Dict),
        // `test_getpath` reads the interpreter's `Modules/getpath.py` through
        // this entry point (it returns the compiled code object). It is only
        // called when the test is run outside a source tree; the source-tree
        // branch reads the file directly.
        f("get_getpath_codeobject", 0, 0, Type::Any),
        // `test_tracemalloc` reads the recorded allocation traceback for a
        // `(domain, pointer)` pair; `None` when no trace was recorded.
        f("_PyTraceMalloc_GetTraceback", 2, 2, Type::Any),
        f("new_instruction_sequence", 0, 0, Type::Any),
        // The CPython compiler stages exist as names so callers that only
        // exercise the instruction-sequence surface compile; invoking them
        // raises `NotImplementedError` because Hydro has no CPython bytecode.
        f("compiler_codegen", 3, 4, Type::Any),
        f("optimize_cfg", 3, 3, Type::Any),
        f("assemble_code_object", 3, 3, Type::Any),
        f("code_returns_only_none", 1, 1, Type::Bool),
        kw(
            "get_code_var_counts",
            1,
            5,
            Type::Dict,
            &[
                "code",
                "globalnames",
                "attrnames",
                "globalsns",
                "builtinsns",
            ],
        ),
        kw(
            "verify_stateless_code",
            1,
            4,
            Type::None,
            &["code", "globalnames", "globalsns", "builtinsns"],
        ),
        // `InstructionSequence` methods. The receiver is the first argument,
        // exactly like CPython's C methods; the values are only reachable
        // through `new_instruction_sequence()`.
        f("InstructionSequence.addop", 7, 7, Type::None),
        f("InstructionSequence.new_label", 1, 1, Type::Int),
        f("InstructionSequence.use_label", 2, 2, Type::None),
        f("InstructionSequence.add_nested", 2, 2, Type::None),
        f("InstructionSequence.get_nested", 1, 1, Type::List),
        f("InstructionSequence.get_instructions", 1, 1, Type::List),
    ],
    constants: &[
        c("SIZEOF_PYGC_HEAD", Type::Int),
        c("SIZEOF_MANAGED_PRE_HEADER", Type::Int),
        c("SIZEOF_PYOBJECT", Type::Int),
        c("SIZEOF_PYTHON_RECORD", Type::Int),
        c("SIZEOF_TIME_T", Type::Int),
        c("SIZEOF_PYHASH", Type::Int),
        c("TIER2_THRESHOLD", Type::Int),
        c("SPECIALIZATION_THRESHOLD", Type::Int),
        c("SPECIALIZATION_COOLDOWN", Type::Int),
        c("SHARED_KEYS_MAX_SIZE", Type::Int),
    ],
};
