//! Shared lowering from the typed Hydro IR to Cranelift IR.
//!
//! The same lowering feeds the JIT (`backend/jit.rs`) and the object-file
//! backend (`backend/aot.rs`); the only difference is the `Module`
//! implementation and the target flags. All runtime entry points are declared
//! as imports with the exact signatures from `docs/ARCHITECTURE.md` §3.

mod frame;

use std::collections::{BTreeSet, HashMap, HashSet};

use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    self, types, AbiParam, Block, FuncRef, InstBuilder, MemFlags, Signature, StackSlot,
    StackSlotData, StackSlotKind, Value,
};
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module, ModuleReloc};
use hydro_ir::{
    BinOp, BoolOp, Builtin, Callee, CompClause, CompTarget, Const, DeleteTarget, ExcKind, Expr,
    ExprKind, Function, FunctionId, Handler, LocalId, LocalInfo, Param, ParamKind, Program, Stmt,
    StmtKind, Type, UnpackTarget,
};

use crate::{CodegenError, CodegenOptions};

/// The `None` immediate, see `ARCHITECTURE.md` §3.1.
const NONE_TAG: i64 = 1;
/// Sentinel returned by `hydro_yield` when a thrown/closed/cancelled
/// generator left an exception pending, and by an exception epilogue when a
/// generated function unwinds with an exception in flight. Not a valid tagged
/// value.
const YIELD_ERROR_TAG: i64 = 2;
/// Sentinel returned by a synthesized multi-return variant after it has
/// written every element of a matching tuple/list return to the caller's out
/// buffer. Low bits `101` are not a valid tagged value and differ from every
/// special immediate and from [`YIELD_ERROR_TAG`].
const MULTI_RETURN_SUCCESS_TAG: i64 = 5;
const FALSE_TAG: i64 = 9;
const TRUE_TAG: i64 = 17;
/// Reserved special immediate for `NotImplemented` (special payload 3); see
/// `hydro_runtime::value::NOT_IMPLEMENTED`.
const NOT_IMPLEMENTED_TAG: i64 = 25;
/// Reserved special immediate for `Ellipsis` (special payload 4); see
/// `hydro_runtime::value::ELLIPSIS`.
const ELLIPSIS_TAG: i64 = 33;

/// Tagged-immediate integers are `payload << 3`; the payload is recovered with
/// an arithmetic shift right.
const INT_TAG_SHIFT: i64 = 3;

/// Low bits of every runtime value. Heap-allocated objects (including
/// arbitrary-precision `int`s) carry the heap tag `0b010`; tagged integers
/// keep them clear and the special immediates use `0b001`.
const TAG_MASK: i64 = 0b111;
const TAG_INT: i64 = 0b000;
const TAG_HEAP: i64 = 0b010;

/// Heap object kinds and cached fast-view offsets, mirroring
/// `hydro_runtime::value::HydroObj` (kept in sync by compile-time asserts in
/// the runtime). Generated fast paths load these directly after guarding the
/// dynamic kind; every fallback takes the unchanged runtime entry point.
const KIND_STR: u32 = 0;
const KIND_FLOAT: u32 = 1;
const KIND_LIST: u32 = 3;
const KIND_TUPLE: u32 = 6;
const KIND_INSTANCE: u32 = 30;
/// `InstanceState` payload fields read by the inlined attribute cache.
const INSTANCE_CLASS_OFFSET: i32 = 0;
const INSTANCE_GENERIC_OFFSET: i32 = 80;
/// `value::INLINE_ATTR_UNSET`: the slot holds no attribute.
const INLINE_ATTR_UNSET: i64 = 3;
const OBJ_KIND_OFFSET: i32 = 0;
/// `HydroObj::data` pointer; a plain heap float stores its `f64` payload at
/// offset 0 of that block.
const OBJ_DATA_OFFSET: i32 = 8;
const OBJ_FAST_FLAGS_OFFSET: i32 = 6;
const OBJ_FAST_PTR_OFFSET: i32 = 16;
const OBJ_FAST_LEN_OFFSET: i32 = 24;
const OBJ_FAST_AUX_OFFSET: i32 = 32;
const FAST_FLAG_ASCII: i64 = 1;

/// Payload bounds of a tagged immediate, mirroring `value::MIN_INT` and
/// `value::MAX_INT` in `hydro-runtime` (`i64::MIN >> 3` and `i64::MAX >> 3`, i.e.
/// `-2^60 ..= 2^60 - 1`). A result outside this range cannot be retagged and
/// must go through `hydro_binop`, which returns a heap `BigInt` instead.
const TAGGED_INT_MIN: i64 = i64::MIN >> INT_TAG_SHIFT;
const TAGGED_INT_MAX: i64 = i64::MAX >> INT_TAG_SHIFT;
/// `-TAGGED_INT_MIN`: shifts a payload into an unsigned range where one
/// unsigned compare checks both tagged-result bounds.
const TAGGED_INT_OFFSET: i64 = -TAGGED_INT_MIN;
/// `TAGGED_INT_MAX - TAGGED_INT_MIN`.
const TAGGED_INT_SPAN: i64 = TAGGED_INT_MAX - TAGGED_INT_MIN;

/// Build the native target ISA with the flags appropriate for the backend.
///
/// The JIT requires position-dependent code (`is_pic=false`); the object file
/// is linked into a PIE and therefore uses `is_pic=true`.
pub(crate) fn build_isa(pic: bool) -> Result<OwnedTargetIsa, CodegenError> {
    build_isa_with_opt(pic, "speed")
}

/// Build the AOT target ISA with the size-oriented optimization tier used for
/// cold functions (HS5b). Cranelift 0.120 has no per-function flags, so cold
/// bodies are compiled through this separate ISA and emitted with
/// `define_function_bytes`.
pub(crate) fn build_cold_isa(pic: bool) -> Result<OwnedTargetIsa, CodegenError> {
    build_isa_with_opt(pic, "speed_and_size")
}

fn build_isa_with_opt(pic: bool, opt_level: &str) -> Result<OwnedTargetIsa, CodegenError> {
    let mut flag_builder = settings::builder();
    flag_builder
        .set("is_pic", if pic { "true" } else { "false" })
        .map_err(|e| CodegenError::new(format!("invalid cranelift flag is_pic: {e}")))?;
    flag_builder
        .set("use_colocated_libcalls", "false")
        .map_err(|e| {
            CodegenError::new(format!(
                "invalid cranelift flag use_colocated_libcalls: {e}"
            ))
        })?;
    flag_builder
        .set("opt_level", opt_level)
        .map_err(|e| CodegenError::new(format!("invalid cranelift flag opt_level: {e}")))?;
    // Every generated prologue reports its exact native frame extent to the
    // collector, so a preserved frame pointer is required: the caller's stack
    // pointer at the call is `frame_pointer + 2 * word_size` on the supported
    // ABIs (saved frame pointer and return address/link register).
    flag_builder
        .set("preserve_frame_pointers", "true")
        .map_err(|e| {
            CodegenError::new(format!(
                "invalid cranelift flag preserve_frame_pointers: {e}"
            ))
        })?;
    // Alias analysis is part of the `speed` tier; keep it explicit so a
    // future Cranelift default change cannot silently lose redundant-load
    // elimination on the typed-int fast paths.
    flag_builder
        .set("enable_alias_analysis", "true")
        .map_err(|e| {
            CodegenError::new(format!("invalid cranelift flag enable_alias_analysis: {e}"))
        })?;
    // The IR verifier is a development/CI aid, not a runtime optimization.
    // Debug/test builds keep it; release JIT startup and AOT compile time do
    // not pay for it. Generated code is still verified by the test suite.
    flag_builder
        .set(
            "enable_verifier",
            if cfg!(debug_assertions) {
                "true"
            } else {
                "false"
            },
        )
        .map_err(|e| CodegenError::new(format!("invalid cranelift flag enable_verifier: {e}")))?;
    let flags = settings::Flags::new(flag_builder);
    let isa = cranelift_native::builder()
        .map_err(|e| CodegenError::new(format!("native target not supported: {e}")))?
        .finish(flags)
        .map_err(|e| CodegenError::new(format!("failed to build target ISA: {e}")))?;
    Ok(isa)
}

fn module_error(context: &str, err: impl std::fmt::Display) -> CodegenError {
    CodegenError::new(format!("{context}: {err}"))
}

fn make_signature<M: Module>(module: &M, params: &[ir::Type], ret: Option<ir::Type>) -> Signature {
    let mut sig = module.make_signature();
    for &param in params {
        sig.params.push(AbiParam::new(param));
    }
    if let Some(ret) = ret {
        sig.returns.push(AbiParam::new(ret));
    }
    sig
}

fn declare_runtime<M: Module>(
    module: &mut M,
    name: &str,
    params: &[ir::Type],
    ret: Option<ir::Type>,
) -> Result<FuncId, CodegenError> {
    let sig = make_signature(module, params, ret);
    module
        .declare_function(name, Linkage::Import, &sig)
        .map_err(|e| module_error(&format!("cannot declare runtime symbol {name}"), e))
}

/// Declares an immutable imported data symbol (a runtime static read by
/// generated fast paths).
fn declare_data_symbol<M: Module>(module: &mut M, name: &str) -> Result<DataId, CodegenError> {
    module
        .declare_data(name, Linkage::Import, false, false)
        .map_err(|e| module_error(&format!("cannot declare runtime data symbol {name}"), e))
}

/// Module-local read-only byte constants materialised once per distinct
/// string/byte payload.
///
/// Generated code previously stored every name, module key and literal into
/// per-execution stack slots. Static data has the same read-only contract,
/// keeps pointers stable for runtime inline caches, and costs no stores at
/// run time. Empty payloads still define one zero byte so callers always pass
/// a non-null pointer with length zero.
struct StaticData {
    entries: HashMap<Vec<u8>, (DataId, usize)>,
    /// Number of static frame metadata blobs declared so far.
    frame_meta_count: usize,
    site_cache_count: usize,
    /// One slot-pointer word per `(module, name)` global read by the module.
    global_cells: HashMap<(String, String), DataId>,
}

impl StaticData {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            frame_meta_count: 0,
            site_cache_count: 0,
            global_cells: HashMap::new(),
        }
    }

    fn intern<M: Module>(
        &mut self,
        module: &mut M,
        bytes: &[u8],
    ) -> Result<(DataId, usize), CodegenError> {
        if let Some(&(id, len)) = self.entries.get(bytes) {
            return Ok((id, len));
        }
        let len = bytes.len();
        let name = format!("__hydro_bytes_{}", self.entries.len());
        let id = module
            .declare_data(&name, Linkage::Local, false, false)
            .map_err(|e| module_error(&format!("cannot declare byte constant {name}"), e))?;
        let mut data = DataDescription::new();
        if bytes.is_empty() {
            data.define(vec![0u8].into_boxed_slice());
        } else {
            data.define(bytes.to_vec().into_boxed_slice());
        }
        module
            .define_data(id, &data)
            .map_err(|e| module_error(&format!("cannot define byte constant {name}"), e))?;
        self.entries.insert(bytes.to_vec(), (id, len));
        Ok((id, len))
    }

    /// Reserves one zero-initialised, writable inline cache
    /// (`hydro_runtime::abi::SiteCache`) for an attribute or method site.
    fn global_cell<M: Module>(
        &mut self,
        module: &mut M,
        owner: &str,
        global: &str,
    ) -> Result<DataId, CodegenError> {
        let key = (owner.to_string(), global.to_string());
        if let Some(&id) = self.global_cells.get(&key) {
            return Ok(id);
        }
        let name = format!("__hydro_global_cell_{}", self.global_cells.len());
        let id = module
            .declare_data(&name, Linkage::Local, true, false)
            .map_err(|e| module_error(&format!("cannot declare global cell {name}"), e))?;
        let mut data = DataDescription::new();
        data.define_zeroinit(8);
        data.set_align(8);
        module
            .define_data(id, &data)
            .map_err(|e| module_error(&format!("cannot define global cell {name}"), e))?;
        self.global_cells.insert(key, id);
        Ok(id)
    }

    fn site_cache<M: Module>(&mut self, module: &mut M) -> Result<DataId, CodegenError> {
        let name = format!("__hydro_site_cache_{}", self.site_cache_count);
        self.site_cache_count += 1;
        let id = module
            .declare_data(&name, Linkage::Local, true, false)
            .map_err(|e| module_error(&format!("cannot declare inline cache {name}"), e))?;
        let mut data = DataDescription::new();
        data.define_zeroinit(hydro_runtime::abi::SITE_CACHE_SIZE);
        data.set_align(8);
        module
            .define_data(id, &data)
            .map_err(|e| module_error(&format!("cannot define inline cache {name}"), e))?;
        Ok(id)
    }

    /// Materialise one function's static frame metadata blob.
    ///
    /// Layout (72 bytes, little-endian, 8-byte pointers):
    /// `name_ptr@0`, `name_len@8`, `names_ptr@16`, `names_len@24`,
    /// `module_ptr@32`, `module_len@40`, `slots@48`,
    /// `params@56` (low 32 bits = positional argument count, high 32 bits =
    /// definition line / `co_firstlineno`), `flags@64 (u32)`,
    /// `first_line@68 (u32)` (first executable body line). The name, names and
    /// module byte blobs stay shared through [`Self::intern`]; the relocation
    /// slots point at them.
    #[allow(clippy::too_many_arguments)]
    fn frame_meta<M: Module>(
        &mut self,
        module: &mut M,
        name: &[u8],
        names: &[u8],
        module_name: &[u8],
        slots: usize,
        params: usize,
        flags: u32,
        definition_line: u32,
        first_exec_line: u32,
    ) -> Result<DataId, CodegenError> {
        let (name_id, name_len) = self.intern(module, name)?;
        let (names_id, names_len) = self.intern(module, names)?;
        let (module_id, module_len) = self.intern(module, module_name)?;
        let name = format!("__hydro_frame_meta_{}", self.frame_meta_count);
        self.frame_meta_count += 1;
        let id = module
            .declare_data(&name, Linkage::Local, false, false)
            .map_err(|e| module_error(&format!("cannot declare frame metadata {name}"), e))?;
        let mut contents = [0u8; 72];
        contents[8..16].copy_from_slice(&(name_len as u64).to_le_bytes());
        contents[24..32].copy_from_slice(&(names_len as u64).to_le_bytes());
        contents[40..48].copy_from_slice(&(module_len as u64).to_le_bytes());
        contents[48..56].copy_from_slice(&(slots as u64).to_le_bytes());
        let params_word =
            (params as u64 & 0xffff_ffff) | ((u64::from(definition_line) & 0xffff_ffff) << 32);
        contents[56..64].copy_from_slice(&params_word.to_le_bytes());
        contents[64..68].copy_from_slice(&flags.to_le_bytes());
        contents[68..72].copy_from_slice(&first_exec_line.to_le_bytes());
        let mut data = DataDescription::new();
        data.define(contents.to_vec().into_boxed_slice());
        data.set_align(8);
        let name_gv = module.declare_data_in_data(name_id, &mut data);
        data.write_data_addr(0, name_gv, 0);
        let names_gv = module.declare_data_in_data(names_id, &mut data);
        data.write_data_addr(16, names_gv, 0);
        let module_gv = module.declare_data_in_data(module_id, &mut data);
        data.write_data_addr(32, module_gv, 0);
        module
            .define_data(id, &data)
            .map_err(|e| module_error(&format!("cannot define frame metadata {name}"), e))?;
        Ok(id)
    }
}

/// Materialise a read-only byte constant in a function context.
fn static_bytes_extern<M: Module>(
    module: &mut M,
    consts: &mut StaticData,
    builder: &mut FunctionBuilder,
    ptr_ty: ir::Type,
    bytes: &[u8],
) -> Result<(Value, Value), CodegenError> {
    let (id, len) = consts.intern(module, bytes)?;
    let gv = module.declare_data_in_func(id, &mut *builder.func);
    let ptr = builder.ins().symbol_value(ptr_ty, gv);
    let len = builder.ins().iconst(ptr_ty, len as i64);
    Ok((ptr, len))
}

/// Declared runtime entry points used by the generated code.
struct Runtime {
    /// Exported data symbols read directly by generated fast paths.
    char_cache: DataId,
    trace_line_active: DataId,
    /// Depth up to which activations are entered and left inline.
    frame_limit: DataId,
    attribute_overrides: DataId,
    class_epoch: DataId,
    str_new: FuncId,
    /// Internal string accumulator (`StrBuilderNew/Append/Finish`).
    str_builder_new: FuncId,
    str_builder_append: FuncId,
    str_builder_finish: FuncId,
    /// Capacity-initialised string builder for fused f-string chains
    /// (`hydro_str_builder_new_capacity`/`hydro_str_builder_append_text`).
    str_builder_new_capacity: FuncId,
    str_builder_append_text: FuncId,
    bigint_from_str: FuncId,
    bytes_build: FuncId,
    float_new: FuncId,
    /// Interned float literal (`hydro_const_float`).
    const_float: FuncId,
    /// Interned string literal (`hydro_const_str`).
    const_str: FuncId,
    /// Interned bytes literal (`hydro_const_bytes`).
    const_bytes: FuncId,
    complex_new: FuncId,
    binop: FuncId,
    /// `str == str` / `str != str` for operands statically typed `str`: native
    /// text equality without the generic operator dispatch.
    /// Augmented-assignment operator: tries the left operand's `__i<op>__`
    /// method before falling back to [`Self::binop`].
    inplace_binop: FuncId,
    unop: FuncId,
    truthy: FuncId,
    print: FuncId,
    len: FuncId,
    to_str: FuncId,
    to_repr: FuncId,
    hash: FuncId,
    format: FuncId,
    /// Appends one f-string field into a native string builder with a static
    /// spec (`hydro_format_append`).
    format_append: FuncId,
    /// PEP 750 template construction: `Template` from ordered strings and
    /// interpolation objects.
    template_new: FuncId,
    /// One `Interpolation` object (value, expression text, conversion,
    /// format spec and debug flag).
    interpolation_new: FuncId,
    to_int: FuncId,
    to_float: FuncId,
    abs: FuncId,
    all: FuncId,
    min: FuncId,
    max: FuncId,
    ord: FuncId,
    chr: FuncId,
    list_new: FuncId,
    list_append: FuncId,
    tuple_new: FuncId,
    set_new: FuncId,
    set_add: FuncId,
    set_from: FuncId,
    frozenset_new: FuncId,
    frozenset_from: FuncId,
    range_new: FuncId,
    list_from: FuncId,
    tuple_from: FuncId,
    dict_from: FuncId,
    /// Static `dict.get` fast path (`hydro_dict_get_method`).
    dict_get_method: FuncId,
    function_new: FuncId,
    /// Process cache of first-class function values
    /// (`hydro_function_cache_get`/`hydro_function_cache_put`).
    function_cache_get: FuncId,
    function_cache_put: FuncId,
    closure_new: FuncId,
    cell_new: FuncId,
    cell_get: FuncId,
    cell_set: FuncId,
    function_params: FuncId,
    /// Attaches the source docstring of a generated wrapper
    /// (`hydro_function_set_doc(function, ptr, len)`).
    function_set_doc: FuncId,
    /// Stamps the defining module on a generated function value
    /// (`hydro_function_set_module(function, ptr, len)`).
    function_set_module: FuncId,
    function_meta: FuncId,
    coroutine_new: FuncId,
    generator_new: FuncId,
    async_generator_new: FuncId,
    await_value: FuncId,
    await_call: FuncId,
    await_entry: FuncId,
    yield_value: FuncId,
    yield_from: FuncId,
    builtin_function: FuncId,
    call: FuncId,
    call_star: FuncId,
    deferred_call: FuncId,
    arity_error: FuncId,
    map: FuncId,
    map_many: FuncId,
    filter: FuncId,
    sum: FuncId,
    enumerate: FuncId,
    zip: FuncId,
    unpack_seq: FuncId,
    unpack_star: FuncId,
    dict_new: FuncId,
    dict_set: FuncId,
    dict_merge: FuncId,
    subscript: FuncId,
    subscript_set: FuncId,
    /// Typed fast paths for operands whose static type proves the receiver:
    /// `list[index]`, `list[index] = value` and `str[index]`. Each falls back to
    /// the generic subscript inside the runtime when the dynamic value does not
    /// match, so behaviour is always identical to `hydro_subscript[_set]`.
    list_get: FuncId,
    list_set: FuncId,
    str_index: FuncId,
    /// Typed slice/index paths for statically known list/tuple receivers; each
    /// falls back to the generic runtime path for other dynamic receivers.
    list_slice: FuncId,
    tuple_slice: FuncId,
    tuple_get: FuncId,
    delete_subscript: FuncId,
    slice: FuncId,
    slice_set: FuncId,
    delete_slice: FuncId,
    module_call: FuncId,
    module_call_kw: FuncId,
    /// Fallback for the inline `math.floor(math.sqrt(int))` fast path.
    math_floor_sqrt_int: FuncId,
    module_get: FuncId,
    module_value: FuncId,
    /// Materializes a compiled extension module value (import name + path).
    extension_module_value: FuncId,
    deferred_import: FuncId,
    global_get: FuncId,
    global_set: FuncId,
    global_delete: FuncId,
    extension_call: FuncId,
    extension_get: FuncId,
    getattr: FuncId,
    getattr_ic: FuncId,
    global_get_cell: FuncId,
    setattr_ic: FuncId,
    method_ic: FuncId,
    await_method_ic: FuncId,
    plain_method_receiver_ic: FuncId,
    hasattr: FuncId,
    /// Direct guarded entries for statically named builtin calls.
    isinstance: FuncId,
    issubclass: FuncId,
    callable: FuncId,
    builtin_getattr_bytes: FuncId,
    builtin_getattr: FuncId,
    builtin_hasattr: FuncId,
    builtin_setattr_bytes: FuncId,
    builtin_setattr: FuncId,
    delete_attr: FuncId,
    class_new: FuncId,
    /// Class creation with several bases and/or an explicit metaclass.
    class_new_multi: FuncId,
    /// Allocates the pre-`__init__` instance of the class-call fast path,
    /// installing the payload a native container/scalar base supplies.
    instance_alloc: FuncId,
    /// Routes a dynamic `**mapping` into class-constructor slots.
    bind_class_kwargs: FuncId,
    /// Hidden ABI: the cached native class object of a built-in exception.
    exception_class: FuncId,
    method: FuncId,
    method_kw: FuncId,
    call_kw: FuncId,
    /// Call through a value with `*args` and/or `**kwargs` operands.
    call_star_kw: FuncId,
    /// Method call with `*args` and/or `**kwargs` operands.
    method_star_kw: FuncId,
    iter_new: FuncId,
    iter_next: FuncId,
    iter_of: FuncId,
    /// Phase-2 iteration unpacking helper (`hydro_iter_next_unpack`).
    iter_next_unpack: FuncId,
    /// `next(obj[, default])` fast entry: returns the value or
    /// `YIELD_ERROR_TAG` with the exception already pending.
    next_checked: FuncId,
    set_file: FuncId,
    set_line: FuncId,
    /// Fused frame entry/exit helpers used by generated function prologues
    /// and epilogues.
    frame_stack: FuncId,
    frame_enter_slow: FuncId,
    safepoint: FuncId,
    frame_leave_slow: FuncId,
    /// Precise shadow frame for locals/return/temporaries. The `_sp` variant
    /// also records the exact native stack extent of the generated frame so
    /// the conservative scan can skip its (possibly stale) spill slots.
    gc_frame_push_sp: FuncId,
    gc_frame_pop: FuncId,
    /// Narrows the scanned prefix of the innermost precise frame.
    /// Registered ranges over argument/literal stack arrays.
    gc_scope_push: FuncId,
    gc_scope_pop: FuncId,
    /// Announces a fiber's creation-time argument buffer from the entry
    /// wrapper, and releases it from the target prologue.
    fiber_release_args: FuncId,
    fiber_finish_args_release: FuncId,
    exc_pending: FuncId,
    exc_value: FuncId,
    /// Exception whose handler is active (bare `raise` across calls).
    exc_handled: FuncId,
    exc_clear: FuncId,
    exc_handler_push: FuncId,
    exc_handler_pop: FuncId,
    exc_handler_depth: FuncId,
    exc_handler_truncate: FuncId,
    raise: FuncId,
    raise_value: FuncId,
    raise_from: FuncId,
    raise_value_from: FuncId,
    exc_matches: FuncId,
    /// `except <expr>:` value matcher: (exception, matcher) -> i32, with
    /// CPython's `TypeError` for operands that cannot catch.
    exc_matches_value: FuncId,
    /// `except*` protocol. `exc_star_begin(orig) -> token` opens a split
    /// session over the caught exception; `exc_star_match(token, matcher)`
    /// returns the subset one clause selects (or `None`) and advances the
    /// unhandled remainder; `exc_star_raised(token)` records the exception a
    /// clause body raised (reading and clearing the pending exception);
    /// `exc_star_finish(token)` returns the exception to re-raise after the
    /// last clause (or `None`) and closes the session.
    exc_star_begin: FuncId,
    exc_star_match: FuncId,
    exc_star_raised: FuncId,
    exc_star_finish: FuncId,
    uncaught: FuncId,
    runtime_init: FuncId,
    runtime_shutdown: FuncId,
    register_function: FuncId,
    /// Registers a compiled module body, keyed by import name.
    register_module_initializer: FuncId,
    /// Runs a registered module body once, on demand.
    initialize_module: FuncId,
    spawn_child: FuncId,
    /// Function-entry profiling hook, declared only when
    /// [`CodegenOptions::collect_profile`] is set so default objects contain
    /// no extra import.
    profile_hit: Option<FuncId>,
}

impl Runtime {
    fn declare<M: Module>(module: &mut M, collect_profile: bool) -> Result<Runtime, CodegenError> {
        let ptr = module.target_config().pointer_type();
        let i64t = types::I64;
        let i32t = types::I32;
        let char_cache = declare_data_symbol(module, "HYDRO_CHAR_CACHE")?;
        let trace_line_active = declare_data_symbol(module, "HYDRO_TRACE_LINE_ACTIVE")?;
        let frame_limit = declare_data_symbol(module, "HYDRO_FRAME_LIMIT")?;
        let attribute_overrides = declare_data_symbol(module, "HYDRO_ATTRIBUTE_OVERRIDES")?;
        let class_epoch = declare_data_symbol(module, "HYDRO_CLASS_EPOCH")?;
        Ok(Runtime {
            char_cache,
            trace_line_active,
            frame_limit,
            attribute_overrides,
            class_epoch,
            str_new: declare_runtime(module, "hydro_str_new", &[ptr, ptr], Some(i64t))?,
            // String accumulator for a proved `s += ...` loop: build (seed,
            // value) -> builder, append (builder, value) -> builder, finish
            // (builder) -> str.
            str_builder_new: declare_runtime(module, "hydro_str_builder_new", &[i64t], Some(i64t))?,
            str_builder_append: declare_runtime(
                module,
                "hydro_str_builder_append",
                &[i64t, i64t],
                Some(i64t),
            )?,
            str_builder_finish: declare_runtime(
                module,
                "hydro_str_builder_finish",
                &[i64t],
                Some(i64t),
            )?,
            // Capacity is an `i64` in the ABI; the append text pointer/length
            // pair has a `size_t` length (pointer-width).
            str_builder_new_capacity: declare_runtime(
                module,
                "hydro_str_builder_new_capacity",
                &[i64t],
                Some(i64t),
            )?,
            str_builder_append_text: declare_runtime(
                module,
                "hydro_str_builder_append_text",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            // Decimal literal bytes (the ABI parses an optional leading `-`);
            // the result is a tagged `int` or a heap `BigInt` value.
            bigint_from_str: declare_runtime(
                module,
                "hydro_bigint_from_str",
                &[ptr, ptr],
                Some(i64t),
            )?,
            // `argc` is `uint64_t` in the ABI: pointer-width.
            bytes_build: declare_runtime(module, "hydro_bytes_build", &[ptr, ptr], Some(i64t))?,
            float_new: declare_runtime(module, "hydro_float_new", &[types::F64], Some(i64t))?,
            const_float: declare_runtime(module, "hydro_const_float", &[types::F64], Some(i64t))?,
            const_str: declare_runtime(module, "hydro_const_str", &[ptr, ptr], Some(i64t))?,
            const_bytes: declare_runtime(module, "hydro_const_bytes", &[ptr, ptr], Some(i64t))?,
            // Complex literals: one tagged `complex` instance with its real
            // and imaginary parts (both binary64).
            complex_new: declare_runtime(
                module,
                "hydro_complex_new",
                &[types::F64, types::F64],
                Some(i64t),
            )?,
            binop: declare_runtime(module, "hydro_binop", &[i32t, i64t, i64t], Some(i64t))?,
            inplace_binop: declare_runtime(
                module,
                "hydro_inplace_binop",
                &[i32t, i64t, i64t],
                Some(i64t),
            )?,
            unop: declare_runtime(module, "hydro_unop", &[i32t, i64t], Some(i64t))?,
            truthy: declare_runtime(module, "hydro_truthy", &[i64t], Some(i64t))?,
            print: declare_runtime(module, "hydro_print", &[i64t, ptr], Some(i64t))?,
            len: declare_runtime(module, "hydro_len", &[i64t], Some(i64t))?,
            to_str: declare_runtime(module, "hydro_to_str", &[i64t], Some(i64t))?,
            to_repr: declare_runtime(module, "hydro_to_repr", &[i64t], Some(i64t))?,
            hash: declare_runtime(module, "hydro_hash", &[i64t], Some(i64t))?,
            // One f-string field: value, static spec (ptr+len) and a `uint8_t`
            // conversion flag passed in a 32-bit register (C ABI).
            format: declare_runtime(
                module,
                "hydro_format_value",
                &[i64t, ptr, ptr, i32t],
                Some(i64t),
            )?,
            // Fused f-string field append: builder, value, static spec bytes
            // (ptr+len, `size_t`) and a `uint8_t` conversion in a 32-bit
            // register.
            format_append: declare_runtime(
                module,
                "hydro_format_append",
                &[i64t, i64t, ptr, ptr, i32t],
                Some(i64t),
            )?,
            // `strings_len`/`interpolations_len` are `size_t` in the ABI
            // (pointer-width); the two pointers reference tagged arrays.
            template_new: declare_runtime(
                module,
                "hydro_template_new",
                &[ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // `value`, expression bytes (ptr+len), a `uint8_t` conversion in a
            // 32-bit register, the tagged format spec (or `None`) and a
            // `uint8_t` debug flag in a 32-bit register.
            interpolation_new: declare_runtime(
                module,
                "hydro_interpolation_new",
                &[i64t, ptr, ptr, i32t, i64t, i32t],
                Some(i64t),
            )?,
            to_int: declare_runtime(module, "hydro_to_int", &[i64t], Some(i64t))?,
            to_float: declare_runtime(module, "hydro_to_float", &[i64t], Some(i64t))?,
            abs: declare_runtime(module, "hydro_abs", &[i64t], Some(i64t))?,
            all: declare_runtime(module, "hydro_all", &[i64t], Some(i64t))?,
            // `argc` is `usize` in the ABI: pointer-width.
            min: declare_runtime(module, "hydro_min", &[ptr, ptr], Some(i64t))?,
            max: declare_runtime(module, "hydro_max", &[ptr, ptr], Some(i64t))?,
            ord: declare_runtime(module, "hydro_ord", &[i64t], Some(i64t))?,
            chr: declare_runtime(module, "hydro_chr", &[i64t], Some(i64t))?,
            // `argc`/lengths are `usize`/`uint64_t` in the ABI: pointer-width.
            list_new: declare_runtime(module, "hydro_list_new", &[ptr, ptr], Some(i64t))?,
            list_append: declare_runtime(module, "hydro_list_append", &[i64t, i64t], Some(i64t))?,
            tuple_new: declare_runtime(module, "hydro_tuple_new", &[ptr, ptr], Some(i64t))?,
            // `argc` is `uint64_t` in the ABI: pointer-width.
            set_new: declare_runtime(module, "hydro_set_new", &[ptr, ptr], Some(i64t))?,
            set_add: declare_runtime(module, "hydro_set_add", &[i64t, i64t], Some(i64t))?,
            set_from: declare_runtime(module, "hydro_set_from", &[i64t], Some(i64t))?,
            // `frozenset` builds the native immutable class instead of a set.
            frozenset_new: declare_runtime(module, "hydro_frozenset_new", &[ptr, ptr], Some(i64t))?,
            frozenset_from: declare_runtime(module, "hydro_frozenset_from", &[i64t], Some(i64t))?,
            range_new: declare_runtime(module, "hydro_range_new", &[i64t, i64t, i64t], Some(i64t))?,
            list_from: declare_runtime(module, "hydro_list_from", &[i64t], Some(i64t))?,
            tuple_from: declare_runtime(module, "hydro_tuple_from", &[i64t], Some(i64t))?,
            dict_from: declare_runtime(module, "hydro_dict_from", &[i64t], Some(i64t))?,
            dict_get_method: declare_runtime(
                module,
                "hydro_dict_get_method",
                &[i64t, i64t, i64t, i64t],
                Some(i64t),
            )?,
            // `wrapper` is an `i64` function pointer in the ABI; `arity` and
            // `name_len` are `uint64_t`/`size_t`: pointer-width. `flags` is a
            // `uint32_t` (bit0 async, bit1 generator).
            function_new: declare_runtime(
                module,
                "hydro_function_new",
                &[i64t, ptr, ptr, ptr, i32t],
                Some(i64t),
            )?,
            // `hydro_function_cache_get(key_ptr, key_len, wrapper)` and
            // `hydro_function_cache_put(key_ptr, key_len, function)`: the
            // process-wide identity cache for capture-free function values.
            function_cache_get: declare_runtime(
                module,
                "hydro_function_cache_get",
                &[ptr, ptr, i64t],
                Some(i64t),
            )?,
            function_cache_put: declare_runtime(
                module,
                "hydro_function_cache_put",
                &[ptr, ptr, i64t],
                Some(i64t),
            )?,
            // `wrapper` is an `i64`; `arity`, `name_len` and `capture_count`
            // are `size_t`, `captures` is a pointer to tagged values and
            // `flags` is a `uint32_t` (bit0 async, bit1 generator).
            closure_new: declare_runtime(
                module,
                "hydro_closure_new",
                &[i64t, ptr, ptr, ptr, ptr, ptr, i32t],
                Some(i64t),
            )?,
            // Closure cells: allocate with an initial value, read, store.
            cell_new: declare_runtime(module, "hydro_cell_new", &[i64t], Some(i64t))?,
            cell_get: declare_runtime(module, "hydro_cell_get", &[i64t], Some(i64t))?,
            cell_set: declare_runtime(module, "hydro_cell_set", &[i64t, i64t], None)?,
            // `function`, the parameter count and a pointer to `2 * count`
            // words (name pointer, name length) of user-visible parameter
            // names. Returns the function value unchanged.
            function_params: declare_runtime(
                module,
                "hydro_function_params",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            function_set_doc: declare_runtime(
                module,
                "hydro_function_set_doc",
                &[i64t, ptr, ptr],
                None,
            )?,
            // Returns the stamped function value; invalid input reports
            // `None` without raising, so the result needs no exception check.
            function_set_module: declare_runtime(
                module,
                "hydro_function_set_module",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            function_meta: declare_runtime(
                module,
                "hydro_function_meta",
                &[i64t, i64t, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // `entry` is the `__hydro_wrap_N` trampoline address passed as an
            // `i64` (like `wrapper` above); `argc` is `size_t` and `argv`
            // points to the tagged arguments.
            coroutine_new: declare_runtime(
                module,
                "hydro_coroutine_new",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            generator_new: declare_runtime(
                module,
                "hydro_generator_new",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            async_generator_new: declare_runtime(
                module,
                "hydro_async_generator_new",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            // `hydro_await` takes the awaitable and returns its result;
            // `hydro_yield` takes the yielded value and returns the value sent
            // on resume; `hydro_yield_from` delegates iteration to an iterable
            // and returns its result.
            await_value: declare_runtime(module, "hydro_await", &[i64t], Some(i64t))?,
            await_call: declare_runtime(module, "hydro_await_call", &[i64t, ptr, ptr], Some(i64t))?,
            await_entry: declare_runtime(
                module,
                "hydro_await_entry",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            yield_value: declare_runtime(module, "hydro_yield_checked", &[i64t], Some(i64t))?,
            yield_from: declare_runtime(module, "hydro_yield_from", &[i64t], Some(i64t))?,
            // `name_len` is a `size_t` in the ABI: pointer-width.
            builtin_function: declare_runtime(
                module,
                "hydro_builtin_function",
                &[ptr, ptr],
                Some(i64t),
            )?,
            call: declare_runtime(module, "hydro_call", &[i64t, ptr, ptr], Some(i64t))?,
            // Generic starred call: `fn(args, *star)`. `argc`/`argv` are the
            // leading positional operands; `star` is the tagged list/tuple to
            // flatten after them.
            call_star: declare_runtime(
                module,
                "hydro_call_star",
                &[i64t, ptr, ptr, i64t],
                Some(i64t),
            )?,
            // `argc` is `size_t`/pointer-width; the helper only raises.
            deferred_call: declare_runtime(module, "hydro_deferred_call", &[ptr, ptr], Some(i64t))?,
            // `(expected, actual)` as `i64`; the wrapper passes its bound
            // positional maximum and the supplied count.
            arity_error: declare_runtime(module, "hydro_arity_error", &[i64t, i64t], Some(i64t))?,
            map: declare_runtime(module, "hydro_map", &[i64t, i64t], Some(i64t))?,
            map_many: declare_runtime(module, "hydro_map_many", &[ptr, ptr], Some(i64t))?,
            filter: declare_runtime(module, "hydro_filter", &[i64t, i64t], Some(i64t))?,
            sum: declare_runtime(module, "hydro_sum", &[i64t, i64t], Some(i64t))?,
            enumerate: declare_runtime(module, "hydro_enumerate", &[i64t, i64t], Some(i64t))?,
            // `argc` is `uint64_t` in the ABI: pointer-width.
            zip: declare_runtime(module, "hydro_zip", &[ptr, ptr], Some(i64t))?,
            // `expected` is a `size_t` in the ABI: pointer-width. Returns the
            // sequence being unpacked (the input itself for strings, bytes,
            // lists and tuples; a fresh list for other iterables).
            unpack_seq: declare_runtime(module, "hydro_unpack_seq", &[i64t, ptr], Some(i64t))?,
            // `value`, the number of targets before and after the starred one.
            // Returns a fresh list whose starred slot holds the middle list.
            unpack_star: declare_runtime(
                module,
                "hydro_unpack_star",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            dict_new: declare_runtime(module, "hydro_dict_new", &[ptr, ptr, ptr], Some(i64t))?,
            dict_set: declare_runtime(module, "hydro_dict_set", &[i64t, i64t, i64t], Some(i64t))?,
            dict_merge: declare_runtime(module, "hydro_dict_merge", &[i64t, i64t], Some(i64t))?,
            subscript: declare_runtime(module, "hydro_subscript", &[i64t, i64t], Some(i64t))?,
            subscript_set: declare_runtime(
                module,
                "hydro_subscript_set",
                &[i64t, i64t, i64t],
                Some(i64t),
            )?,
            list_get: declare_runtime(module, "hydro_list_get", &[i64t, i64t], Some(i64t))?,
            list_set: declare_runtime(module, "hydro_list_set", &[i64t, i64t, i64t], Some(i64t))?,
            str_index: declare_runtime(module, "hydro_str_index", &[i64t, i64t], Some(i64t))?,
            // Typed slice/index fast paths; each falls back to the generic
            // runtime entry point for any other dynamic receiver.
            list_slice: declare_runtime(
                module,
                "hydro_list_slice",
                &[i64t, i64t, i64t, i64t],
                Some(i64t),
            )?,
            tuple_slice: declare_runtime(
                module,
                "hydro_tuple_slice",
                &[i64t, i64t, i64t, i64t],
                Some(i64t),
            )?,
            tuple_get: declare_runtime(module, "hydro_tuple_get", &[i64t, i64t], Some(i64t))?,
            // `del object[index]`: removes a list element or a dict entry.
            // Returns the runtime `None`; errors are reported through the
            // pending exception.
            delete_subscript: declare_runtime(
                module,
                "hydro_delete_subscript",
                &[i64t, i64t],
                Some(i64t),
            )?,
            slice: declare_runtime(module, "hydro_slice", &[i64t, i64t, i64t, i64t], Some(i64t))?,
            // `target[start:stop:step] = value`; bounds and value are tagged
            // values, omitted bounds are `None`. Returns the runtime `None`;
            // errors are reported through the pending exception.
            slice_set: declare_runtime(
                module,
                "hydro_slice_set",
                &[i64t, i64t, i64t, i64t, i64t],
                Some(i64t),
            )?,
            // `del target[start:stop:step]`; bounds are tagged values, omitted
            // bounds are `None`. Only lists accept slice deletion.
            delete_slice: declare_runtime(
                module,
                "hydro_delete_slice",
                &[i64t, i64t, i64t, i64t],
                Some(i64t),
            )?,
            // `module_len`, `function_len` and `argc` are `size_t`/`uint64_t`
            // in the ABI: pointer-width.
            module_call: declare_runtime(
                module,
                "hydro_module_call",
                &[ptr, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // Same prefix as `hydro_module_call`, plus `kwargc` and `kw_argv`
            // (`2 * kwargc` tagged values: name, value, ...).
            module_call_kw: declare_runtime(
                module,
                "hydro_module_call_kw",
                &[ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // Fallback for the inline `math.floor(math.sqrt(int))` fast path:
            // one tagged value in, one tagged value out.
            math_floor_sqrt_int: declare_runtime(
                module,
                "hydro_math_floor_sqrt_int",
                &[i64t],
                Some(i64t),
            )?,
            // `module_len`/`name_len` are `size_t` in the ABI: pointer-width.
            module_get: declare_runtime(
                module,
                "hydro_module_get",
                &[ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // `name_len` is a `size_t` in the ABI: pointer-width.
            module_value: declare_runtime(module, "hydro_module_value", &[ptr, ptr], Some(i64t))?,
            // Import name and shared-object path, each a pointer/length pair.
            extension_module_value: declare_runtime(
                module,
                "hydro_extension_module_value",
                &[ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // Module name, optional member and optional shared-object path,
            // each a pointer/length pair. The helper resolves the name from
            // the runtime registry or raises `ImportError`.
            deferred_import: declare_runtime(
                module,
                "hydro_deferred_import",
                &[ptr, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // Module name plus global name, each a pointer/length pair.
            global_get: declare_runtime(
                module,
                "hydro_global_get",
                &[ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            global_set: declare_runtime(
                module,
                "hydro_global_set",
                &[ptr, ptr, ptr, ptr, i64t],
                Some(i64t),
            )?,
            // Module name plus global name, each a pointer/length pair. The
            // helper removes the entry and raises `NameError` when it is
            // missing.
            global_delete: declare_runtime(
                module,
                "hydro_global_delete",
                &[ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // Compiled CPython extension member: `path_len`, `member_len` and
            // `argc` are `size_t`/`usize` in the ABI: pointer-width. `argv`
            // points to `argc` tagged values and `path` is the shared-object
            // file name (not `init_name`).
            extension_call: declare_runtime(
                module,
                "hydro_extension_call",
                &[ptr, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // Same `path`/`member` (ptr+len) pair as `extension_call`.
            extension_get: declare_runtime(
                module,
                "hydro_extension_get",
                &[ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // `name_len` is a `size_t` in the ABI: pointer-width.
            getattr: declare_runtime(module, "hydro_getattr", &[i64t, ptr, ptr], Some(i64t))?,
            global_get_cell: declare_runtime(
                module,
                "hydro_global_get_cell",
                &[ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // The `_ic` variants take the site's inline cache as last argument.
            getattr_ic: declare_runtime(
                module,
                "hydro_getattr_ic",
                &[i64t, ptr, ptr, ptr],
                Some(i64t),
            )?,
            setattr_ic: declare_runtime(
                module,
                "hydro_setattr_ic",
                &[i64t, ptr, ptr, i64t, ptr],
                Some(i64t),
            )?,
            method_ic: declare_runtime(
                module,
                "hydro_method_ic",
                &[i64t, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            await_method_ic: declare_runtime(
                module,
                "hydro_await_method_ic",
                &[i64t, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            plain_method_receiver_ic: declare_runtime(
                module,
                "hydro_plain_method_receiver_ic",
                &[i64t, ptr, ptr, ptr],
                Some(i32t),
            )?,
            hasattr: declare_runtime(module, "hydro_hasattr", &[i64t, ptr, ptr], Some(i64t))?,
            // `name_len` is a `size_t` in the ABI: pointer-width.
            isinstance: declare_runtime(module, "hydro_isinstance", &[i64t, i64t], Some(i64t))?,
            issubclass: declare_runtime(module, "hydro_issubclass", &[i64t, i64t], Some(i64t))?,
            callable: declare_runtime(module, "hydro_callable", &[i64t], Some(i64t))?,
            // `name_len` is pointer-width; the trailing flag is `int32_t`.
            builtin_getattr_bytes: declare_runtime(
                module,
                "hydro_builtin_getattr_bytes",
                &[i64t, ptr, ptr, i64t, i32t],
                Some(i64t),
            )?,
            builtin_getattr: declare_runtime(
                module,
                "hydro_builtin_getattr",
                &[i64t, i64t, i64t, i32t],
                Some(i64t),
            )?,
            builtin_hasattr: declare_runtime(
                module,
                "hydro_builtin_hasattr",
                &[i64t, i64t],
                Some(i64t),
            )?,
            builtin_setattr_bytes: declare_runtime(
                module,
                "hydro_builtin_setattr_bytes",
                &[i64t, ptr, ptr, i64t],
                Some(i64t),
            )?,
            builtin_setattr: declare_runtime(
                module,
                "hydro_builtin_setattr",
                &[i64t, i64t, i64t],
                Some(i64t),
            )?,
            // `del obj.name`: `name_len` is a `size_t` in the ABI. Removes an
            // instance attribute; classes and other receivers raise.
            delete_attr: declare_runtime(
                module,
                "hydro_delete_attr",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            // `name_len`, `method_count` and `attr_count` are `usize` in the
            // ABI: pointer-width. `names_ptr`/`funcs_ptr`/`kinds_ptr` hold the
            // method names, function values and raw binding-kind tags;
            // `attr_names_ptr`/`attr_values_ptr` hold class attribute
            // name/value pairs.
            class_new: declare_runtime(
                module,
                "hydro_class_new",
                &[ptr, ptr, i64t, ptr, ptr, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // `argc`/`fixed_count` are pointer-width (`size_t`); `vararg_index`
            // is an `int64_t` (`-1` when the initializer has no `*args`).
            instance_alloc: declare_runtime(
                module,
                "hydro_instance_alloc",
                &[i64t, ptr, ptr, ptr, i64t],
                Some(i64t),
            )?,
            // `name_len`/`base_count`/`method_count`/`attr_count` are
            // pointer-width; `bases_ptr` points at `base_count` class values
            // and `metaclass` is the tagged class value or `None`.
            class_new_multi: declare_runtime(
                module,
                "hydro_class_new_multi",
                &[ptr, ptr, ptr, ptr, i64t, ptr, ptr, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            bind_class_kwargs: declare_runtime(
                module,
                "hydro_bind_class_kwargs",
                &[i64t, ptr, ptr, ptr, i64t, ptr, ptr],
                Some(i64t),
            )?,
            // `tag` is a `uint32_t`; the runtime returns the cached native
            // class object for that built-in exception.
            exception_class: declare_runtime(module, "hydro_exception_class", &[i32t], Some(i64t))?,
            // `name_len`/`argc` are `size_t`/`uint64_t` in the ABI: pointer-width.
            method: declare_runtime(
                module,
                "hydro_method",
                &[i64t, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // `name_len`, `argc` and `kwargc` are `size_t`/`uint64_t` in the
            // ABI: pointer-width. `kw_argv` holds `[name, value]` pairs.
            method_kw: declare_runtime(
                module,
                "hydro_method_kw",
                &[i64t, ptr, ptr, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            call_kw: declare_runtime(
                module,
                "hydro_call_kw",
                &[i64t, ptr, ptr, ptr, ptr],
                Some(i64t),
            )?,
            // `name_len` and `kwargc` are pointer-width; `star` is the tagged
            // operand to flatten, `kw_argv` holds `[name, value]` pairs.
            // `f(args..., *star, kw=..., **star_map)`: `argc`/`kwargc` are
            // pointer-width, `star`/`star_map` are tagged values (`None`
            // sentinel when absent).
            call_star_kw: declare_runtime(
                module,
                "hydro_call_star_kw",
                &[i64t, ptr, ptr, i64t, ptr, ptr, i64t],
                Some(i64t),
            )?,
            method_star_kw: declare_runtime(
                module,
                "hydro_method_star_kw",
                &[i64t, ptr, ptr, ptr, ptr, i64t, ptr, ptr, i64t],
                Some(i64t),
            )?,
            iter_new: declare_runtime(module, "hydro_iter_new", &[i64t], Some(i64t))?,
            iter_next: declare_runtime(module, "hydro_iter_next", &[i64t, ptr], Some(i64t))?,
            iter_of: declare_runtime(module, "hydro_iter", &[i64t], Some(i64t))?,
            // `out` points to `count` tagged output slots; `count` is
            // `size_t` (pointer-width).
            iter_next_unpack: declare_runtime(
                module,
                "hydro_iter_next_unpack",
                &[i64t, ptr, ptr],
                Some(i64t),
            )?,
            // `has_default` is a plain `i64` flag (1/0).
            // `has_default` is a plain `i64` flag (1/0). The checked variant
            // returns `YIELD_ERROR_TAG` when an exception is pending instead
            // of forcing generated code to poll the pending flag.
            next_checked: declare_runtime(
                module,
                "hydro_next_checked",
                &[i64t, i64t, i64t],
                Some(i64t),
            )?,
            set_file: declare_runtime(module, "hydro_set_file", &[ptr, ptr], None)?,
            set_line: declare_runtime(module, "hydro_set_line", &[i32t], None)?,
            // The running context's activation list, and the cold halves of
            // entering and leaving an activation (see `frame.rs`).
            frame_stack: declare_runtime(module, "hydro_frame_stack", &[], Some(ptr))?,
            frame_enter_slow: declare_runtime(
                module,
                "hydro_frame_enter_slow",
                &[ptr, ptr],
                Some(i64t),
            )?,
            frame_leave_slow: declare_runtime(module, "hydro_frame_leave_slow", &[ptr], None)?,
            // Cooperative GC safepoint: no arguments, no result. AOT resolves
            // it by name; the JIT binds it in `backend::jit::register_runtime_symbols`.
            safepoint: declare_runtime(module, "hydro_safepoint", &[], None)?,
            // Precise roots: `frame_push_sp(base, capacity, sp, stack_high)`
            // zero-fills the shadow frame and records the generated frame's
            // native stack extent, `frame_pop(token)` unregisters it, and
            // `frame_used(token, used)` sets the scanned prefix. Stack arrays
            // are registered with `scope_push(base, count)`/`scope_pop(token)`.
            gc_frame_push_sp: declare_runtime(
                module,
                "hydro_gc_frame_push_sp",
                &[ptr, ptr, ptr, ptr],
                Some(ptr),
            )?,
            gc_frame_pop: declare_runtime(module, "hydro_gc_frame_pop", &[ptr], None)?,
            gc_scope_push: declare_runtime(module, "hydro_gc_scope_push", &[ptr, ptr], Some(ptr))?,
            gc_scope_pop: declare_runtime(module, "hydro_gc_scope_pop", &[ptr], None)?,
            fiber_release_args: declare_runtime(module, "hydro_fiber_release_args", &[ptr], None)?,
            fiber_finish_args_release: declare_runtime(
                module,
                "hydro_fiber_finish_args_release",
                &[],
                None,
            )?,
            exc_pending: declare_runtime(module, "hydro_exc_pending", &[], Some(i64t))?,
            exc_value: declare_runtime(module, "hydro_exc_value", &[], Some(i64t))?,
            exc_handled: declare_runtime(module, "hydro_exc_handled", &[], Some(i64t))?,
            exc_clear: declare_runtime(module, "hydro_exc_clear", &[], Some(i64t))?,
            exc_handler_push: declare_runtime(
                module,
                "hydro_exc_handler_push",
                &[i64t],
                Some(i64t),
            )?,
            exc_handler_pop: declare_runtime(module, "hydro_exc_handler_pop", &[], Some(i64t))?,
            exc_handler_depth: declare_runtime(module, "hydro_exc_handler_depth", &[], Some(i64t))?,
            exc_handler_truncate: declare_runtime(
                module,
                "hydro_exc_handler_truncate",
                &[i64t],
                Some(i64t),
            )?,
            raise: declare_runtime(module, "hydro_raise", &[i32t, i64t], Some(i64t))?,
            raise_value: declare_runtime(module, "hydro_raise_value", &[i64t], Some(i64t))?,
            // Explicit chaining. Both arguments are tagged values; a `None`
            // cause stands for `from None` (no chained traceback).
            raise_from: declare_runtime(
                module,
                "hydro_raise_from",
                &[i32t, i64t, i64t],
                Some(i64t),
            )?,
            raise_value_from: declare_runtime(
                module,
                "hydro_raise_value_from",
                &[i64t, i64t],
                Some(i64t),
            )?,
            // Exception-hierarchy test used by `except Exception` /
            // `except BaseException`; returns 1 when the pending exception
            // matches the encoded hierarchy kind.
            exc_matches: declare_runtime(module, "hydro_exc_matches", &[i32t], Some(i32t))?,
            // Dynamic `except <expr>:` matcher: (exception, matcher) -> i32.
            exc_matches_value: declare_runtime(
                module,
                "hydro_exc_matches_value",
                &[i64t, i64t],
                Some(i32t),
            )?,
            // `except*` split sessions (see `RuntimeFns`): every argument and
            // result is a tagged value; the token returned by `begin` is a
            // tagged integer identifying the session.
            exc_star_begin: declare_runtime(module, "hydro_exc_star_begin", &[i64t], Some(i64t))?,
            exc_star_match: declare_runtime(
                module,
                "hydro_exc_star_match",
                &[i64t, i64t],
                Some(i64t),
            )?,
            exc_star_raised: declare_runtime(module, "hydro_exc_star_raised", &[i64t], Some(i64t))?,
            exc_star_finish: declare_runtime(module, "hydro_exc_star_finish", &[i64t], Some(i64t))?,
            uncaught: declare_runtime(module, "hydro_uncaught", &[], Some(i64t))?,
            runtime_init: declare_runtime(module, "hydro_runtime_init", &[], None)?,
            runtime_shutdown: declare_runtime(module, "hydro_runtime_shutdown", &[], None)?,
            register_function: declare_runtime(
                module,
                "hydro_register_function",
                &[ptr, ptr, ptr, ptr],
                None,
            )?,
            register_module_initializer: declare_runtime(
                module,
                "hydro_register_module_initializer",
                &[ptr, ptr, ptr],
                None,
            )?,
            initialize_module: declare_runtime(
                module,
                "hydro_initialize_module",
                &[ptr, ptr],
                Some(i64t),
            )?,
            spawn_child: declare_runtime(module, "hydro_spawn_child", &[], Some(i32t))?,
            // Only declared when profiling is requested: an unused import
            // would otherwise change object output under default options.
            profile_hit: if collect_profile {
                Some(declare_runtime(
                    module,
                    "hydro_profile_hit",
                    &[ptr, ptr],
                    None,
                )?)
            } else {
                None
            },
        })
    }
}

/// Lower the complete program into `module` and return the `hydro_main` symbol.
///
/// All program functions are declared first so that calls (including forward
/// references and recursion) can be emitted while the bodies are lowered.
/// `options` only affects instrumentation and the order in which real function
/// bodies are emitted; symbol ids and semantics are unchanged.
pub(crate) fn lower_program<M: Module>(
    module: &mut M,
    program: &Program,
    options: &CodegenOptions,
) -> Result<FuncId, CodegenError> {
    let cold = BTreeSet::new();
    lower_program_with_cold(module, program, options, &cold)
}

pub(crate) fn lower_program_with_cold<M: Module>(
    module: &mut M,
    program: &Program,
    options: &CodegenOptions,
    cold_functions: &BTreeSet<String>,
) -> Result<FuncId, CodegenError> {
    let cold_isa = if cold_functions.is_empty() {
        None
    } else {
        Some(build_cold_isa(module.isa().flags().is_pic())?)
    };
    if program.functions.is_empty() {
        return Err(CodegenError::new(
            "program contains no functions (module body missing)",
        ));
    }
    if program.main as usize >= program.functions.len() {
        let main_id = program.main;
        return Err(CodegenError::new(format!(
            "program main function id {main_id} is out of range"
        )));
    }

    let runtime = Runtime::declare(module, options.collect_profile)?;
    let mut consts = StaticData::new();
    let ptr_ty = module.target_config().pointer_type();

    let mut symbols: HashMap<FunctionId, FuncId> = HashMap::new();
    for (index, function) in program.functions.iter().enumerate() {
        let signature = make_signature(
            module,
            &vec![types::I64; function.params.len()],
            Some(types::I64),
        );
        let name = format!("__hydro_fn_{index}");
        let id = module
            .declare_function(&name, Linkage::Local, &signature)
            .map_err(|e| module_error(&format!("cannot declare function {name}"), e))?;
        symbols.insert(index as FunctionId, id);
    }

    // Multi-value direct-return variants: one hidden symbol per (callee,
    // arity) pair used by an immediately-unpacked tuple/list return. The
    // normal function symbols and wrappers stay unchanged.
    let variants_needed = discover_multi_return_variants(program);
    let mut variants: HashMap<(FunctionId, usize), FuncId> = HashMap::new();
    for &(callee_id, arity) in &variants_needed {
        let function = &program.functions[callee_id as usize];
        let mut param_types = vec![types::I64; function.params.len()];
        param_types.push(ptr_ty);
        let signature = make_signature(module, &param_types, Some(types::I64));
        let name = format!("__hydro_mv_{callee_id}_{arity}");
        let id = module
            .declare_function(&name, Linkage::Local, &signature)
            .map_err(|e| module_error(&format!("cannot declare variant {name}"), e))?;
        variants.insert((callee_id, arity), id);
    }

    // One trampoline per program function: `hydro_call` passes a uniform
    // `(argv)` pointer and expects an `i64` result, while the program
    // functions take their arguments individually. The wrappers live in the
    // same module, so both the JIT and the object backend resolve them.
    let mut wrappers: HashMap<FunctionId, FuncId> = HashMap::new();
    for index in 0..program.functions.len() {
        let signature = make_signature(module, &[ptr_ty], Some(types::I64));
        let name = format!("__hydro_wrap_{index}");
        let id = module
            .declare_function(&name, Linkage::Local, &signature)
            .map_err(|e| module_error(&format!("cannot declare wrapper {name}"), e))?;
        wrappers.insert(index as FunctionId, id);
    }

    // Uniform `(argv) -> i64` trampolines that forward every declared
    // parameter slot. Runtime keyword binding builds the full slot vector and
    // calls these, bypassing the generated default/vararg binder.
    let mut full_wrappers: HashMap<FunctionId, FuncId> = HashMap::new();
    for index in 0..program.functions.len() {
        let signature = make_signature(module, &[ptr_ty], Some(types::I64));
        let name = format!("__hydro_full_{index}");
        let id = module
            .declare_function(&name, Linkage::Local, &signature)
            .map_err(|e| module_error(&format!("cannot declare full wrapper {name}"), e))?;
        full_wrappers.insert(index as FunctionId, id);
    }

    let hydro_main_sig = make_signature(module, &[], Some(types::I32));
    let hydro_main = module
        .declare_function("hydro_main", Linkage::Export, &hydro_main_sig)
        .map_err(|e| module_error("cannot declare hydro_main", e))?;

    let main_sig = make_signature(module, &[types::I32, ptr_ty], Some(types::I32));
    let c_main = module
        .declare_function("main", Linkage::Export, &main_sig)
        .map_err(|e| module_error("cannot declare main", e))?;

    for (index, function) in program.functions.iter().enumerate() {
        define_wrapper(
            module,
            &mut consts,
            index as FunctionId,
            function,
            &runtime,
            *symbols.get(&(index as FunctionId)).ok_or_else(|| {
                CodegenError::new(format!("internal error: function {index} was not declared"))
            })?,
            *wrappers.get(&(index as FunctionId)).ok_or_else(|| {
                CodegenError::new(format!("internal error: wrapper {index} was not declared"))
            })?,
        )?;
    }

    for (index, function) in program.functions.iter().enumerate() {
        define_full_wrapper(
            module,
            function,
            index as FunctionId,
            &symbols,
            &full_wrappers,
            &runtime,
        )?;
    }

    let definitions = function_definitions(program);
    for index in body_order(program, options) {
        let function = &program.functions[index];
        lower_function(
            module,
            program,
            function,
            index as FunctionId,
            &definitions,
            &symbols,
            &wrappers,
            &full_wrappers,
            &variants,
            &runtime,
            &mut consts,
            cold_isa
                .as_ref()
                .filter(|_| cold_functions.contains(&function.name)),
            None,
        )?;
    }

    for &(callee_id, arity) in &variants_needed {
        let function = &program.functions[callee_id as usize];
        let variant_id = variants.get(&(callee_id, arity)).copied().ok_or_else(|| {
            CodegenError::new(format!(
                "internal error: multi-return variant for function {callee_id}/{arity} was not declared"
            ))
        })?;
        lower_function(
            module,
            program,
            function,
            callee_id,
            &definitions,
            &symbols,
            &wrappers,
            &full_wrappers,
            &variants,
            &runtime,
            &mut consts,
            cold_isa
                .as_ref()
                .filter(|_| cold_functions.contains(&function.name)),
            Some((arity, variant_id)),
        )?;
    }

    build_hydro_main(
        module,
        program,
        hydro_main,
        &symbols,
        &wrappers,
        &runtime,
        &mut consts,
    )?;
    build_c_main(module, c_main, hydro_main)?;

    Ok(hydro_main)
}

/// Emission order for real function bodies.
///
/// With profile data, functions with higher observed call counts are lowered
/// first so the hottest code lands at the front of the object. Ties keep the
/// original function-id order, and functions absent from the map count as
/// zero. Without profile data the identity order is returned unchanged.
fn body_order(program: &Program, options: &CodegenOptions) -> Vec<usize> {
    let mut order: Vec<usize> = (0..program.functions.len()).collect();
    if options.hot_functions.is_empty() {
        return order;
    }
    order.sort_by(|&left, &right| {
        let left_count = options
            .hot_functions
            .get(&program.functions[left].name)
            .copied()
            .unwrap_or(0);
        let right_count = options
            .hot_functions
            .get(&program.functions[right].name)
            .copied()
            .unwrap_or(0);
        right_count.cmp(&left_count).then(left.cmp(&right))
    });
    order
}

fn is_module_body_name(name: &str) -> bool {
    name == "<module>" || name.ends_with(".<module>")
}

/// First nonzero source line among a function body's statements.
fn first_body_line(function: &Function) -> u32 {
    function
        .body
        .iter()
        .map(|stmt| stmt.line)
        .find(|line| *line != 0)
        .unwrap_or(0)
}

/// Definition line carried by a synthetic `Pass` marker.
///
/// Class methods keep their leading marker for existing callers; every other
/// generated function receives a trailing marker instead, so the first real
/// statement remains at `body[0]` while codegen still learns `co_firstlineno`
/// for functions that have no `FunctionRef` statement.
fn marker_definition_line(function: &Function) -> u32 {
    let first = function
        .body
        .first()
        .filter(|stmt| matches!(&stmt.kind, StmtKind::Pass) && stmt.line != 0)
        .map(|stmt| stmt.line);
    let last = function
        .body
        .last()
        .filter(|stmt| matches!(&stmt.kind, StmtKind::Pass) && stmt.line != 0)
        .map(|stmt| stmt.line);
    match (first, last) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => 0,
    }
}

/// What one pass over the program learns about its function definitions.
#[derive(Default)]
struct Definitions {
    /// See [`function_definitions`].
    lines: HashMap<FunctionId, u32>,
    /// Functions whose body creates functions or classes, or uses `super()`:
    /// they read the function value and class they were called through.
    scoped: HashSet<FunctionId>,
    /// Function whose body is being walked.
    current: FunctionId,
}

impl Definitions {
    fn record(&mut self, function: FunctionId, line: u32) {
        self.scoped.insert(self.current);
        self.lines.entry(function).or_insert(line);
    }
}

/// Source line of the statement that creates each function value.
///
/// The runtime records a function object's `__code__.co_firstlineno` from the
/// source line published when `hydro_function_new` runs, which for a `def` or
/// `lambda` is its definition line: the line of the [`StmtKind::Closure`] that
/// builds the closure value, the [`StmtKind::ClassDef`] whose method table
/// builds a method's value, or the [`ExprKind::FunctionRef`] that creates a
/// module-level function value. A frame reports the same line as its code's
/// `co_firstlineno` (`sys.setprofile` identities compare exactly that), not the
/// first line of the lowered body. Module bodies, deferred-import initializers
/// and synthesized helpers have no definition entry; module bodies use
/// CPython's line 1 and the others keep their first nonzero statement line.
fn function_definitions(program: &Program) -> Definitions {
    fn walk_unpack_target(target: &UnpackTarget, lines: &mut Definitions) {
        match target {
            UnpackTarget::Attr { object, .. } => walk_expr(object, lines),
            UnpackTarget::Subscript { object, index } => {
                walk_expr(object, lines);
                walk_expr(index, lines);
            }
            UnpackTarget::Star(inner) => walk_unpack_target(inner, lines),
            UnpackTarget::Nested(targets) => {
                for target in targets {
                    walk_unpack_target(target, lines);
                }
            }
            UnpackTarget::Name(_) | UnpackTarget::Cell(_) | UnpackTarget::Global { .. } => {}
        }
    }

    fn walk_comp_clause(clause: &CompClause, lines: &mut Definitions) {
        if let CompTarget::Unpack(targets) = &clause.target {
            for target in targets {
                walk_unpack_target(target, lines);
            }
        }
        walk_expr(&clause.iterable, lines);
        for condition in &clause.conditions {
            walk_expr(condition, lines);
        }
    }

    fn walk_delete_target(target: &DeleteTarget, lines: &mut Definitions) {
        match target {
            DeleteTarget::Attr { object, .. } => walk_expr(object, lines),
            DeleteTarget::Subscript { object, index } => {
                walk_expr(object, lines);
                walk_expr(index, lines);
            }
            DeleteTarget::Slice {
                object,
                start,
                stop,
                step,
            } => {
                walk_expr(object, lines);
                walk_expr(start, lines);
                walk_expr(stop, lines);
                walk_expr(step, lines);
            }
            DeleteTarget::Name(_) | DeleteTarget::Cell(_) | DeleteTarget::Global { .. } => {}
        }
    }

    fn walk_expr(expr: &Expr, lines: &mut Definitions) {
        match &expr.kind {
            ExprKind::FunctionRef(id) => {
                if expr.line != 0 {
                    lines.record(*id, expr.line);
                }
            }
            ExprKind::CellSet { value, .. }
            | ExprKind::NamedExpr { value, .. }
            | ExprKind::GlobalSet { value, .. } => walk_expr(value, lines),
            ExprKind::StrBuilderNew { init } => walk_expr(init, lines),
            ExprKind::StrBuilderAppend { builder, value } => {
                walk_expr(builder, lines);
                walk_expr(value, lines);
            }
            ExprKind::StrBuilderFinish { builder } => walk_expr(builder, lines),
            ExprKind::Bin { lhs, rhs, .. } | ExprKind::BoolOp { lhs, rhs, .. } => {
                walk_expr(lhs, lines);
                walk_expr(rhs, lines);
            }
            ExprKind::Un { operand, .. } => walk_expr(operand, lines),
            ExprKind::IfExp { test, then, orelse } => {
                walk_expr(test, lines);
                walk_expr(then, lines);
                walk_expr(orelse, lines);
            }
            ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
                for item in items {
                    walk_expr(item, lines);
                }
            }
            ExprKind::Dict(items) => {
                for (key, value) in items {
                    walk_expr(key, lines);
                    walk_expr(value, lines);
                }
            }
            ExprKind::Subscript { object, index } => {
                walk_expr(object, lines);
                walk_expr(index, lines);
            }
            ExprKind::Slice {
                object,
                start,
                stop,
                step,
            } => {
                walk_expr(object, lines);
                for bound in [start, stop, step].into_iter().flatten() {
                    walk_expr(bound, lines);
                }
            }
            ExprKind::ModuleCall { args, keywords, .. } => {
                for arg in args {
                    walk_expr(arg, lines);
                }
                for (_, value) in keywords {
                    walk_expr(value, lines);
                }
            }
            ExprKind::GetAttr { object, .. } => walk_expr(object, lines),
            ExprKind::IndirectCall { callee, args, star } => {
                walk_expr(callee, lines);
                for arg in args {
                    walk_expr(arg, lines);
                }
                if let Some(star) = star {
                    walk_expr(star, lines);
                }
            }
            ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
                walk_expr(element, lines);
                for clause in clauses {
                    walk_comp_clause(clause, lines);
                }
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                walk_expr(key, lines);
                walk_expr(value, lines);
                for clause in clauses {
                    walk_comp_clause(clause, lines);
                }
            }
            ExprKind::MethodCall {
                object,
                method,
                args,
                star,
                keywords,
                double_star,
            } => {
                if method.starts_with("$super") {
                    lines.scoped.insert(lines.current);
                }
                walk_expr(object, lines);
                for arg in args {
                    walk_expr(arg, lines);
                }
                if let Some(star) = star {
                    walk_expr(star, lines);
                }
                for (_, value) in keywords {
                    walk_expr(value, lines);
                }
                if let Some(double_star) = double_star {
                    walk_expr(double_star, lines);
                }
            }
            ExprKind::Call { args, .. } => {
                for arg in args {
                    walk_expr(arg, lines);
                }
            }
            ExprKind::CallKw {
                callee,
                args,
                keywords,
            } => {
                walk_expr(callee, lines);
                for arg in args {
                    walk_expr(arg, lines);
                }
                for (_, value) in keywords {
                    walk_expr(value, lines);
                }
            }
            ExprKind::CallFull {
                callee,
                args,
                star,
                keywords,
                double_star,
            } => {
                walk_expr(callee, lines);
                for arg in args {
                    walk_expr(arg, lines);
                }
                if let Some(star) = star {
                    walk_expr(star, lines);
                }
                for (_, value) in keywords {
                    walk_expr(value, lines);
                }
                if let Some(double_star) = double_star {
                    walk_expr(double_star, lines);
                }
            }
            ExprKind::ClassCall {
                class,
                args,
                dynamic_kwargs,
                ..
            } => {
                walk_expr(class, lines);
                for arg in args {
                    walk_expr(arg, lines);
                }
                if let Some(dynamic_kwargs) = dynamic_kwargs {
                    walk_expr(dynamic_kwargs, lines);
                }
            }
            ExprKind::DeferredCall { callee, args } => {
                if let Some(callee) = callee {
                    walk_expr(callee, lines);
                }
                for arg in args {
                    walk_expr(arg, lines);
                }
            }
            ExprKind::Await { value } | ExprKind::YieldFrom { value } => {
                walk_expr(value, lines);
            }
            ExprKind::Yield { value: Some(value) } => walk_expr(value, lines),
            ExprKind::Yield { value: None } => {}
            ExprKind::Template { interpolations, .. } => {
                for interpolation in interpolations {
                    walk_expr(&interpolation.value, lines);
                    if let Some(format_spec) = &interpolation.format_spec {
                        walk_expr(format_spec, lines);
                    }
                }
            }
            _ => {}
        }
    }

    fn walk(program: &Program, stmts: &[Stmt], lines: &mut Definitions) {
        for stmt in stmts {
            match &stmt.kind {
                StmtKind::Closure { function, .. } => {
                    lines.record(*function, stmt.line);
                }
                StmtKind::ClassDef {
                    bases,
                    metaclass,
                    methods,
                    attributes,
                    ..
                } => {
                    for method in methods {
                        let line = program
                            .functions
                            .get(method.function as usize)
                            .and_then(|function| function.body.first())
                            .map(|first| first.line)
                            .filter(|line| *line != 0)
                            .unwrap_or(stmt.line);
                        lines.record(method.function, line);
                    }
                    for base in bases {
                        walk_expr(base, lines);
                    }
                    if let Some(metaclass) = metaclass {
                        walk_expr(metaclass, lines);
                    }
                    for attribute in attributes {
                        walk_expr(&attribute.value, lines);
                    }
                }
                StmtKind::Expr(expr) => walk_expr(expr, lines),
                StmtKind::Assign { value, .. }
                | StmtKind::CellAssign { value, .. }
                | StmtKind::GlobalSet { value, .. }
                | StmtKind::AugAssign { value, .. } => walk_expr(value, lines),
                StmtKind::CellInit {
                    value: Some(value), ..
                } => walk_expr(value, lines),
                StmtKind::CellInit { value: None, .. } => {}
                StmtKind::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    walk_expr(cond, lines);
                    walk(program, then_body, lines);
                    walk(program, else_body, lines);
                }
                StmtKind::While {
                    cond,
                    body,
                    else_body,
                } => {
                    walk_expr(cond, lines);
                    walk(program, body, lines);
                    walk(program, else_body, lines);
                }
                StmtKind::ForRange {
                    start,
                    stop,
                    step,
                    body,
                    else_body,
                    ..
                } => {
                    walk_expr(start, lines);
                    walk_expr(stop, lines);
                    if let Some(step) = step {
                        walk_expr(step, lines);
                    }
                    walk(program, body, lines);
                    walk(program, else_body, lines);
                }
                StmtKind::ForEach {
                    iterable,
                    body,
                    else_body,
                    ..
                } => {
                    walk_expr(iterable, lines);
                    walk(program, body, lines);
                    walk(program, else_body, lines);
                }
                StmtKind::Unpack { targets, value } => {
                    walk_expr(value, lines);
                    for target in targets {
                        walk_unpack_target(target, lines);
                    }
                }
                StmtKind::SetSubscript {
                    object,
                    index,
                    value,
                } => {
                    walk_expr(object, lines);
                    walk_expr(index, lines);
                    walk_expr(value, lines);
                }
                StmtKind::SetSlice {
                    target,
                    start,
                    stop,
                    step,
                    value,
                } => {
                    walk_expr(target, lines);
                    walk_expr(start, lines);
                    walk_expr(stop, lines);
                    walk_expr(step, lines);
                    walk_expr(value, lines);
                }
                StmtKind::SetAttr { object, value, .. } => {
                    walk_expr(object, lines);
                    walk_expr(value, lines);
                }
                StmtKind::Return(Some(expr)) => walk_expr(expr, lines),
                StmtKind::Yield { value: Some(value) } => walk_expr(value, lines),
                StmtKind::Raise { msg, cause, .. } => {
                    if let Some(msg) = msg {
                        walk_expr(msg, lines);
                    }
                    if let Some(cause) = cause {
                        walk_expr(cause, lines);
                    }
                }
                StmtKind::Assert { test, msg } => {
                    walk_expr(test, lines);
                    if let Some(msg) = msg {
                        walk_expr(msg, lines);
                    }
                }
                StmtKind::Delete { targets } => {
                    for target in targets {
                        walk_delete_target(target, lines);
                    }
                }
                StmtKind::Try {
                    body,
                    handlers,
                    else_body,
                    finally_body,
                }
                | StmtKind::TryStar {
                    body,
                    handlers,
                    else_body,
                    finally_body,
                } => {
                    walk(program, body, lines);
                    for handler in handlers {
                        if let Some(exc_expr) = &handler.exc_expr {
                            walk_expr(exc_expr, lines);
                        }
                        walk(program, &handler.body, lines);
                    }
                    walk(program, else_body, lines);
                    walk(program, finally_body, lines);
                }
                _ => {}
            }
        }
    }
    let mut lines = Definitions::default();
    // Module bodies own the module-level `def` statements, so inspect them
    // first; dependency order keeps defining modules ahead of importers.
    for (id, function) in program.functions.iter().enumerate() {
        if is_module_body_name(&function.name) {
            lines.current = id as FunctionId;
            walk(program, &function.body, &mut lines);
        }
    }
    for (id, function) in program.functions.iter().enumerate() {
        if !is_module_body_name(&function.name) {
            lines.current = id as FunctionId;
            walk(program, &function.body, &mut lines);
        }
    }
    lines
}

/// Encode the function kind as the runtime's `flags` word: bit0 marks an
/// `async def`, bit1 a generator, bit2 a dynamic signature (`*args`,
/// keyword-only or `**kwargs`) and bit3 a parameter default that only
/// exists when the function value is created (a non-literal `default_expr`).
/// The static frame metadata blob and the runtime function values share this
/// encoding.
fn function_flags_bits(function: &Function) -> u32 {
    let dynamic_defaults = function.params.iter().any(|param| {
        !matches!(param.kind, ParamKind::VarArg | ParamKind::KwArg) && param.default_expr.is_some()
    });
    u32::from(function.is_async)
        | (u32::from(function.is_generator) << 1)
        | (u32::from(function.has_dynamic_signature()) << 2)
        | (u32::from(dynamic_defaults) << 3)
}

/// CPython `co_flags` published in the static frame metadata: optimized +
/// newlocals, plus the generator and coroutine bits (an async generator
/// carries both).
fn frame_code_flags(function: &Function) -> u32 {
    let mut flags = 0x3u32;
    if function.is_generator {
        flags |= 0x20;
    }
    if function.is_async {
        flags |= 0x80;
    }
    flags
}

#[allow(clippy::too_many_arguments)]
fn lower_function<M: Module>(
    module: &mut M,
    program: &Program,
    function: &Function,
    index: FunctionId,
    definitions: &Definitions,
    symbols: &HashMap<FunctionId, FuncId>,
    wrappers: &HashMap<FunctionId, FuncId>,
    full_wrappers: &HashMap<FunctionId, FuncId>,
    variants: &HashMap<(FunctionId, usize), FuncId>,
    runtime: &Runtime,
    consts: &mut StaticData,
    cold_isa: Option<&OwnedTargetIsa>,
    variant: Option<(usize, FuncId)>,
) -> Result<(), CodegenError> {
    let ptr_ty = module.target_config().pointer_type();
    let definition_line = definitions.lines.get(&index).copied().unwrap_or(0);
    let (func_id, signature, variant_arity) = match variant {
        Some((arity, id)) => {
            let mut param_types = vec![types::I64; function.params.len()];
            param_types.push(ptr_ty);
            let signature = make_signature(module, &param_types, Some(types::I64));
            (id, signature, Some(arity))
        }
        None => {
            let func_id = *symbols.get(&index).ok_or_else(|| {
                CodegenError::new(format!("internal error: function {index} was not declared"))
            })?;
            let signature = make_signature(
                module,
                &vec![types::I64; function.params.len()],
                Some(types::I64),
            );
            (func_id, signature, None)
        }
    };

    let module_name = program.module_of(index);
    let slots = function.locals.len();
    let params = function.params[function.capture_count.min(function.params.len())..]
        .iter()
        .filter(|param| param.kind.is_positional())
        .count();
    let definition_line = if definition_line != 0 {
        definition_line
    } else if is_module_body_name(&function.name) {
        // CPython reports `co_firstlineno == 1` for module bodies regardless
        // of where the first executable statement sits.
        1
    } else {
        let marker = marker_definition_line(function);
        if marker != 0 {
            marker
        } else {
            function
                .body
                .first()
                .map(|stmt| stmt.line)
                .filter(|line| *line != 0)
                .unwrap_or_else(|| first_body_line(function))
        }
    };
    let first_exec_line = if is_module_body_name(&function.name) {
        definition_line
    } else {
        function
            .body
            .iter()
            .find(|stmt| {
                stmt.line != 0
                    && !(stmt.line == definition_line
                        && matches!(&stmt.kind, StmtKind::Pass | StmtKind::CellInit { .. }))
            })
            .map(|stmt| stmt.line)
            .unwrap_or(definition_line)
    };
    let mut names = Vec::new();
    for (position, local) in function.locals.iter().enumerate() {
        if position != 0 {
            names.push(0);
        }
        names.extend_from_slice(local.name.as_bytes());
    }
    let frame_meta = consts.frame_meta(
        module,
        function.name.as_bytes(),
        &names,
        module_name.as_bytes(),
        slots,
        params,
        frame_code_flags(function),
        definition_line,
        first_exec_line,
    )?;

    // Lower once into a throwaway context to measure the exact number of
    // temporary and scratch roots this function needs. The old layout reserved
    // several slots per HIR node; a two-line lambda got >100 shadow slots and
    // paid a zero-fill/scan for all of them on every call. The measurement pass
    // keeps the compile-time contract exact while the emitted pass uses only
    // the slots the function actually wrote.
    let reserved = root_layout(function, program);
    let (temp_used, scratch_used) = {
        let mut ctx = module.make_context();
        ctx.func.signature = signature.clone();
        let mut builder_ctx = FunctionBuilderContext::new();
        let builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let mut lower = Lower::new(
            module,
            program,
            function,
            program.module_of(index),
            symbols,
            wrappers,
            full_wrappers,
            variants,
            runtime,
            consts,
            frame_meta,
            first_exec_line,
            definition_line,
            definitions,
            variant_arity,
            builder,
            ptr_ty,
            reserved,
        )?;
        lower.run()?;
        (lower.temp_peak, lower.scratch_peak)
    };
    let capacity = function
        .locals
        .len()
        .saturating_add(1)
        .saturating_add(temp_used)
        .saturating_add(scratch_used);
    let exact = (capacity, temp_used, scratch_used);

    let mut ctx = module.make_context();
    ctx.func.signature = signature;
    let mut builder_ctx = FunctionBuilderContext::new();
    {
        let builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let mut lower = Lower::new(
            module,
            program,
            function,
            program.module_of(index),
            symbols,
            wrappers,
            full_wrappers,
            variants,
            runtime,
            consts,
            frame_meta,
            first_exec_line,
            definition_line,
            definitions,
            variant_arity,
            builder,
            ptr_ty,
            exact,
        )?;
        lower.run()?;
        lower.finish();
    }

    if std::env::var_os("HYDRO_TRACE_COMPILE").is_some() {
        eprintln!(
            "TRACE body index={index} name={} params={}",
            function.name,
            function.params.len()
        );
    }
    if let Some(cold_isa) = cold_isa {
        let mut ctrl_plane = ControlPlane::default();
        ctx.compile(&**cold_isa, &mut ctrl_plane).map_err(|e| {
            module_error(
                &format!("cannot compile cold function {index}"),
                format!("{e:?}"),
            )
        })?;
        let compiled = ctx.compiled_code().ok_or_else(|| {
            CodegenError::new(format!(
                "internal error: cold function {index} produced no compiled code"
            ))
        })?;
        let alignment = compiled.buffer.alignment as u64;
        let buffer = &compiled.buffer;
        let relocs: Vec<ModuleReloc> = buffer
            .relocs()
            .iter()
            .map(|reloc| ModuleReloc::from_mach_reloc(reloc, &ctx.func, func_id))
            .collect();
        module
            .define_function_bytes(func_id, alignment, buffer.data(), &relocs)
            .map_err(|e| module_error(&format!("cannot define function {index}"), e))
    } else {
        module
            .define_function(func_id, &mut ctx)
            .map_err(|e| module_error(&format!("cannot define function {index}"), e))
    }
}

/// Shadow frame used by the generated call wrappers.
///
/// Wrappers run before the lowered body's frame exists, so they need their own
/// precise frame for the tagged values they materialise (defaults, `*args`
/// lists, `**kwargs` dicts) while a later runtime helper may allocate.
struct WrapperRoots {
    slot: StackSlot,
    token: Value,
    capacity: usize,
}

fn wrapper_frame<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    runtime: &Runtime,
    ptr_ty: ir::Type,
    capacity: usize,
) -> Result<WrapperRoots, CodegenError> {
    let capacity = capacity.max(1);
    let bytes = capacity
        .checked_mul(8)
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(|| CodegenError::new("wrapper GC root frame is too large"))?;
    let slot =
        builder.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, bytes, 3));
    let base = builder.ins().stack_addr(ptr_ty, slot, 0);
    let cap = builder.ins().iconst(ptr_ty, capacity as i64);
    // Same frame extent as a lowered body (see `Lower::native_frame_extent`):
    // the wrapper is generated code too, so its spill slots must not be
    // conservatively scanned either.
    let sp = builder.ins().get_stack_pointer(ptr_ty);
    let frame_pointer = builder.ins().get_frame_pointer(ptr_ty);
    let up = builder
        .ins()
        .iadd_imm(frame_pointer, 2 * i64::from(ptr_ty.bytes()));
    let token = call_val_extern(
        module,
        builder,
        runtime.gc_frame_push_sp,
        &[base, cap, sp, up],
    );
    Ok(WrapperRoots {
        slot,
        token,
        capacity,
    })
}

fn wrapper_root(
    builder: &mut FunctionBuilder,
    roots: &WrapperRoots,
    index: usize,
    value: Value,
) -> Result<(), CodegenError> {
    if index >= roots.capacity {
        return Err(CodegenError::new(
            "internal error: wrapper GC root index out of range",
        ));
    }
    builder
        .ins()
        .stack_store(value, roots.slot, (index * 8) as i32);
    Ok(())
}

fn wrapper_frame_pop<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    runtime: &Runtime,
    roots: &WrapperRoots,
) {
    call_void_extern(module, builder, runtime.gc_frame_pop, &[roots.token]);
}

/// Drops the wrapper's temporary argument roots once the values have been
/// copied into the callee's frame locals.
///
/// The roots are needed while arguments are loaded and dynamically bound
/// (defaults, `*args`, `**kwargs` allocate), but they must not survive into
/// the callee: a generator body that rebinds a parameter would otherwise
/// keep the original argument reachable. The callee publishes its own
/// parameters into its shadow frame before its first safepoint, so the values
/// stay live across the call; there is no allocation between this clear and
/// that publication.
fn wrapper_clear_args(
    builder: &mut FunctionBuilder,
    roots: &WrapperRoots,
    count: usize,
) -> Result<(), CodegenError> {
    let none = builder.ins().iconst(types::I64, NONE_TAG);
    for index in 0..count.min(roots.capacity) {
        let offset = i32::try_from(index * 8)
            .map_err(|_| CodegenError::new("wrapper GC root slot offset out of range"))?;
        builder.ins().stack_store(none, roots.slot, offset);
    }
    Ok(())
}

/// Announces the entry wrapper's argument buffer so the target prologue can
/// release it once the values live in frame locals.
///
/// Called before the arguments are loaded: the buffer must stay valid for the
/// loads, and this call carries no tagged values, so it cannot force them to
/// be spilled into the conservatively scanned stack.
fn wrapper_note_fiber_args<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    runtime: &Runtime,
    argv: Value,
) {
    call_void_extern(module, builder, runtime.fiber_release_args, &[argv]);
}

fn push_wrapper_arg(
    builder: &mut FunctionBuilder,
    roots: &WrapperRoots,
    args: &mut Vec<Value>,
    value: Value,
) -> Result<(), CodegenError> {
    let index = args.len();
    wrapper_root(builder, roots, index, value)?;
    args.push(value);
    Ok(())
}

/// Define the `(argv: ptr) -> i64` trampoline for program function `index`.
///
/// `hydro_call` invokes function values with a uniform array of tagged values;
/// the wrapper loads the arguments from `argv` and forwards them to the
/// concrete `__hydro_fn_N` symbol. Functions with a dynamic signature (`*args`,
/// `**kwargs` or keyword-only parameters) receive their total argument count
/// as a tagged value at `argv[0]`; the wrapper then binds literal defaults,
/// packs the remaining positional arguments into the `*args` list and creates
/// the `**kwargs` dict before the call.
fn define_wrapper<M: Module>(
    module: &mut M,
    consts: &mut StaticData,
    index: FunctionId,
    function: &Function,
    runtime: &Runtime,
    target: FuncId,
    wrapper: FuncId,
) -> Result<(), CodegenError> {
    let ptr_ty = module.target_config().pointer_type();
    let mut ctx = module.make_context();
    ctx.func.signature = make_signature(module, &[ptr_ty], Some(types::I64));

    let mut builder_ctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);

        let argv = *builder.block_params(entry).first().ok_or_else(|| {
            CodegenError::new(format!(
                "internal error: wrapper {index} has no argv parameter"
            ))
        })?;
        // Generator/coroutine wrappers are fiber entry points. Announce the
        // creation buffer before loading it; the target prologue releases it
        // once the values are copied into frame locals.
        if function.is_generator || function.is_async {
            wrapper_note_fiber_args(module, &mut builder, runtime, argv);
        }
        let epilogue = builder.create_block();
        let ret_var = Variable::from_u32(function.params.len() as u32);
        builder.declare_var(ret_var, types::I64);
        // A fixed-signature ordinary wrapper only loads arguments and forwards
        // them to the target, which registers its own precise frame before any
        // safepoint or allocation. It does not need a second GC frame of its
        // own; dynamic binders (defaults/`*args`/`**kwargs`) and fiber entry
        // wrappers still materialise values here and keep the frame.
        let needs_roots =
            function.has_dynamic_signature() || function.is_generator || function.is_async;
        let roots = if needs_roots {
            Some(wrapper_frame(
                module,
                &mut builder,
                runtime,
                ptr_ty,
                function.params.len() + 1,
            )?)
        } else {
            None
        };

        let mut args = Vec::with_capacity(function.params.len());
        if function.has_dynamic_signature() {
            let roots = roots
                .as_ref()
                .ok_or_else(|| CodegenError::new("wrapper missing GC root frame"))?;
            bind_dynamic_arguments(
                module,
                consts,
                &mut builder,
                ptr_ty,
                function,
                runtime,
                index,
                argv,
                roots,
                epilogue,
                ret_var,
                &mut args,
            )?;
        } else {
            for position in 0..function.params.len() {
                let offset = wrapper_arg_offset(index, position)?;
                let value = builder
                    .ins()
                    .load(types::I64, MemFlags::new(), argv, offset);
                if let Some(roots) = &roots {
                    wrapper_root(&mut builder, roots, position, value)?;
                }
                args.push(value);
            }
        }

        // The values now live in the target's parameters; a fiber body that
        // rebinds a parameter must not be kept alive by the wrapper's copies.
        // The creation buffer is released by the target prologue.
        if function.is_generator || function.is_async {
            let roots = roots
                .as_ref()
                .ok_or_else(|| CodegenError::new("fiber wrapper missing GC root frame"))?;
            wrapper_clear_args(&mut builder, roots, args.len())?;
        }

        let reference = declare_ref(module, &mut builder, target);
        let call = builder.ins().call(reference, &args);
        let result = builder.inst_results(call).first().copied().ok_or_else(|| {
            CodegenError::new(format!(
                "internal error: wrapper {index} target returned no value"
            ))
        })?;
        // Runtime callers observe a pending exception, never the internal
        // error sentinel returned by an unwinding generated callee.
        let failed = builder
            .ins()
            .icmp_imm(IntCC::Equal, result, YIELD_ERROR_TAG);
        let none = builder.ins().iconst(types::I64, NONE_TAG);
        let result = builder.ins().select(failed, none, result);
        builder.def_var(ret_var, result);
        if let Some(roots) = &roots {
            wrapper_root(&mut builder, roots, function.params.len(), result)?;
        }
        builder.ins().jump(epilogue, &[]);
        builder.switch_to_block(epilogue);
        if let Some(roots) = &roots {
            wrapper_frame_pop(module, &mut builder, runtime, roots);
        }
        let result = builder.use_var(ret_var);
        builder.ins().return_(&[result]);

        builder.seal_all_blocks();
        builder.finalize();
    }

    if std::env::var_os("HYDRO_TRACE_COMPILE").is_some() {
        eprintln!(
            "TRACE wrapper index={index} name={} params={} gen={}",
            function.name,
            function.params.len(),
            function.is_generator || function.is_async
        );
    }
    module
        .define_function(wrapper, &mut ctx)
        .map_err(|e| module_error(&format!("cannot define wrapper {index}"), e))
}

/// Defines the uniform `(argv: ptr) -> i64` trampoline used by runtime
/// keyword binding. It forwards exactly one value per declared parameter.
fn define_full_wrapper<M: Module>(
    module: &mut M,
    function: &Function,
    index: FunctionId,
    symbols: &HashMap<FunctionId, FuncId>,
    full_wrappers: &HashMap<FunctionId, FuncId>,
    runtime: &Runtime,
) -> Result<(), CodegenError> {
    let ptr_ty = module.target_config().pointer_type();
    let wrapper = *full_wrappers.get(&index).ok_or_else(|| {
        CodegenError::new(format!(
            "internal error: full wrapper {index} was not declared"
        ))
    })?;
    let target = *symbols.get(&index).ok_or_else(|| {
        CodegenError::new(format!("internal error: function {index} was not declared"))
    })?;

    let mut ctx = module.make_context();
    ctx.func.signature = make_signature(module, &[ptr_ty], Some(types::I64));
    let mut builder_ctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        let argv = *builder.block_params(entry).first().ok_or_else(|| {
            CodegenError::new(format!(
                "internal error: full wrapper {index} has no argv parameter"
            ))
        })?;
        // See `define_wrapper`: a generator/coroutine wrapper is a fiber
        // entry point.
        if function.is_generator || function.is_async {
            wrapper_note_fiber_args(module, &mut builder, runtime, argv);
        }
        let mut values = Vec::with_capacity(function.params.len());
        let roots = wrapper_frame(
            module,
            &mut builder,
            runtime,
            ptr_ty,
            function.params.len() + 1,
        )?;
        for position in 0..function.params.len() {
            let offset = wrapper_arg_offset(index, position)?;
            let value = builder
                .ins()
                .load(types::I64, MemFlags::new(), argv, offset);
            wrapper_root(&mut builder, &roots, position, value)?;
            values.push(value);
        }
        // See `define_wrapper`: a fiber body owns the values from here on.
        if function.is_generator || function.is_async {
            wrapper_clear_args(&mut builder, &roots, values.len())?;
        }
        let reference = declare_ref(module, &mut builder, target);
        let call = builder.ins().call(reference, &values);
        let result = builder.inst_results(call).first().copied().ok_or_else(|| {
            CodegenError::new(format!(
                "internal error: full wrapper {index} target returned no value"
            ))
        })?;
        // Runtime callers observe a pending exception, never the internal
        // error sentinel returned by an unwinding generated callee.
        let failed = builder
            .ins()
            .icmp_imm(IntCC::Equal, result, YIELD_ERROR_TAG);
        let none = builder.ins().iconst(types::I64, NONE_TAG);
        let result = builder.ins().select(failed, none, result);
        wrapper_root(&mut builder, &roots, function.params.len(), result)?;
        wrapper_frame_pop(module, &mut builder, runtime, &roots);
        builder.ins().return_(&[result]);
        builder.seal_all_blocks();
        builder.finalize();
    }
    if std::env::var_os("HYDRO_TRACE_COMPILE").is_some() {
        eprintln!(
            "TRACE full_wrapper index={index} name={} params={} gen={}",
            function.name,
            function.params.len(),
            function.is_generator || function.is_async
        );
    }
    module
        .define_function(wrapper, &mut ctx)
        .map_err(|e| module_error(&format!("cannot define full wrapper {index}"), e))
}

/// Byte offset of argument slot `position` in a wrapper's `argv` buffer.
fn wrapper_arg_offset(index: FunctionId, position: usize) -> Result<i32, CodegenError> {
    position
        .checked_mul(8)
        .and_then(|offset| i32::try_from(offset).ok())
        .ok_or_else(|| {
            CodegenError::new(format!(
                "internal error: wrapper {index} argument offset out of range"
            ))
        })
}

/// Reinterpret an `i64` as a pointer-width integer (the ABI uses `usize` for
/// lengths).
fn as_pointer_width(builder: &mut FunctionBuilder, ptr_ty: ir::Type, value: Value) -> Value {
    if ptr_ty == types::I64 {
        value
    } else {
        builder.ins().ireduce(ptr_ty, value)
    }
}

/// Materialise an IR [`Const`] in a wrapper body.
fn wrapper_const<M: Module>(
    module: &mut M,
    consts: &mut StaticData,
    builder: &mut FunctionBuilder,
    ptr_ty: ir::Type,
    runtime: &Runtime,
    value: &Const,
) -> Result<Value, CodegenError> {
    Ok(match value {
        Const::Int(value) => builder.ins().iconst(types::I64, value.wrapping_shl(3)),
        Const::Bool(true) => builder.ins().iconst(types::I64, TRUE_TAG),
        Const::Bool(false) => builder.ins().iconst(types::I64, FALSE_TAG),
        Const::None => builder.ins().iconst(types::I64, NONE_TAG),
        Const::NotImplemented => builder.ins().iconst(types::I64, NOT_IMPLEMENTED_TAG),
        // `...` materialises the distinct `Ellipsis` singleton.
        Const::Ellipsis => builder.ins().iconst(types::I64, ELLIPSIS_TAG),
        Const::Float(value) => {
            let float = builder.ins().f64const(*value);
            call_val_extern(module, builder, runtime.const_float, &[float])
        }
        Const::Complex { real, imag } => {
            let real = builder.ins().f64const(*real);
            let imag = builder.ins().f64const(*imag);
            call_val_extern(module, builder, runtime.complex_new, &[real, imag])
        }
        Const::Str(text) => {
            let (ptr, len) = static_bytes_extern(module, consts, builder, ptr_ty, text.as_bytes())?;
            call_val_extern(module, builder, runtime.const_str, &[ptr, len])
        }
        // A literal default is a valid decimal string, so the runtime parse
        // cannot raise here; it returns a tagged int or a heap `BigInt`
        // depending on the value's magnitude.
        Const::BigInt(text) => {
            let (ptr, len) = static_bytes_extern(module, consts, builder, ptr_ty, text.as_bytes())?;
            call_val_extern(module, builder, runtime.bigint_from_str, &[ptr, len])
        }
        Const::Bytes(bytes) => {
            let (ptr, len) = static_bytes_extern(module, consts, builder, ptr_ty, bytes)?;
            call_val_extern(module, builder, runtime.const_bytes, &[ptr, len])
        }
        Const::Global {
            module: module_name,
            name: global_name,
        } => {
            let (module_ptr, module_len) =
                static_bytes_extern(module, consts, builder, ptr_ty, module_name.as_bytes())?;
            let (name_ptr, name_len) =
                static_bytes_extern(module, consts, builder, ptr_ty, global_name.as_bytes())?;
            call_val_extern(
                module,
                builder,
                runtime.global_get,
                &[module_ptr, module_len, name_ptr, name_len],
            )
        }
        Const::Tuple(items) => {
            let slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                ((items.len().max(1)) * 8) as u32,
                3,
            ));
            // Zero-fill with tagged `None` before publishing the buffer: the
            // scope is live while the elements are materialised.
            let none = builder.ins().iconst(types::I64, NONE_TAG);
            for index in 0..items.len().max(1) {
                builder.ins().stack_store(none, slot, (index * 8) as i32);
            }
            let ptr = builder.ins().stack_addr(ptr_ty, slot, 0);
            let len = builder.ins().iconst(types::I64, items.len() as i64);
            let len_ptr = as_pointer_width(builder, ptr_ty, len);
            let scope = call_val_extern(module, builder, runtime.gc_scope_push, &[ptr, len_ptr]);
            for (index, item) in items.iter().enumerate() {
                let value = wrapper_const(module, consts, builder, ptr_ty, runtime, item)?;
                builder.ins().stack_store(value, slot, (index * 8) as i32);
            }
            let value = call_val_extern(module, builder, runtime.tuple_new, &[len_ptr, ptr]);
            call_void_extern(module, builder, runtime.gc_scope_pop, &[scope]);
            // Drop the dead argument copies; the scope is gone, so the
            // conservative stack scan would otherwise keep them alive.
            let none = builder.ins().iconst(types::I64, NONE_TAG);
            for index in 0..items.len() {
                builder.ins().stack_store(none, slot, (index * 8) as i32);
            }
            value
        }
    })
}

/// Bind the arguments of a dynamic signature in a generated wrapper.
///
/// The buffer layout is `[tagged total count, captures..., user arguments...]`.
/// The wrapper fills the concrete function's parameter slots in order:
/// captures, positional parameters (literal defaults replace missing values),
/// the `*args` list, keyword-only parameters (their defaults) and the
/// `**kwargs` dict.
#[allow(clippy::too_many_arguments)]
fn bind_dynamic_arguments<M: Module>(
    module: &mut M,
    consts: &mut StaticData,
    builder: &mut FunctionBuilder,
    ptr_ty: ir::Type,
    function: &Function,
    runtime: &Runtime,
    index: FunctionId,
    argv: Value,
    roots: &WrapperRoots,
    epilogue: Block,
    ret_var: Variable,
    args: &mut Vec<Value>,
) -> Result<(), CodegenError> {
    let total = builder.ins().load(types::I64, MemFlags::new(), argv, 0);
    let total = builder.ins().sshr_imm(total, INT_TAG_SHIFT);
    let capture_count = function.capture_count;
    let user_count = builder.ins().iadd_imm(total, -(capture_count as i64));
    let positional_end = function.positional_end();
    let fixed = positional_end.saturating_sub(capture_count);

    // Without a `*args` slot, extra positional arguments cannot be bound.
    // The runtime checked the minimum arity before entering the wrapper, so
    // only the maximum is validated here.
    if function.vararg().is_none() {
        let raise_block = builder.create_block();
        let continue_block = builder.create_block();
        let too_many = builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThan, user_count, fixed as i64);
        builder
            .ins()
            .brif(too_many, raise_block, &[], continue_block, &[]);
        builder.switch_to_block(raise_block);
        let expected = builder.ins().iconst(types::I64, fixed as i64);
        let result = call_val_extern(
            module,
            builder,
            runtime.arity_error,
            &[expected, user_count],
        );
        builder.def_var(ret_var, result);
        wrapper_root(builder, roots, function.params.len(), result)?;
        builder.ins().jump(epilogue, &[]);
        builder.switch_to_block(continue_block);
    }

    for position in 0..capture_count {
        let offset = wrapper_arg_offset(index, position + 1)?;
        let value = builder
            .ins()
            .load(types::I64, MemFlags::new(), argv, offset);
        push_wrapper_arg(builder, roots, args, value)?;
    }

    for position in 0..fixed {
        let offset = wrapper_arg_offset(index, position + 1 + capture_count)?;
        let loaded = builder
            .ins()
            .load(types::I64, MemFlags::new(), argv, offset);
        let value = match &function.params[capture_count + position].default {
            Some(default) => {
                let fallback = wrapper_const(module, consts, builder, ptr_ty, runtime, default)?;
                let present =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThan, user_count, position as i64);
                builder.ins().select(present, loaded, fallback)
            }
            None => loaded,
        };
        push_wrapper_arg(builder, roots, args, value)?;
    }

    if function.vararg().is_some() {
        let extra = builder.ins().iadd_imm(user_count, -(fixed as i64));
        let count = if fixed == 0 {
            user_count
        } else {
            let has_extra =
                builder
                    .ins()
                    .icmp_imm(IntCC::SignedGreaterThan, user_count, fixed as i64 - 1);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().select(has_extra, extra, zero)
        };
        let count = as_pointer_width(builder, ptr_ty, count);
        let first_extra = wrapper_arg_offset(index, 1 + capture_count + fixed)?;
        let extras = builder.ins().iadd_imm(argv, i64::from(first_extra));
        let varargs = call_val_extern(module, builder, runtime.tuple_new, &[count, extras]);
        push_wrapper_arg(builder, roots, args, varargs)?;
    }

    for param in function.kwonly_params() {
        let value = match &param.default {
            Some(default) => wrapper_const(module, consts, builder, ptr_ty, runtime, default)?,
            None => builder.ins().iconst(types::I64, NONE_TAG),
        };
        push_wrapper_arg(builder, roots, args, value)?;
    }

    if function.kwarg().is_some() {
        let null = builder.ins().iconst(ptr_ty, 0);
        let dict = call_val_extern(module, builder, runtime.dict_new, &[null, null, null]);
        push_wrapper_arg(builder, roots, args, dict)?;
    }

    if args.len() != function.params.len() {
        return Err(CodegenError::new(format!(
            "internal error: wrapper {index} bound {} of {} parameters",
            args.len(),
            function.params.len()
        )));
    }
    Ok(())
}

/// Loop targets for `break`/`continue`.
#[derive(Clone, Copy)]
struct LoopTargets {
    break_block: Block,
    continue_block: Block,
    /// Runtime handler depth at the loop's entry; `break`/`continue` unwind
    /// to it.
    handler_depth: Variable,
}

/// The payload a comprehension emits once all clauses have matched.
#[derive(Clone, Copy)]
enum CompEmit<'a> {
    List(&'a Expr),
    Set(&'a Expr),
    Dict(&'a Expr, &'a Expr),
}

/// Identifier for an active `finally` block.
type CleanupId = usize;

/// Where an in-flight exception is routed.
#[derive(Clone, Copy)]
enum ExcTarget {
    /// Jump into the handler dispatch block of an enclosing `try`; the
    /// variable holds the runtime handler depth outside that `try`.
    Handler(Block, Variable),
    /// Run the `finally` block of the cleanup, which then re-propagates.
    Cleanup(CleanupId),
    /// Leave the function through the epilogue.
    Function,
}

/// State of one active `finally` block.
#[derive(Clone, Copy)]
struct CleanupInfo {
    /// Entry block of the `finally` body.
    finally_entry: Block,
    /// Action selector (`0` normal, `1` return, `2` break, `3` continue,
    /// `4` exception).
    action_var: Variable,
    /// Index in `Lower::loops` of the loop enclosing the `try`, if any.
    break_loop: Option<usize>,
    /// Where exceptions raised by the `finally` body itself propagate.
    outer_exc: ExcTarget,
    /// Shadow-frame root holding the exception object in flight when the
    /// cleanup is entered with action `4`.
    pending_root: Variable,
    /// Runtime handler depth outside the `try`.
    handler_depth: Variable,
}

/// Count one expression node and its descendants.
///
/// The count is used only to size the precise shadow frame conservatively; it
/// does not have to match lowering one-to-one, only to grow with the program.
fn count_expr(expr: &Expr) -> usize {
    1 + match &expr.kind {
        ExprKind::Const(_)
        | ExprKind::Local(_)
        | ExprKind::CellGet(_)
        | ExprKind::FunctionRef(_)
        | ExprKind::BuiltinRef(_)
        | ExprKind::ExceptionClass(_)
        | ExprKind::ModuleRef { .. }
        | ExprKind::ExtensionModuleRef { .. }
        | ExprKind::DeferredImport { .. }
        | ExprKind::ModuleAttr { .. }
        | ExprKind::GlobalGet { .. }
        | ExprKind::ExtensionAttr { .. } => 0,
        ExprKind::CellSet { value, .. } | ExprKind::NamedExpr { value, .. } => count_expr(value),
        ExprKind::GlobalSet { value, .. } => count_expr(value),
        ExprKind::StrBuilderNew { init } => count_expr(init),
        ExprKind::StrBuilderAppend { builder, value } => count_expr(builder) + count_expr(value),
        ExprKind::StrBuilderFinish { builder } => count_expr(builder),
        ExprKind::Bin { lhs, rhs, .. }
        | ExprKind::BoolOp { lhs, rhs, .. }
        | ExprKind::Subscript {
            object: lhs,
            index: rhs,
        } => count_expr(lhs) + count_expr(rhs),
        ExprKind::Un { operand, .. } => count_expr(operand),
        ExprKind::IfExp { test, then, orelse } => {
            count_expr(test) + count_expr(then) + count_expr(orelse)
        }
        ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
            items.iter().map(count_expr).sum()
        }
        ExprKind::Dict(pairs) => pairs
            .iter()
            .map(|(key, value)| count_expr(key) + count_expr(value))
            .sum(),
        ExprKind::Slice {
            object,
            start,
            stop,
            step,
        } => {
            count_expr(object)
                + start.as_deref().map_or(0, count_expr)
                + stop.as_deref().map_or(0, count_expr)
                + step.as_deref().map_or(0, count_expr)
        }
        ExprKind::ModuleCall { args, keywords, .. } => {
            args.iter().map(count_expr).sum::<usize>()
                + keywords
                    .iter()
                    .map(|(_, value)| count_expr(value))
                    .sum::<usize>()
        }
        ExprKind::GetAttr { object, .. } => count_expr(object),
        ExprKind::IndirectCall { callee, args, star } => {
            count_expr(callee)
                + args.iter().map(count_expr).sum::<usize>()
                + star.as_deref().map_or(0, count_expr)
        }
        ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
            count_expr(element) + count_comp_clauses(clauses)
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => count_expr(key) + count_expr(value) + count_comp_clauses(clauses),
        ExprKind::MethodCall {
            object,
            args,
            star,
            keywords,
            double_star,
            ..
        } => {
            count_expr(object)
                + args.iter().map(count_expr).sum::<usize>()
                + star.as_deref().map_or(0, count_expr)
                + keywords
                    .iter()
                    .map(|(_, value)| count_expr(value))
                    .sum::<usize>()
                + double_star.as_deref().map_or(0, count_expr)
        }
        ExprKind::Call { args, .. } => args.iter().map(count_expr).sum(),
        ExprKind::CallKw {
            callee,
            args,
            keywords,
        } => {
            count_expr(callee)
                + args.iter().map(count_expr).sum::<usize>()
                + keywords
                    .iter()
                    .map(|(_, value)| count_expr(value))
                    .sum::<usize>()
        }
        ExprKind::CallFull {
            callee,
            args,
            star,
            keywords,
            double_star,
        } => {
            count_expr(callee)
                + args.iter().map(count_expr).sum::<usize>()
                + star.as_deref().map_or(0, count_expr)
                + keywords
                    .iter()
                    .map(|(_, value)| count_expr(value))
                    .sum::<usize>()
                + double_star.as_deref().map_or(0, count_expr)
        }
        ExprKind::ClassCall {
            class,
            args,
            dynamic_kwargs,
            ..
        } => {
            count_expr(class)
                + args.iter().map(count_expr).sum::<usize>()
                + dynamic_kwargs.as_deref().map_or(0, count_expr)
        }
        ExprKind::DeferredCall { callee, args } => {
            callee.as_deref().map_or(0, count_expr) + args.iter().map(count_expr).sum::<usize>()
        }
        ExprKind::Await { value } | ExprKind::YieldFrom { value } => count_expr(value),
        ExprKind::Yield { value } => value.as_deref().map_or(0, count_expr),
        ExprKind::Template {
            strings,
            interpolations,
        } => {
            // Strings, each interpolation's value/spec and the per-field
            // scratch roots all occupy shadow-frame slots.
            strings.len()
                + interpolations
                    .iter()
                    .map(|interpolation| {
                        count_expr(&interpolation.value)
                            + interpolation.format_spec.as_deref().map_or(0, count_expr)
                            + 2
                    })
                    .sum::<usize>()
        }
    }
}

fn count_comp_clauses(clauses: &[CompClause]) -> usize {
    clauses
        .iter()
        .map(|clause| {
            1 + count_expr(&clause.iterable)
                + clause.conditions.iter().map(count_expr).sum::<usize>()
                + count_comp_target(&clause.target)
        })
        .sum()
}

fn count_comp_target(target: &CompTarget) -> usize {
    match target {
        CompTarget::Name(_) => 0,
        CompTarget::Unpack(targets) => count_unpack_targets(targets),
    }
}

fn count_unpack_targets(targets: &[UnpackTarget]) -> usize {
    targets.iter().map(count_unpack_target).sum()
}

fn count_unpack_target(target: &UnpackTarget) -> usize {
    1 + match target {
        UnpackTarget::Name(_) | UnpackTarget::Cell(_) | UnpackTarget::Global { .. } => 0,
        UnpackTarget::Star(inner) => count_unpack_target(inner),
        UnpackTarget::Attr { object, .. } => count_expr(object),
        UnpackTarget::Subscript { object, index } => count_expr(object) + count_expr(index),
        UnpackTarget::Nested(targets) => count_unpack_targets(targets),
    }
}

/// Whether evaluating `expr` yields a value that is already reachable without
/// a fresh scratch-frame root: a local's own frame slot holds it, and literal
/// immediates plus interned/global constants are kept alive by the runtime.
/// Fresh heap objects (`Tuple`, `Complex`, `BigInt`) are deliberately excluded.
fn expr_is_rooted_simple(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Local(_) => true,
        ExprKind::Const(constant) => match constant {
            Const::Bool(_)
            | Const::None
            | Const::Int(_)
            | Const::Float(_)
            | Const::NotImplemented
            | Const::Ellipsis => true,
            // Non-empty literals are interned with global roots; the empty
            // spelling allocates a fresh object on each lowering.
            Const::Str(text) => !text.is_empty(),
            Const::Bytes(bytes) => !bytes.is_empty(),
            // Heap/global reads can become the only reference to a value if a
            // later operand mutates or deletes the owning slot.
            Const::Global { .. } | Const::BigInt(_) | Const::Complex { .. } | Const::Tuple(_) => {
                false
            }
        },
        _ => false,
    }
}

/// Compile-time truthiness of a side-effect-free constant condition.
///
/// Only `ExprKind::Const` literals whose evaluation has no user-visible effect
/// qualify (`Global`, `Tuple` and other runtime constructors stay dynamic).
/// `None`/`False`/`0`/empty `str`/empty `bytes` are falsy; every other handled
/// constant is truthy, matching the runtime's immediate and interned-literal
/// rules.
fn constant_condition_truthiness(expr: &Expr) -> Option<bool> {
    let ExprKind::Const(constant) = &expr.kind else {
        return None;
    };
    match constant {
        Const::Bool(value) => Some(*value),
        Const::None => Some(false),
        Const::Int(value) => Some(*value != 0),
        Const::NotImplemented | Const::Ellipsis => Some(true),
        Const::Str(text) => Some(!text.is_empty()),
        Const::Bytes(bytes) => Some(!bytes.is_empty()),
        _ => None,
    }
}

/// Tagged-integer delta for adding (`op == Add`) or subtracting
/// (`op == Sub`) a constant `payload` from a tagged int. Returns `None` when
/// the constant or the negated constant cannot be represented as a tagged
/// immediate (for example `TAGGED_INT_MIN` on a subtraction).
fn tagged_int_const_delta(op: BinOp, payload: i64) -> Option<i64> {
    if !(TAGGED_INT_MIN..=TAGGED_INT_MAX).contains(&payload) {
        return None;
    }
    match op {
        BinOp::Add => Some(payload << INT_TAG_SHIFT),
        BinOp::Sub => {
            let negated = payload.checked_neg()?;
            if !(TAGGED_INT_MIN..=TAGGED_INT_MAX).contains(&negated) {
                return None;
            }
            Some(negated << INT_TAG_SHIFT)
        }
        _ => None,
    }
}

/// Identify a binary `+`/`-` expression with a tagged-integer constant
/// operand: returns whether the right operand is the base and the signed
/// tagged delta to apply to it. A constant left operand is only useful for
/// commutative `+`; `-` would need negation of the variable operand.
fn int_const_arith_delta(op: BinOp, lhs: &Expr, rhs: &Expr) -> Option<(bool, i64)> {
    match (&rhs.kind, op) {
        (ExprKind::Const(Const::Int(value)), BinOp::Add | BinOp::Sub) => {
            tagged_int_const_delta(op, *value).map(|delta| (false, delta))
        }
        (_, BinOp::Add) => match &lhs.kind {
            ExprKind::Const(Const::Int(value)) => {
                tagged_int_const_delta(BinOp::Add, *value).map(|delta| (true, delta))
            }
            _ => None,
        },
        _ => None,
    }
}

fn count_stmt(stmt: &Stmt) -> usize {
    1 + match &stmt.kind {
        StmtKind::Expr(expr) => count_expr(expr),
        StmtKind::Assign { value, .. }
        | StmtKind::CellAssign { value, .. }
        | StmtKind::GlobalSet { value, .. } => count_expr(value),
        StmtKind::CellInit { value, .. } => value.as_ref().map_or(0, count_expr),
        StmtKind::AugAssign { value, .. } => count_expr(value),
        StmtKind::If {
            cond,
            then_body,
            else_body,
        } => count_expr(cond) + count_body(then_body) + count_body(else_body),
        StmtKind::While {
            cond,
            body,
            else_body,
        } => count_expr(cond) + count_body(body) + count_body(else_body),
        StmtKind::ForRange {
            start,
            stop,
            step,
            body,
            else_body,
            ..
        } => {
            count_expr(start)
                + count_expr(stop)
                + step.as_ref().map_or(0, count_expr)
                + count_body(body)
                + count_body(else_body)
        }
        StmtKind::ForEach {
            iterable,
            body,
            else_body,
            ..
        } => count_expr(iterable) + count_body(body) + count_body(else_body),
        StmtKind::Unpack { targets, value } => count_unpack_targets(targets) + count_expr(value),
        StmtKind::SetSubscript {
            object,
            index,
            value,
        } => count_expr(object) + count_expr(index) + count_expr(value),
        StmtKind::SetSlice {
            target,
            start,
            stop,
            step,
            value,
        } => {
            count_expr(target)
                + count_expr(start)
                + count_expr(stop)
                + count_expr(step)
                + count_expr(value)
        }
        StmtKind::Closure { captures, .. } => captures.len(),
        StmtKind::ClassDef {
            bases,
            metaclass,
            methods,
            attributes,
            ..
        } => {
            bases.iter().map(count_expr).sum::<usize>()
                + metaclass.as_ref().map_or(0, count_expr)
                + methods.len()
                + attributes
                    .iter()
                    .map(|attribute| count_expr(&attribute.value))
                    .sum::<usize>()
        }
        StmtKind::SetAttr { object, value, .. } => count_expr(object) + count_expr(value),
        StmtKind::Return(value) => value.as_ref().map_or(0, count_expr),
        StmtKind::Break | StmtKind::Continue | StmtKind::Pass => 0,
        StmtKind::Yield { value } => value.as_ref().map_or(0, count_expr),
        StmtKind::Raise { msg, cause, .. } => {
            msg.as_ref().map_or(0, count_expr) + cause.as_ref().map_or(0, count_expr)
        }
        StmtKind::Assert { test, msg } => count_expr(test) + msg.as_ref().map_or(0, count_expr),
        StmtKind::Delete { targets } => targets
            .iter()
            .map(|target| match target {
                DeleteTarget::Name(_) | DeleteTarget::Cell(_) | DeleteTarget::Global { .. } => 0,
                DeleteTarget::Attr { object, .. } => count_expr(object),
                DeleteTarget::Subscript { object, index } => count_expr(object) + count_expr(index),
                DeleteTarget::Slice {
                    object,
                    start,
                    stop,
                    step,
                } => count_expr(object) + count_expr(start) + count_expr(stop) + count_expr(step),
            })
            .sum(),
        StmtKind::Try {
            body,
            handlers,
            else_body,
            finally_body,
        }
        | StmtKind::TryStar {
            body,
            handlers,
            else_body,
            finally_body,
        } => {
            count_body(body)
                + handlers
                    .iter()
                    .map(|handler| {
                        1 + handler.exc_expr.as_ref().map_or(0, count_expr)
                            + count_body(&handler.body)
                    })
                    .sum::<usize>()
                + count_body(else_body)
                + count_body(finally_body)
        }
    }
}

/// Collects a comprehension target's local bindings (conservatively marking
/// them assigned for fast-loop view analysis).
fn collect_comp_target_locals(
    target: &CompTarget,
    assigned: &mut std::collections::HashSet<LocalId>,
) {
    match target {
        CompTarget::Name(id) => {
            assigned.insert(*id);
        }
        CompTarget::Unpack(targets) => {
            for target in targets {
                collect_unpack_target_locals(target, assigned);
            }
        }
    }
}

fn collect_unpack_target_locals(
    target: &UnpackTarget,
    assigned: &mut std::collections::HashSet<LocalId>,
) {
    match target {
        UnpackTarget::Name(id) | UnpackTarget::Cell(id) => {
            assigned.insert(*id);
        }
        UnpackTarget::Global { .. } => {}
        UnpackTarget::Attr { .. } => { /* receiver expression is scanned by the caller */ }
        UnpackTarget::Subscript { .. } => {}
        UnpackTarget::Nested(targets) => {
            for target in targets {
                collect_unpack_target_locals(target, assigned);
            }
        }
        UnpackTarget::Star(inner) => collect_unpack_target_locals(inner, assigned),
    }
}

/// Walks one expression for fast-loop analysis: records referenced locals,
/// locals assigned through `:=`/comprehension targets, and local receivers
/// that are subscripted (candidates for a hoisted loop view).
fn scan_fast_expr(
    expr: &Expr,
    used: &mut std::collections::HashSet<LocalId>,
    assigned: &mut std::collections::HashSet<LocalId>,
    subscript_locals: &mut std::collections::HashSet<LocalId>,
) {
    match &expr.kind {
        ExprKind::Const(_)
        | ExprKind::CellGet(_)
        | ExprKind::FunctionRef(_)
        | ExprKind::BuiltinRef(_)
        | ExprKind::ExceptionClass(_)
        | ExprKind::ModuleRef { .. }
        | ExprKind::ExtensionModuleRef { .. }
        | ExprKind::DeferredImport { .. }
        | ExprKind::ModuleAttr { .. }
        | ExprKind::GlobalGet { .. }
        | ExprKind::ExtensionAttr { .. } => {}
        ExprKind::Local(id) => {
            used.insert(*id);
        }
        ExprKind::CellSet { target, value } => {
            assigned.insert(*target);
            scan_fast_expr(value, used, assigned, subscript_locals);
        }
        ExprKind::NamedExpr { target, value } => {
            assigned.insert(*target);
            scan_fast_expr(value, used, assigned, subscript_locals);
        }
        ExprKind::GlobalSet { value, .. } => {
            scan_fast_expr(value, used, assigned, subscript_locals);
        }
        ExprKind::StrBuilderNew { init } => scan_fast_expr(init, used, assigned, subscript_locals),
        ExprKind::StrBuilderAppend { builder, value } => {
            scan_fast_expr(builder, used, assigned, subscript_locals);
            scan_fast_expr(value, used, assigned, subscript_locals);
        }
        ExprKind::StrBuilderFinish { builder } => {
            scan_fast_expr(builder, used, assigned, subscript_locals)
        }
        ExprKind::Bin { lhs, rhs, .. } | ExprKind::BoolOp { lhs, rhs, .. } => {
            scan_fast_expr(lhs, used, assigned, subscript_locals);
            scan_fast_expr(rhs, used, assigned, subscript_locals);
        }
        ExprKind::Un { operand, .. } => scan_fast_expr(operand, used, assigned, subscript_locals),
        ExprKind::IfExp { test, then, orelse } => {
            scan_fast_expr(test, used, assigned, subscript_locals);
            scan_fast_expr(then, used, assigned, subscript_locals);
            scan_fast_expr(orelse, used, assigned, subscript_locals);
        }
        ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
            for item in items {
                scan_fast_expr(item, used, assigned, subscript_locals);
            }
        }
        ExprKind::Dict(pairs) => {
            for (key, value) in pairs {
                scan_fast_expr(key, used, assigned, subscript_locals);
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
        }
        ExprKind::Subscript { object, index } => {
            if let ExprKind::Local(id) = &object.kind {
                used.insert(*id);
                subscript_locals.insert(*id);
            } else {
                scan_fast_expr(object, used, assigned, subscript_locals);
            }
            scan_fast_expr(index, used, assigned, subscript_locals);
        }
        ExprKind::Slice {
            object,
            start,
            stop,
            step,
        } => {
            scan_fast_expr(object, used, assigned, subscript_locals);
            for bound in [start, stop, step].into_iter().flatten() {
                scan_fast_expr(bound, used, assigned, subscript_locals);
            }
        }
        ExprKind::ModuleCall { args, keywords, .. } => {
            for arg in args {
                scan_fast_expr(arg, used, assigned, subscript_locals);
            }
            for (_, value) in keywords {
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
        }
        ExprKind::GetAttr { object, .. } => {
            scan_fast_expr(object, used, assigned, subscript_locals)
        }
        ExprKind::IndirectCall { callee, args, star } => {
            scan_fast_expr(callee, used, assigned, subscript_locals);
            for arg in args {
                scan_fast_expr(arg, used, assigned, subscript_locals);
            }
            if let Some(star) = star {
                scan_fast_expr(star, used, assigned, subscript_locals);
            }
        }
        ExprKind::ListComp { element, clauses } => {
            scan_fast_comp(element, None, clauses, used, assigned, subscript_locals);
        }
        ExprKind::SetComp { element, clauses } => {
            scan_fast_comp(element, None, clauses, used, assigned, subscript_locals);
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            scan_fast_comp(key, Some(value), clauses, used, assigned, subscript_locals);
        }
        ExprKind::MethodCall {
            object,
            args,
            star,
            keywords,
            double_star,
            ..
        } => {
            scan_fast_expr(object, used, assigned, subscript_locals);
            for arg in args {
                scan_fast_expr(arg, used, assigned, subscript_locals);
            }
            if let Some(star) = star {
                scan_fast_expr(star, used, assigned, subscript_locals);
            }
            for (_, value) in keywords {
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
            if let Some(double) = double_star {
                scan_fast_expr(double, used, assigned, subscript_locals);
            }
        }
        ExprKind::Call { args, .. } => {
            for arg in args {
                scan_fast_expr(arg, used, assigned, subscript_locals);
            }
        }
        ExprKind::CallKw {
            callee,
            args,
            keywords,
        } => {
            scan_fast_expr(callee, used, assigned, subscript_locals);
            for arg in args {
                scan_fast_expr(arg, used, assigned, subscript_locals);
            }
            for (_, value) in keywords {
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
        }
        ExprKind::CallFull {
            callee,
            args,
            star,
            keywords,
            double_star,
        } => {
            scan_fast_expr(callee, used, assigned, subscript_locals);
            for arg in args {
                scan_fast_expr(arg, used, assigned, subscript_locals);
            }
            if let Some(star) = star {
                scan_fast_expr(star, used, assigned, subscript_locals);
            }
            for (_, value) in keywords {
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
            if let Some(double) = double_star {
                scan_fast_expr(double, used, assigned, subscript_locals);
            }
        }
        ExprKind::ClassCall {
            class,
            args,
            dynamic_kwargs,
            ..
        } => {
            scan_fast_expr(class, used, assigned, subscript_locals);
            for arg in args {
                scan_fast_expr(arg, used, assigned, subscript_locals);
            }
            if let Some(double) = dynamic_kwargs {
                scan_fast_expr(double, used, assigned, subscript_locals);
            }
        }
        ExprKind::DeferredCall { callee, args } => {
            if let Some(callee) = callee {
                scan_fast_expr(callee, used, assigned, subscript_locals);
            }
            for arg in args {
                scan_fast_expr(arg, used, assigned, subscript_locals);
            }
        }
        ExprKind::Await { value } | ExprKind::YieldFrom { value } => {
            scan_fast_expr(value, used, assigned, subscript_locals)
        }
        ExprKind::Yield { value } => {
            if let Some(value) = value {
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
        }
        ExprKind::Template { interpolations, .. } => {
            for interpolation in interpolations {
                scan_fast_expr(&interpolation.value, used, assigned, subscript_locals);
                if let Some(spec) = &interpolation.format_spec {
                    scan_fast_expr(spec, used, assigned, subscript_locals);
                }
            }
        }
    }
}

fn scan_fast_comp(
    element: &Expr,
    second: Option<&Expr>,
    clauses: &[CompClause],
    used: &mut std::collections::HashSet<LocalId>,
    assigned: &mut std::collections::HashSet<LocalId>,
    subscript_locals: &mut std::collections::HashSet<LocalId>,
) {
    scan_fast_expr(element, used, assigned, subscript_locals);
    if let Some(second) = second {
        scan_fast_expr(second, used, assigned, subscript_locals);
    }
    for clause in clauses {
        collect_comp_target_locals(&clause.target, assigned);
        scan_fast_expr(&clause.iterable, used, assigned, subscript_locals);
        for condition in &clause.conditions {
            scan_fast_expr(condition, used, assigned, subscript_locals);
        }
    }
}

/// True when every statement in a loop body is one of the straight-line /
/// single-`if` shapes whose exits never bypass the loop-exit root flush.
fn simple_fast_loop_body(body: &[Stmt]) -> bool {
    body.iter().all(|stmt| match &stmt.kind {
        StmtKind::Expr(_)
        | StmtKind::Assign { .. }
        | StmtKind::AugAssign { .. }
        | StmtKind::SetSubscript { .. }
        | StmtKind::Pass
        | StmtKind::Assert { .. } => true,
        StmtKind::If {
            then_body,
            else_body,
            ..
        } => simple_fast_loop_body(then_body) && simple_fast_loop_body(else_body),
        _ => false,
    })
}

fn scan_fast_loop_body(
    body: &[Stmt],
    used: &mut std::collections::HashSet<LocalId>,
    assigned: &mut std::collections::HashSet<LocalId>,
    subscript_locals: &mut std::collections::HashSet<LocalId>,
) -> bool {
    let mut ok = true;
    for stmt in body {
        match &stmt.kind {
            StmtKind::Expr(expr) => {
                scan_fast_expr(expr, used, assigned, subscript_locals);
            }
            StmtKind::Assign { target, value } => {
                assigned.insert(*target);
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
            StmtKind::AugAssign { target, value, .. } => {
                assigned.insert(*target);
                used.insert(*target);
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
            StmtKind::SetSubscript {
                object,
                index,
                value,
            } => {
                if let ExprKind::Local(id) = &object.kind {
                    used.insert(*id);
                    subscript_locals.insert(*id);
                } else {
                    scan_fast_expr(object, used, assigned, subscript_locals);
                }
                scan_fast_expr(index, used, assigned, subscript_locals);
                scan_fast_expr(value, used, assigned, subscript_locals);
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                scan_fast_expr(cond, used, assigned, subscript_locals);
                ok &= scan_fast_loop_body(then_body, used, assigned, subscript_locals);
                ok &= scan_fast_loop_body(else_body, used, assigned, subscript_locals);
            }
            StmtKind::Assert { test, msg } => {
                scan_fast_expr(test, used, assigned, subscript_locals);
                if let Some(msg) = msg {
                    scan_fast_expr(msg, used, assigned, subscript_locals);
                }
            }
            StmtKind::Pass => {}
            _ => ok = false,
        }
    }
    ok
}

fn count_body(body: &[Stmt]) -> usize {
    body.iter().map(count_stmt).sum()
}

/// Whether a function body can leave runtime exception-handler contexts
/// pushed on return. Normal functions never touch the handler stack, so they
/// do not need to capture/truncate its depth on entry and return.
fn body_has_handler(body: &[Stmt]) -> bool {
    body.iter().any(|stmt| match &stmt.kind {
        StmtKind::Try {
            body,
            handlers,
            else_body,
            finally_body,
        }
        | StmtKind::TryStar {
            body,
            handlers,
            else_body,
            finally_body,
        } => {
            !handlers.is_empty()
                || !finally_body.is_empty()
                || body_has_handler(body)
                || body_has_handler(else_body)
        }
        StmtKind::If {
            then_body,
            else_body,
            ..
        } => body_has_handler(then_body) || body_has_handler(else_body),
        StmtKind::While {
            body, else_body, ..
        }
        | StmtKind::ForRange {
            body, else_body, ..
        }
        | StmtKind::ForEach {
            body, else_body, ..
        } => body_has_handler(body) || body_has_handler(else_body),
        _ => false,
    })
}

/// Whether a statement tree contains a `return` of a tuple/list literal with
/// exactly `arity` elements. A synthesized multi-return variant only needs to
/// exist when the callee can reach such a return; every other path keeps the
/// normal return value and the caller falls back to the regular unpack.
fn body_returns_literal_of_arity(body: &[Stmt], arity: usize) -> bool {
    body.iter().any(|stmt| match &stmt.kind {
        StmtKind::Return(Some(expr)) => match &expr.kind {
            ExprKind::Tuple(items) | ExprKind::List(items) => items.len() == arity,
            _ => false,
        },
        StmtKind::If {
            then_body,
            else_body,
            ..
        } => {
            body_returns_literal_of_arity(then_body, arity)
                || body_returns_literal_of_arity(else_body, arity)
        }
        StmtKind::While {
            body, else_body, ..
        }
        | StmtKind::ForRange {
            body, else_body, ..
        }
        | StmtKind::ForEach {
            body, else_body, ..
        } => {
            body_returns_literal_of_arity(body, arity)
                || body_returns_literal_of_arity(else_body, arity)
        }
        StmtKind::Try {
            body,
            handlers,
            else_body,
            finally_body,
        }
        | StmtKind::TryStar {
            body,
            handlers,
            else_body,
            finally_body,
        } => {
            body_returns_literal_of_arity(body, arity)
                || handlers
                    .iter()
                    .any(|handler| body_returns_literal_of_arity(&handler.body, arity))
                || body_returns_literal_of_arity(else_body, arity)
                || body_returns_literal_of_arity(finally_body, arity)
        }
        _ => false,
    })
}

/// Key of the multi-return variant an unpack call needs, if any.
///
/// The literal RHS path (`a, b = b, a + 1`) is handled by the existing
/// non-allocating lowering, so only a direct call to a fixed-signature plain
/// program function that can return a matching tuple/list literal qualifies.
fn multi_return_variant_key(
    program: &Program,
    targets: &[UnpackTarget],
    value: &Expr,
) -> Option<(FunctionId, usize)> {
    if !targets
        .iter()
        .all(|target| matches!(target, UnpackTarget::Name(_) | UnpackTarget::Cell(_)))
    {
        return None;
    }
    if matches!(&value.kind, ExprKind::Tuple(_) | ExprKind::List(_)) {
        return None;
    }
    let ExprKind::Call {
        callee: Callee::Function(id),
        ..
    } = &value.kind
    else {
        return None;
    };
    let function = program.functions.get(*id as usize)?;
    if function.capture_count != 0
        || function.is_async
        || function.is_generator
        || function.has_dynamic_signature()
    {
        return None;
    }
    let arity = targets.len();
    if !body_returns_literal_of_arity(&function.body, arity) {
        return None;
    }
    Some((*id, arity))
}

fn collect_multi_return_variants_in_body(
    program: &Program,
    body: &[Stmt],
    variants: &mut BTreeSet<(FunctionId, usize)>,
) {
    for stmt in body {
        match &stmt.kind {
            StmtKind::Unpack { targets, value } => {
                if let Some(key) = multi_return_variant_key(program, targets, value) {
                    variants.insert(key);
                }
            }
            StmtKind::If {
                then_body,
                else_body,
                ..
            } => {
                collect_multi_return_variants_in_body(program, then_body, variants);
                collect_multi_return_variants_in_body(program, else_body, variants);
            }
            StmtKind::While {
                body, else_body, ..
            }
            | StmtKind::ForRange {
                body, else_body, ..
            }
            | StmtKind::ForEach {
                body, else_body, ..
            } => {
                collect_multi_return_variants_in_body(program, body, variants);
                collect_multi_return_variants_in_body(program, else_body, variants);
            }
            StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            }
            | StmtKind::TryStar {
                body,
                handlers,
                else_body,
                finally_body,
            } => {
                collect_multi_return_variants_in_body(program, body, variants);
                for handler in handlers {
                    collect_multi_return_variants_in_body(program, &handler.body, variants);
                }
                collect_multi_return_variants_in_body(program, else_body, variants);
                collect_multi_return_variants_in_body(program, finally_body, variants);
            }
            _ => {}
        }
    }
}

fn discover_multi_return_variants(program: &Program) -> BTreeSet<(FunctionId, usize)> {
    let mut variants = BTreeSet::new();
    for function in &program.functions {
        collect_multi_return_variants_in_body(program, &function.body, &mut variants);
    }
    variants
}

/// Number of shadow-frame slots reserved for one function.
///
/// Every local and the return slot always own a slot. Temporary roots grow
/// with the HIR size: a lowering step allocates at most four temporaries per
/// node or per unpack target (which is a local), and operand scratch is bounded
/// by two slots per node on the deepest evaluated path (an operand plus a
/// tagged keyword name can both be pending). The fixed margin keeps small
/// functions and nested literals safe. `temp_var` and `scratch_reserve` raise a
/// lowering error instead of writing past the frame.
fn root_layout(function: &Function, program: &Program) -> (usize, usize, usize) {
    let nodes = count_body(&function.body)
        + function
            .params
            .iter()
            .map(|param| param.default_expr.as_deref().map_or(0, count_expr))
            .sum::<usize>();
    let locals = function.locals.len();
    let temp_roots = nodes
        .saturating_mul(4)
        .saturating_add(locals.saturating_mul(4))
        .saturating_add(16);
    // A direct call roots one operand per parameter slot while the remaining
    // arguments (and any default it supplies for an omitted parameter) are
    // evaluated, so the widest signature in the program bounds that transient
    // usage.
    let call_slots = program
        .functions
        .iter()
        .map(|callee| callee.params.len())
        .max()
        .unwrap_or(0);
    let scratch_roots = nodes
        .saturating_mul(2)
        .saturating_add(64)
        .saturating_add(call_slots);
    let capacity = locals
        .saturating_add(1)
        .saturating_add(temp_roots)
        .saturating_add(scratch_roots);
    (capacity, temp_roots, scratch_roots)
}

/// Hoisted, loop-invariant view of a local's heap object used by the fast
/// loop body. `obj_ptr` is the untagged object pointer; `list_ok`/`str_ok`
/// guard the exact list / ASCII-str shapes; `str_ptr`/`str_len` cache the
/// immutable string data (lists reload `fast_ptr`/`fast_len` from the header
/// on every access so mutations inside the body stay visible).
#[derive(Clone, Copy)]
struct FastView {
    obj_ptr: Variable,
    list_ok: Variable,
    str_ok: Variable,
    str_ptr: Variable,
    str_len: Variable,
}

/// Expected heap shape of an object local referenced by a hot loop kernel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KernelViewKind {
    List,
    Str,
}

#[derive(Clone, Copy)]
struct KernelViewPlan {
    kind: KernelViewKind,
    /// Smallest index offset added to the loop variable (`j - 1` is `-1`).
    min_offset: i64,
    /// Largest index offset added to the loop variable.
    max_offset: i64,
    /// The local is compared as a one-character ASCII string.
    one_char: bool,
}

struct KernelPlan {
    views: HashMap<LocalId, KernelViewPlan>,
    assigned: Vec<LocalId>,
}

/// Where a staged arithmetic operand's boxed value comes from.
#[derive(Clone, Copy)]
enum FusedOrigin {
    /// The original evaluated value is already boxed in `boxed`.
    Leaf,
    /// A float literal whose interned object is materialised only on a slow path.
    ConstFloat(f64),
    /// Either the unboxed fast value (when `fast_ok`) or the boxed slow result.
    Computed,
}

/// One staged float-arithmetic value produced while lowering a fused tree.
#[derive(Clone, Copy)]
struct FusedResult {
    fast_ok: Value,
    fast_val: Value,
    is_float: Value,
    boxed: Value,
    origin: FusedOrigin,
    needs_root: bool,
}

#[derive(Clone, Copy)]
enum FusedPowExp {
    SqrtHalf,
    SquareFloat,
    SquareInt,
}

#[derive(Clone, Copy)]
enum FusedCombineMode {
    Binary,
    Inplace,
}

/// One operand of a flattened unboxed float expression.
enum FlatFloatLeaf {
    /// A dynamically typed local guarded as a plain heap `float`.
    Local(LocalId),
    /// A numeric constant converted once at compile time.
    Value(f64),
}

/// A pure nested arithmetic tree lowered to unboxed `f64` values.
enum FlatFloatNode {
    Leaf(usize),
    Bin {
        op: BinOp,
        lhs: Box<FlatFloatNode>,
        rhs: Box<FlatFloatNode>,
    },
}

/// Collects a pure nested `+`/`-`/`*`/`/` tree over float-capable locals and
/// numeric constants. Returns the node and whether the node's fast result is
/// a float (the fused fast condition requires at least one float operand at
/// every operator, matching the guarded per-operator fast path).
fn flat_float_node(expr: &Expr, leaves: &mut Vec<FlatFloatLeaf>) -> Option<(FlatFloatNode, bool)> {
    match &expr.kind {
        ExprKind::Local(id) => {
            // Statically int/bigint/bool locals always take the tagged-int or
            // generic path; only `Any` or proven float locals can be plain
            // heap floats at runtime.
            if !matches!(expr.ty, Type::Any | Type::Float) {
                return None;
            }
            let index = leaves.len();
            leaves.push(FlatFloatLeaf::Local(*id));
            Some((FlatFloatNode::Leaf(index), true))
        }
        ExprKind::Const(Const::Float(value)) => {
            let index = leaves.len();
            leaves.push(FlatFloatLeaf::Value(*value));
            Some((FlatFloatNode::Leaf(index), true))
        }
        ExprKind::Const(Const::Int(value)) if (TAGGED_INT_MIN..=TAGGED_INT_MAX).contains(value) => {
            let index = leaves.len();
            // Tagged ints fit in 60 bits; converting to `f64` is the same
            // correctly-rounded conversion CPython and the guarded int fast
            // path perform for mixed int/float arithmetic.
            leaves.push(FlatFloatLeaf::Value(*value as f64));
            Some((FlatFloatNode::Leaf(index), false))
        }
        ExprKind::Bin { op, lhs, rhs }
            if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) =>
        {
            let (left, left_float) = flat_float_node(lhs, leaves)?;
            let (right, right_float) = flat_float_node(rhs, leaves)?;
            if !(left_float || right_float) {
                return None;
            }
            Some((
                FlatFloatNode::Bin {
                    op: *op,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                true,
            ))
        }
        // Every other expression can have side effects, raise, or produce a
        // non-numeric value; keep the existing guarded lowering instead.
        _ => None,
    }
}

/// Builds a flattened plan for a top-level arithmetic operation. Only pure
/// arithmetic trees containing at least one dynamically typed local operand
/// are eligible; everything else keeps the generic guarded lowering.
fn flat_float_plan(
    op: BinOp,
    lhs_expr: &Expr,
    rhs_expr: &Expr,
) -> Option<(Vec<FlatFloatLeaf>, FlatFloatNode)> {
    if !matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) {
        return None;
    }
    let mut leaves = Vec::new();
    let (left, left_float) = flat_float_node(lhs_expr, &mut leaves)?;
    let (right, right_float) = flat_float_node(rhs_expr, &mut leaves)?;
    if (!left_float && !right_float)
        || !leaves
            .iter()
            .any(|leaf| matches!(leaf, FlatFloatLeaf::Local(_)))
    {
        return None;
    }
    let tree = FlatFloatNode::Bin {
        op,
        lhs: Box::new(left),
        rhs: Box::new(right),
    };
    Some((leaves, tree))
}

/// Whether `expr` is a pure arithmetic read tree that cannot rebind a local
/// variable. Used to skip scratch-root bookkeeping when an already-rooted
/// local operand is only evaluated alongside such a tree.
fn expr_is_pure_arith_reads(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Local(_) | ExprKind::Const(Const::Float(_)) | ExprKind::Const(Const::Int(_)) => {
            true
        }
        ExprKind::Bin {
            op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div,
            lhs,
            rhs,
        } => expr_is_pure_arith_reads(lhs) && expr_is_pure_arith_reads(rhs),
        _ => false,
    }
}

/// The operand of a one-argument `math.sqrt(x)` whose type is not statically
/// `int` (that case has its own lowering).
fn math_sqrt_argument(expr: &Expr) -> Option<&Expr> {
    match &expr.kind {
        ExprKind::ModuleCall {
            module,
            function,
            args,
            keywords,
        } if module.as_str() == "math" && function.as_str() == "sqrt" && keywords.is_empty() => {
            match args.as_slice() {
                [argument] if argument.ty != Type::Int => Some(argument),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The fused `**` fast paths, recognised only for these literal exponents.
fn fused_pow_exponent(rhs: &Expr) -> Option<FusedPowExp> {
    match &rhs.kind {
        ExprKind::Const(Const::Float(value)) if *value == 0.5 => Some(FusedPowExp::SqrtHalf),
        ExprKind::Const(Const::Float(value)) if *value == 2.0 => Some(FusedPowExp::SquareFloat),
        ExprKind::Const(Const::Int(2)) => Some(FusedPowExp::SquareInt),
        _ => None,
    }
}

/// True when a kernel-supported expression reads local `id`. Unsupported
/// shapes answer conservatively `true` so callers bail out of planning.
fn kernel_expr_reads_local(expr: &Expr, id: LocalId) -> bool {
    match &expr.kind {
        ExprKind::Local(local) => *local == id,
        ExprKind::Const(_) => false,
        ExprKind::Bin { lhs, rhs, .. } => {
            kernel_expr_reads_local(lhs, id) || kernel_expr_reads_local(rhs, id)
        }
        ExprKind::IfExp { test, then, orelse } => {
            kernel_expr_reads_local(test, id)
                || kernel_expr_reads_local(then, id)
                || kernel_expr_reads_local(orelse, id)
        }
        ExprKind::Subscript { object, index } => {
            kernel_expr_reads_local(object, id) || kernel_expr_reads_local(index, id)
        }
        ExprKind::Call { args, .. } => args.iter().any(|arg| kernel_expr_reads_local(arg, id)),
        _ => true,
    }
}

/// Per-loop state for the innermost simple `for range` loop: hoisted object
/// views plus deferred shadow-root updates. Fast paths do no shadow-frame
/// stores; locals and pending expression operands are flushed only before a
/// runtime call, a safepoint poll or loop exit (and scratch slots are cleared
/// again inside the slow block after the call), so the fast path has the same
/// GC-root obligations at every collection point with far fewer stores.
struct FastLoopState {
    views: HashMap<LocalId, FastView>,
    dirty_locals: Vec<(usize, Variable)>,
    dirty_seen: std::collections::HashSet<usize>,
    pending_scratch: Vec<(usize, Value)>,
    /// Latest SSA value of a local assigned earlier in this kernel body block
    /// (straight-line kernel bodies have no statement branches).
    kernel_values: HashMap<LocalId, Value>,
    /// Hoisted one-character byte codes for char-compare locals.
    char_codes: HashMap<LocalId, Variable>,
}

struct Lower<'a, 'b, M: Module> {
    module: &'a mut M,
    program: &'a Program,
    locals: &'a [LocalInfo],
    params: &'a [Param],
    body: &'a [Stmt],
    name: &'a str,
    /// Module globals key of this function (see `Program::module_of`).
    module_name: &'a str,
    /// First executable source line of this body, as in the frame metadata.
    first_line: u32,
    /// Definition line (`co_firstlineno`) carried by the synthetic Pass marker.
    definition_line: u32,
    is_async: bool,
    is_generator: bool,
    symbols: &'a HashMap<FunctionId, FuncId>,
    wrappers: &'a HashMap<FunctionId, FuncId>,
    full_wrappers: &'a HashMap<FunctionId, FuncId>,
    /// Synthesized multi-value return variants, keyed by (callee, arity).
    variants: &'a HashMap<(FunctionId, usize), FuncId>,
    runtime: &'a Runtime,
    /// Program-wide read-only byte constants (names, module keys, literals).
    static_data: &'a mut StaticData,
    definitions: &'a Definitions,
    /// Static frame metadata blob for this function's activation.
    frame_meta: DataId,
    builder: FunctionBuilder<'b>,
    ptr_ty: ir::Type,
    /// Normal-completion epilogue (returns `ret_var`).
    epilogue: Option<Block>,
    /// Exceptional epilogue (returns [`YIELD_ERROR_TAG`]).
    exc_epilogue: Option<Block>,
    ret_var: Variable,
    /// Per-function counter for loop safepoint polling. Generated loops call
    /// the runtime only every 64th iteration instead of on every backedge.
    safepoint_counter: Variable,
    /// Address of the exported Latin-1 character cache, loaded once per
    /// function entry for inline `str[int]`.
    char_cache_var: Variable,
    /// Data symbol addresses materialised inside this function.
    data_values: HashMap<DataId, ir::GlobalValue>,
    /// Active fast-loop state (innermost simple range loop), if any.
    fast_loop: Option<FastLoopState>,
    /// Re-entrancy guard for flushing fast-loop roots around one runtime call.
    fast_in_call: bool,
    /// Fused-kernel bailout target and the variable carrying the tagged loop
    /// value the generic tail loop must resume from.
    kernel_fallback_var: Option<Variable>,
    kernel_fallback_block: Option<Block>,
    exc_target: ExcTarget,
    /// Exception object handled by the enclosing `except` arm, for bare `raise`.
    current_exc: Option<Variable>,
    /// Runtime handler depth at function entry; leaving the function unwinds
    /// to it so caller contexts stay intact.
    handler_base: Variable,
    /// Whether this body pushes handler contexts, making `handler_base`
    /// meaningful.
    needs_handler_unwind: bool,
    /// Current runtime handler depth along the lowered control-flow path.
    /// Updated statically around every emitted push/pop/truncate so captured
    /// depths follow the actual runtime stack even across paths that enter a
    /// `finally` with different active contexts.
    current_handler_depth: Variable,
    /// Arity when this lowering is a synthesized multi-return variant body.
    variant_arity: Option<usize>,
    /// The variant's caller-owned out-buffer pointer parameter (entry block
    /// SSA value), available while lowering `return` statements.
    variant_out_ptr: Option<Value>,
    /// Explicit, 8-byte-aligned stack slot backing the precise shadow frame.
    root_slot: StackSlot,
    /// Root slot base address computed once in the entry block so every root
    /// write addresses it with a small offset instead of materialising and
    /// spilling a separate stack address per slot.
    root_base: Option<Value>,
    /// The function's activation record (see `frame.rs`).
    frame_slot: StackSlot,
    /// The activation list the record is linked into.
    frame_stack: Variable,
    /// Last line published as a trace `line` event. Starts at zero instead of
    /// the frame's first line so the first statement still reports its line
    /// event when a `sys.settrace` hook is active, matching CPython.
    trace_line_cache: Variable,
    /// Source line of the statement currently being lowered; used to publish
    /// the line lazily before runtime calls that can raise or observe it.
    current_line: u32,
    /// Number of tagged shadow slots (`root_slot` size / 8).
    root_capacity: usize,
    /// Highest number of temporary slots any single statement reserved.
    temp_peak: usize,
    /// Number of `temp_var` ids declared so far. Temporary ids are reused
    /// across statements, so each Cranelift variable is declared only once.
    declared_temps: u32,
    /// First shadow index reserved for `temp_var` roots.
    temp_root_base: usize,
    /// First Cranelift variable id handed out by `temp_var`.
    temp_var_base: u32,
    /// Shadow index range reserved for operands live across nested lowering.
    scratch_base: usize,
    scratch_budget: usize,
    scratch_next: usize,
    scratch_peak: usize,
    /// Local slots that have been assigned so far in the linear lowering
    /// order. CPython's `locals()` only reports bound names, so the
    /// materialiser skips slots that are still uninitialised. This is a
    /// deliberately conservative approximation across control-flow merges:
    /// a slot assigned on any lowered path is reported.
    assigned_locals: std::collections::HashSet<LocalId>,
    loops: Vec<LoopTargets>,
    /// Active `finally` blocks, innermost last.
    cleanups: Vec<CleanupId>,
    /// Append-only table of cleanup metadata (ids stay stable).
    cleanup_infos: Vec<CleanupInfo>,
    /// Pending-exception roots of the `finally` bodies currently being
    /// lowered, innermost last. A bare `raise` inside a `finally` re-raises
    /// the exception parked here (CPython semantics).
    finally_slots: Vec<Variable>,
    /// Number of enclosing `finally` bodies currently being lowered; pending
    /// exceptions must be cleared before transferring control out of them.
    suppress_pending: usize,
    next_temp: u32,
    terminated: bool,
    /// Set by `lower_stmts` before lowering a continuation statement that
    /// shares its physical line with the previous normally-completing
    /// statement, so that statement skips its inline trace check. Consumed
    /// for a single `lower_stmt` call; nested bodies start with it cleared.
    suppress_trace_line: bool,
    func_refs: HashMap<FuncId, FuncRef>,
    /// Constant `str` values already materialised in the current block.
    ///
    /// CPython's compiler folds equal literals in one code object into a
    /// single constant, so `"a" is "a"` is true. The cache reproduces that
    /// identity within a block; switching blocks clears it because an SSA
    /// value does not dominate a sibling block.
    str_consts: HashMap<String, Value>,
    /// Constant `bytes` values already materialised in the current block.
    ///
    /// Equal byte literals in one block reuse the same interned object, as in
    /// CPython's code-object constants; switching blocks clears the cache
    /// because an SSA value does not dominate a sibling block.
    bytes_consts: HashMap<Vec<u8>, Value>,
}

impl<'a, 'b, M: Module> Lower<'a, 'b, M> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        module: &'a mut M,
        program: &'a Program,
        function: &'a Function,
        module_name: &'a str,
        symbols: &'a HashMap<FunctionId, FuncId>,
        wrappers: &'a HashMap<FunctionId, FuncId>,
        full_wrappers: &'a HashMap<FunctionId, FuncId>,
        variants: &'a HashMap<(FunctionId, usize), FuncId>,
        runtime: &'a Runtime,
        static_data: &'a mut StaticData,
        frame_meta: DataId,
        first_line: u32,
        definition_line: u32,
        definitions: &'a Definitions,
        variant_arity: Option<usize>,
        mut builder: FunctionBuilder<'b>,
        ptr_ty: ir::Type,
        layout: (usize, usize, usize),
    ) -> Result<Lower<'a, 'b, M>, CodegenError> {
        let locals = function.locals.len();
        let needs_handler_unwind = body_has_handler(&function.body);
        let ret_var = Variable::from_u32(locals as u32);
        let safepoint_counter = Variable::from_u32(locals as u32 + 1);
        let handler_base = Variable::from_u32(locals as u32 + 2);
        let frame_stack = Variable::from_u32(locals as u32 + 4);
        let char_cache_var = Variable::from_u32(locals as u32 + 5);
        let trace_line_cache = Variable::from_u32(locals as u32 + 7);
        let current_handler_depth = if needs_handler_unwind {
            Variable::from_u32(locals as u32 + 8)
        } else {
            handler_base
        };
        let temp_var_base = locals as u32 + if needs_handler_unwind { 9 } else { 8 };

        let (capacity, temp_roots, scratch_roots) = layout;
        let capacity = capacity.max(1);
        let bytes = capacity
            .checked_mul(8)
            .and_then(|bytes| u32::try_from(bytes).ok())
            .ok_or_else(|| {
                CodegenError::new(format!(
                    "function {} needs more GC root slots than a stack frame can hold",
                    function.name
                ))
            })?;
        let root_slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            bytes,
            3,
        ));
        let frame_slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            frame::RECORD_SIZE,
            3,
        ));

        Ok(Lower {
            module,
            program,
            locals: &function.locals,
            params: &function.params,
            body: &function.body,
            name: &function.name,
            module_name,
            first_line,
            definition_line,
            is_async: function.is_async,
            is_generator: function.is_generator,
            symbols,
            wrappers,
            full_wrappers,
            variants,
            runtime,
            static_data,
            definitions,
            frame_meta,
            builder,
            ptr_ty,
            epilogue: None,
            exc_epilogue: None,
            ret_var,
            safepoint_counter,
            char_cache_var,
            data_values: HashMap::new(),
            fast_loop: None,
            fast_in_call: false,
            kernel_fallback_var: None,
            kernel_fallback_block: None,
            exc_target: ExcTarget::Function,
            current_exc: None,
            handler_base,
            needs_handler_unwind,
            current_handler_depth,
            variant_arity,
            variant_out_ptr: None,
            root_slot,
            root_base: None,
            frame_slot,
            frame_stack,
            trace_line_cache,
            current_line: 0,
            root_capacity: capacity,
            temp_peak: 0,
            declared_temps: 0,
            temp_root_base: locals + 1,
            temp_var_base,
            scratch_base: locals + 1 + temp_roots,
            scratch_budget: scratch_roots,
            scratch_next: 0,
            scratch_peak: 0,
            assigned_locals: std::collections::HashSet::new(),
            loops: Vec::new(),
            cleanups: Vec::new(),
            cleanup_infos: Vec::new(),
            finally_slots: Vec::new(),
            suppress_pending: 0,
            next_temp: temp_var_base,
            terminated: false,
            suppress_trace_line: false,
            func_refs: HashMap::new(),
            str_consts: HashMap::new(),
            bytes_consts: HashMap::new(),
        })
    }

    fn run(&mut self) -> Result<(), CodegenError> {
        let entry = self.builder.create_block();
        self.builder.append_block_params_for_function_params(entry);
        self.builder.switch_to_block(entry);

        let epilogue = self.builder.create_block();
        self.epilogue = Some(epilogue);
        let exc_epilogue = self.builder.create_block();
        self.exc_epilogue = Some(exc_epilogue);

        // Declare the prologue variables before any slot stores.
        self.builder.declare_var(self.frame_stack, self.ptr_ty);
        // All locals start out as None; parameters overwrite their slots.
        self.builder.declare_var(self.ret_var, types::I64);
        self.builder.declare_var(self.safepoint_counter, types::I64);
        self.builder.declare_var(self.trace_line_cache, types::I64);
        self.builder.declare_var(self.char_cache_var, self.ptr_ty);
        for index in 0..self.locals.len() {
            self.builder
                .declare_var(Variable::from_u32(index as u32), types::I64);
        }
        let root_base = self
            .builder
            .ins()
            .stack_addr(self.ptr_ty, self.root_slot, 0);
        self.root_base = Some(root_base);
        // Initialise every shadow-frame slot to tagged `None` before
        // publishing parameters: the fused entry helper registers this
        // already-initialised array without zero-filling it.
        self.prefill_root_slots()?;
        let none = self.none();
        for index in 0..self.locals.len() {
            self.define_var_zeroed(Variable::from_u32(index as u32), none)?;
        }
        // The prologue initialisation above does not count as a Python
        // binding; parameters (defined next) and body assignments do.
        self.assigned_locals.clear();
        self.define_var_zeroed(self.ret_var, none)?;
        let zero = self.builder.ins().iconst(types::I64, 0);
        self.builder.def_var(self.safepoint_counter, zero);
        self.builder.def_var(self.trace_line_cache, zero);
        let char_cache = self.data_addr(self.runtime.char_cache);
        self.builder.def_var(self.char_cache_var, char_cache);
        // Handler contexts of enclosing callers stay on the runtime stack;
        // leaving this function unwinds only to this baseline. Functions
        // without a `try` cannot push a handler, so they skip both runtime
        // calls entirely.
        if self.needs_handler_unwind {
            self.builder.declare_var(self.handler_base, types::I64);
            self.builder
                .declare_var(self.current_handler_depth, types::I64);
            let handler_base = self.call_rt(self.runtime.exc_handler_depth, &[])?;
            self.builder.def_var(self.handler_base, handler_base);
            self.builder
                .def_var(self.current_handler_depth, handler_base);
        }

        let entry_params = self.builder.block_params(entry).to_vec();
        if self.variant_arity.is_some() {
            let out_ptr = *entry_params.get(self.params.len()).ok_or_else(|| {
                CodegenError::new(format!(
                    "internal error: multi-return variant '{}' has no out-buffer parameter",
                    self.name
                ))
            })?;
            self.variant_out_ptr = Some(out_ptr);
        }
        for (position, param) in self.params.iter().enumerate() {
            let var = self.local_var(param.local)?;
            let function_name = self.name;
            let value = *entry_params.get(position).ok_or_else(|| {
                CodegenError::new(format!(
                    "parameter {position} of function {function_name} has no Cranelift parameter"
                ))
            })?;
            self.define_var(var, value)?;
        }
        // A generator/coroutine body runs on a fiber whose entry wrapper
        // announced the creation buffer. Every parameter is now in a precise
        // local slot, so the original argument values can be released
        // (`test_contextlib.test_nokeepref` observes this with weak refs).
        if self.is_generator || self.is_async {
            let id = self.runtime.fiber_finish_args_release;
            self.call_void(id, &[]);
        }

        self.emit_frame_enter()?;
        // Every function (including the module body) polls once on entry so a
        // thread that just started running can park before touching the heap.
        self.emit_safepoint();
        // Profiling runs after the precise frame is registered and the entry
        // safepoint has been served, so the hook cannot perturb root ordering.
        self.emit_profile_hit()?;
        // Synthetic `Pass` markers carry the definition line without
        // executing: class methods have one at the front, other functions at
        // the end. Strip them before lowering so they add no trace `line`
        // event or stale current-line state.
        let body = self.body;
        let mut start = 0;
        let mut end = body.len();
        if !is_module_body_name(self.name) {
            while start < end
                && matches!(&body[start].kind, StmtKind::Pass)
                && body[start].line == self.definition_line
            {
                start += 1;
            }
            while end > start
                && matches!(&body[end - 1].kind, StmtKind::Pass)
                && body[end - 1].line == self.definition_line
            {
                end -= 1;
            }
        }
        self.lower_stmts(&body[start..end])?;
        if !self.terminated {
            self.builder.ins().jump(epilogue, &[]);
        }
        self.builder.switch_to_block(epilogue);
        self.terminated = false;
        self.emit_frame_leave();
        let result = self.builder.use_var(self.ret_var);
        self.builder.ins().return_(&[result]);

        self.builder.switch_to_block(exc_epilogue);
        self.terminated = false;
        self.emit_frame_unwind();
        let result = self.builder.ins().iconst(types::I64, YIELD_ERROR_TAG);
        self.builder.ins().return_(&[result]);
        self.terminated = true;
        Ok(())
    }

    fn finish(self) {
        let mut builder = self.builder;
        builder.seal_all_blocks();
        builder.finalize();
    }

    fn none(&mut self) -> Value {
        self.builder.ins().iconst(types::I64, NONE_TAG)
    }

    /// The generated function's exact native stack extent: its own lowered
    /// stack pointer and the caller's stack pointer at the call that entered
    /// it.
    ///
    /// With `preserve_frame_pointers` enabled (see [`build_isa`]), Cranelift
    /// puts the standard frame record at the top of the frame: the saved
    /// frame pointer at `fp` and the return address (x86_64) or link
    /// register (AArch64) at `fp + word_size`. The caller's stack pointer
    /// before that call is therefore `fp + 2 * word_size` on both ABIs, so
    /// `[sp, up)` covers exactly this frame and its call linkage. Bytes
    /// outside it belong to the Rust caller's frame and stay conservatively
    /// scanned.
    fn native_frame_extent(&mut self) -> (Value, Value) {
        let sp = self.builder.ins().get_stack_pointer(self.ptr_ty);
        let frame_pointer = self.builder.ins().get_frame_pointer(self.ptr_ty);
        let up = self
            .builder
            .ins()
            .iadd_imm(frame_pointer, 2 * i64::from(self.ptr_ty.bytes()));
        (sp, up)
    }

    fn tagged_int(&mut self, value: i64) -> Value {
        self.builder.ins().iconst(types::I64, value)
    }

    /// Encode the function kind as the runtime's `flags` word: bit0 marks an
    /// `async def`, bit1 a generator, bit2 a dynamic signature (`*args`,
    /// keyword-only or `**kwargs`) and bit3 a parameter default that only
    /// exists when the function value is created (a non-literal
    /// `default_expr`). A dynamic wrapper cannot embed such a default, so the
    /// runtime binder must bind it from the attached signature.
    fn function_flags(&mut self, id: FunctionId, function: &Function) -> Value {
        let mut flags = function_flags_bits(function);
        if !self.definitions.scoped.contains(&id) {
            flags |= hydro_runtime::abi::FUNCTION_FLAG_SELF_CONTAINED;
        }
        self.builder.ins().iconst(types::I32, i64::from(flags))
    }

    fn local_var(&self, id: LocalId) -> Result<Variable, CodegenError> {
        if id as usize >= self.locals.len() {
            let function_name = self.name;
            return Err(CodegenError::new(format!(
                "local id {id} out of range for function {function_name}"
            )));
        }
        Ok(Variable::from_u32(id))
    }

    /// Allocate a temporary Cranelift variable and its dedicated shadow-frame
    /// root. The root index is permanent for the function, so a value parked
    /// in the variable stays reachable across any runtime call, including loop
    /// backedges. Exceeding the precomputed capacity is a codegen error, never
    /// an out-of-bounds write.
    fn temp_var(&mut self) -> Result<Variable, CodegenError> {
        let var = Variable::from_u32(self.next_temp);
        self.next_temp += 1;
        let ordinal = (var.as_u32() - self.temp_var_base) as usize;
        self.temp_peak = self.temp_peak.max(ordinal + 1);
        let index = self.temp_root_base + ordinal;
        if index >= self.scratch_base {
            let function_name = self.name;
            return Err(CodegenError::new(format!(
                "function {function_name} exceeds its GC root capacity (temporary {ordinal})"
            )));
        }
        // Ids are reused by the next statement, so they are declared once.
        if ordinal >= self.declared_temps as usize {
            self.declared_temps = ordinal as u32 + 1;
            self.builder.declare_var(var, types::I64);
        }
        Ok(var)
    }

    /// Allocates a Cranelift variable that is deliberately not mirrored into
    /// the precise shadow frame. Used for untagged loop scaffolding (payload
    /// counters, stop bounds, mode flags) that never holds a heap pointer.
    fn scratch_variable(&mut self, _ty: ir::Type) -> Variable {
        let var = Variable::from_u32(self.next_temp);
        self.next_temp += 1;
        let ordinal = (var.as_u32() - self.temp_var_base) as usize;
        self.temp_peak = self.temp_peak.max(ordinal + 1);
        if ordinal >= self.declared_temps as usize {
            self.declared_temps = ordinal as u32 + 1;
            // Temporary ids are reused by later statements, so every scratch
            // variable uses the universal I64 declaration; booleans are kept
            // as 0/1 I64 words and materialised as I8 only for branches.
            self.builder.declare_var(var, types::I64);
        }
        var
    }

    /// Map a Cranelift variable to its shadow-frame slot, if it carries a
    /// tagged value. Control variables (`safepoint_counter`, `handler_base`,
    /// the frame token and cleanup actions) have no root slot.
    fn root_index(&self, var: Variable) -> Option<usize> {
        let index = var.as_u32() as usize;
        if index <= self.locals.len() {
            // Locals occupy `0..len`; the return value uses `locals.len()`.
            return Some(index);
        }
        if (self.temp_var_base..self.next_temp).contains(&var.as_u32()) {
            return Some(self.temp_root_base + (var.as_u32() - self.temp_var_base) as usize);
        }
        None
    }

    /// Define a tagged variable and mirror the value into its shadow slot.
    ///
    /// Inside a fast loop, function-local slots are deferred: the value stays
    /// in the Cranelift variable and is published to the shadow frame before
    /// the next runtime call/safepoint (or at loop exit). Temporaries keep the
    /// eager path.
    fn define_var(&mut self, var: Variable, value: Value) -> Result<(), CodegenError> {
        let index = var.as_u32() as usize;
        if index < self.locals.len() {
            self.assigned_locals.insert(index as LocalId);
        }
        self.builder.def_var(var, value);
        if let Some(index) = self.root_index(var) {
            if index >= self.temp_root_base {
                self.ensure_frame_wide();
            }
            let is_local = (var.as_u32() as usize) < self.locals.len();
            if is_local {
                if let Some(state) = self.fast_loop.as_mut() {
                    if state.dirty_seen.insert(index) {
                        state.dirty_locals.push((index, var));
                    }
                    return Ok(());
                }
            }
            self.write_root(index, value)?;
        }
        Ok(())
    }

    /// Defines a tagged variable whose shadow slot is already initialised to
    /// `None` by the prologue prefill. Used only by the prologue for fresh
    /// locals and the return slot, where writing `None` again is redundant;
    /// later definitions still mirror through [`Self::define_var`].
    fn define_var_zeroed(&mut self, var: Variable, value: Value) -> Result<(), CodegenError> {
        let index = var.as_u32() as usize;
        if index < self.locals.len() {
            self.assigned_locals.insert(index as LocalId);
        }
        self.builder.def_var(var, value);
        Ok(())
    }

    /// Publishes every deferred fast-loop local and pending scratch operand
    /// into the precise shadow frame before a call that may collect.
    fn fast_flush_roots(&mut self) -> Result<(), CodegenError> {
        if self.terminated {
            return Ok(());
        }
        let (locals, pending) = match self.fast_loop.as_ref() {
            Some(state) => (state.dirty_locals.clone(), state.pending_scratch.clone()),
            None => return Ok(()),
        };
        let mut writes = Vec::with_capacity(locals.len() + pending.len());
        for (index, var) in locals {
            let value = self.builder.use_var(var);
            writes.push((index, value));
        }
        writes.extend(pending);
        for (index, value) in writes {
            self.write_root(index, value)?;
        }
        Ok(())
    }

    /// Clears scratch slots written by the last fast-loop runtime call.
    fn fast_clear_pending_roots(&mut self) -> Result<(), CodegenError> {
        if self.terminated {
            return Ok(());
        }
        let indices: Vec<usize> = match self.fast_loop.as_ref() {
            Some(state) => state
                .pending_scratch
                .iter()
                .map(|(index, _)| *index)
                .collect(),
            None => return Ok(()),
        };
        if indices.is_empty() {
            return Ok(());
        }
        let none = self.none();
        for index in indices {
            self.write_root(index, none)?;
        }
        Ok(())
    }

    /// Initialise every shadow-frame slot to tagged `None` before parameter
    /// publication and frame registration. The fused frame-entry helper no
    /// longer zero-fills the slot array, so generated code owns this store.
    fn prefill_root_slots(&mut self) -> Result<(), CodegenError> {
        let none = self.none();
        for index in 0..self.root_capacity {
            let offset = index
                .checked_mul(8)
                .and_then(|offset| i32::try_from(offset).ok())
                .ok_or_else(|| {
                    CodegenError::new(format!(
                        "function {}: GC root slot {index} offset out of range",
                        self.name
                    ))
                })?;
            self.builder.ins().stack_store(none, self.root_slot, offset);
        }
        Ok(())
    }

    /// Store one tagged value into a shadow-frame slot.
    fn write_root(&mut self, index: usize, value: Value) -> Result<(), CodegenError> {
        if index >= self.root_capacity {
            let function_name = self.name;
            return Err(CodegenError::new(format!(
                "function {function_name} writes GC root slot {index} beyond capacity {}",
                self.root_capacity
            )));
        }
        let offset = i32::try_from(index * 8).map_err(|_| {
            CodegenError::new(format!(
                "function {}: GC root slot {index} offset out of range",
                self.name
            ))
        })?;
        let base = self
            .root_base
            .ok_or_else(|| CodegenError::new("internal error: root slot base not initialised"))?;
        self.builder
            .ins()
            .store(MemFlags::new(), value, base, offset);
        Ok(())
    }

    /// No-op kept for the call sites that used to widen the scanned prefix.
    ///
    /// The runtime zero-fills the whole shadow frame with `None` when it is
    /// pushed, and dead temporary/scratch slots are cleared to `None` when
    /// they are released, so scanning the frame's full capacity is always
    /// sound. Keeping the published prefix fixed at capacity removes two
    /// runtime calls per statement (a narrowing at the statement end and a
    /// widening on the next temporary write) from hot loops.
    fn ensure_frame_wide(&mut self) {}

    /// Clear the temporaries `stmt` reserved.
    ///
    /// `temp_snapshot`/`scratch_snapshot` are the watermarks taken at
    /// statement entry: temporaries below them belong to enclosing statements
    /// (a `try`'s cleanup slots, a comprehension's iterator) and stay live.
    /// Dead slots are overwritten with `None`; the published scanned prefix
    /// stays at the frame capacity (see [`Self::ensure_frame_wide`]), so no
    /// runtime call is needed here.
    fn release_statement_temps(
        &mut self,
        temp_snapshot: u32,
        _scratch_snapshot: usize,
    ) -> Result<(), CodegenError> {
        let start = (temp_snapshot - self.temp_var_base) as usize;
        let end = (self.next_temp - self.temp_var_base) as usize;
        if start >= end {
            return Ok(());
        }
        self.next_temp = temp_snapshot;
        let none = self.none();
        for ordinal in start..end {
            self.write_root(self.temp_root_base + ordinal, none)?;
        }
        Ok(())
    }

    /// Overwrite an argument/literal stack array with tagged `None`.
    ///
    /// The array is only a scope range for the duration of the call; once the
    /// scope is popped its words are ordinary native stack memory and the
    /// conservative scan would keep otherwise dead copies of the arguments
    /// alive. Sizes are known at compile time, so this costs only stores.
    fn clear_stack_array(&mut self, slot: StackSlot, count: usize) -> Result<(), CodegenError> {
        if count == 0 {
            return Ok(());
        }
        let none = self.none();
        for index in 0..count {
            let offset = i32::try_from(index * 8)
                .map_err(|_| CodegenError::new("argument GC slot offset out of range"))?;
            self.builder.ins().stack_store(none, slot, offset);
        }
        Ok(())
    }

    /// Current top of the scratch-root stack (an absolute shadow index).
    fn scratch_mark(&self) -> usize {
        self.scratch_base + self.scratch_next
    }

    /// Pointer to `count` contiguous tagged values parked in the precise root
    /// frame starting at absolute slot `base`. The runtime scans the whole
    /// frame, so the region needs no `gc_scope_push`/`gc_scope_pop`. A valid
    /// non-null pointer is still returned for empty buffers (the ABI treats
    /// argv/kw_argv as pointers even when the count is zero).
    fn scratch_array_ptr(&mut self, base: usize, count: usize) -> Result<Value, CodegenError> {
        if count == 0 {
            return Ok(self
                .builder
                .ins()
                .stack_addr(self.ptr_ty, self.root_slot, 0));
        }
        let end = base.checked_add(count).ok_or_else(|| {
            CodegenError::new(format!("function {}: scratch range overflow", self.name))
        })?;
        if base < self.scratch_base || end > self.root_capacity {
            return Err(CodegenError::new(format!(
                "internal error: scratch range {base}..{end} out of bounds in function {}",
                self.name
            )));
        }
        let offset = i32::try_from(base * 8).map_err(|_| {
            CodegenError::new(format!(
                "function {}: scratch range offset out of range",
                self.name
            ))
        })?;
        Ok(self
            .builder
            .ins()
            .stack_addr(self.ptr_ty, self.root_slot, offset))
    }

    /// Reserve `count` contiguous scratch roots and return the first absolute
    /// shadow index. Returns an error when the statically reserved capacity is
    /// exhausted instead of writing past the frame.
    fn scratch_reserve(&mut self, count: usize) -> Result<usize, CodegenError> {
        let end = self.scratch_next.checked_add(count).ok_or_else(|| {
            CodegenError::new(format!("function {}: GC root scratch overflow", self.name))
        })?;
        if end > self.scratch_budget {
            let function_name = self.name;
            return Err(CodegenError::new(format!(
                "function {function_name} exceeds its GC root scratch capacity \
                 ({} slots needed, {} reserved)",
                end, self.scratch_budget
            )));
        }
        let base = self.scratch_base + self.scratch_next;
        self.scratch_next = end;
        self.scratch_peak = self.scratch_peak.max(end);
        Ok(base)
    }

    /// Root one value on the scratch stack and return its absolute slot.
    fn scratch_push(&mut self, value: Value) -> Result<usize, CodegenError> {
        let index = self.scratch_reserve(1)?;
        self.ensure_frame_wide();
        if let Some(state) = self.fast_loop.as_mut() {
            state.pending_scratch.push((index, value));
            return Ok(index);
        }
        self.write_root(index, value)?;
        Ok(index)
    }

    /// Release scratch roots reserved at `mark`, clearing them to `None` so a
    /// dead operand cannot retain a heap object.
    fn scratch_release(&mut self, mark: usize) -> Result<(), CodegenError> {
        if mark < self.scratch_base || mark > self.scratch_base + self.scratch_next {
            return Err(CodegenError::new(format!(
                "internal error: unbalanced GC scratch release in function {}",
                self.name
            )));
        }
        if let Some(state) = self.fast_loop.as_mut() {
            state.pending_scratch.retain(|(index, _)| *index < mark);
            self.scratch_next = mark - self.scratch_base;
            return Ok(());
        }
        if !self.terminated {
            let none = self.none();
            for index in mark..self.scratch_base + self.scratch_next {
                self.write_root(index, none)?;
            }
        }
        self.scratch_next = mark - self.scratch_base;
        Ok(())
    }

    /// Register an already-initialised tagged stack array as a GC scope for
    /// exactly one runtime call. The returned token must be passed to
    /// [`Self::close_scope`] immediately after the call and before
    /// `emit_exc_check`, so the scope cannot leak on the exceptional path.
    ///
    /// Arrays whose elements are still being evaluated are rooted through the
    /// scratch region instead: that region is a permanent part of the frame
    /// and needs no dynamic unwinding.
    fn open_scope(&mut self, base: Value, count: usize) -> Result<Value, CodegenError> {
        let count_value = self.builder.ins().iconst(self.ptr_ty, count as i64);
        // Registering a root range is pure GC bookkeeping: it neither raises
        // nor observes the line table.
        self.call_rt_nosync(self.runtime.gc_scope_push, &[base, count_value])
    }

    /// Unregister a scope created by [`Self::open_scope`].
    fn close_scope(&mut self, token: Value) {
        if self.terminated {
            return;
        }
        self.call_void(self.runtime.gc_scope_pop, &[token]);
    }

    #[allow(clippy::explicit_auto_deref, clippy::needless_borrow)]
    fn func_ref(&mut self, id: FuncId) -> FuncRef {
        if let Some(reference) = self.func_refs.get(&id) {
            return *reference;
        }
        let reference = self
            .module
            .declare_func_in_func(id, &mut *self.builder.func);
        self.func_refs.insert(id, reference);
        reference
    }

    /// Publishes the deferred fast-loop roots before a direct call into
    /// generated code. The callee can allocate and start a collection exactly
    /// like a runtime helper, so a local that only lives in a Cranelift
    /// variable (a boxed float assigned in the loop body, say) must already be
    /// in the precise shadow frame. Returns whether a flush happened, to be
    /// passed to [`Self::fast_call_leave`].
    fn fast_call_enter(&mut self) -> Result<bool, CodegenError> {
        let fast = self.fast_loop.is_some() && !self.fast_in_call;
        if fast {
            self.fast_in_call = true;
            self.fast_flush_roots()?;
        }
        Ok(fast)
    }

    /// Counterpart of [`Self::fast_call_enter`]: clears the scratch slots the
    /// flush wrote.
    fn fast_call_leave(&mut self, fast: bool) -> Result<(), CodegenError> {
        if fast {
            self.fast_clear_pending_roots()?;
            self.fast_in_call = false;
        }
        Ok(())
    }

    fn call_rt(&mut self, id: FuncId, args: &[Value]) -> Result<Value, CodegenError> {
        self.call_runtime(id, args, true)
    }

    /// Runtime call for pure non-raising GC/frame support helpers that must
    /// not publish or observe the current source line.
    fn call_rt_nosync(&mut self, id: FuncId, args: &[Value]) -> Result<Value, CodegenError> {
        self.call_runtime(id, args, false)
    }

    fn call_runtime(
        &mut self,
        id: FuncId,
        args: &[Value],
        sync_line: bool,
    ) -> Result<Value, CodegenError> {
        let fast = self.fast_loop.is_some() && !self.fast_in_call;
        if fast {
            self.fast_in_call = true;
            self.fast_flush_roots()?;
        }
        if sync_line {
            // Publish the current statement line before any runtime helper that
            // may raise or expose `f_lineno`. Fast paths emit no calls at all,
            // so this cost is confined to real runtime entry points and slow
            // paths.
            self.sync_line()?;
        }
        let reference = self.func_ref(id);
        let inst = self.builder.ins().call(reference, args);
        let result = self
            .builder
            .inst_results(inst)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: runtime call returned no value"));
        if fast {
            self.fast_clear_pending_roots()?;
            self.fast_in_call = false;
        }
        result
    }

    /// Emits a direct call to a read-only runtime query.
    ///
    /// Use only when the preceding operation already published the current
    /// statement line and the query cannot allocate, run user code, or raise.
    /// Such a query does not need to repeat the line cache check and must not
    /// touch the fast-loop dirty-local/pending-scratch roots or `fast_in_call`:
    /// skipping them leaves the line cache, root state and fast-loop call
    /// state exactly as the preceding operation left them.
    fn call_rt_query(&mut self, id: FuncId, args: &[Value]) -> Result<Value, CodegenError> {
        let reference = self.func_ref(id);
        let inst = self.builder.ins().call(reference, args);
        self.builder
            .inst_results(inst)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: runtime query returned no value"))
    }

    fn call_void(&mut self, id: FuncId, args: &[Value]) {
        let fast = self.fast_loop.is_some() && !self.fast_in_call;
        if fast {
            self.fast_in_call = true;
            if self.fast_flush_roots().is_err() {
                self.fast_in_call = false;
                return;
            }
        }
        let reference = self.func_ref(id);
        self.builder.ins().call(reference, args);
        if fast {
            let _ = self.fast_clear_pending_roots();
            self.fast_in_call = false;
        }
    }

    /// Materialises the address of an imported data symbol inside the current
    /// function (cached per symbol so repeated loads share one GlobalValue).
    fn data_addr(&mut self, id: DataId) -> Value {
        let gv = if let Some(existing) = self.data_values.get(&id) {
            *existing
        } else {
            let gv = self
                .module
                .declare_data_in_func(id, &mut *self.builder.func);
            self.data_values.insert(id, gv);
            gv
        };
        self.builder.ins().symbol_value(self.ptr_ty, gv)
    }

    /// Materialises a read-only byte constant and returns `(pointer, length)`
    /// in pointer-width values. The blob lives in module data for the whole
    /// program, so every execution sees the same address and pays no stores.
    fn static_bytes(&mut self, bytes: &[u8]) -> Result<(Value, Value), CodegenError> {
        let (id, len) = self.static_data.intern(&mut *self.module, bytes)?;
        let ptr = self.data_addr(id);
        let len = self.builder.ins().iconst(self.ptr_ty, len as i64);
        Ok((ptr, len))
    }

    /// Condition: `value` carries the heap tag (`0b010`).
    fn is_heap_value(&mut self, value: Value) -> Value {
        let tag = self.builder.ins().band_imm(value, TAG_MASK);
        self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_HEAP)
    }

    /// Loads a pointer-sized word from `base + offset`.
    fn load_word(&mut self, base: Value, offset: i32) -> Value {
        self.builder
            .ins()
            .load(types::I64, MemFlags::new(), base, offset)
    }

    /// Loads a 32-bit kind word from `base + offset`.
    fn load_kind(&mut self, base: Value, offset: i32) -> Value {
        self.builder
            .ins()
            .load(types::I32, MemFlags::new(), base, offset)
    }

    /// Loads an unsigned byte from `base + offset`, widened to I64.
    fn load_byte_u64(&mut self, base: Value, offset: i32) -> Value {
        let byte = self
            .builder
            .ins()
            .load(types::I8, MemFlags::new(), base, offset);
        self.builder.ins().uextend(types::I64, byte)
    }

    /// Branches to `slow` unless the decoded tagged-int index is in bounds,
    /// normalising negative immediate indices like Python (`index + len`).
    ///
    /// The non-negative path keeps the same three-instruction guard as before;
    /// only a negative or out-of-range index enters the extra block. `valid`
    /// receives the normalised position as a block parameter, so callers use
    /// the returned value inside `valid` exactly as before.
    fn guard_index_bounds(
        &mut self,
        index: Value,
        len: Value,
        slow: Block,
        valid: Block,
    ) -> Result<Value, CodegenError> {
        let raw = self.builder.ins().sshr_imm(index, INT_TAG_SHIFT);
        let position = self.builder.append_block_param(valid, types::I64);
        let in_bounds = self.builder.ins().icmp(IntCC::UnsignedLessThan, raw, len);
        let negative_block = self.builder.create_block();
        self.builder.ins().brif(
            in_bounds,
            valid,
            &[ir::BlockArg::from(raw)],
            negative_block,
            &[],
        );

        self.switch_to(negative_block);
        // Normalise a negative immediate index the way Python list/str
        // indexing does (`index + len`); a still-negative result is a huge
        // unsigned value and fails the bounds check into the slow path. A
        // non-negative out-of-range raw index also lands here and is rejected
        // by the sign guard. Negative immediate payloads are at least -2^60
        // and lengths are non-negative, so the adjustment cannot overflow.
        let negative = self.builder.ins().icmp_imm(IntCC::SignedLessThan, raw, 0);
        let adjusted = self.builder.ins().iadd(raw, len);
        let negative_in_bounds = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, adjusted, len);
        let ok = self.builder.ins().band(negative, negative_in_bounds);
        self.builder
            .ins()
            .brif(ok, valid, &[ir::BlockArg::from(adjusted)], slow, &[]);
        Ok(position)
    }

    fn fast_view_for(&self, id: LocalId) -> Option<FastView> {
        self.fast_loop
            .as_ref()
            .and_then(|state| state.views.get(&id).copied())
    }

    /// Emits the loop-preheader guard/cache for a loop-invariant local used as
    /// a subscript receiver. The resulting `FastView` has `list_ok`/`str_ok`
    /// flags derived from the object's immutable kind and string ASCII flag;
    /// strings additionally cache the immutable data pointer/length.
    fn emit_loop_view(&mut self, id: LocalId) -> Result<FastView, CodegenError> {
        let local = self.local_var(id)?;
        let value = self.builder.use_var(local);
        let obj_ptr = self.scratch_variable(types::I64);
        let list_ok = self.scratch_variable(types::I8);
        let str_ok = self.scratch_variable(types::I8);
        let str_ptr = self.scratch_variable(types::I64);
        let str_len = self.scratch_variable(types::I64);
        let zero64 = self.builder.ins().iconst(types::I64, 0);
        self.builder.def_var(obj_ptr, zero64);
        self.builder.def_var(str_ptr, zero64);
        self.builder.def_var(str_len, zero64);
        self.builder.def_var(list_ok, zero64);
        self.builder.def_var(str_ok, zero64);

        let heap = self.is_heap_value(value);
        let check = self.builder.create_block();
        let after = self.builder.create_block();
        self.builder.ins().brif(heap, check, &[], after, &[]);
        self.switch_to(check);
        let ptr = self.builder.ins().band_imm(value, !TAG_MASK);
        self.builder.def_var(obj_ptr, ptr);
        let kind = self.load_kind(ptr, OBJ_KIND_OFFSET);
        let is_list = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_LIST));
        let is_list = self.builder.ins().uextend(types::I64, is_list);
        self.builder.def_var(list_ok, is_list);
        let is_str = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_STR));
        let flags = self.load_byte_u64(ptr, OBJ_FAST_FLAGS_OFFSET);
        let ascii = self.builder.ins().band_imm(flags, FAST_FLAG_ASCII);
        let is_ascii = self.builder.ins().icmp_imm(IntCC::NotEqual, ascii, 0);
        let str_ok_value = self.builder.ins().band(is_str, is_ascii);
        let str_ok_value = self.builder.ins().uextend(types::I64, str_ok_value);
        self.builder.def_var(str_ok, str_ok_value);
        let raw_ptr = self.load_word(ptr, OBJ_FAST_PTR_OFFSET);
        let raw_len = self.load_word(ptr, OBJ_FAST_LEN_OFFSET);
        self.builder.def_var(str_ptr, raw_ptr);
        self.builder.def_var(str_len, raw_len);
        self.jump(after);
        self.switch_to(after);
        Ok(FastView {
            obj_ptr,
            list_ok,
            str_ok,
            str_ptr,
            str_len,
        })
    }

    /// Subscript lowering for a hoisted loop-invariant receiver view. The
    /// dynamic kind/tag checks are replaced by the preheader flags; list
    /// data pointer/length still come from the refreshed header so mutations
    /// inside the loop are respected.
    fn lower_subscript_view(
        &mut self,
        view: FastView,
        object: Value,
        index: Value,
        object_ty: Type,
    ) -> Result<Value, CodegenError> {
        let try_list = matches!(object_ty, Type::List | Type::Any);
        let try_str = matches!(object_ty, Type::Str | Type::Any);
        let slow_id = match object_ty {
            Type::List | Type::Any => self.runtime.list_get,
            Type::Str => self.runtime.str_index,
            _ => self.runtime.subscript,
        };
        if !try_list && !try_str {
            // The receiver's static type is neither list nor str (a dict
            // class namespace, for example): the hoisted view cannot take a
            // fast path, so call the runtime directly instead of branching to
            // blocks that would have no fast lowering.
            let result = self.call_rt(slow_id, &[object, index])?;
            self.emit_exc_check()?;
            return Ok(result);
        }
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        let slow = self.builder.create_block();
        let list_fast = self.builder.create_block();
        let str_check = self.builder.create_block();
        let str_fast = self.builder.create_block();

        let idx_tag = self.builder.ins().band_imm(index, TAG_MASK);
        let idx_ok = self.builder.ins().icmp_imm(IntCC::Equal, idx_tag, TAG_INT);
        if try_list && !try_str {
            let ok = self.builder.use_var(view.list_ok);
            let ok = self.builder.ins().icmp_imm(IntCC::NotEqual, ok, 0);
            let guard = self.builder.ins().band(idx_ok, ok);
            self.builder.ins().brif(guard, list_fast, &[], slow, &[]);
        } else if try_str && !try_list {
            let ok = self.builder.use_var(view.str_ok);
            let ok = self.builder.ins().icmp_imm(IntCC::NotEqual, ok, 0);
            let guard = self.builder.ins().band(idx_ok, ok);
            self.builder.ins().brif(guard, str_fast, &[], slow, &[]);
        } else {
            let list_ok = self.builder.use_var(view.list_ok);
            let list_ok = self.builder.ins().icmp_imm(IntCC::NotEqual, list_ok, 0);
            let list_guard = self.builder.ins().band(idx_ok, list_ok);
            self.builder
                .ins()
                .brif(list_guard, list_fast, &[], str_check, &[]);
            self.switch_to(str_check);
            let str_ok = self.builder.use_var(view.str_ok);
            let str_ok = self.builder.ins().icmp_imm(IntCC::NotEqual, str_ok, 0);
            let str_guard = self.builder.ins().band(idx_ok, str_ok);
            self.builder.ins().brif(str_guard, str_fast, &[], slow, &[]);
        }

        if try_list {
            let load_block = self.builder.create_block();
            self.switch_to(list_fast);
            let obj_ptr = self.builder.use_var(view.obj_ptr);
            let ptr = self.load_word(obj_ptr, OBJ_FAST_PTR_OFFSET);
            let len = self.load_word(obj_ptr, OBJ_FAST_LEN_OFFSET);
            let position = self.guard_index_bounds(index, len, slow, load_block)?;
            self.switch_to(load_block);
            let offset = self.builder.ins().ishl_imm(position, 3);
            let addr = self.builder.ins().iadd(ptr, offset);
            let element = self.load_word(addr, 0);
            self.builder
                .ins()
                .jump(join, &[ir::BlockArg::from(element)]);
            self.terminated = true;
        }
        if try_str {
            let char_load = self.builder.create_block();
            let char_cached = self.builder.create_block();
            self.switch_to(str_fast);
            let ptr = self.builder.use_var(view.str_ptr);
            let len = self.builder.use_var(view.str_len);
            let position = self.guard_index_bounds(index, len, slow, char_load)?;
            self.switch_to(char_load);
            let byte_addr = self.builder.ins().iadd(ptr, position);
            let code = self.load_byte_u64(byte_addr, 0);
            let cache_addr = self.builder.use_var(self.char_cache_var);
            let slot_offset = self.builder.ins().ishl_imm(code, 3);
            let slot_addr = self.builder.ins().iadd(cache_addr, slot_offset);
            let cached = self.load_word(slot_addr, 0);
            let hit = self.builder.ins().icmp_imm(IntCC::NotEqual, cached, 0);
            self.builder.ins().brif(hit, char_cached, &[], slow, &[]);
            self.switch_to(char_cached);
            self.builder.ins().jump(join, &[ir::BlockArg::from(cached)]);
            self.terminated = true;
        }

        self.switch_to(slow);
        let result = self.call_rt(slow_id, &[object, index])?;
        self.emit_exc_check()?;
        if !self.terminated {
            self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
            self.terminated = true;
        }
        self.switch_to(join);
        self.block_param(join)
    }

    /// Lowers `object[index]` with inline fast paths for exact `list` and
    /// ASCII `str` receivers, falling back to the runtime for everything else
    /// (negative/out-of-range errors, subclasses, big/int-like indexes,
    /// non-ASCII strings, non-sequence receivers).
    fn lower_subscript_fast(
        &mut self,
        object: Value,
        index: Value,
        object_ty: Type,
        view: Option<FastView>,
    ) -> Result<Value, CodegenError> {
        if matches!(object_ty, Type::Tuple) {
            let result = self.call_rt(self.runtime.tuple_get, &[object, index])?;
            self.emit_exc_check()?;
            return Ok(result);
        }
        if let Some(view) = view {
            return self.lower_subscript_view(view, object, index, object_ty);
        }
        let try_list = matches!(object_ty, Type::List | Type::Any);
        let try_str = matches!(object_ty, Type::Str | Type::Any);
        let try_tuple = matches!(object_ty, Type::Any);
        let slow_id = match object_ty {
            Type::List | Type::Any => self.runtime.list_get,
            Type::Str => self.runtime.str_index,
            _ => self.runtime.subscript,
        };
        if !try_list && !try_str {
            // No useful fast path for this static receiver kind.
            let result = self.call_rt(slow_id, &[object, index])?;
            self.emit_exc_check()?;
            return Ok(result);
        }
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        let slow = self.builder.create_block();

        // Common guard: heap receiver and tagged-int index. Heap pointers are
        // masked only after the heap-tag branch, so a non-pointer value is
        // never dereferenced.
        let heap_ok = self.is_heap_value(object);
        let idx_tag = self.builder.ins().band_imm(index, TAG_MASK);
        let idx_ok = self.builder.ins().icmp_imm(IntCC::Equal, idx_tag, TAG_INT);
        let guard = self.builder.ins().band(heap_ok, idx_ok);
        let dispatch = self.builder.create_block();
        self.builder.ins().brif(guard, dispatch, &[], slow, &[]);

        // Prepare the fast blocks.
        let list_fast = if try_list {
            Some(self.builder.create_block())
        } else {
            None
        };
        let str_blocks =
            try_str.then(|| (self.builder.create_block(), self.builder.create_block()));
        let tuple_blocks =
            try_tuple.then(|| (self.builder.create_block(), self.builder.create_block()));

        self.switch_to(dispatch);
        let object_ptr = self.builder.ins().band_imm(object, !TAG_MASK);
        let kind = self.load_kind(object_ptr, OBJ_KIND_OFFSET);
        let after_list = if let Some((tuple_check, _)) = tuple_blocks {
            tuple_check
        } else if let Some((str_check, _)) = str_blocks {
            str_check
        } else {
            slow
        };
        if let Some(list_fast) = list_fast {
            let is_list = self
                .builder
                .ins()
                .icmp_imm(IntCC::Equal, kind, i64::from(KIND_LIST));
            self.builder
                .ins()
                .brif(is_list, list_fast, &[], after_list, &[]);
        } else {
            self.jump(after_list);
        }
        if let Some((tuple_check, tuple_fast)) = tuple_blocks {
            self.switch_to(tuple_check);
            let is_tuple = self
                .builder
                .ins()
                .icmp_imm(IntCC::Equal, kind, i64::from(KIND_TUPLE));
            let next = if let Some((str_check, _)) = str_blocks {
                str_check
            } else {
                slow
            };
            self.builder
                .ins()
                .brif(is_tuple, tuple_fast, &[], next, &[]);
        }

        if let Some(list_fast) = list_fast {
            let list_load = self.builder.create_block();
            self.switch_to(list_fast);
            let ptr = self.load_word(object_ptr, OBJ_FAST_PTR_OFFSET);
            let len = self.load_word(object_ptr, OBJ_FAST_LEN_OFFSET);
            let position = self.guard_index_bounds(index, len, slow, list_load)?;
            self.switch_to(list_load);
            let offset = self.builder.ins().ishl_imm(position, 3);
            let addr = self.builder.ins().iadd(ptr, offset);
            let element = self.load_word(addr, 0);
            self.builder
                .ins()
                .jump(join, &[ir::BlockArg::from(element)]);
            self.terminated = true;
        }

        if let Some((str_check, str_fast)) = str_blocks {
            self.switch_to(str_check);
            let is_str = self
                .builder
                .ins()
                .icmp_imm(IntCC::Equal, kind, i64::from(KIND_STR));
            let ascii_check = self.builder.create_block();
            self.builder.ins().brif(is_str, ascii_check, &[], slow, &[]);
            self.switch_to(ascii_check);
            let flags = self.load_byte_u64(object_ptr, OBJ_FAST_FLAGS_OFFSET);
            let ascii = self.builder.ins().band_imm(flags, FAST_FLAG_ASCII);
            let is_ascii = self.builder.ins().icmp_imm(IntCC::NotEqual, ascii, 0);
            self.builder.ins().brif(is_ascii, str_fast, &[], slow, &[]);

            let char_load = self.builder.create_block();
            let char_cached = self.builder.create_block();
            self.switch_to(str_fast);
            let ptr = self.load_word(object_ptr, OBJ_FAST_PTR_OFFSET);
            let len = self.load_word(object_ptr, OBJ_FAST_LEN_OFFSET);
            let position = self.guard_index_bounds(index, len, slow, char_load)?;
            self.switch_to(char_load);
            let byte_addr = self.builder.ins().iadd(ptr, position);
            let code = self.load_byte_u64(byte_addr, 0);
            let cache_addr = self.builder.use_var(self.char_cache_var);
            let slot_offset = self.builder.ins().ishl_imm(code, 3);
            let slot_addr = self.builder.ins().iadd(cache_addr, slot_offset);
            let cached = self.load_word(slot_addr, 0);
            let hit = self.builder.ins().icmp_imm(IntCC::NotEqual, cached, 0);
            self.builder.ins().brif(hit, char_cached, &[], slow, &[]);
            self.switch_to(char_cached);
            self.builder.ins().jump(join, &[ir::BlockArg::from(cached)]);
            self.terminated = true;
        }

        if let Some((_, tuple_fast)) = tuple_blocks {
            self.switch_to(tuple_fast);
            let result = self.call_rt(self.runtime.tuple_get, &[object, index])?;
            self.emit_exc_check()?;
            if !self.terminated {
                self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
                self.terminated = true;
            }
        }

        // Slow path: exact runtime semantics, including exception checks.
        self.switch_to(slow);
        let result = self.call_rt(slow_id, &[object, index])?;
        self.emit_exc_check()?;
        if !self.terminated {
            self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
            self.terminated = true;
        }

        self.switch_to(join);
        self.block_param(join)
    }

    fn block_param(&mut self, block: Block) -> Result<Value, CodegenError> {
        self.builder
            .block_params(block)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: join block has no parameter"))
    }

    /// List-store fast path using a hoisted loop view for the receiver.
    fn lower_subscript_set_view(
        &mut self,
        view: FastView,
        object: Value,
        index: Value,
        value: Value,
    ) -> Result<(), CodegenError> {
        // `hydro_list_set` is an exact specialization of the generic subscript
        // store: non-list receivers, non-int keys and out-of-range indexes fall
        // back to `hydro_subscript_set`, and real list stores still publish the
        // GC barrier and graph lock. It is safe even for a string view.
        let slow_id = self.runtime.list_set;
        let join = self.builder.create_block();
        let slow = self.builder.create_block();
        let fast = self.builder.create_block();
        let store_block = self.builder.create_block();
        let value_tag = self.builder.ins().band_imm(value, TAG_MASK);
        let value_immediate = self
            .builder
            .ins()
            .icmp_imm(IntCC::NotEqual, value_tag, TAG_HEAP);
        let immediate = self.builder.create_block();
        self.builder
            .ins()
            .brif(value_immediate, immediate, &[], slow, &[]);

        self.switch_to(immediate);
        let idx_tag = self.builder.ins().band_imm(index, TAG_MASK);
        let idx_ok = self.builder.ins().icmp_imm(IntCC::Equal, idx_tag, TAG_INT);
        let list_ok = self.builder.use_var(view.list_ok);
        let list_ok = self.builder.ins().icmp_imm(IntCC::NotEqual, list_ok, 0);
        let guard = self.builder.ins().band(idx_ok, list_ok);
        self.builder.ins().brif(guard, fast, &[], slow, &[]);

        self.switch_to(fast);
        let obj_ptr = self.builder.use_var(view.obj_ptr);
        let ptr = self.load_word(obj_ptr, OBJ_FAST_PTR_OFFSET);
        let len = self.load_word(obj_ptr, OBJ_FAST_LEN_OFFSET);
        let position = self.guard_index_bounds(index, len, slow, store_block)?;
        self.switch_to(store_block);
        let offset = self.builder.ins().ishl_imm(position, 3);
        let addr = self.builder.ins().iadd(ptr, offset);
        self.builder.ins().store(MemFlags::new(), value, addr, 0);
        self.jump(join);

        self.switch_to(slow);
        let result = self.call_rt(slow_id, &[object, index, value])?;
        if slow_id == self.runtime.list_set {
            self.emit_error_sentinel_check(result)?;
        } else {
            self.emit_exc_check()?;
        }
        if !self.terminated {
            self.jump(join);
        }
        self.switch_to(join);
        Ok(())
    }

    /// Lowers `object[index] = value` with an inline fast path for exact
    /// `list` receivers and immediate stored values. Heap values and every
    /// other receiver use the runtime (which publishes the GC insertion
    /// barrier and the graph lock in shared-heap mode); out-of-range indexes
    /// and non-integer indexes always take the runtime path for exact errors.
    /// Receivers that can be lists take the `hydro_list_set` slow path, whose
    /// list specialization falls back to the generic store for everything else.
    fn lower_subscript_set_fast(
        &mut self,
        object: Value,
        index: Value,
        value: Value,
        typed_list: bool,
        list_possible: bool,
        view: Option<FastView>,
    ) -> Result<(), CodegenError> {
        if let Some(view) = view {
            return self.lower_subscript_set_view(view, object, index, value);
        }
        let slow_id = if typed_list || list_possible {
            self.runtime.list_set
        } else {
            self.runtime.subscript_set
        };
        let join = self.builder.create_block();
        let slow = self.builder.create_block();
        let dispatch = self.builder.create_block();
        let fast = self.builder.create_block();
        let store_block = self.builder.create_block();

        let value_tag = self.builder.ins().band_imm(value, TAG_MASK);
        // Immediate values need no GC insertion barrier; heap values take the
        // runtime path where the graph lock and barrier are published.
        let value_immediate = self
            .builder
            .ins()
            .icmp_imm(IntCC::NotEqual, value_tag, TAG_HEAP);
        let immediate = self.builder.create_block();
        self.builder
            .ins()
            .brif(value_immediate, immediate, &[], slow, &[]);

        self.switch_to(immediate);
        let heap_ok = self.is_heap_value(object);
        let idx_tag = self.builder.ins().band_imm(index, TAG_MASK);
        let idx_ok = self.builder.ins().icmp_imm(IntCC::Equal, idx_tag, TAG_INT);
        let guard = self.builder.ins().band(heap_ok, idx_ok);
        self.builder.ins().brif(guard, dispatch, &[], slow, &[]);

        self.switch_to(dispatch);
        let object_ptr = self.builder.ins().band_imm(object, !TAG_MASK);
        let kind = self.load_kind(object_ptr, OBJ_KIND_OFFSET);
        let is_list = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_LIST));
        self.builder.ins().brif(is_list, fast, &[], slow, &[]);

        self.switch_to(fast);
        let ptr = self.load_word(object_ptr, OBJ_FAST_PTR_OFFSET);
        let len = self.load_word(object_ptr, OBJ_FAST_LEN_OFFSET);
        let position = self.guard_index_bounds(index, len, slow, store_block)?;
        self.switch_to(store_block);
        let offset = self.builder.ins().ishl_imm(position, 3);
        let addr = self.builder.ins().iadd(ptr, offset);
        self.builder.ins().store(MemFlags::new(), value, addr, 0);
        self.jump(join);

        self.switch_to(slow);
        let result = self.call_rt(slow_id, &[object, index, value])?;
        if slow_id == self.runtime.list_set {
            self.emit_error_sentinel_check(result)?;
        } else {
            self.emit_exc_check()?;
        }
        if !self.terminated {
            self.jump(join);
        }
        self.switch_to(join);
        Ok(())
    }

    /// Emit a cooperative GC safepoint poll.
    ///
    /// This is a no-op when the current block is already terminated (the
    /// builder would otherwise reject instructions after a terminator). The
    /// call takes and returns nothing, so it never changes values, locals or
    /// the pending-exception state. Call sites must only use it at points
    /// where no runtime lock is held and no runtime call is in flight.
    fn emit_safepoint(&mut self) {
        if self.terminated {
            return;
        }
        let id = self.runtime.safepoint;
        self.call_void(id, &[]);
    }

    /// Polls the collector at a loop backedge, but only every 64th iteration.
    ///
    /// A thread that is stopped in a loop parks within at most 64 iterations;
    /// each iteration is bounded user code (allocations and blocking calls
    /// still poll on their own). This removes the dominant call/load overhead
    /// from hot integer loops while keeping collection latency bounded.
    fn emit_loop_safepoint(&mut self) {
        if self.terminated {
            return;
        }
        let counter = self.builder.use_var(self.safepoint_counter);
        let next = self.builder.ins().iadd_imm(counter, 1);
        self.builder.def_var(self.safepoint_counter, next);
        // Counter runs 1..=64 and resets to 0 in the poll block: a direct
        // compare against 64 replaces the mask+zero test pair on every
        // iteration while still polling exactly every 64th backedge.
        let due = self.builder.ins().icmp_imm(IntCC::Equal, next, 64);
        let poll = self.builder.create_block();
        let after = self.builder.create_block();
        self.builder.ins().brif(due, poll, &[], after, &[]);
        self.switch_to(poll);
        self.emit_safepoint();
        if !self.terminated {
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.def_var(self.safepoint_counter, zero);
            self.builder.ins().jump(after, &[]);
        }
        self.switch_to(after);
    }

    fn switch_to(&mut self, block: Block) {
        self.builder.switch_to_block(block);
        self.terminated = false;
        // A cached constant's SSA value is defined in the block it was first
        // materialised in; it does not dominate a sibling block.
        self.str_consts.clear();
        self.bytes_consts.clear();
    }

    fn jump(&mut self, block: Block) {
        self.builder.ins().jump(block, &[]);
        self.terminated = true;
    }

    fn cleanup_info(&self, id: CleanupId) -> Result<CleanupInfo, CodegenError> {
        self.cleanup_infos
            .get(id)
            .copied()
            .ok_or_else(|| CodegenError::new(format!("internal error: unknown cleanup id {id}")))
    }

    /// Update the tracked runtime handler depth after an emitted push/pop.
    fn shift_handler_depth(&mut self, delta: i64) {
        if !self.needs_handler_unwind {
            return;
        }
        let depth = self.builder.use_var(self.current_handler_depth);
        let next = self.builder.ins().iadd_imm(depth, delta);
        self.builder.def_var(self.current_handler_depth, next);
    }

    /// Capture the current runtime handler depth in a fresh variable.
    ///
    /// The runtime stack depth changes only at generated push/pop/truncate
    /// sites, all of which update `current_handler_depth` statically. This
    /// keeps captured depths exact even when different paths enter the same
    /// `finally` with different active handler contexts, while emitting no
    /// runtime `hydro_exc_handler_depth` calls on hot entries. Functions with
    /// no handler region never capture a depth: every unwind is a no-op
    /// because the function cannot change the stack.
    fn capture_handler_depth(&mut self) -> Result<Variable, CodegenError> {
        if !self.needs_handler_unwind {
            return Ok(self.handler_base);
        }
        let var = self.scratch_variable(types::I64);
        let depth = self.builder.use_var(self.current_handler_depth);
        self.builder.def_var(var, depth);
        Ok(var)
    }

    /// Pop handler contexts down to the absolute `depth` variable.
    fn emit_handler_unwind(&mut self, depth: Variable) -> Result<(), CodegenError> {
        if !self.needs_handler_unwind {
            return Ok(());
        }
        let depth_value = self.builder.use_var(depth);
        let id = self.runtime.exc_handler_truncate;
        self.call_rt(id, &[depth_value])?;
        // `hydro_exc_handler_truncate` leaves the runtime stack at `depth`
        // (or a shorter stack when it was already below it).
        self.builder
            .def_var(self.current_handler_depth, depth_value);
        Ok(())
    }

    /// Enter a `finally` body, recording `value` (or `None` when the body was
    /// entered without an in-flight exception) as the active handler context.
    fn enter_finally(&mut self, entry: Block, value: Option<Value>) -> Result<(), CodegenError> {
        let value = match value {
            Some(value) => value,
            None => self.none(),
        };
        let id = self.runtime.exc_handler_push;
        self.call_rt(id, &[value])?;
        self.shift_handler_depth(1);
        self.jump(entry);
        Ok(())
    }

    /// Leave the current block for `target`.
    ///
    /// Handler contexts entered inside the construct are popped first.
    /// Cleanup targets park the pending exception in the cleanup's slot,
    /// clear it, select action `4` and enter the `finally` body; the action
    /// dispatch re-raises it afterwards. Clearing it first keeps runtime
    /// calls inside `finally` from observing the exception that is already
    /// being handled.
    fn emit_jump_exc_target(&mut self, target: ExcTarget) -> Result<(), CodegenError> {
        match target {
            ExcTarget::Function => {
                if self.needs_handler_unwind {
                    self.emit_handler_unwind(self.handler_base)?;
                }
                let epilogue = self.exc_epilogue.ok_or_else(|| {
                    CodegenError::new(
                        "internal error: exception target before epilogue was created",
                    )
                })?;
                self.jump(epilogue);
            }
            ExcTarget::Handler(block, depth) => {
                self.emit_handler_unwind(depth)?;
                self.jump(block);
            }
            ExcTarget::Cleanup(id) => {
                let info = self.cleanup_info(id)?;
                self.emit_handler_unwind(info.handler_depth)?;
                let value_id = self.runtime.exc_value;
                let value = self.call_rt(value_id, &[])?;
                self.define_var(info.pending_root, value)?;
                let clear_id = self.runtime.exc_clear;
                self.call_rt(clear_id, &[])?;
                let action = self.tagged_int(4);
                self.builder.def_var(info.action_var, action);
                self.enter_finally(info.finally_entry, Some(value))?;
            }
        }
        Ok(())
    }

    fn emit_exc_check(&mut self) -> Result<(), CodegenError> {
        if self.terminated {
            return Ok(());
        }
        let id = self.runtime.exc_pending;
        // The raising runtime call that set the pending flag already published
        // this statement line; reading the thread-local flag allocates
        // nothing, runs no user code and raises nothing, so it must not repeat
        // line syncing or fast-loop root flushing.
        let pending = self.call_rt_query(id, &[])?;
        let has_exception = self.builder.ins().icmp_imm(IntCC::NotEqual, pending, 0);
        let continuation = self.builder.create_block();
        let exceptional = self.builder.create_block();
        self.builder
            .ins()
            .brif(has_exception, exceptional, &[], continuation, &[]);
        self.switch_to(exceptional);
        let target = self.exc_target;
        self.emit_jump_exc_target(target)?;
        self.switch_to(continuation);
        Ok(())
    }

    /// Branch to the current exception target when `result` is the internal
    /// failed-store sentinel `2` returned by `hydro_list_set`, without a
    /// pending-state runtime call. Successful stores return `None`.
    fn emit_error_sentinel_check(&mut self, result: Value) -> Result<(), CodegenError> {
        if self.terminated {
            return Ok(());
        }
        let failed = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, result, YIELD_ERROR_TAG);
        let exceptional = self.builder.create_block();
        let continuation = self.builder.create_block();
        self.builder
            .ins()
            .brif(failed, exceptional, &[], continuation, &[]);
        self.switch_to(exceptional);
        let target = self.exc_target;
        self.emit_jump_exc_target(target)?;
        self.switch_to(continuation);
        Ok(())
    }

    /// Re-raises an already-raised exception object with CPython's `RERAISE`
    /// semantics.
    ///
    /// A plain `raise value` is a source-level raise and attaches the handler
    /// active at the raise site as `__context__` when the object has none.
    /// Re-raising a parked exception must instead preserve its context
    /// exactly (including an explicit `__context__ = None`), so the object is
    /// published with itself as the active handler: `raise_value` then finds
    /// no *other* context to attach. The handler marker is popped immediately
    /// after, before any user code can observe it.
    fn emit_reraise(&mut self, value: Value) -> Result<(), CodegenError> {
        let push_id = self.runtime.exc_handler_push;
        self.call_rt(push_id, &[value])?;
        let raise_id = self.runtime.raise_value;
        self.call_rt(raise_id, &[value])?;
        let pop_id = self.runtime.exc_handler_pop;
        self.call_rt(pop_id, &[])?;
        Ok(())
    }

    /// Route a yield that reported the exceptional sentinel through the
    /// current exception target without a separate pending-state runtime call.
    fn emit_yield_error_check(&mut self, sent: Value) -> Result<Value, CodegenError> {
        if self.terminated {
            return Ok(sent);
        }
        let failed = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, sent, YIELD_ERROR_TAG);
        let error = self.builder.create_block();
        let continuation = self.builder.create_block();
        self.builder
            .ins()
            .brif(failed, error, &[], continuation, &[]);
        self.switch_to(error);
        let target = self.exc_target;
        self.emit_jump_exc_target(target)?;
        self.switch_to(continuation);
        Ok(sent)
    }

    /// Clear the pending exception before transferring control out of a
    /// `finally` body (it suppresses an exception that was in flight).
    fn clear_pending(&mut self) -> Result<(), CodegenError> {
        if !self.terminated {
            let id = self.runtime.exc_clear;
            self.call_rt(id, &[])?;
        }
        Ok(())
    }

    /// Mark a cleanup as entered without an in-flight exception.
    ///
    /// The slot is a per-cleanup parking spot for the exception that forced
    /// the `finally` to run. Normal completion, `return`, `break` and
    /// `continue` all enter the `finally` without one, so the slot is reset
    /// to tagged `None`; only an exception entry parks a value via
    /// `hydro_exc_value`. Bare `raise` inside the `finally` body therefore
    /// re-raises exactly the in-flight exception, and raises `RuntimeError`
    /// when there is none (matching CPython).
    fn reset_finally_slot(&mut self, slot: Variable) -> Result<(), CodegenError> {
        let none = self.none();
        self.define_var(slot, none)
    }

    /// Transfer control out of the current function, running every active
    /// `finally` on the way.
    fn emit_return(&mut self) -> Result<(), CodegenError> {
        if self.suppress_pending > 0 {
            self.clear_pending()?;
        }
        if self.needs_handler_unwind {
            self.emit_handler_unwind(self.handler_base)?;
        }
        if let Some(id) = self.cleanups.last().copied() {
            let info = self.cleanup_info(id)?;
            // Entering for `return` without an in-flight exception.
            self.reset_finally_slot(info.pending_root)?;
            let action = self.tagged_int(1);
            self.builder.def_var(info.action_var, action);
            self.enter_finally(info.finally_entry, None)?;
        } else {
            let epilogue = self.epilogue.ok_or_else(|| {
                CodegenError::new("internal error: return before epilogue was created")
            })?;
            self.jump(epilogue);
        }
        Ok(())
    }

    /// Jump to the innermost loop's `break` block, running the `finally`
    /// blocks that enclose both the `break` and its target loop.
    fn emit_break(&mut self) -> Result<(), CodegenError> {
        let index = self
            .loops
            .len()
            .checked_sub(1)
            .ok_or_else(|| CodegenError::new("`break` outside of a loop"))?;
        let target = self.loops[index];
        if self.suppress_pending > 0 {
            self.clear_pending()?;
        }
        self.emit_handler_unwind(target.handler_depth)?;
        if let Some(id) = self.cleanups.last().copied() {
            let info = self.cleanup_info(id)?;
            if info.break_loop == Some(index) {
                self.reset_finally_slot(info.pending_root)?;
                let action = self.tagged_int(2);
                self.builder.def_var(info.action_var, action);
                self.enter_finally(info.finally_entry, None)?;
                return Ok(());
            }
        }
        self.jump(target.break_block);
        Ok(())
    }

    /// Jump to the innermost loop's `continue` block, running the `finally`
    /// blocks that enclose both the `continue` and its target loop.
    fn emit_continue(&mut self) -> Result<(), CodegenError> {
        let index = self
            .loops
            .len()
            .checked_sub(1)
            .ok_or_else(|| CodegenError::new("`continue` outside of a loop"))?;
        let target = self.loops[index];
        if self.suppress_pending > 0 {
            self.clear_pending()?;
        }
        self.emit_handler_unwind(target.handler_depth)?;
        if let Some(id) = self.cleanups.last().copied() {
            let info = self.cleanup_info(id)?;
            if info.break_loop == Some(index) {
                self.reset_finally_slot(info.pending_root)?;
                let action = self.tagged_int(3);
                self.builder.def_var(info.action_var, action);
                self.enter_finally(info.finally_entry, None)?;
                return Ok(());
            }
        }
        self.jump(target.continue_block);
        Ok(())
    }

    /// Finish a normally completed region: run the pending `finally` (if any)
    /// and continue at `after`.
    fn emit_finally_normal(
        &mut self,
        cleanup: Option<CleanupId>,
        after: Block,
    ) -> Result<(), CodegenError> {
        match cleanup {
            Some(id) => {
                let info = self.cleanup_info(id)?;
                // Normal completion enters the `finally` without an
                // exception in flight.
                self.reset_finally_slot(info.pending_root)?;
                let action = self.tagged_int(0);
                self.builder.def_var(info.action_var, action);
                self.enter_finally(info.finally_entry, None)?;
            }
            None => self.jump(after),
        }
        Ok(())
    }

    /// Dispatch the action selected in a `finally` block's action variable.
    fn emit_action_dispatch(
        &mut self,
        cleanup: CleanupId,
        after: Block,
    ) -> Result<(), CodegenError> {
        let info = self.cleanup_info(cleanup)?;
        let action = self.builder.use_var(info.action_var);

        let normal = self.builder.create_block();
        let check_return = self.builder.create_block();
        let check_break = self.builder.create_block();
        let check_continue = self.builder.create_block();
        let exceptional = self.builder.create_block();

        let is_zero = self.builder.ins().icmp_imm(IntCC::Equal, action, 0);
        self.builder
            .ins()
            .brif(is_zero, normal, &[], check_return, &[]);

        self.switch_to(check_return);
        let is_return = self.builder.ins().icmp_imm(IntCC::Equal, action, 1);
        let propagate_return = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_return, propagate_return, &[], check_break, &[]);

        self.switch_to(check_break);
        let is_break = self.builder.ins().icmp_imm(IntCC::Equal, action, 2);
        let propagate_break = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_break, propagate_break, &[], check_continue, &[]);

        self.switch_to(check_continue);
        let is_continue = self.builder.ins().icmp_imm(IntCC::Equal, action, 3);
        let propagate_continue = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_continue, propagate_continue, &[], exceptional, &[]);

        // Normal completion of the `finally` body.
        self.switch_to(normal);
        self.jump(after);

        // `return` propagates through the remaining cleanups.
        self.switch_to(propagate_return);
        if let Some(outer_id) = self.cleanups.last().copied() {
            let outer = self.cleanup_info(outer_id)?;
            // An outer cleanup entered for `return` has no exception in
            // flight.
            self.reset_finally_slot(outer.pending_root)?;
            let action = self.tagged_int(1);
            self.builder.def_var(outer.action_var, action);
            self.enter_finally(outer.finally_entry, None)?;
        } else {
            let epilogue = self.epilogue.ok_or_else(|| {
                CodegenError::new("internal error: return before epilogue was created")
            })?;
            self.jump(epilogue);
        }

        // `break`/`continue` only propagate through a cleanup that belongs to
        // the same loop; otherwise the loop itself handles them.
        self.switch_to(propagate_break);
        self.propagate_loop_action(&info, 2, true)?;

        self.switch_to(propagate_continue);
        self.propagate_loop_action(&info, 3, false)?;

        // An exception (or an unknown action) re-propagates to the enclosing
        // exception target, re-raising the parked exception object first.
        self.switch_to(exceptional);
        let value = self.builder.use_var(info.pending_root);
        self.emit_reraise(value)?;
        let target = info.outer_exc;
        self.emit_jump_exc_target(target)?;
        Ok(())
    }

    /// Emit the transfer for a `break` (`code == 2`) or `continue` (`code
    /// == 3`) that finished a `finally` body.
    fn propagate_loop_action(
        &mut self,
        info: &CleanupInfo,
        code: i64,
        is_break: bool,
    ) -> Result<(), CodegenError> {
        let Some(loop_index) = info.break_loop else {
            // A loop action can only be selected for a cleanup that recorded
            // an enclosing loop, so this block is unreachable; keep it
            // well-formed by leaving the function.
            let epilogue = self.epilogue.ok_or_else(|| {
                CodegenError::new("internal error: loop action before epilogue was created")
            })?;
            self.jump(epilogue);
            return Ok(());
        };
        if let Some(outer_id) = self.cleanups.last().copied() {
            let outer = self.cleanup_info(outer_id)?;
            if outer.break_loop == Some(loop_index) {
                // An outer cleanup entered for `break`/`continue` has no
                // exception in flight.
                self.reset_finally_slot(outer.pending_root)?;
                let action = self.tagged_int(code);
                self.builder.def_var(outer.action_var, action);
                self.enter_finally(outer.finally_entry, None)?;
                return Ok(());
            }
        }
        let target =
            self.loops.get(loop_index).copied().ok_or_else(|| {
                CodegenError::new("internal error: loop target is no longer active")
            })?;
        if is_break {
            self.jump(target.break_block);
        } else {
            self.jump(target.continue_block);
        }
        Ok(())
    }

    /// Reports `line` as a trace event unless it was the last one reported.
    fn emit_traced_line(&mut self, line: u32) {
        let cached = self.builder.use_var(self.trace_line_cache);
        let changed = self
            .builder
            .ins()
            .icmp_imm(IntCC::NotEqual, cached, i64::from(line));
        let call = self.builder.create_block();
        let after = self.builder.create_block();
        self.builder.ins().brif(changed, call, &[], after, &[]);
        self.switch_to(call);
        let value = self.builder.ins().iconst(types::I32, i64::from(line));
        self.call_void(self.runtime.set_line, &[value]);
        let line_value = self.builder.ins().iconst(types::I64, i64::from(line));
        self.builder.def_var(self.trace_line_cache, line_value);
        self.jump(after);
        self.switch_to(after);
    }

    /// Publishes the current statement line before a runtime call that may
    /// raise or read `f_lineno`: one store into the activation.
    fn sync_line(&mut self) -> Result<(), CodegenError> {
        if !self.terminated && self.current_line != 0 {
            self.emit_store_line(self.current_line);
        }
        Ok(())
    }

    /// Emits the statement's line only when a `sys.settrace` or `sys.setprofile`
    /// callback is installed (the exported global flag counts both). With hooks
    /// off a pure fast-path statement pays one load and branch, not a runtime
    /// call.
    fn emit_trace_line(&mut self, line: u32) -> Result<(), CodegenError> {
        if self.terminated {
            return Ok(());
        }
        // Re-materialise the global address at each check instead of keeping
        // it in a variable spilled across runtime calls: with the address
        // local to this load the backend folds it into a direct RIP-relative
        // compare/test, saving two instructions on every traced-line check.
        let flag_addr = self.data_addr(self.runtime.trace_line_active);
        let active = self.load_word(flag_addr, 0);
        let is_active = self.builder.ins().icmp_imm(IntCC::NotEqual, active, 0);
        let call = self.builder.create_block();
        let after = self.builder.create_block();
        self.builder.ins().brif(is_active, call, &[], after, &[]);
        self.switch_to(call);
        self.emit_traced_line(line);
        if !self.terminated {
            self.jump(after);
        }
        self.switch_to(after);
        Ok(())
    }

    /// Bump this function's process-global profile counter.
    ///
    /// The name is shared read-only module data, so the hook adds no heap
    /// allocation or per-entry stores. Under default options no hook is
    /// declared and this is a no-op.
    fn emit_profile_hit(&mut self) -> Result<(), CodegenError> {
        let Some(id) = self.runtime.profile_hit else {
            return Ok(());
        };
        let name = self.name;
        let (ptr, len_value) = self.static_bytes(name.as_bytes())?;
        self.call_void(id, &[ptr, len_value]);
        Ok(())
    }

    fn str_const(&mut self, text: &str) -> Result<Value, CodegenError> {
        // Equal string literals in one block are one object, matching the
        // CPython compiler's constant folding (`"a" is "a"`).
        if let Some(value) = self.str_consts.get(text).copied() {
            return Ok(value);
        }
        let (ptr, len_value) = self.static_bytes(text.as_bytes())?;
        let id = self.runtime.const_str;
        let value = self.call_rt(id, &[ptr, len_value])?;
        self.str_consts.insert(text.to_string(), value);
        Ok(value)
    }

    /// Materialise an arbitrary-precision integer literal through
    /// `hydro_bigint_from_str`. The helper returns a tagged immediate when the
    /// value fits and a heap `BigInt` otherwise; a malformed literal raises
    /// `ValueError`, so the result is exception-checked.
    fn bigint_const(&mut self, text: &str) -> Result<Value, CodegenError> {
        let (ptr, len_value) = self.static_bytes(text.as_bytes())?;
        let id = self.runtime.bigint_from_str;
        let result = self.call_rt(id, &[ptr, len_value])?;
        self.emit_exc_check()?;
        Ok(result)
    }

    fn bytes_const(&mut self, bytes: &[u8]) -> Result<Value, CodegenError> {
        // Equal byte literals in one block are one object, matching the
        // CPython compiler's constant folding.
        if let Some(value) = self.bytes_consts.get(bytes).copied() {
            return Ok(value);
        }
        let (ptr, len_value) = self.static_bytes(bytes)?;
        let id = self.runtime.const_bytes;
        let value = self.call_rt(id, &[ptr, len_value])?;
        self.bytes_consts.insert(bytes.to_vec(), value);
        Ok(value)
    }

    /// Truthiness of an expression value. A statically `bool` expression is
    /// already one of the `True`/`False` sentinels (compared results, bool
    /// literals), so testing it is one compare instead of the general
    /// immediate/heap truthiness dispatch.
    fn truthy_cond_typed(&mut self, _expr: &Expr, value: Value) -> Result<Value, CodegenError> {
        // A value statically typed `bool` can still be an arbitrary object at
        // runtime (`__gt__` returning a custom truthiness object), so never
        // bypass the protocol dispatch.
        self.truthy_cond(value)
    }

    /// Lowers a condition expression to an I8 truthiness flag. Comparisons
    /// take a fused branch path: both-int operands compare their tagged
    /// payloads directly without materialising `True`/`False` and re-dispatching
    /// through `truthy_cond`; float operands keep their inline fcmp path; any
    /// protocol operand calls the generic comparison and then runs the normal
    /// truthiness protocol on its result.
    fn lower_condition(&mut self, expr: &'a Expr) -> Result<Value, CodegenError> {
        if let ExprKind::Bin { op, lhs, rhs } = &expr.kind {
            if matches!(
                op,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
            ) {
                return self.lower_comparison_condition(*op, lhs, rhs);
            }
        }
        let value = self.lower_expr(expr)?;
        self.truthy_cond_typed(expr, value)
    }

    /// Condition-only comparison lowering (see [`Self::lower_condition`]).
    fn lower_comparison_condition(
        &mut self,
        op: BinOp,
        lhs_expr: &'a Expr,
        rhs_expr: &'a Expr,
    ) -> Result<Value, CodegenError> {
        let (condition_code, float_code) = match op {
            BinOp::Eq => (IntCC::Equal, FloatCC::Equal),
            BinOp::Ne => (IntCC::NotEqual, FloatCC::NotEqual),
            BinOp::Lt => (IntCC::SignedLessThan, FloatCC::LessThan),
            BinOp::Le => (IntCC::SignedLessThanOrEqual, FloatCC::LessThanOrEqual),
            BinOp::Gt => (IntCC::SignedGreaterThan, FloatCC::GreaterThan),
            BinOp::Ge => (IntCC::SignedGreaterThanOrEqual, FloatCC::GreaterThanOrEqual),
            _ => {
                return Err(CodegenError::new(
                    "internal error: non-comparison operator on condition path",
                ))
            }
        };
        let root_operands = !(expr_is_rooted_simple(lhs_expr) && expr_is_rooted_simple(rhs_expr));
        let mark = self.scratch_mark();
        let lhs = self.lower_expr(lhs_expr)?;
        if root_operands {
            self.scratch_push(lhs)?;
        }
        let rhs = self.lower_expr(rhs_expr)?;
        if root_operands {
            self.scratch_push(rhs)?;
        }
        let result = self.lower_comparison_truth(op, condition_code, float_code, lhs, rhs)?;
        if root_operands {
            self.scratch_release(mark)?;
        }
        Ok(result)
    }

    fn lower_comparison_truth(
        &mut self,
        op: BinOp,
        condition_code: IntCC,
        float_code: FloatCC,
        lhs: Value,
        rhs: Value,
    ) -> Result<Value, CodegenError> {
        let operands_tagged = self.int_operands_tagged(lhs, rhs);
        let fast_block = self.builder.create_block();
        let slow_block = self.builder.create_block();
        let non_int = self.builder.create_block();
        let heap_dispatch = self.builder.create_block();
        let float_block = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I8);
        self.builder
            .ins()
            .brif(operands_tagged, fast_block, &[], non_int, &[]);

        self.switch_to(fast_block);
        // Tagged integers are shifted left by three with zero low bits, so
        // their signed order and equality are identical to the payload order.
        let condition = self.builder.ins().icmp(condition_code, lhs, rhs);
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(condition)]);
        self.terminated = true;

        self.switch_to(non_int);
        let lhs_heap = self.is_heap_value(lhs);
        let rhs_heap = self.is_heap_value(rhs);
        let both_heap = self.builder.ins().band(lhs_heap, rhs_heap);
        self.builder
            .ins()
            .brif(both_heap, heap_dispatch, &[], slow_block, &[]);

        self.switch_to(heap_dispatch);
        let float_lhs_ptr = self.builder.ins().band_imm(lhs, !TAG_MASK);
        let float_rhs_ptr = self.builder.ins().band_imm(rhs, !TAG_MASK);
        let float_lhs_kind = self.load_kind(float_lhs_ptr, OBJ_KIND_OFFSET);
        let float_rhs_kind = self.load_kind(float_rhs_ptr, OBJ_KIND_OFFSET);
        let float_lhs_is_float =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, float_lhs_kind, i64::from(KIND_FLOAT));
        let float_rhs_is_float =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, float_rhs_kind, i64::from(KIND_FLOAT));
        let both_float = self
            .builder
            .ins()
            .band(float_lhs_is_float, float_rhs_is_float);
        self.builder
            .ins()
            .brif(both_float, float_block, &[], slow_block, &[]);

        self.switch_to(float_block);
        let float_lhs_data = self.load_word(float_lhs_ptr, OBJ_DATA_OFFSET);
        let float_rhs_data = self.load_word(float_rhs_ptr, OBJ_DATA_OFFSET);
        let float_lhs_value =
            self.builder
                .ins()
                .load(types::F64, MemFlags::new(), float_lhs_data, 0);
        let float_rhs_value =
            self.builder
                .ins()
                .load(types::F64, MemFlags::new(), float_rhs_data, 0);
        let float_condition = self
            .builder
            .ins()
            .fcmp(float_code, float_lhs_value, float_rhs_value);
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(float_condition)]);
        self.terminated = true;

        self.switch_to(slow_block);
        let code = self.builder.ins().iconst(types::I32, op.code() as i64);
        let id = self.runtime.binop;
        let slow_value = self.call_rt(id, &[code, lhs, rhs])?;
        self.emit_exc_check()?;
        let truth = self.truthy_cond(slow_value)?;
        self.builder.ins().jump(join, &[ir::BlockArg::from(truth)]);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: comparison condition join has no parameter")
            })
    }

    fn truthy_cond(&mut self, value: Value) -> Result<Value, CodegenError> {
        // Only heap values can carry user truthiness (`__bool__`/`__len__`,
        // including a user comparison result), so they take the runtime slow
        // block. Every other representation is decided inline: tagged ints
        // are truthy iff nonzero, and special immediates are truthy above
        // `False` (`None`/`False` are falsy; `True`, `NotImplemented` and
        // `Ellipsis` are truthy). The fast path does no shadow-root stores or
        // exception polls; those stay confined to the slow block.
        let tag = self.builder.ins().band_imm(value, TAG_MASK);
        let is_heap = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_HEAP);
        let slow_block = self.builder.create_block();
        let fast_block = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I8);
        self.builder
            .ins()
            .brif(is_heap, slow_block, &[], fast_block, &[]);

        self.switch_to(fast_block);
        let is_int = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
        let int_nonzero = self.builder.ins().icmp_imm(IntCC::NotEqual, value, 0);
        let special_truth =
            self.builder
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, value, FALSE_TAG);
        let fast_truth = self
            .builder
            .ins()
            .select(is_int, int_nonzero, special_truth);
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(fast_truth)]);
        self.terminated = true;

        self.switch_to(slow_block);
        // The truthiness helper can invoke user `__bool__`/`__len__` and
        // allocate, so root the tested value and any deferred fast-loop roots
        // immediately before the call. This cost stays off the immediate path.
        let mark = self.scratch_mark();
        self.scratch_push(value)?;
        let id = self.runtime.truthy;
        let truth = self.call_rt(id, &[value])?;
        self.scratch_release(mark)?;
        // The instance protocol (`__bool__`/`__len__`) can raise; route the
        // pending exception to the current handler before branching.
        self.emit_exc_check()?;
        let truth_i8 = self.builder.ins().icmp_imm(IntCC::NotEqual, truth, 0);
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(truth_i8)]);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: truthy join has no parameter"))
    }

    fn lower_stmts(&mut self, body: &'a [Stmt]) -> Result<(), CodegenError> {
        self.lower_stmts_with_trace(body, None)
    }

    /// Lower `body` statements, suppressing the leading trace-line check when
    /// the previous statement already reported the same physical line.
    fn lower_stmts_with_trace(
        &mut self,
        body: &'a [Stmt],
        mut last_trace_line: Option<u32>,
    ) -> Result<(), CodegenError> {
        // Statements sharing a physical line (for example the frontend's
        // synthetic read/augmented-assign/subscript-store sequence) produce a
        // single line event: only the first needs the inline trace-flag check.
        for stmt in body {
            let previous = self.suppress_trace_line;
            self.suppress_trace_line = last_trace_line == Some(stmt.line);
            let result = self.lower_stmt(stmt);
            self.suppress_trace_line = previous;
            result?;
            if self.terminated {
                last_trace_line = None;
            } else {
                last_trace_line = Some(stmt.line);
            }
        }
        Ok(())
    }

    fn lower_stmt(&mut self, stmt: &'a Stmt) -> Result<(), CodegenError> {
        let suppress_trace_line = self.suppress_trace_line;
        self.suppress_trace_line = false;
        if self.terminated {
            return Ok(());
        }
        // Temporaries allocated while lowering this statement are dead once it
        // completes. Remember the watermarks so their shadow slots can be
        // cleared (and the scanned prefix narrowed) without disturbing the
        // temporaries an enclosing statement still holds live.
        let temp_snapshot = self.next_temp;
        let scratch_snapshot = self.scratch_next;
        let previous_line = self.current_line;
        self.current_line = stmt.line;
        // The frontend wraps augmented assignment in a synthetic `if True:`
        // block whose statements all share the wrapper's line. That wrapper
        // emits no trace event of its own: the first inner statement has the
        // same line and emits the same event, and the constant condition has
        // no side effects that could change tracing state in between.
        let fold_true_wrapper = matches!(
            &stmt.kind,
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } if matches!(&cond.kind, ExprKind::Const(Const::Bool(true)))
                && else_body.is_empty()
                && !then_body.is_empty()
                && then_body.iter().all(|inner| inner.line == stmt.line)
        );
        if !fold_true_wrapper && !suppress_trace_line {
            self.emit_trace_line(stmt.line)?;
        }
        match &stmt.kind {
            // A docstring or any other bare literal has no effect.
            StmtKind::Expr(Expr {
                kind: ExprKind::Const(_),
                ..
            }) => {}
            StmtKind::Expr(expr) => {
                self.lower_expr(expr)?;
            }
            StmtKind::Assign { target, value } => {
                let var = self.local_var(*target)?;
                let defines = self.locals[*target as usize]
                    .name
                    .starts_with(hydro_ir::DEFINITION_TEMP);
                let value = match &value.kind {
                    ExprKind::FunctionRef(id) if defines => self.lower_function_ref(*id, true)?,
                    _ => self.lower_expr(value)?,
                };
                self.define_var(var, value)?;
            }
            StmtKind::CellInit { target, value } => {
                // Creating an empty cell for a captured name is not a Python
                // binding: `locals()` must not report it until the cell is
                // actually written (a walrus inside a generator expression
                // is still unbound when the generator object is created).
                let initially_bound = value.is_some();
                let value = match value {
                    Some(expr) => {
                        // Park the initial value in a stack slot so a
                        // collection during `cell_new` still sees it.
                        let holder = self.temp_var()?;
                        let value = self.lower_expr(expr)?;
                        self.define_var(holder, value)?;
                        self.builder.use_var(holder)
                    }
                    None => self.none(),
                };
                let var = self.local_var(*target)?;
                let id = self.runtime.cell_new;
                let cell = self.call_rt(id, &[value])?;
                self.emit_exc_check()?;
                self.define_var(var, cell)?;
                if !initially_bound {
                    self.assigned_locals.remove(target);
                }
            }
            StmtKind::CellAssign { target, value } => {
                let value = self.lower_expr(value)?;
                let var = self.local_var(*target)?;
                let cell = self.builder.use_var(var);
                let id = self.runtime.cell_set;
                self.call_void(id, &[cell, value]);
            }
            StmtKind::GlobalSet {
                module,
                name,
                value,
            } => {
                // The result is `None` and is never observed.
                self.lower_global_set(module, name, value)?;
            }
            StmtKind::AugAssign { target, op, value } => {
                let var = self.local_var(*target)?;
                let value_ty = value.ty;
                let target_ty = self.locals.get(*target as usize).map(|info| info.ty);
                // `i += 1` is `i = i + 1`: with both sides statically `int`
                // and an arithmetic operator the checked tagged-int path
                // applies, guarding heap `BigInt` operands and joining both
                // outcomes as one tagged value; anything else keeps the
                // dynamic operator. When either side is statically unknown
                // (`Any` or an untyped local, for example `t += a.m()` in a
                // method loop), both operands are still guarded for tagged
                // ints; any heap/BigInt/other operand (or an overflow) falls
                // back to the in-place runtime operator, which matches
                // CPython's `__iadd__`/`__add__` protocol for exact ints.
                // Statically float (or otherwise typed) targets take the fused
                // unboxed float path below.
                let guarded_int = matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Mod)
                    && matches!(target_ty, Some(Type::Int) | Some(Type::Any) | None)
                    && matches!(value_ty, Type::Int | Type::Any);
                // `x[i] -= a * b`: the operand types are only known at run time.
                // An arithmetic right-hand side stays unboxed through the fused
                // path, which checks for floats first and then for tagged ints.
                let fused_any = guarded_int
                    && *op != BinOp::Mod
                    && target_ty != Some(Type::Int)
                    && matches!(
                        &value.kind,
                        ExprKind::Bin {
                            op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div,
                            ..
                        }
                    )
                    && value_ty != Type::Int;
                let guarded_int = guarded_int && !fused_any;
                let const_delta = if guarded_int {
                    match &value.kind {
                        ExprKind::Const(Const::Int(payload)) => {
                            tagged_int_const_delta(*op, *payload)
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                let result = if guarded_int {
                    // Python evaluates the right-hand side before the read of
                    // the target; for a local the read has no side effects.
                    let rhs = self.lower_expr(value)?;
                    let lhs = self.builder.use_var(var);
                    let slow_id = if target_ty == Some(Type::Int) && value_ty == Type::Int {
                        self.runtime.binop
                    } else {
                        self.runtime.inplace_binop
                    };
                    if let Some(delta) = const_delta {
                        // `i += 1` / `i -= 1`: add the tagged delta directly
                        // with one signed tagged-range check instead of
                        // untagging and retagging both operands.
                        self.lower_guarded_int_const_arith(*op, lhs, rhs, lhs, delta, slow_id)?
                    } else if target_ty == Some(Type::Int) && value_ty == Type::Int {
                        // Both operands are statically `int`: exact tagged
                        // values stay on the arithmetic binop fallback.
                        self.lower_int_arith(*op, lhs, rhs)?
                    } else {
                        // At least one operand is statically unknown; guard
                        // both tags and use the in-place runtime operator as
                        // the slow path so a heap/BigInt/object operand keeps
                        // CPython's `__i<op>__` protocol.
                        self.lower_inplace_int_arith(*op, lhs, rhs)?
                    }
                } else if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) {
                    self.lower_fused_aug_assign(var, *op, value)?
                } else {
                    let rhs = self.lower_expr(value)?;
                    let lhs = self.builder.use_var(var);
                    self.lower_inplace_binop(*op, lhs, rhs)?
                };
                self.define_var(var, result)?;
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                // Folding the exact synthetic `if True:` wrapper shape removes
                // a branch and block; requiring every inner statement to share
                // the wrapper's line keeps line tracing (the wrapper's event was
                // skipped above) and exception-line behavior identical.
                if fold_true_wrapper {
                    self.lower_stmts(then_body.as_slice())?;
                } else if let Some(truthy) = constant_condition_truthiness(cond) {
                    if truthy {
                        self.lower_stmts(then_body.as_slice())?;
                    } else {
                        self.lower_stmts(else_body.as_slice())?;
                    }
                } else {
                    let branch = self.lower_condition(cond)?;
                    let then_block = self.builder.create_block();
                    let else_block = self.builder.create_block();
                    let after = self.builder.create_block();
                    self.builder
                        .ins()
                        .brif(branch, then_block, &[], else_block, &[]);
                    self.switch_to(then_block);
                    self.lower_stmts(then_body.as_slice())?;
                    if !self.terminated {
                        self.jump(after);
                    }
                    self.switch_to(else_block);
                    self.lower_stmts(else_body.as_slice())?;
                    if !self.terminated {
                        self.jump(after);
                    }
                    self.switch_to(after);
                }
            }
            StmtKind::While {
                cond,
                body,
                else_body,
            } => {
                let truthy = constant_condition_truthiness(cond);
                if truthy == Some(false) {
                    // `while False:` never enters the loop or polls a
                    // safepoint; its `else` body runs once with its own
                    // per-statement traces.
                    self.lower_stmts(else_body.as_slice())?;
                } else {
                    let condition_block = self.builder.create_block();
                    let body_block = self.builder.create_block();
                    // A false condition falls into `else`; `break` jumps to
                    // `after`, skipping it. Loops without `else` keep their
                    // original shape (exhaustion goes straight to `after`).
                    // A constant-true loop can never exhaust, so its `else`
                    // is unreachable and is not emitted.
                    let has_else = !else_body.is_empty() && truthy != Some(true);
                    let after = self.builder.create_block();
                    let else_block = if has_else {
                        self.builder.create_block()
                    } else {
                        after
                    };
                    let handler_depth = self.capture_handler_depth()?;
                    self.jump(condition_block);
                    self.switch_to(condition_block);
                    // Backedge landing pad: poll every 64th iteration before
                    // re-checking the condition (or on first entry).
                    self.emit_loop_safepoint();
                    if truthy == Some(true) {
                        // `while True:` keeps the backedge safepoint and the
                        // break/continue targets, but skips condition lowering,
                        // truthiness dispatch and the pending-exception poll.
                        self.jump(body_block);
                    } else {
                        let branch = self.lower_condition(cond)?;
                        self.builder
                            .ins()
                            .brif(branch, body_block, &[], else_block, &[]);
                    }
                    self.loops.push(LoopTargets {
                        break_block: after,
                        continue_block: condition_block,
                        handler_depth,
                    });
                    self.switch_to(body_block);
                    self.lower_stmts(body.as_slice())?;
                    if !self.terminated {
                        self.jump(condition_block);
                    }
                    self.loops.pop();
                    if has_else {
                        // `else` is outside the loop: `break`/`continue` inside
                        // it target an enclosing loop.
                        self.switch_to(else_block);
                        self.lower_stmts(else_body.as_slice())?;
                        if !self.terminated {
                            self.jump(after);
                        }
                    }
                    self.switch_to(after);
                }
            }
            StmtKind::ForRange {
                var,
                start,
                stop,
                step,
                body,
                else_body,
            } => {
                self.lower_for_range(
                    *var,
                    start,
                    stop,
                    step.as_ref(),
                    body.as_slice(),
                    else_body.as_slice(),
                )?;
            }
            StmtKind::ForEach {
                var,
                iterable,
                body,
                else_body,
            } => {
                self.lower_for_each(*var, iterable, body.as_slice(), else_body.as_slice())?;
            }
            StmtKind::SetSubscript {
                object,
                index,
                value,
            } => {
                // Python evaluates the right-hand side first, then the object,
                // then the index. Each value stays in the scratch region until
                // the store call returns. A proved `list` receiver uses the
                // typed store; the runtime falls back to the generic path when
                // the dynamic value is not a list.
                let typed_list = object.ty == Type::List && index.ty == Type::Int;
                let view = match &object.kind {
                    ExprKind::Local(id) => self.fast_view_for(*id),
                    _ => None,
                };
                let list_possible = matches!(object.ty, Type::List | Type::Any) || view.is_some();
                // When every operand is a plain local read, each local's own
                // frame root slot already holds its current value (eager
                // defines update it; fast-loop assigned/loop locals flush it
                // and loop-invariant locals were rooted before the loop). No
                // operand can rebind another, so no scratch push is needed for
                // GC safety.
                let all_local_operands = matches!(&value.kind, ExprKind::Local(_))
                    && matches!(&object.kind, ExprKind::Local(_))
                    && matches!(&index.kind, ExprKind::Local(_));
                let mark = self.scratch_mark();
                let value = self.lower_expr(value)?;
                if !all_local_operands {
                    self.scratch_push(value)?;
                }
                let object = self.lower_expr(object)?;
                if !all_local_operands {
                    self.scratch_push(object)?;
                }
                let index = self.lower_expr(index)?;
                if !all_local_operands {
                    self.scratch_push(index)?;
                }
                self.lower_subscript_set_fast(
                    object,
                    index,
                    value,
                    typed_list,
                    list_possible,
                    view,
                )?;
                self.scratch_release(mark)?;
            }
            StmtKind::SetSlice {
                target,
                start,
                stop,
                step,
                value,
            } => {
                // Python evaluates the right-hand side first, then the target
                // expression, then the bounds in source order. Omitted bounds
                // arrive as `Const::None`, which lowers to the runtime `None`
                // sentinel.
                let mark = self.scratch_mark();
                let value = self.lower_expr(value)?;
                self.scratch_push(value)?;
                let object = self.lower_expr(target)?;
                self.scratch_push(object)?;
                let start = self.lower_expr(start)?;
                self.scratch_push(start)?;
                let stop = self.lower_expr(stop)?;
                self.scratch_push(stop)?;
                let step = self.lower_expr(step)?;
                self.scratch_push(step)?;
                let id = self.runtime.slice_set;
                let _ = self.call_rt(id, &[object, start, stop, step, value])?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
            }
            StmtKind::Closure {
                target,
                function,
                captures,
            } => {
                let func = self
                    .program
                    .functions
                    .get(*function as usize)
                    .ok_or_else(|| {
                        CodegenError::new(format!(
                            "closure refers to unknown function id {function}"
                        ))
                    })?;
                if func.capture_count != captures.len() {
                    return Err(CodegenError::new(format!(
                        "internal error: closure {} captures {} values but declares {}",
                        func.name,
                        captures.len(),
                        func.capture_count
                    )));
                }
                let user_arity = func.call_arity();
                let name = Self::value_name(&func.name).to_string();
                let wrapper = *self.wrappers.get(function).ok_or_else(|| {
                    CodegenError::new(format!(
                        "closure refers to undeclared wrapper for function id {function}"
                    ))
                })?;

                // Capture values are read at the definition site; only the
                // tagged values are copied into the function object.
                let captures_slot = self.stack_array_slot(captures.len(), "closure captures")?;
                let mut capture_values = Vec::with_capacity(captures.len());
                for (position, capture) in captures.iter().enumerate() {
                    let var = self.local_var(*capture)?;
                    let value = self.builder.use_var(var);
                    self.builder
                        .ins()
                        .stack_store(value, captures_slot, (position * 8) as i32);
                    capture_values.push(value);
                }

                let reference = self.func_ref(wrapper);
                let wrapper_address = self.builder.ins().func_addr(self.ptr_ty, reference);
                let wrapper_address = self.pointer_to_i64(wrapper_address);
                let arity = self.builder.ins().iconst(self.ptr_ty, user_arity as i64);
                let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
                let capture_count = self
                    .builder
                    .ins()
                    .iconst(self.ptr_ty, captures.len() as i64);
                let captures_ptr = self.builder.ins().stack_addr(self.ptr_ty, captures_slot, 0);
                let flags = self.function_flags(*function, func);
                let id = self.runtime.closure_new;
                let captures_scope = self.open_scope(captures_ptr, captures.len())?;
                let closure = self.call_rt(
                    id,
                    &[
                        wrapper_address,
                        arity,
                        name_ptr,
                        name_len,
                        capture_count,
                        captures_ptr,
                        flags,
                    ],
                )?;
                self.close_scope(captures_scope);
                self.clear_stack_array(captures_slot, captures.len())?;
                self.emit_exc_check()?;
                // Metadata attachment allocates (default values, trampoline
                // registration); keep the new closure in a permanent root slot
                // across it. Full parameter metadata is what lets a closure
                // value be called with keywords and `**mapping` through the
                // runtime binder, exactly like a named function value.
                let closure_holder = self.temp_var()?;
                self.define_var(closure_holder, closure)?;
                let closure = self.builder.use_var(closure_holder);
                let closure =
                    self.attach_closure_signature(closure, func, *function, &capture_values)?;
                let closure = self.attach_function_params(closure, func)?;
                let var = self.local_var(*target)?;
                self.define_var(var, closure)?;
            }
            StmtKind::ClassDef {
                target,
                name,
                bases,
                metaclass,
                methods,
                attributes,
            } => {
                // Python evaluates the base expressions first, then the
                // metaclass keyword, then executes the class body (creating
                // methods and evaluating attributes).
                let mark = self.scratch_mark();
                let bases_slot = self.stack_array_slot(bases.len(), "class bases")?;
                for (index, base) in bases.iter().enumerate() {
                    let value = self.lower_expr(base)?;
                    self.scratch_push(value)?;
                    self.builder
                        .ins()
                        .stack_store(value, bases_slot, (index * 8) as i32);
                }
                let metaclass_value = match metaclass {
                    Some(expression) => {
                        let value = self.lower_expr(expression)?;
                        self.scratch_push(value)?;
                        value
                    }
                    None => self.none(),
                };

                let names_slot = self.stack_array_slot(methods.len(), "class method names")?;
                let funcs_slot = self.stack_array_slot(methods.len(), "class method functions")?;
                let kinds_slot = self.stack_array_slot(methods.len(), "class method kinds")?;
                for (index, method) in methods.iter().enumerate() {
                    let (name_ptr, name_len) = self.static_bytes(method.name.as_bytes())?;
                    let id = self.runtime.str_new;
                    let method_name = self.call_rt(id, &[name_ptr, name_len])?;
                    self.emit_exc_check()?;
                    self.scratch_push(method_name)?;
                    self.builder
                        .ins()
                        .stack_store(method_name, names_slot, (index * 8) as i32);

                    let method_line = self
                        .program
                        .functions
                        .get(method.function as usize)
                        .and_then(|function| function.body.first())
                        .map(|first| first.line)
                        .filter(|line| *line != 0)
                        .unwrap_or(self.current_line);
                    let saved_line = self.current_line;
                    self.current_line = method_line;
                    let function = self.lower_function_ref(method.function, false)?;
                    self.current_line = saved_line;
                    self.scratch_push(function)?;
                    self.builder
                        .ins()
                        .stack_store(function, funcs_slot, (index * 8) as i32);

                    let kind = self
                        .builder
                        .ins()
                        .iconst(self.ptr_ty, method.kind.abi_tag());
                    self.builder
                        .ins()
                        .stack_store(kind, kinds_slot, (index * 8) as i32);
                }

                let attr_names_slot =
                    self.stack_array_slot(attributes.len(), "class attribute names")?;
                let attr_values_slot =
                    self.stack_array_slot(attributes.len(), "class attribute values")?;
                for (index, attribute) in attributes.iter().enumerate() {
                    let (name_ptr, name_len) = self.static_bytes(attribute.name.as_bytes())?;
                    let id = self.runtime.str_new;
                    let attr_name = self.call_rt(id, &[name_ptr, name_len])?;
                    self.emit_exc_check()?;
                    self.scratch_push(attr_name)?;
                    self.builder
                        .ins()
                        .stack_store(attr_name, attr_names_slot, (index * 8) as i32);

                    let value = self.lower_expr(&attribute.value)?;
                    self.scratch_push(value)?;
                    self.builder
                        .ins()
                        .stack_store(value, attr_values_slot, (index * 8) as i32);
                }

                let (class_ptr, class_len) = self.static_bytes(name.as_bytes())?;
                let count = self.builder.ins().iconst(self.ptr_ty, methods.len() as i64);
                let names_ptr = self.builder.ins().stack_addr(self.ptr_ty, names_slot, 0);
                let funcs_ptr = self.builder.ins().stack_addr(self.ptr_ty, funcs_slot, 0);
                let kinds_ptr = self.builder.ins().stack_addr(self.ptr_ty, kinds_slot, 0);
                let attr_count = self
                    .builder
                    .ins()
                    .iconst(self.ptr_ty, attributes.len() as i64);
                let attr_names_ptr = self
                    .builder
                    .ins()
                    .stack_addr(self.ptr_ty, attr_names_slot, 0);
                let attr_values_ptr =
                    self.builder
                        .ins()
                        .stack_addr(self.ptr_ty, attr_values_slot, 0);
                // Only the arrays that hold tagged values are registered as
                // scopes; `kinds` stores raw integer tags.
                let names_scope = self.open_scope(names_ptr, methods.len())?;
                let funcs_scope = self.open_scope(funcs_ptr, methods.len())?;
                let attr_names_scope = self.open_scope(attr_names_ptr, attributes.len())?;
                let attr_values_scope = self.open_scope(attr_values_ptr, attributes.len())?;
                let bases_ptr = self.builder.ins().stack_addr(self.ptr_ty, bases_slot, 0);
                let bases_scope = self.open_scope(bases_ptr, bases.len())?;
                let class = if bases.len() <= 1 && metaclass.is_none() {
                    // The single-base fast path: one base value or `None`.
                    let base = if bases.is_empty() {
                        self.none()
                    } else {
                        self.builder.ins().stack_load(types::I64, bases_slot, 0)
                    };
                    let id = self.runtime.class_new;
                    self.call_rt(
                        id,
                        &[
                            class_ptr,
                            class_len,
                            base,
                            count,
                            names_ptr,
                            funcs_ptr,
                            kinds_ptr,
                            attr_count,
                            attr_names_ptr,
                            attr_values_ptr,
                        ],
                    )?
                } else {
                    let base_count = self.builder.ins().iconst(self.ptr_ty, bases.len() as i64);
                    let id = self.runtime.class_new_multi;
                    self.call_rt(
                        id,
                        &[
                            class_ptr,
                            class_len,
                            bases_ptr,
                            base_count,
                            metaclass_value,
                            names_ptr,
                            funcs_ptr,
                            kinds_ptr,
                            count,
                            attr_names_ptr,
                            attr_values_ptr,
                            attr_count,
                        ],
                    )?
                };
                self.close_scope(bases_scope);
                self.close_scope(attr_values_scope);
                self.close_scope(attr_names_scope);
                self.close_scope(funcs_scope);
                self.close_scope(names_scope);
                self.clear_stack_array(bases_slot, bases.len())?;
                self.clear_stack_array(attr_values_slot, attributes.len())?;
                self.clear_stack_array(attr_names_slot, attributes.len())?;
                self.clear_stack_array(funcs_slot, methods.len())?;
                self.clear_stack_array(names_slot, methods.len())?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                let var = self.local_var(*target)?;
                self.define_var(var, class)?;
            }
            StmtKind::SetAttr {
                object,
                name,
                value,
            } => {
                // Python evaluates the right-hand side first, then the target
                // object. Both intermediate values must survive the calls that
                // may raise, so they are parked in variables.
                let value = self.lower_expr(value)?;
                let value_holder = self.temp_var()?;
                self.define_var(value_holder, value)?;
                let object = self.lower_expr(object)?;
                let object_holder = self.temp_var()?;
                self.define_var(object_holder, object)?;

                let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
                let object = self.builder.use_var(object_holder);
                let value = self.builder.use_var(value_holder);
                let cache = self.site_cache()?;
                let id = self.runtime.setattr_ic;
                let _ = self.call_rt(id, &[object, name_ptr, name_len, value, cache])?;
                self.emit_exc_check()?;
            }
            StmtKind::Unpack { targets, value } => {
                // `a, b = b, a` / `a, b = 0, 1`: when the right-hand side is a
                // literal tuple/list of the same length and every target is a
                // plain local/cell binding, evaluate each element once into a
                // rooted scratch slot and bind left to right. This keeps
                // CPython's evaluation/binding order without allocating the
                // intermediate tuple or calling the unpack runtime.
                let literal_items = match &value.kind {
                    ExprKind::Tuple(items) | ExprKind::List(items) => Some(items.as_slice()),
                    _ => None,
                };
                let simple_targets = targets
                    .iter()
                    .all(|target| matches!(target, UnpackTarget::Name(_) | UnpackTarget::Cell(_)));
                match literal_items {
                    Some(items) if simple_targets && targets.len() == items.len() => {
                        let mark = self.scratch_mark();
                        let mut values = Vec::with_capacity(items.len());
                        for item in items {
                            let item_value = self.lower_expr(item)?;
                            self.scratch_push(item_value)?;
                            values.push(item_value);
                        }
                        for (target, item_value) in targets.iter().zip(values) {
                            match target {
                                UnpackTarget::Name(local) => {
                                    let var = self.local_var(*local)?;
                                    self.define_var(var, item_value)?;
                                }
                                UnpackTarget::Cell(local) => {
                                    let var = self.local_var(*local)?;
                                    let cell = self.builder.use_var(var);
                                    let id = self.runtime.cell_set;
                                    self.call_void(id, &[cell, item_value]);
                                }
                                _ => {
                                    return Err(CodegenError::new(
                                        "internal error: filtered unpack target",
                                    ));
                                }
                            }
                        }
                        self.scratch_release(mark)?;
                    }
                    // `self.a, self.b = a, b`: same elimination for targets
                    // that evaluate a receiver. Every element is parked before
                    // the first target binds, as CPython's stack does.
                    Some(items)
                        if targets.len() == items.len()
                            && !targets.iter().any(|target| {
                                matches!(target, UnpackTarget::Star(_) | UnpackTarget::Nested(_))
                            }) =>
                    {
                        let mut holders = Vec::with_capacity(items.len());
                        for item in items {
                            let item_value = self.lower_expr(item)?;
                            let holder = self.temp_var()?;
                            self.define_var(holder, item_value)?;
                            holders.push(holder);
                        }
                        for (target, holder) in targets.iter().zip(holders) {
                            let item_value = self.builder.use_var(holder);
                            self.bind_unpack_target(target, item_value)?;
                        }
                    }
                    _ => {
                        let lowered_variant = if literal_items.is_none() && simple_targets {
                            self.try_lower_multi_return_unpack(targets.as_slice(), value)?
                        } else {
                            false
                        };
                        if !lowered_variant {
                            let value = self.lower_expr(value)?;
                            if literal_items.is_none() && simple_targets {
                                self.lower_unpack_fast(targets.as_slice(), value)?;
                            } else {
                                self.bind_unpack(targets.as_slice(), value)?;
                            }
                        }
                    }
                }
            }
            StmtKind::Return(value) => {
                // A frame object that outlives the call reports this line.
                self.sync_line()?;
                let mut handled_multi_return = false;
                if let Some(arity) = self.variant_arity {
                    let matching_items = match value {
                        Some(expr) => match &expr.kind {
                            ExprKind::Tuple(items) | ExprKind::List(items)
                                if items.len() == arity =>
                            {
                                Some(items.as_slice())
                            }
                            _ => None,
                        },
                        None => None,
                    };
                    if let Some(items) = matching_items {
                        let out_ptr = self.variant_out_ptr.ok_or_else(|| {
                            CodegenError::new(
                                "internal error: multi-return variant missing its out buffer",
                            )
                        })?;
                        for (index, item) in items.iter().enumerate() {
                            let item_value = self.lower_expr(item)?;
                            let offset = i32::try_from(index * 8).map_err(|_| {
                                CodegenError::new(
                                    "internal error: multi-return slot offset out of range",
                                )
                            })?;
                            self.builder
                                .ins()
                                .store(MemFlags::new(), item_value, out_ptr, offset);
                        }
                        let success = self
                            .builder
                            .ins()
                            .iconst(types::I64, MULTI_RETURN_SUCCESS_TAG);
                        self.define_var(self.ret_var, success)?;
                        self.emit_return()?;
                        handled_multi_return = true;
                    }
                }
                if !handled_multi_return {
                    let value = match value {
                        Some(expr) => self.lower_expr(expr)?,
                        None => self.none(),
                    };
                    self.define_var(self.ret_var, value)?;
                    self.emit_return()?;
                }
            }
            StmtKind::Break => {
                self.emit_break()?;
            }
            StmtKind::Continue => {
                self.emit_continue()?;
            }
            StmtKind::Pass => {}
            StmtKind::Yield { value } => {
                // A local slot or interned/global constant already roots the
                // yielded value; only a freshly computed expression needs a
                // scratch root across `hydro_yield_checked`.
                let needs_root = value
                    .as_ref()
                    .is_some_and(|expr| !expr_is_rooted_simple(expr));
                let value = match value {
                    Some(expr) => self.lower_expr(expr)?,
                    None => self.none(),
                };
                // Statement form: the value sent on resume is discarded.
                // `yield` in an expression position uses `ExprKind::Yield`
                // instead, which keeps the sent value.
                let mark = if needs_root {
                    let mark = self.scratch_mark();
                    self.scratch_push(value)?;
                    Some(mark)
                } else {
                    None
                };
                let id = self.runtime.yield_value;
                let sent = self.call_rt(id, &[value])?;
                if let Some(mark) = mark {
                    self.scratch_release(mark)?;
                }
                self.emit_yield_error_check(sent)?;
            }
            StmtKind::Raise { exc, msg, cause } => {
                self.lower_raise(*exc, msg.as_ref(), cause.as_ref())?;
            }
            StmtKind::Assert { test, msg } => {
                let condition = self.lower_expr(test)?;
                let passed = self.truthy_cond(condition)?;
                let failure = self.builder.create_block();
                let after = self.builder.create_block();
                self.builder.ins().brif(passed, after, &[], failure, &[]);
                self.switch_to(failure);
                // The message is evaluated only on failure and becomes the
                // `AssertionError` message (`assert x` has none).
                self.lower_raise(Some(ExcKind::AssertionError), msg.as_ref(), None)?;
                self.switch_to(after);
            }
            StmtKind::Delete { targets } => {
                for target in targets {
                    match target {
                        DeleteTarget::Cell(local) => {
                            let var = self.local_var(*local)?;
                            let cell = self.builder.use_var(var);
                            let none = self.none();
                            let id = self.runtime.cell_set;
                            self.call_void(id, &[cell, none]);
                        }
                        DeleteTarget::Name(local) => {
                            // Documented limitation: Hydro does not track unbound
                            // locals, so deleting a name clears its slot to
                            // `None` instead of making later reads raise
                            // `NameError`.
                            let var = self.local_var(*local)?;
                            let none = self.none();
                            self.define_var(var, none)?;
                            self.assigned_locals.remove(local);
                        }
                        DeleteTarget::Global { module, name } => {
                            let module_args = self.module_name_args(module)?;
                            let name_args = self.module_name_args(name)?;
                            let id = self.runtime.global_delete;
                            let _ = self.call_rt(
                                id,
                                &[module_args.0, module_args.1, name_args.0, name_args.1],
                            )?;
                            self.emit_exc_check()?;
                        }
                        DeleteTarget::Attr { object, name } => {
                            // The receiver must survive the name allocation,
                            // which may collect and raise.
                            let object = self.lower_expr(object)?;
                            let object_holder = self.temp_var()?;
                            self.define_var(object_holder, object)?;
                            let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
                            let object = self.builder.use_var(object_holder);
                            let id = self.runtime.delete_attr;
                            let _ = self.call_rt(id, &[object, name_ptr, name_len])?;
                            self.emit_exc_check()?;
                        }
                        DeleteTarget::Subscript { object, index } => {
                            // Python evaluates the receiver before the index;
                            // the receiver stays parked while the index runs.
                            let object = self.lower_expr(object)?;
                            let object_holder = self.temp_var()?;
                            self.define_var(object_holder, object)?;
                            let index = self.lower_expr(index)?;
                            let object = self.builder.use_var(object_holder);
                            let id = self.runtime.delete_subscript;
                            let _ = self.call_rt(id, &[object, index])?;
                            self.emit_exc_check()?;
                        }
                        DeleteTarget::Slice {
                            object,
                            start,
                            stop,
                            step,
                        } => {
                            let mark = self.scratch_mark();
                            let object = self.lower_expr(object)?;
                            self.scratch_push(object)?;
                            let start = self.lower_expr(start)?;
                            self.scratch_push(start)?;
                            let stop = self.lower_expr(stop)?;
                            self.scratch_push(stop)?;
                            let step = self.lower_expr(step)?;
                            self.scratch_push(step)?;
                            let id = self.runtime.delete_slice;
                            let _ = self.call_rt(id, &[object, start, stop, step])?;
                            self.scratch_release(mark)?;
                            self.emit_exc_check()?;
                        }
                    }
                }
            }
            StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            } => {
                self.lower_try(
                    body.as_slice(),
                    handlers.as_slice(),
                    else_body.as_slice(),
                    finally_body.as_slice(),
                )?;
            }
            StmtKind::TryStar {
                body,
                handlers,
                else_body,
                finally_body,
            } => {
                self.lower_try_star(
                    body.as_slice(),
                    handlers.as_slice(),
                    else_body.as_slice(),
                    finally_body.as_slice(),
                )?;
            }
        }
        if !self.terminated {
            self.release_statement_temps(temp_snapshot, scratch_snapshot)?;
        }
        self.current_line = previous_line;
        Ok(())
    }

    /// Plans the fused kernel for a simple positive-step range loop. The
    /// plan records the exact expected list/ASCII-str shapes of invariant
    /// receivers and the index offsets relative to the loop variable; `None`
    /// keeps the generic loop lowering (which remains fully correct).
    fn plan_kernel_loop(
        &mut self,
        var: LocalId,
        body: &[Stmt],
    ) -> Result<Option<KernelPlan>, CodegenError> {
        if !simple_fast_loop_body(body) {
            return Ok(None);
        }
        let mut used = std::collections::HashSet::new();
        let mut assigned = std::collections::HashSet::new();
        let mut subscript_locals = std::collections::HashSet::new();
        if !scan_fast_loop_body(body, &mut used, &mut assigned, &mut subscript_locals) {
            return Ok(None);
        }
        if assigned.contains(&var) {
            return Ok(None);
        }
        // Kernel bodies are straight-line local assignments followed by at
        // most one final subscript store. That makes a mid-iteration bailout
        // safe: re-running the iteration in the generic tail loop overwrites
        // the same locals before observing them, and no heap side effect has
        // happened yet.
        let Some((last, prefix)) = body.split_last() else {
            return Ok(None);
        };
        if !matches!(last.kind, StmtKind::SetSubscript { .. }) {
            return Ok(None);
        }
        if !prefix
            .iter()
            .all(|stmt| matches!(stmt.kind, StmtKind::Assign { .. }))
        {
            return Ok(None);
        }
        for (index, stmt) in prefix.iter().enumerate() {
            if let StmtKind::Assign { target, value } = &stmt.kind {
                if kernel_expr_reads_local(value, *target) {
                    return Ok(None);
                }
                for earlier in &prefix[..index] {
                    if let StmtKind::Assign { value, .. } = &earlier.kind {
                        if kernel_expr_reads_local(value, *target) {
                            return Ok(None);
                        }
                    }
                }
            }
        }
        let mut plan = KernelPlan {
            views: HashMap::new(),
            assigned: Vec::new(),
        };
        for stmt in body {
            if !self.plan_kernel_stmt(stmt, var, &mut plan) {
                return Ok(None);
            }
        }
        if plan
            .views
            .keys()
            .any(|id| assigned.contains(id) || *id == var)
        {
            return Ok(None);
        }
        let mut assigned_ids: Vec<LocalId> = assigned.into_iter().collect();
        assigned_ids.sort_unstable();
        plan.assigned = assigned_ids;
        Ok(Some(plan))
    }

    fn plan_kernel_view(
        &mut self,
        plan: &mut KernelPlan,
        id: LocalId,
        kind: KernelViewKind,
        offsets: (i64, i64),
        one_char: bool,
    ) -> bool {
        let entry = plan.views.entry(id).or_insert(KernelViewPlan {
            kind,
            min_offset: offsets.0,
            max_offset: offsets.1,
            one_char,
        });
        if entry.kind != kind {
            return false;
        }
        entry.min_offset = entry.min_offset.min(offsets.0);
        entry.max_offset = entry.max_offset.max(offsets.1);
        entry.one_char |= one_char;
        true
    }

    fn kernel_index_offsets(&self, expr: &Expr, var: LocalId) -> Option<(i64, i64)> {
        match &expr.kind {
            ExprKind::Local(id) if *id == var => Some((0, 0)),
            ExprKind::Bin {
                op: BinOp::Sub,
                lhs,
                rhs,
            } if matches!(&lhs.kind, ExprKind::Local(id) if *id == var) => match &rhs.kind {
                ExprKind::Const(Const::Int(value)) if *value >= 0 => Some((-*value, -*value)),
                _ => None,
            },
            ExprKind::Bin {
                op: BinOp::Add,
                lhs,
                rhs,
            } if matches!(&lhs.kind, ExprKind::Local(id) if *id == var) => match &rhs.kind {
                ExprKind::Const(Const::Int(value)) if *value >= 0 => Some((*value, *value)),
                _ => None,
            },
            _ => None,
        }
    }

    fn plan_kernel_expr(&mut self, expr: &Expr, var: LocalId, plan: &mut KernelPlan) -> bool {
        match &expr.kind {
            ExprKind::Local(_) => true,
            ExprKind::Const(Const::Int(_) | Const::Bool(_) | Const::None) => true,
            ExprKind::Bin { op, lhs, rhs } => match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul => {
                    self.plan_kernel_expr(lhs, var, plan) && self.plan_kernel_expr(rhs, var, plan)
                }
                BinOp::Eq | BinOp::Ne => match (&lhs.kind, &rhs.kind) {
                    (ExprKind::Local(id), ExprKind::Subscript { object, index }) => {
                        let object_id = match &object.kind {
                            ExprKind::Local(object_id) => *object_id,
                            _ => return false,
                        };
                        let Some(offsets) = self.kernel_index_offsets(index, var) else {
                            return false;
                        };
                        self.plan_kernel_view(plan, *id, KernelViewKind::Str, (0, 0), true)
                            && self.plan_kernel_view(
                                plan,
                                object_id,
                                KernelViewKind::Str,
                                offsets,
                                false,
                            )
                    }
                    (ExprKind::Subscript { object, index }, ExprKind::Local(id)) => {
                        let object_id = match &object.kind {
                            ExprKind::Local(object_id) => *object_id,
                            _ => return false,
                        };
                        let Some(offsets) = self.kernel_index_offsets(index, var) else {
                            return false;
                        };
                        self.plan_kernel_view(plan, *id, KernelViewKind::Str, (0, 0), true)
                            && self.plan_kernel_view(
                                plan,
                                object_id,
                                KernelViewKind::Str,
                                offsets,
                                false,
                            )
                    }
                    _ => false,
                },
                _ => false,
            },
            ExprKind::IfExp { test, then, orelse } => {
                self.plan_kernel_expr(test, var, plan)
                    && self.plan_kernel_expr(then, var, plan)
                    && self.plan_kernel_expr(orelse, var, plan)
            }
            ExprKind::Subscript { object, index } => {
                let object_id = match &object.kind {
                    ExprKind::Local(object_id) => *object_id,
                    _ => return false,
                };
                let Some(offsets) = self.kernel_index_offsets(index, var) else {
                    return false;
                };
                self.plan_kernel_view(plan, object_id, KernelViewKind::List, offsets, false)
            }
            ExprKind::Call { callee, args } => match callee {
                Callee::Builtin(Builtin::Min | Builtin::Max) => {
                    if !(3..=4).contains(&args.len()) {
                        return false;
                    }
                    if !matches!(args[args.len() - 1].kind, ExprKind::Const(Const::None)) {
                        return false;
                    }
                    args[..args.len() - 1]
                        .iter()
                        .all(|arg| self.plan_kernel_expr(arg, var, plan))
                }
                Callee::Builtin(Builtin::Len) if args.len() == 1 => {
                    self.plan_kernel_expr(&args[0], var, plan)
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn plan_kernel_stmt(&mut self, stmt: &Stmt, var: LocalId, plan: &mut KernelPlan) -> bool {
        match &stmt.kind {
            StmtKind::Assign { target, value } => {
                *target != var && self.plan_kernel_expr(value, var, plan)
            }
            StmtKind::SetSubscript {
                object,
                index,
                value,
            } => {
                let object_id = match &object.kind {
                    ExprKind::Local(object_id) => *object_id,
                    _ => return false,
                };
                let Some(offsets) = self.kernel_index_offsets(index, var) else {
                    return false;
                };
                self.plan_kernel_view(plan, object_id, KernelViewKind::List, offsets, false)
                    && self.plan_kernel_expr(value, var, plan)
            }
            _ => false,
        }
    }

    fn kernel_index(
        &mut self,
        expr: &Expr,
        var: LocalId,
        payload: Value,
    ) -> Result<(Value, Value), CodegenError> {
        let payload_value = match &expr.kind {
            ExprKind::Local(id) if *id == var => payload,
            ExprKind::Bin {
                op: BinOp::Sub,
                lhs,
                rhs,
            } if matches!(&lhs.kind, ExprKind::Local(id) if *id == var) => match &rhs.kind {
                ExprKind::Const(Const::Int(value)) => self.builder.ins().iadd_imm(payload, -*value),
                _ => return Err(CodegenError::new("internal error: kernel index shape")),
            },
            ExprKind::Bin {
                op: BinOp::Add,
                lhs,
                rhs,
            } if matches!(&lhs.kind, ExprKind::Local(id) if *id == var) => match &rhs.kind {
                ExprKind::Const(Const::Int(value)) => self.builder.ins().iadd_imm(payload, *value),
                _ => return Err(CodegenError::new("internal error: kernel index shape")),
            },
            _ => return Err(CodegenError::new("internal error: kernel index shape")),
        };
        let tagged = self.builder.ins().ishl_imm(payload_value, INT_TAG_SHIFT);
        Ok((payload_value, tagged))
    }

    /// Emits an unconditional transfer from a kernel guard failure to the
    /// shared generic tail loop, resuming this iteration at `payload`.
    fn emit_kernel_bailout(&mut self, payload: Value) -> Result<(), CodegenError> {
        let var = self
            .kernel_fallback_var
            .ok_or_else(|| CodegenError::new("internal error: kernel bailout target missing"))?;
        let block = self
            .kernel_fallback_block
            .ok_or_else(|| CodegenError::new("internal error: kernel bailout block missing"))?;
        let tagged = self.builder.ins().ishl_imm(payload, INT_TAG_SHIFT);
        self.builder.def_var(var, tagged);
        self.jump(block);
        Ok(())
    }

    fn kernel_bail_block(&mut self) -> Block {
        self.builder.create_block()
    }

    fn kernel_subscript(
        &mut self,
        object: &Expr,
        index: &Expr,
        var: LocalId,
        payload: Value,
        kind: KernelViewKind,
    ) -> Result<Value, CodegenError> {
        let id = match &object.kind {
            ExprKind::Local(id) => *id,
            _ => {
                return Err(CodegenError::new(
                    "internal error: kernel subscript receiver",
                ))
            }
        };
        let view = self
            .fast_view_for(id)
            .ok_or_else(|| CodegenError::new("internal error: missing kernel view"))?;
        let (position, _tagged_index) = self.kernel_index(index, var, payload)?;
        let obj_ptr = self.builder.use_var(view.obj_ptr);
        let ptr = self.load_word(obj_ptr, OBJ_FAST_PTR_OFFSET);
        let len = self.load_word(obj_ptr, OBJ_FAST_LEN_OFFSET);
        let in_bounds = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, position, len);
        let fail = self.kernel_bail_block();
        let fast = self.builder.create_block();
        self.builder.ins().brif(in_bounds, fast, &[], fail, &[]);
        self.switch_to(fail);
        self.emit_kernel_bailout(payload)?;
        self.switch_to(fast);
        match kind {
            KernelViewKind::List => {
                let offset = self.builder.ins().ishl_imm(position, 3);
                let addr = self.builder.ins().iadd(ptr, offset);
                Ok(self.load_word(addr, 0))
            }
            KernelViewKind::Str => {
                let addr = self.builder.ins().iadd(ptr, position);
                let code = self.load_byte_u64(addr, 0);
                let cache_addr = self.builder.use_var(self.char_cache_var);
                let slot_offset = self.builder.ins().ishl_imm(code, 3);
                let slot_addr = self.builder.ins().iadd(cache_addr, slot_offset);
                let cached = self.load_word(slot_addr, 0);
                let hit = self.builder.ins().icmp_imm(IntCC::NotEqual, cached, 0);
                let miss = self.kernel_bail_block();
                let ok = self.builder.create_block();
                self.builder.ins().brif(hit, ok, &[], miss, &[]);
                self.switch_to(miss);
                self.emit_kernel_bailout(payload)?;
                self.switch_to(ok);
                Ok(cached)
            }
        }
    }

    fn kernel_char_condition(
        &mut self,
        char_expr: &Expr,
        subscript: &Expr,
        var: LocalId,
        payload: Value,
    ) -> Result<Value, CodegenError> {
        let char_id = match &char_expr.kind {
            ExprKind::Local(id) => *id,
            _ => return Err(CodegenError::new("internal error: kernel char equality")),
        };
        let (object, index) = match &subscript.kind {
            ExprKind::Subscript { object, index } => (object, index),
            _ => return Err(CodegenError::new("internal error: kernel char equality")),
        };
        let object_id = match &object.kind {
            ExprKind::Local(id) => *id,
            _ => return Err(CodegenError::new("internal error: kernel char equality")),
        };
        let str_view = self
            .fast_view_for(object_id)
            .ok_or_else(|| CodegenError::new("internal error: missing str view"))?;
        let (position, _tagged_index) = self.kernel_index(index, var, payload)?;
        let obj_ptr = self.builder.use_var(str_view.obj_ptr);
        let ptr = self.load_word(obj_ptr, OBJ_FAST_PTR_OFFSET);
        let len = self.load_word(obj_ptr, OBJ_FAST_LEN_OFFSET);
        let in_bounds = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, position, len);
        let fail = self.kernel_bail_block();
        let fast = self.builder.create_block();
        self.builder.ins().brif(in_bounds, fast, &[], fail, &[]);
        self.switch_to(fail);
        self.emit_kernel_bailout(payload)?;
        self.switch_to(fast);
        let addr = self.builder.ins().iadd(ptr, position);
        let rhs_byte = self.load_byte_u64(addr, 0);
        let char_code = self
            .fast_loop
            .as_ref()
            .and_then(|state| state.char_codes.get(&char_id).copied());
        let lhs_byte = match char_code {
            Some(var) => self.builder.use_var(var),
            None => {
                let char_view = self
                    .fast_view_for(char_id)
                    .ok_or_else(|| CodegenError::new("internal error: missing char view"))?;
                let lhs_ptr = self.builder.use_var(char_view.str_ptr);
                self.load_byte_u64(lhs_ptr, 0)
            }
        };
        Ok(self.builder.ins().icmp(IntCC::Equal, lhs_byte, rhs_byte))
    }

    fn kernel_char_equality(
        &mut self,
        char_expr: &Expr,
        subscript: &Expr,
        var: LocalId,
        payload: Value,
        is_eq: bool,
    ) -> Result<Value, CodegenError> {
        let condition = self.kernel_char_condition(char_expr, subscript, var, payload)?;
        let condition = if is_eq {
            condition
        } else {
            self.builder.ins().icmp_imm(IntCC::Equal, condition, 0)
        };
        let truthy = self.builder.ins().iconst(types::I64, TRUE_TAG);
        let falsy = self.builder.ins().iconst(types::I64, FALSE_TAG);
        Ok(self.builder.ins().select(condition, truthy, falsy))
    }

    /// Tagged-integer `+`/`-` with a small integer constant in a loop kernel.
    /// A tagged operand's low bits are zero, so the result is computed by
    /// adding the tagged delta directly; one signed bound check catches both
    /// overflow and promotion out of the tagged range. Any non-int or overflow
    /// bails out to the generic tail loop.
    fn lower_kernel_const_arith(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs_const: i64,
        payload: Value,
    ) -> Result<Value, CodegenError> {
        let delta = rhs_const << INT_TAG_SHIFT;
        let max_tagged = TAGGED_INT_MAX << INT_TAG_SHIFT;
        let join_fast = self.builder.create_block();
        let fail_tag = self.kernel_bail_block();
        let tag = self.builder.ins().band_imm(lhs, TAG_MASK);
        let is_int = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
        self.builder
            .ins()
            .brif(is_int, join_fast, &[], fail_tag, &[]);
        self.switch_to(fail_tag);
        self.emit_kernel_bailout(payload)?;
        self.switch_to(join_fast);
        let retag = self.builder.create_block();
        let fail_range = self.kernel_bail_block();
        let in_range = if delta >= 0 {
            let limit = max_tagged
                .checked_sub(delta)
                .ok_or_else(|| CodegenError::new("internal error: constant add overflow"))?;
            self.builder
                .ins()
                .icmp_imm(IntCC::SignedLessThanOrEqual, lhs, limit)
        } else {
            let lower_bound = i64::MIN
                .checked_sub(delta)
                .ok_or_else(|| CodegenError::new("internal error: constant add overflow"))?;
            self.builder
                .ins()
                .icmp_imm(IntCC::SignedGreaterThanOrEqual, lhs, lower_bound)
        };
        self.builder
            .ins()
            .brif(in_range, retag, &[], fail_range, &[]);
        self.switch_to(fail_range);
        self.emit_kernel_bailout(payload)?;
        self.switch_to(retag);
        let _ = op;
        Ok(self.builder.ins().iadd_imm(lhs, delta))
    }

    fn lower_kernel_arith(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs: Value,
        payload: Value,
    ) -> Result<Value, CodegenError> {
        let combined = self.builder.ins().bor(lhs, rhs);
        let tag = self.builder.ins().band_imm(combined, TAG_MASK);
        let operands_tagged = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
        let fast = self.builder.create_block();
        let fail_tag = self.kernel_bail_block();
        self.builder
            .ins()
            .brif(operands_tagged, fast, &[], fail_tag, &[]);
        self.switch_to(fail_tag);
        self.emit_kernel_bailout(payload)?;
        self.switch_to(fast);
        let a = self.builder.ins().sshr_imm(lhs, INT_TAG_SHIFT);
        let b = self.builder.ins().sshr_imm(rhs, INT_TAG_SHIFT);
        let (result, in_range) = match op {
            BinOp::Add | BinOp::Sub => {
                let result = if op == BinOp::Add {
                    self.builder.ins().iadd(a, b)
                } else {
                    self.builder.ins().isub(a, b)
                };
                let shifted = self.builder.ins().iadd_imm(result, TAGGED_INT_OFFSET);
                let ok = self.builder.ins().icmp_imm(
                    IntCC::UnsignedLessThanOrEqual,
                    shifted,
                    TAGGED_INT_SPAN,
                );
                (result, ok)
            }
            BinOp::Mul => {
                let (result, overflowed) = self.builder.ins().smul_overflow(a, b);
                let no_overflow = self.builder.ins().icmp_imm(IntCC::Equal, overflowed, 0);
                let shifted = self.builder.ins().iadd_imm(result, TAGGED_INT_OFFSET);
                let range = self.builder.ins().icmp_imm(
                    IntCC::UnsignedLessThanOrEqual,
                    shifted,
                    TAGGED_INT_SPAN,
                );
                let ok = self.builder.ins().band(no_overflow, range);
                (result, ok)
            }
            _ => return Err(CodegenError::new("internal error: kernel arithmetic op")),
        };
        let retag = self.builder.create_block();
        let fail_range = self.kernel_bail_block();
        self.builder
            .ins()
            .brif(in_range, retag, &[], fail_range, &[]);
        self.switch_to(fail_range);
        self.emit_kernel_bailout(payload)?;
        self.switch_to(retag);
        let tagged = self.builder.ins().ishl_imm(result, INT_TAG_SHIFT);
        Ok(tagged)
    }

    fn kernel_extremum(
        &mut self,
        builtin: Builtin,
        candidates: &[Value],
        payload: Value,
    ) -> Result<Value, CodegenError> {
        let mut combined = candidates[0];
        for candidate in &candidates[1..] {
            combined = self.builder.ins().bor(combined, *candidate);
        }
        let tag = self.builder.ins().band_imm(combined, TAG_MASK);
        let all_ints = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
        let fast = self.builder.create_block();
        let fail = self.kernel_bail_block();
        self.builder.ins().brif(all_ints, fast, &[], fail, &[]);
        self.switch_to(fail);
        self.emit_kernel_bailout(payload)?;
        self.switch_to(fast);
        let want_max = builtin == Builtin::Max;
        let cmp = if want_max {
            IntCC::SignedGreaterThan
        } else {
            IntCC::SignedLessThan
        };
        let mut best = candidates[0];
        for candidate in &candidates[1..] {
            let better = self.builder.ins().icmp(cmp, *candidate, best);
            best = self.builder.ins().select(better, *candidate, best);
        }
        Ok(best)
    }

    fn lower_kernel_expr(
        &mut self,
        expr: &Expr,
        var: LocalId,
        payload: Value,
    ) -> Result<Value, CodegenError> {
        match &expr.kind {
            ExprKind::Const(value) => self.lower_const(value),
            ExprKind::Local(id) => {
                if *id == var {
                    return Ok(self.builder.ins().ishl_imm(payload, INT_TAG_SHIFT));
                }
                if let Some(value) = self
                    .fast_loop
                    .as_ref()
                    .and_then(|state| state.kernel_values.get(id).copied())
                {
                    return Ok(value);
                }
                Ok(self.builder.use_var(self.local_var(*id)?))
            }
            ExprKind::Bin { op, lhs, rhs } => match op {
                BinOp::Eq | BinOp::Ne => match (&lhs.kind, &rhs.kind) {
                    (ExprKind::Local(_), ExprKind::Subscript { .. }) => {
                        self.kernel_char_equality(lhs, rhs, var, payload, *op == BinOp::Eq)
                    }
                    (ExprKind::Subscript { .. }, ExprKind::Local(_)) => {
                        self.kernel_char_equality(rhs, lhs, var, payload, *op == BinOp::Eq)
                    }
                    _ => Err(CodegenError::new("internal error: kernel equality shape")),
                },
                BinOp::Add | BinOp::Sub | BinOp::Mul => {
                    if *op != BinOp::Mul {
                        if let ExprKind::Const(Const::Int(constant)) = &rhs.kind {
                            let lhs_value = self.lower_kernel_expr(lhs, var, payload)?;
                            return self
                                .lower_kernel_const_arith(*op, lhs_value, *constant, payload);
                        }
                        if *op == BinOp::Add {
                            if let ExprKind::Const(Const::Int(constant)) = &lhs.kind {
                                let rhs_value = self.lower_kernel_expr(rhs, var, payload)?;
                                return self
                                    .lower_kernel_const_arith(*op, rhs_value, *constant, payload);
                            }
                        }
                    }
                    let lhs_value = self.lower_kernel_expr(lhs, var, payload)?;
                    let rhs_value = self.lower_kernel_expr(rhs, var, payload)?;
                    self.lower_kernel_arith(*op, lhs_value, rhs_value, payload)
                }
                _ => Err(CodegenError::new("internal error: kernel binary op")),
            },
            ExprKind::IfExp { test, then, orelse } => {
                let condition = match &test.kind {
                    ExprKind::Bin {
                        op: op @ (BinOp::Eq | BinOp::Ne),
                        lhs,
                        rhs,
                    } if matches!(
                        (&lhs.kind, &rhs.kind),
                        (ExprKind::Local(_), ExprKind::Subscript { .. })
                            | (ExprKind::Subscript { .. }, ExprKind::Local(_))
                    ) =>
                    {
                        let (char_expr, subscript, is_eq) = match (&lhs.kind, &rhs.kind) {
                            (ExprKind::Local(_), ExprKind::Subscript { .. }) => {
                                (&**lhs, &**rhs, *op == BinOp::Eq)
                            }
                            _ => (&**rhs, &**lhs, *op == BinOp::Eq),
                        };
                        let equal =
                            self.kernel_char_condition(char_expr, subscript, var, payload)?;
                        if is_eq {
                            equal
                        } else {
                            self.builder.ins().icmp_imm(IntCC::Equal, equal, 0)
                        }
                    }
                    _ => {
                        let value = self.lower_kernel_expr(test, var, payload)?;
                        self.truthy_cond_typed(test, value)?
                    }
                };
                let then_const = matches!(
                    then.kind,
                    ExprKind::Const(Const::Int(_) | Const::Bool(_) | Const::None)
                );
                let else_const = matches!(
                    orelse.kind,
                    ExprKind::Const(Const::Int(_) | Const::Bool(_) | Const::None)
                );
                if then_const && else_const {
                    let then_value = self.lower_kernel_expr(then, var, payload)?;
                    let else_value = self.lower_kernel_expr(orelse, var, payload)?;
                    return Ok(self.builder.ins().select(condition, then_value, else_value));
                }
                let then_block = self.builder.create_block();
                let else_block = self.builder.create_block();
                let after = self.builder.create_block();
                self.builder.append_block_param(after, types::I64);
                self.builder
                    .ins()
                    .brif(condition, then_block, &[], else_block, &[]);
                self.switch_to(then_block);
                let then_value = self.lower_kernel_expr(then, var, payload)?;
                self.builder
                    .ins()
                    .jump(after, &[ir::BlockArg::from(then_value)]);
                self.terminated = true;
                self.switch_to(else_block);
                let else_value = self.lower_kernel_expr(orelse, var, payload)?;
                self.builder
                    .ins()
                    .jump(after, &[ir::BlockArg::from(else_value)]);
                self.terminated = true;
                self.switch_to(after);
                self.block_param(after)
            }
            ExprKind::Subscript { object, index } => {
                self.kernel_subscript(object, index, var, payload, KernelViewKind::List)
            }
            ExprKind::Call { callee, args } => match callee {
                Callee::Builtin(builtin @ (Builtin::Min | Builtin::Max)) => {
                    let mut values = Vec::with_capacity(args.len() - 1);
                    for arg in &args[..args.len() - 1] {
                        values.push(self.lower_kernel_expr(arg, var, payload)?);
                    }
                    self.kernel_extremum(*builtin, &values, payload)
                }
                _ => Err(CodegenError::new("internal error: unsupported kernel call")),
            },
            _ => Err(CodegenError::new(
                "internal error: unsupported kernel expression",
            )),
        }
    }

    fn lower_kernel_stmt(
        &mut self,
        stmt: &Stmt,
        var: LocalId,
        payload: Value,
    ) -> Result<(), CodegenError> {
        match &stmt.kind {
            StmtKind::Assign { target, value } => {
                let value = self.lower_kernel_expr(value, var, payload)?;
                let local = self.local_var(*target)?;
                self.define_var(local, value)?;
                if let Some(state) = self.fast_loop.as_mut() {
                    state.kernel_values.insert(*target, value);
                }
            }
            StmtKind::SetSubscript {
                object,
                index,
                value,
            } => {
                let id = match &object.kind {
                    ExprKind::Local(id) => *id,
                    _ => return Err(CodegenError::new("internal error: kernel store receiver")),
                };
                let view = self
                    .fast_view_for(id)
                    .ok_or_else(|| CodegenError::new("internal error: missing store view"))?;
                let value = self.lower_kernel_expr(value, var, payload)?;
                let (position, _tagged_index) = self.kernel_index(index, var, payload)?;
                let value_tag = self.builder.ins().band_imm(value, TAG_MASK);
                let immediate = self
                    .builder
                    .ins()
                    .icmp_imm(IntCC::NotEqual, value_tag, TAG_HEAP);
                let obj_ptr = self.builder.use_var(view.obj_ptr);
                let ptr = self.load_word(obj_ptr, OBJ_FAST_PTR_OFFSET);
                let len = self.load_word(obj_ptr, OBJ_FAST_LEN_OFFSET);
                let in_bounds = self
                    .builder
                    .ins()
                    .icmp(IntCC::UnsignedLessThan, position, len);
                let guard = self.builder.ins().band(in_bounds, immediate);
                let fast = self.builder.create_block();
                let fail = self.kernel_bail_block();
                self.builder.ins().brif(guard, fast, &[], fail, &[]);
                self.switch_to(fail);
                self.emit_kernel_bailout(payload)?;
                self.switch_to(fast);
                let offset = self.builder.ins().ishl_imm(position, 3);
                let addr = self.builder.ins().iadd(ptr, offset);
                self.builder.ins().store(MemFlags::new(), value, addr, 0);
            }
            _ => {
                return Err(CodegenError::new(
                    "internal error: unsupported kernel statement",
                ))
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_for_range_kernel(
        &mut self,
        var: LocalId,
        step: Option<&'a Expr>,
        body: &'a [Stmt],
        start_value: Value,
        stop_value: Value,
        step_value: Value,
        step_const: Option<i64>,
        mark: usize,
        plan: KernelPlan,
    ) -> Result<(), CodegenError> {
        let local = self.local_var(var)?;
        let shared_after = self.builder.create_block();
        let kernel_entry = self.builder.create_block();
        let fallback = self.builder.create_block();
        let fallback_start_var = self.scratch_variable(types::I64);
        self.builder.def_var(fallback_start_var, start_value);

        let start_payload = self.builder.ins().sshr_imm(start_value, INT_TAG_SHIFT);
        let stop_payload = self.builder.ins().sshr_imm(stop_value, INT_TAG_SHIFT);
        let stop_var = self.scratch_variable(types::I64);
        let payload_var = self.scratch_variable(types::I64);
        self.builder.def_var(stop_var, stop_payload);
        self.builder.def_var(payload_var, start_payload);
        let step_payload_var = if step_const.is_none() {
            let step_payload = self.builder.ins().sshr_imm(step_value, INT_TAG_SHIFT);
            let var = self.scratch_variable(types::I64);
            self.builder.def_var(var, step_payload);
            Some(var)
        } else {
            None
        };

        // Entry guard: immediate integer bounds, positive step, no overflow of
        // the historical post-loop counter, no active line tracing, and every
        // planned view has the expected exact kind / sufficient length.
        let combined = self.builder.ins().bor(start_value, stop_value);
        let combined = self.builder.ins().bor(combined, step_value);
        let tag = self.builder.ins().band_imm(combined, TAG_MASK);
        let mut guard = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
        if let Some(step_var) = step_payload_var {
            let step_payload = self.builder.use_var(step_var);
            let positive = self
                .builder
                .ins()
                .icmp_imm(IntCC::SignedGreaterThan, step_payload, 0);
            guard = self.builder.ins().band(guard, positive);
        }
        let room = self.builder.ins().iadd_imm(stop_payload, -TAGGED_INT_MAX);
        let no_overflow = if let Some(constant) = step_const {
            let limit = TAGGED_INT_MAX.checked_sub(constant).ok_or_else(|| {
                CodegenError::new("internal error: range step outside tagged bounds")
            })?;
            self.builder
                .ins()
                .icmp_imm(IntCC::SignedLessThanOrEqual, stop_payload, limit)
        } else {
            let step_var = step_payload_var
                .ok_or_else(|| CodegenError::new("internal error: range step payload missing"))?;
            let step_payload = self.builder.use_var(step_var);
            let negative_step = self.builder.ins().ineg(step_payload);
            self.builder
                .ins()
                .icmp(IntCC::SignedLessThanOrEqual, room, negative_step)
        };
        guard = self.builder.ins().band(guard, no_overflow);
        let trace_addr = self.data_addr(self.runtime.trace_line_active);
        let trace_value = self.load_word(trace_addr, 0);
        let no_trace = self.builder.ins().icmp_imm(IntCC::Equal, trace_value, 0);
        guard = self.builder.ins().band(guard, no_trace);

        let mut view_ids: Vec<LocalId> = plan.views.keys().copied().collect();
        view_ids.sort_unstable();
        let mut views = HashMap::new();
        for id in view_ids {
            let plan_view = plan.views[&id];
            let view = self.emit_loop_view(id)?;
            let kind_ok = match plan_view.kind {
                KernelViewKind::List => self.builder.use_var(view.list_ok),
                KernelViewKind::Str => self.builder.use_var(view.str_ok),
            };
            let kind_ok = self.builder.ins().icmp_imm(IntCC::NotEqual, kind_ok, 0);
            guard = self.builder.ins().band(guard, kind_ok);
            if !plan_view.one_char {
                let required = self
                    .builder
                    .ins()
                    .iadd_imm(stop_payload, plan_view.max_offset);
                let view_len = self.builder.use_var(view.str_len);
                let long_enough =
                    self.builder
                        .ins()
                        .icmp(IntCC::SignedGreaterThanOrEqual, view_len, required);
                guard = self.builder.ins().band(guard, long_enough);
                if plan_view.min_offset < 0 {
                    let enough_start = self.builder.ins().icmp_imm(
                        IntCC::SignedGreaterThanOrEqual,
                        start_payload,
                        -plan_view.min_offset,
                    );
                    guard = self.builder.ins().band(guard, enough_start);
                }
            }
            if plan_view.one_char {
                let view_len = self.builder.use_var(view.str_len);
                let is_one = self.builder.ins().icmp_imm(IntCC::Equal, view_len, 1);
                guard = self.builder.ins().band(guard, is_one);
            }
            views.insert(id, view);
        }
        self.builder
            .ins()
            .brif(guard, kernel_entry, &[], fallback, &[]);

        self.switch_to(kernel_entry);
        self.scratch_release(mark)?;
        self.define_var(local, start_value)?;
        let mut char_codes = HashMap::new();
        let one_char_ids: Vec<LocalId> = plan
            .views
            .iter()
            .filter_map(|(id, view)| view.one_char.then_some(*id))
            .collect();
        for id in one_char_ids {
            let view = views[&id];
            let var = self.scratch_variable(types::I64);
            let ptr = self.builder.use_var(view.str_ptr);
            let code = self.load_byte_u64(ptr, 0);
            self.builder.def_var(var, code);
            char_codes.insert(id, var);
        }
        let count_var = if step_const == Some(1) {
            None
        } else {
            let var = self.scratch_variable(types::I64);
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.def_var(var, zero);
            Some(var)
        };
        let mut save_vars = vec![payload_var, stop_var];
        if let Some(var) = step_payload_var {
            save_vars.push(var);
        }
        if let Some(var) = count_var {
            save_vars.push(var);
        }
        for view in views.values() {
            if !save_vars.contains(&view.obj_ptr) {
                save_vars.push(view.obj_ptr);
            }
        }
        for var in char_codes.values() {
            if !save_vars.contains(var) {
                save_vars.push(*var);
            }
        }
        let save_slot = self.stack_array_slot(save_vars.len(), "kernel loop state")?;

        let condition = self.builder.create_block();
        let body_block = self.builder.create_block();
        self.builder.append_block_param(body_block, types::I64);
        let increment = self.builder.create_block();
        let kernel_exit = self.builder.create_block();
        self.jump(condition);
        self.switch_to(condition);
        let current = self.builder.use_var(payload_var);
        let limit = self.builder.use_var(stop_var);
        let go = self
            .builder
            .ins()
            .icmp(IntCC::SignedLessThan, current, limit);
        self.builder.ins().brif(
            go,
            body_block,
            &[ir::BlockArg::from(current)],
            kernel_exit,
            &[],
        );

        let mut dirty_locals = Vec::new();
        let mut dirty_seen = std::collections::HashSet::new();
        for id in plan.assigned.iter().copied() {
            let local = self.local_var(id)?;
            if let Some(index) = self.root_index(local) {
                if dirty_seen.insert(index) {
                    dirty_locals.push((index, local));
                }
            }
        }
        self.fast_loop = Some(FastLoopState {
            views,
            dirty_locals,
            dirty_seen,
            pending_scratch: Vec::new(),
            kernel_values: HashMap::new(),
            char_codes,
        });
        self.kernel_fallback_var = Some(fallback_start_var);
        self.kernel_fallback_block = Some(fallback);

        self.switch_to(body_block);
        if let Some(state) = self.fast_loop.as_mut() {
            state.kernel_values.clear();
        }
        let iteration_payload = self.block_param(body_block)?;
        let line = self.current_line;
        for stmt in body {
            self.current_line = stmt.line;
            self.lower_kernel_stmt(stmt, var, iteration_payload)?;
        }
        self.current_line = line;
        if !self.terminated {
            self.jump(increment);
        }

        self.switch_to(increment);
        let current = self.builder.use_var(payload_var);
        let next = if let Some(constant) = step_const {
            self.builder.ins().iadd_imm(current, constant)
        } else {
            let step_var = step_payload_var
                .ok_or_else(|| CodegenError::new("internal error: range step payload missing"))?;
            let step_current = self.builder.use_var(step_var);
            self.builder.ins().iadd(current, step_current)
        };
        self.builder.def_var(payload_var, next);
        let due = if let Some(counter) = count_var {
            let count = self.builder.use_var(counter);
            let count = self.builder.ins().iadd_imm(count, 1);
            self.builder.def_var(counter, count);
            let low = self.builder.ins().band_imm(count, 63);
            self.builder.ins().icmp_imm(IntCC::Equal, low, 0)
        } else {
            let low = self.builder.ins().band_imm(next, 63);
            self.builder.ins().icmp_imm(IntCC::Equal, low, 0)
        };
        let poll = self.builder.create_block();
        self.builder.ins().brif(due, poll, &[], condition, &[]);
        // Safepoint chunk boundary: spill the untagged loop state into an
        // explicit stack slot, call the collector, then reload fresh SSA
        // values. No SSA value used by the inner loop is live across the call,
        // so the hot loop stays in registers.
        self.switch_to(poll);
        for (index, var) in save_vars.iter().enumerate() {
            let value = self.builder.use_var(*var);
            self.builder
                .ins()
                .stack_store(value, save_slot, (index * 8) as i32);
        }
        let safepoint = self.runtime.safepoint;
        self.call_void(safepoint, &[]);
        for (index, var) in save_vars.iter().enumerate() {
            let value = self
                .builder
                .ins()
                .stack_load(types::I64, save_slot, (index * 8) as i32);
            self.builder.def_var(*var, value);
        }
        let trace_addr = self.data_addr(self.runtime.trace_line_active);
        let trace_value = self.load_word(trace_addr, 0);
        let tracing = self.builder.ins().icmp_imm(IntCC::NotEqual, trace_value, 0);
        let resume = self.builder.create_block();
        let bail = self.builder.create_block();
        self.builder.ins().brif(tracing, bail, &[], resume, &[]);
        self.switch_to(bail);
        let current_payload = self.builder.use_var(payload_var);
        let tagged = self.builder.ins().ishl_imm(current_payload, INT_TAG_SHIFT);
        let fallback_var = self
            .kernel_fallback_var
            .ok_or_else(|| CodegenError::new("internal error: kernel bailout target missing"))?;
        let fallback_block = self
            .kernel_fallback_block
            .ok_or_else(|| CodegenError::new("internal error: kernel bailout block missing"))?;
        self.builder.def_var(fallback_var, tagged);
        self.jump(fallback_block);
        self.switch_to(resume);
        if let Some(counter) = count_var {
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.def_var(counter, zero);
        }
        self.jump(condition);

        self.switch_to(kernel_exit);
        if self.fast_loop.is_some() {
            let next_payload = self.builder.use_var(payload_var);
            let next_tagged = self.builder.ins().ishl_imm(next_payload, INT_TAG_SHIFT);
            self.define_var(local, next_tagged)?;
            self.fast_flush_roots()?;
            self.fast_loop = None;
        }
        self.jump(shared_after);

        self.switch_to(fallback);
        if self.fast_loop.is_some() {
            self.fast_flush_roots()?;
            self.fast_clear_pending_roots()?;
            self.fast_loop = None;
        }
        self.kernel_fallback_var = None;
        self.kernel_fallback_block = None;
        let fallback_start = self.builder.use_var(fallback_start_var);
        self.lower_for_range_values(
            var,
            step,
            body,
            &[],
            fallback_start,
            stop_value,
            step_value,
            mark,
        )?;
        self.jump(shared_after);
        self.switch_to(shared_after);
        Ok(())
    }

    fn lower_for_range(
        &mut self,
        var: LocalId,
        start: &'a Expr,
        stop: &'a Expr,
        step: Option<&'a Expr>,
        body: &'a [Stmt],
        else_body: &'a [Stmt],
    ) -> Result<(), CodegenError> {
        let statically_zero = match step {
            Some(expr) => matches!(
                &expr.kind,
                ExprKind::Const(Const::Int(0)) | ExprKind::Const(Const::Bool(false))
            ),
            None => false,
        };
        let mark = self.scratch_mark();
        let start_value = self.lower_expr(start)?;
        self.scratch_push(start_value)?;
        let stop_value = self.lower_expr(stop)?;
        self.scratch_push(stop_value)?;
        let step_value = match step {
            Some(expr) => {
                let value = self.lower_expr(expr)?;
                self.scratch_push(value)?;
                value
            }
            None => self.tagged_int(8),
        };
        let fast_direction = match step {
            None => Some(true),
            Some(expr) => match &expr.kind {
                ExprKind::Const(Const::Int(value)) if *value > 0 => Some(true),
                ExprKind::Const(Const::Int(value)) if *value < 0 => Some(false),
                ExprKind::Const(Const::Bool(true)) => Some(true),
                ExprKind::Const(Const::Bool(false)) => Some(false),
                _ => None,
            },
        };
        if !statically_zero && fast_direction == Some(true) && else_body.is_empty() {
            let step_const = match step {
                None => Some(1),
                Some(expr) => match &expr.kind {
                    ExprKind::Const(Const::Int(value)) if *value > 0 => Some(*value),
                    _ => None,
                },
            };
            if let Some(plan) = self.plan_kernel_loop(var, body)? {
                return self.lower_for_range_kernel(
                    var,
                    step,
                    body,
                    start_value,
                    stop_value,
                    step_value,
                    step_const,
                    mark,
                    plan,
                );
            }
        }
        self.lower_for_range_values(
            var,
            step,
            body,
            else_body,
            start_value,
            stop_value,
            step_value,
            mark,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_for_range_values(
        &mut self,
        var: LocalId,
        step: Option<&'a Expr>,
        body: &'a [Stmt],
        else_body: &'a [Stmt],
        start_value: Value,
        stop_value: Value,
        step_value: Value,
        mark: usize,
    ) -> Result<(), CodegenError> {
        let local = self.local_var(var)?;
        let statically_zero = match step {
            Some(expr) => matches!(
                &expr.kind,
                ExprKind::Const(Const::Int(0)) | ExprKind::Const(Const::Bool(false))
            ),
            None => false,
        };
        if statically_zero {
            let message = self.str_const("range() arg 3 must not be zero")?;
            let tag = self
                .builder
                .ins()
                .iconst(types::I32, ExcKind::ValueError.tag() as i64);
            let id = self.runtime.raise;
            self.call_rt(id, &[tag, message])?;
            let target = self.exc_target;
            self.emit_jump_exc_target(target)?;
            self.scratch_release(mark)?;
            return Ok(());
        }

        // `range()` rejects a zero step before entering the loop.
        let is_zero = self.builder.ins().icmp_imm(IntCC::Equal, step_value, 0);
        let zero_block = self.builder.create_block();
        let ready_block = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_zero, zero_block, &[], ready_block, &[]);
        self.switch_to(zero_block);
        let message = self.str_const("range() arg 3 must not be zero")?;
        let tag = self
            .builder
            .ins()
            .iconst(types::I32, ExcKind::ValueError.tag() as i64);
        let id = self.runtime.raise;
        self.call_rt(id, &[tag, message])?;
        let target = self.exc_target;
        self.emit_jump_exc_target(target)?;
        self.switch_to(ready_block);

        let start_var = self.temp_var()?;
        let stop_var = self.temp_var()?;
        let step_var = self.temp_var()?;
        // The counter is a private slot: the body may rebind the user-visible
        // loop variable (`for i in range(n): i = ...`), and CPython still keeps
        // iterating from the internal index. Reusing the user local as the
        // counter would make such a loop depend on the body's last assignment
        // and can never terminate.
        let counter_var = self.temp_var()?;
        self.define_var(start_var, start_value)?;
        self.define_var(stop_var, stop_value)?;
        self.define_var(step_var, step_value)?;
        self.define_var(counter_var, start_value)?;
        self.define_var(local, start_value)?;
        // The bounds now live in permanent root slots.
        self.scratch_release(mark)?;

        let condition_generic = self.builder.create_block();
        let positive = self.builder.create_block();
        let negative = self.builder.create_block();
        let condition_fast = self.builder.create_block();
        let body_block = self.builder.create_block();
        self.builder.append_block_param(body_block, types::I64);
        let increment = self.builder.create_block();
        let loop_exit = self.builder.create_block();
        // Normal exhaustion enters `else`; `break` jumps to `after`, skipping
        // it. Loops without `else` keep their original shape.
        let has_else = !else_body.is_empty();
        let after = self.builder.create_block();
        let else_block = if has_else {
            self.builder.create_block()
        } else {
            after
        };

        let handler_depth = self.capture_handler_depth()?;

        // Hoist loop-invariant heap views and enable deferred shadow-root
        // updates for simple innermost range loops. Nested loops keep the
        // normal eager-root lowering for the outer body.
        let fast_loop_allowed = self.fast_loop.is_none() && simple_fast_loop_body(body);
        if fast_loop_allowed {
            let mut used = std::collections::HashSet::new();
            let mut assigned = std::collections::HashSet::new();
            let mut subscript_locals = std::collections::HashSet::new();
            let ok = scan_fast_loop_body(body, &mut used, &mut assigned, &mut subscript_locals);
            if ok {
                let mut view_ids: Vec<LocalId> = used
                    .iter()
                    .copied()
                    .filter(|id| !assigned.contains(id))
                    .collect();
                view_ids.sort_unstable();
                let mut views = HashMap::new();
                for id in view_ids {
                    let view = self.emit_loop_view(id)?;
                    views.insert(id, view);
                }
                let mut dirty_locals = Vec::new();
                let mut dirty_seen = std::collections::HashSet::new();
                let mut dirty_ids: Vec<LocalId> = assigned.iter().copied().collect();
                dirty_ids.push(var);
                dirty_ids.sort_unstable();
                dirty_ids.dedup();
                for id in dirty_ids {
                    if let Ok(local) = self.local_var(id) {
                        if let Some(index) = self.root_index(local) {
                            if dirty_seen.insert(index) {
                                dirty_locals.push((index, local));
                            }
                        }
                    }
                }
                self.fast_loop = Some(FastLoopState {
                    views,
                    dirty_locals,
                    dirty_seen,
                    pending_scratch: Vec::new(),
                    kernel_values: HashMap::new(),
                    char_codes: HashMap::new(),
                });
            }
        }

        // Fast tagged-int loop when the step direction is statically known
        // (the overwhelmingly common `range(...)`/`range(..., step)`) and the
        // entry bounds are tagged immediates. The condition compares untagged
        // payloads and the increment adds payloads with one unsigned range
        // check; overflow or a big-int bound transitions to the generic
        // checked loop without duplicating the body.
        let fast_direction = match step {
            None => Some(true),
            Some(expr) => match &expr.kind {
                ExprKind::Const(Const::Int(value)) if *value > 0 => Some(true),
                ExprKind::Const(Const::Int(value)) if *value < 0 => Some(false),
                ExprKind::Const(Const::Bool(true)) => Some(true),
                ExprKind::Const(Const::Bool(false)) => Some(false),
                _ => None,
            },
        };
        let fast_mode = self.scratch_variable(types::I8);
        let counter_payload = self.scratch_variable(types::I64);
        let stop_payload = self.scratch_variable(types::I64);
        let step_payload = self.scratch_variable(types::I64);
        let generic_init = self.builder.create_block();
        let fast_init = self.builder.create_block();
        if let Some(fast_positive) = fast_direction {
            let combined = self.builder.ins().bor(start_value, stop_value);
            let combined = self.builder.ins().bor(combined, step_value);
            let tag = self.builder.ins().band_imm(combined, TAG_MASK);
            let all_ints = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
            self.builder
                .ins()
                .brif(all_ints, fast_init, &[], generic_init, &[]);

            self.switch_to(fast_init);
            let start_payload = self.builder.ins().sshr_imm(start_value, INT_TAG_SHIFT);
            let stop_value_payload = self.builder.ins().sshr_imm(stop_value, INT_TAG_SHIFT);
            let step_value_payload = self.builder.ins().sshr_imm(step_value, INT_TAG_SHIFT);
            self.builder.def_var(counter_payload, start_payload);
            self.builder.def_var(stop_payload, stop_value_payload);
            self.builder.def_var(step_payload, step_value_payload);
            let on = self.builder.ins().iconst(types::I64, 1);
            self.builder.def_var(fast_mode, on);
            self.jump(condition_fast);
            self.switch_to(condition_fast);
            let current = self.builder.use_var(counter_payload);
            let limit = self.builder.use_var(stop_payload);
            let code = if fast_positive {
                IntCC::SignedLessThan
            } else {
                IntCC::SignedGreaterThan
            };
            let go = self.builder.ins().icmp(code, current, limit);
            let current_tagged = self.builder.ins().ishl_imm(current, INT_TAG_SHIFT);
            self.builder.ins().brif(
                go,
                body_block,
                &[ir::BlockArg::from(current_tagged)],
                loop_exit,
                &[],
            );
        } else {
            self.jump(generic_init);
        }

        // Generic checked loop: direction and comparisons go through the
        // guarded int fast paths and fall back to the dynamic operators for
        // big/typed-dynamic bounds.
        self.switch_to(generic_init);
        let off = self.builder.ins().iconst(types::I64, 0);
        self.builder.def_var(fast_mode, off);
        self.jump(condition_generic);
        self.switch_to(condition_generic);
        let step_current = self.builder.use_var(step_var);
        let zero = self.tagged_int(0);
        let positive_step = self.lower_int_comparison(BinOp::Gt, step_current, zero)?;
        let direction = self.truthy_cond(positive_step)?;
        self.builder
            .ins()
            .brif(direction, positive, &[], negative, &[]);

        self.switch_to(positive);
        let current = self.builder.use_var(counter_var);
        let limit = self.builder.use_var(stop_var);
        let comparison = self.lower_int_comparison(BinOp::Lt, current, limit)?;
        let branch = self.truthy_cond(comparison)?;
        self.builder.ins().brif(
            branch,
            body_block,
            &[ir::BlockArg::from(current)],
            loop_exit,
            &[],
        );

        self.switch_to(negative);
        let current = self.builder.use_var(counter_var);
        let limit = self.builder.use_var(stop_var);
        let comparison = self.lower_int_comparison(BinOp::Gt, current, limit)?;
        let branch = self.truthy_cond(comparison)?;
        self.builder.ins().brif(
            branch,
            body_block,
            &[ir::BlockArg::from(current)],
            loop_exit,
            &[],
        );

        self.loops.push(LoopTargets {
            break_block: after,
            // `continue` must still advance the loop variable.
            continue_block: increment,
            handler_depth,
        });
        self.switch_to(body_block);
        // Publish this iteration's counter value into the user-visible loop
        // variable; the rest of the iteration (and `continue`) may rebind it
        // without disturbing the counter used by the condition and increment.
        let iteration_value = self.block_param(body_block)?;
        self.define_var(local, iteration_value)?;
        self.lower_stmts(body)?;
        if !self.terminated {
            self.jump(increment);
        }

        self.switch_to(increment);
        // Loop backedge (also the `continue` target): poll before advancing.
        self.emit_loop_safepoint();
        let mode = self.builder.use_var(fast_mode);
        let is_fast = self.builder.ins().icmp_imm(IntCC::NotEqual, mode, 0);
        let fast_increment = self.builder.create_block();
        let generic_increment = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_fast, fast_increment, &[], generic_increment, &[]);

        self.switch_to(fast_increment);
        if let Some(fast_positive) = fast_direction {
            let current = self.builder.use_var(counter_payload);
            let step_current = self.builder.use_var(step_payload);
            let next = self.builder.ins().iadd(current, step_current);
            let shifted = self.builder.ins().iadd_imm(next, TAGGED_INT_OFFSET);
            let in_range = self.builder.ins().icmp_imm(
                IntCC::UnsignedLessThanOrEqual,
                shifted,
                TAGGED_INT_SPAN,
            );
            let advance = self.builder.create_block();
            let overflow = self.builder.create_block();
            self.builder
                .ins()
                .brif(in_range, advance, &[], overflow, &[]);

            self.switch_to(advance);
            self.builder.def_var(counter_payload, next);
            let next_tagged = self.builder.ins().ishl_imm(next, INT_TAG_SHIFT);
            self.define_var(local, next_tagged)?;
            let _ = fast_positive;
            self.jump(condition_fast);

            self.switch_to(overflow);
            // Promote to the generic loop once the next index no longer fits
            // a tagged immediate; the runtime add produces a heap BigInt when
            // needed and the generic condition handles it exactly.
            let current_tagged = self.builder.ins().ishl_imm(current, INT_TAG_SHIFT);
            let step_tagged = self.builder.use_var(step_var);
            let next_value = self.lower_int_arith(BinOp::Add, current_tagged, step_tagged)?;
            self.define_var(counter_var, next_value)?;
            self.define_var(local, next_value)?;
            let off = self.builder.ins().iconst(types::I64, 0);
            self.builder.def_var(fast_mode, off);
            self.jump(condition_generic);
        } else {
            self.jump(condition_generic);
        }

        self.switch_to(generic_increment);
        let current = self.builder.use_var(counter_var);
        let step_current = self.builder.use_var(step_var);
        let next = self.lower_int_arith(BinOp::Add, current, step_current)?;
        self.define_var(counter_var, next)?;
        // Keep the historical post-loop value of the loop variable (the value
        // the counter advanced to), matching the pre-existing behaviour.
        self.define_var(local, next)?;
        self.jump(condition_generic);
        self.loops.pop();

        self.switch_to(loop_exit);
        if self.fast_loop.is_some() {
            self.fast_flush_roots()?;
            self.fast_loop = None;
        }
        self.jump(else_block);

        if has_else {
            // `else` is outside the loop: `break`/`continue` inside it target
            // an enclosing loop.
            self.switch_to(else_block);
            self.lower_stmts(else_body)?;
            if !self.terminated {
                self.jump(after);
            }
        }
        self.switch_to(after);
        Ok(())
    }

    /// Lower `for var in iterable` over a runtime iterable (list, str, dict).
    ///
    /// The iterator and the 8-byte output slot live in a block that dominates
    /// the loop; the iteration block calls `hydro_iter_next` once per item and a
    /// zero result terminates the loop. `continue` re-enters the iteration
    /// block, so the next item is fetched without running the loop tail again.
    fn lower_for_each(
        &mut self,
        var: LocalId,
        iterable: &'a Expr,
        body: &'a [Stmt],
        else_body: &'a [Stmt],
    ) -> Result<(), CodegenError> {
        let local = self.local_var(var)?;

        // The frontend lowers `for x, y in iterable:` into a loop over a
        // hidden local whose first body statement unpacks that local into the
        // user's targets. When the unpack is flat (names/cells only), step
        // the iterator straight into the target slots and skip the
        // intermediate row tuple allocation.
        let fused_unpack = match body.first() {
            Some(first) => match &first.kind {
                StmtKind::Unpack { targets, value }
                    if matches!(&value.kind, ExprKind::Local(id) if *id == var)
                        && targets.iter().all(|target| {
                            matches!(target, UnpackTarget::Name(_) | UnpackTarget::Cell(_))
                        }) =>
                {
                    Some((targets.as_slice(), first.line))
                }
                _ => None,
            },
            None => None,
        };

        // A direct call to a plain generator function already produces its own
        // iterator (`iter(gen) is gen`), so skip the `hydro_iter_new` wrapper.
        // Dynamic/local iterables and async generators keep the generic path.
        let direct_generator = matches!(
            &iterable.kind,
            ExprKind::Call {
                callee: Callee::Function(id),
                ..
            } if self.program.functions.get(*id as usize).is_some_and(|function| {
                function.is_generator && !function.is_async
            })
        );
        let iter_var;
        if direct_generator {
            let iterator = self.lower_expr(iterable)?;
            iter_var = self.temp_var()?;
            self.define_var(iter_var, iterator)?;
        } else {
            let root_iterable = !expr_is_rooted_simple(iterable);
            let mark = self.scratch_mark();
            let iterable = self.lower_expr(iterable)?;
            if root_iterable {
                self.scratch_push(iterable)?;
            }
            let iterator = self.call_rt(self.runtime.iter_new, &[iterable])?;
            iter_var = self.temp_var()?;
            self.define_var(iter_var, iterator)?;
            if root_iterable {
                self.scratch_release(mark)?;
            }
            self.emit_exc_check()?;
        }

        // The yielded value or unpacked element slots live in a stack array
        // created once before the loop starts and cleared after it ends. The
        // unpack slots are pre-filled with tagged `None` so a GC scan before
        // the first iteration never sees uninitialised words.
        let (out_addr, unpack_addr, slot_to_clear) = match fused_unpack {
            Some((targets, _)) => {
                let slot = self.stack_array_slot(targets.len(), "for-each unpack")?;
                let count = targets.len().max(1);
                self.clear_stack_array(slot, count)?;
                let addr = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                (None, Some(addr), Some((slot, count)))
            }
            None => {
                let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    8,
                    3,
                ));
                let addr = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                (Some(addr), None, Some((slot, 1)))
            }
        };

        let next_block = self.builder.create_block();
        let body_block = self.builder.create_block();
        let exhausted_check = self.builder.create_block();
        // Iterator exhaustion enters `else`; `break` jumps to `after`,
        // skipping it. Loops without `else` keep their original shape.
        let has_else = !else_body.is_empty();
        let after = self.builder.create_block();
        let else_block = if has_else {
            self.builder.create_block()
        } else {
            after
        };

        let handler_depth = self.capture_handler_depth()?;
        self.jump(next_block);
        self.switch_to(next_block);
        // Loop head / backedge (also the `continue` target).
        self.emit_loop_safepoint();
        let iterator = self.builder.use_var(iter_var);
        let produced = match fused_unpack {
            Some((targets, _)) => {
                let addr = unpack_addr.ok_or_else(|| {
                    CodegenError::new("internal error: missing for-each unpack slots")
                })?;
                let count = self.builder.ins().iconst(self.ptr_ty, targets.len() as i64);
                let id = self.runtime.iter_next_unpack;
                self.call_rt(id, &[iterator, addr, count])?
            }
            None => {
                let addr = out_addr.ok_or_else(|| {
                    CodegenError::new("internal error: missing for-each output slot")
                })?;
                let id = self.runtime.iter_next;
                self.call_rt(id, &[iterator, addr])?
            }
        };
        // `0` means the iterator is exhausted, or an error with the exception
        // pending (a produced item never carries one; the unpack ABI returns
        // `1` only on a successful row). Only that branch polls the pending
        // flag, so every yielded item skips a runtime call.
        let exhausted = self.builder.ins().icmp_imm(IntCC::Equal, produced, 0);
        self.builder
            .ins()
            .brif(exhausted, exhausted_check, &[], body_block, &[]);

        self.switch_to(exhausted_check);
        self.emit_exc_check()?;
        if !self.terminated {
            self.jump(else_block);
        }

        self.loops.push(LoopTargets {
            break_block: after,
            continue_block: next_block,
            handler_depth,
        });
        self.switch_to(body_block);
        match fused_unpack {
            Some((targets, first_line)) => {
                let addr = unpack_addr.ok_or_else(|| {
                    CodegenError::new("internal error: missing for-each unpack slots")
                })?;
                let previous_line = self.current_line;
                self.current_line = first_line;
                self.emit_trace_line(first_line)?;
                for (index, target) in targets.iter().enumerate() {
                    let offset = i32::try_from(index * 8).map_err(|_| {
                        CodegenError::new("internal error: unpack element offset out of range")
                    })?;
                    let value = self
                        .builder
                        .ins()
                        .load(types::I64, MemFlags::new(), addr, offset);
                    match target {
                        UnpackTarget::Name(id) => {
                            let var = self.local_var(*id)?;
                            self.define_var(var, value)?;
                        }
                        UnpackTarget::Cell(id) => {
                            let var = self.local_var(*id)?;
                            let cell = self.builder.use_var(var);
                            let set_cell = self.runtime.cell_set;
                            self.call_void(set_cell, &[cell, value]);
                        }
                        _ => {
                            return Err(CodegenError::new(
                                "internal error: filtered unpack target",
                            ));
                        }
                    }
                }
                self.current_line = previous_line;
                self.lower_stmts_with_trace(&body[1..], Some(first_line))?;
            }
            None => {
                let addr = out_addr.ok_or_else(|| {
                    CodegenError::new("internal error: missing for-each output slot")
                })?;
                let value = self
                    .builder
                    .ins()
                    .load(types::I64, MemFlags::new(), addr, 0);
                self.define_var(local, value)?;
                self.lower_stmts(body)?;
            }
        }
        if !self.terminated {
            self.jump(next_block);
        }
        self.loops.pop();

        if has_else {
            // `else` is outside the loop: `break`/`continue` inside it target
            // an enclosing loop.
            self.switch_to(else_block);
            self.lower_stmts(else_body)?;
            if !self.terminated {
                self.jump(after);
            }
        }
        self.switch_to(after);
        // The last yielded value(s) only lived in the loop's output array;
        // drop the dead copies so the conservative stack scan cannot retain
        // them.
        if let Some((slot, count)) = slot_to_clear {
            self.clear_stack_array(slot, count)?;
        }
        Ok(())
    }

    /// Lower an eager list/set/dict comprehension.
    ///
    /// The result container is created in the current block and kept in a
    /// temporary variable so the generated appends always see a live tagged
    /// root. The clauses are lowered recursively; each level runs its own
    /// iterator loop and jumps back to its head after the nested clauses.
    /// Generator expressions are lazy instead: the frontend lowers them to a
    /// synthetic generator function that codegen calls through the fiber ABI.
    fn lower_comprehension(
        &mut self,
        clauses: &'a [CompClause],
        emit: CompEmit<'a>,
    ) -> Result<Value, CodegenError> {
        if clauses.is_empty() {
            return Err(CodegenError::new(
                "comprehension has no `for` clause to iterate",
            ));
        }

        // An empty argument array still needs a valid, non-null pointer.
        let empty_slot = self.stack_array_slot(0, "comprehension result")?;
        let empty_ptr = self.builder.ins().stack_addr(self.ptr_ty, empty_slot, 0);
        let zero = self.builder.ins().iconst(self.ptr_ty, 0);
        let result = match emit {
            CompEmit::List(_) => self.call_rt(self.runtime.list_new, &[zero, empty_ptr])?,
            CompEmit::Set(_) => self.call_rt(self.runtime.set_new, &[zero, empty_ptr])?,
            CompEmit::Dict(..) => {
                self.call_rt(self.runtime.dict_new, &[zero, empty_ptr, empty_ptr])?
            }
        };
        let result_var = self.temp_var()?;
        self.define_var(result_var, result)?;
        self.emit_exc_check()?;

        self.lower_comp_level(clauses, 0, result_var, emit)?;
        // CPython runs an eager comprehension in its own frame, so its target
        // variables die when the comprehension finishes. Here the targets are
        // synthetic `$compN` locals of the enclosing function; clearing them
        // keeps the last iterated element from staying rooted until this
        // function returns (which would retain a whole object cycle).
        let none = self.none();
        for clause in clauses {
            self.clear_comp_target(&clause.target, none)?;
        }
        Ok(self.builder.use_var(result_var))
    }

    /// Overwrite every synthetic local bound by a comprehension target with
    /// tagged `None`, recursing through sequence targets.
    ///
    /// Only [`CompTarget::Name`]/[`UnpackTarget::Name`] refer to the
    /// implicitly created `$compN` slots. Attribute/subscript targets bind
    /// through the runtime and own no local, so nothing is cleared for them.
    fn clear_comp_target(
        &mut self,
        target: &'a CompTarget,
        none: Value,
    ) -> Result<(), CodegenError> {
        match target {
            CompTarget::Name(id) => {
                let var = self.local_var(*id)?;
                self.define_var(var, none)?;
            }
            CompTarget::Unpack(targets) => {
                for target in targets {
                    self.clear_unpack_target(target, none)?;
                }
            }
        }
        Ok(())
    }

    /// Recursive half of [`Self::clear_comp_target`].
    fn clear_unpack_target(
        &mut self,
        target: &'a UnpackTarget,
        none: Value,
    ) -> Result<(), CodegenError> {
        match target {
            UnpackTarget::Name(id) => {
                let var = self.local_var(*id)?;
                self.define_var(var, none)?;
            }
            UnpackTarget::Star(inner) => self.clear_unpack_target(inner, none)?,
            UnpackTarget::Nested(targets) => {
                for target in targets {
                    self.clear_unpack_target(target, none)?;
                }
            }
            UnpackTarget::Cell(_) | UnpackTarget::Global { .. } => {
                // A comprehension target never binds a cell or a module
                // global; keep the match explicit for future IR variants.
            }
            UnpackTarget::Attr { .. } | UnpackTarget::Subscript { .. } => {}
        }
        Ok(())
    }

    /// Lower one `for target in iterable if ...` level of a comprehension.
    fn lower_comp_level(
        &mut self,
        clauses: &'a [CompClause],
        index: usize,
        result_var: Variable,
        emit: CompEmit<'a>,
    ) -> Result<(), CodegenError> {
        let clause = clauses.get(index).ok_or_else(|| {
            CodegenError::new(format!(
                "internal error: comprehension clause {index} is out of range"
            ))
        })?;

        // The iterable is evaluated once per execution of this level, in the
        // block inherited from the enclosing clause.
        let root_iterable = !expr_is_rooted_simple(&clause.iterable);
        let mark = self.scratch_mark();
        let iterable = self.lower_expr(&clause.iterable)?;
        if root_iterable {
            self.scratch_push(iterable)?;
        }
        let iterator = self.call_rt(self.runtime.iter_new, &[iterable])?;
        let iter_var = self.temp_var()?;
        self.define_var(iter_var, iterator)?;
        if root_iterable {
            self.scratch_release(mark)?;
        }
        self.emit_exc_check()?;

        // Slot for the element yielded by `hydro_iter_next`, created once.
        let out_slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            8,
            3,
        ));
        let out_addr = self.builder.ins().stack_addr(self.ptr_ty, out_slot, 0);

        let loop_block = self.builder.create_block();
        let body_block = self.builder.create_block();
        let after = self.builder.create_block();

        self.jump(loop_block);
        self.switch_to(loop_block);
        // Comprehension iterator loop head; also the backedge and the target
        // of a failed `if` filter.
        self.emit_loop_safepoint();
        let iterator = self.builder.use_var(iter_var);
        let produced = self.call_rt(self.runtime.iter_next, &[iterator, out_addr])?;
        // `0` means the iterator is exhausted or raised (the exception is
        // pending); an item never carries one. Polling only the exhausted
        // branch skips a runtime call per yielded item.
        let exhausted = self.builder.ins().icmp_imm(IntCC::Equal, produced, 0);
        self.builder
            .ins()
            .brif(exhausted, after, &[], body_block, &[]);

        self.switch_to(body_block);
        let value = self
            .builder
            .ins()
            .load(types::I64, MemFlags::new(), out_addr, 0);
        self.bind_comp_target(&clause.target, value)?;

        // Conditions run in source order; a falsy one skips to the next item.
        for condition in &clause.conditions {
            let value = self.lower_expr(condition)?;
            let truth = self.truthy_cond(value)?;
            let next_block = self.builder.create_block();
            self.builder
                .ins()
                .brif(truth, next_block, &[], loop_block, &[]);
            self.switch_to(next_block);
        }

        if index + 1 < clauses.len() {
            self.lower_comp_level(clauses, index + 1, result_var, emit)?;
        } else {
            self.emit_comp_element(result_var, emit)?;
        }

        if !self.terminated {
            self.jump(loop_block);
        }
        self.switch_to(after);
        self.emit_exc_check()?;
        // The comprehension's last yielded element lived only in the output
        // slot; clear the dead copy before the enclosing expression continues.
        self.clear_stack_array(out_slot, 1)?;
        // The exhausted iterator still references the source sequence (which
        // may itself reference the last element); clear it so an eager
        // comprehension releases its loop state when it finishes, like
        // CPython's comprehension frame.
        let none = self.none();
        self.define_var(iter_var, none)?;
        Ok(())
    }

    /// Bind the value yielded by the iterator to a comprehension target.
    fn bind_comp_target(
        &mut self,
        target: &'a CompTarget,
        value: Value,
    ) -> Result<(), CodegenError> {
        match target {
            CompTarget::Name(id) => {
                let var = self.local_var(*id)?;
                self.define_var(var, value)?;
            }
            CompTarget::Unpack(targets) => {
                self.bind_unpack(targets.as_slice(), value)?;
            }
        }
        Ok(())
    }

    /// Materialise and validate `value` against `targets`, then bind the
    /// extracted elements left to right.
    ///
    /// The source is evaluated by the caller (before this runs) and parked in
    /// a variable so it stays a GC root while `hydro_unpack_seq` may allocate.
    /// For lists, tuples, strings and bytes the runtime returns the source
    /// itself; other iterables (including existing iterators and generators)
    /// become a fresh list, which the holder roots for the element reads.
    fn bind_unpack(
        &mut self,
        targets: &'a [UnpackTarget],
        value: Value,
    ) -> Result<(), CodegenError> {
        let holder = self.temp_var()?;
        self.define_var(holder, value)?;
        // One `*target` collects the elements no plain target consumed; the
        // runtime returns a fresh list whose starred slot is that middle list,
        // so the element reads stay identical to the exact-length case.
        let sequence = match targets
            .iter()
            .position(|target| matches!(target, UnpackTarget::Star(_)))
        {
            Some(star) => {
                let before = self.builder.ins().iconst(self.ptr_ty, star as i64);
                let after = self
                    .builder
                    .ins()
                    .iconst(self.ptr_ty, (targets.len() - star - 1) as i64);
                self.call_rt(self.runtime.unpack_star, &[value, before, after])?
            }
            None => {
                let expected = self.builder.ins().iconst(self.ptr_ty, targets.len() as i64);
                self.call_rt(self.runtime.unpack_seq, &[value, expected])?
            }
        };
        self.emit_exc_check()?;
        self.define_var(holder, sequence)?;
        for (index, target) in targets.iter().enumerate() {
            let sequence = self.builder.use_var(holder);
            let index = self.tagged_int((index as i64).wrapping_shl(3));
            let item = self.call_rt(self.runtime.subscript, &[sequence, index])?;
            self.emit_exc_check()?;
            self.bind_unpack_target(target, item)?;
        }
        Ok(())
    }

    /// Fast path for unpacking a runtime value into plain name/cell targets.
    /// The RHS has already been evaluated once and parked in `holder`. Exact
    /// `list`/`tuple` values whose length matches the target count load their
    /// elements directly from the header fast view; every other value (wrong
    /// length, subclass, non-iterable, generator, ...) falls back to the
    /// unchanged runtime unpack so its exact errors and side effects are
    /// preserved.
    fn lower_unpack_fast(
        &mut self,
        targets: &'a [UnpackTarget],
        value: Value,
    ) -> Result<(), CodegenError> {
        let holder = self.temp_var()?;
        self.define_var(holder, value)?;
        let value = self.builder.use_var(holder);
        let cell_root = if targets
            .iter()
            .any(|target| matches!(target, UnpackTarget::Cell(_)))
        {
            Some(self.temp_var()?)
        } else {
            None
        };

        let check = self.builder.create_block();
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();

        let heap = self.is_heap_value(value);
        self.builder.ins().brif(heap, check, &[], slow, &[]);

        self.switch_to(check);
        let ptr = self.builder.ins().band_imm(value, !TAG_MASK);
        let kind = self.load_kind(ptr, OBJ_KIND_OFFSET);
        let is_list = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_LIST));
        let is_tuple = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_TUPLE));
        let is_sequence = self.builder.ins().bor(is_list, is_tuple);
        let len = self.load_word(ptr, OBJ_FAST_LEN_OFFSET);
        let len_ok = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, len, targets.len() as i64);
        let guard = self.builder.ins().band(is_sequence, len_ok);
        self.builder.ins().brif(guard, fast, &[], slow, &[]);

        self.switch_to(fast);
        let fast_ptr = self.load_word(ptr, OBJ_FAST_PTR_OFFSET);
        for (index, target) in targets.iter().enumerate() {
            let offset = i32::try_from(index * 8).map_err(|_| {
                CodegenError::new("internal error: unpack element offset out of range")
            })?;
            let element = self.load_word(fast_ptr, offset);
            match target {
                UnpackTarget::Name(local) => {
                    let var = self.local_var(*local)?;
                    self.define_var(var, element)?;
                }
                UnpackTarget::Cell(local) => {
                    let var = self.local_var(*local)?;
                    let cell = self.builder.use_var(var);
                    let root = cell_root.ok_or_else(|| {
                        CodegenError::new("internal error: missing unpack cell root")
                    })?;
                    self.define_var(root, element)?;
                    let element = self.builder.use_var(root);
                    let id = self.runtime.cell_set;
                    self.call_void(id, &[cell, element]);
                }
                _ => {
                    return Err(CodegenError::new("internal error: filtered unpack target"));
                }
            }
        }
        if !self.terminated {
            self.jump(join);
        }

        self.switch_to(slow);
        self.bind_unpack(targets, value)?;
        if !self.terminated {
            self.jump(join);
        }
        self.switch_to(join);
        Ok(())
    }

    /// Lower one immediate-unpack call through its synthesized multi-return
    /// variant when the callee qualifies and a matching variant was declared.
    /// Returns whether the variant path was emitted.
    fn try_lower_multi_return_unpack(
        &mut self,
        targets: &'a [UnpackTarget],
        value: &'a Expr,
    ) -> Result<bool, CodegenError> {
        let ExprKind::Call {
            callee: Callee::Function(callee_id),
            args,
        } = &value.kind
        else {
            return Ok(false);
        };
        let callee_id = *callee_id;
        let Some(function) = self.program.functions.get(callee_id as usize) else {
            return Ok(false);
        };
        if function.capture_count != 0
            || function.is_async
            || function.is_generator
            || function.has_dynamic_signature()
        {
            return Ok(false);
        }
        let arity = targets.len();
        let Some(&variant) = self.variants.get(&(callee_id, arity)) else {
            return Ok(false);
        };
        self.lower_multi_return_unpack(callee_id, arity, variant, args.as_slice(), targets)?;
        Ok(true)
    }

    /// Lower `targets = callee(args...)` through a synthesized multi-return
    /// variant of `callee`.
    ///
    /// The caller owns an `arity`-slot stack array (initialised to tagged
    /// `None` and registered as a live GC scope across the call and read).
    /// The variant writes matching tuple/list returns into that buffer and
    /// returns [`MULTI_RETURN_SUCCESS_TAG`]; exceptions return
    /// [`YIELD_ERROR_TAG`], and every other return value is unpacked by the
    /// unchanged runtime path so exact errors and side effects are preserved.
    fn lower_multi_return_unpack(
        &mut self,
        callee_id: FunctionId,
        arity: usize,
        variant: FuncId,
        args: &'a [Expr],
        targets: &'a [UnpackTarget],
    ) -> Result<(), CodegenError> {
        let program = self.program;
        let function = program
            .functions
            .get(callee_id as usize)
            .ok_or_else(|| CodegenError::new(format!("call to unknown function id {callee_id}")))?;
        let mark = self.scratch_mark();
        let mut values = Vec::with_capacity(function.params.len() + 1);
        self.lower_direct_call_arguments(function, args, &mut values)?;
        let out_slot = self.stack_array_slot(arity, "multi-return values")?;
        let none = self.none();
        for index in 0..arity {
            let offset = i32::try_from(index * 8).map_err(|_| {
                CodegenError::new("internal error: multi-return slot offset out of range")
            })?;
            self.builder.ins().stack_store(none, out_slot, offset);
        }
        let out_ptr = self.builder.ins().stack_addr(self.ptr_ty, out_slot, 0);
        let scope = self.open_scope(out_ptr, arity)?;
        values.push(out_ptr);
        let reference = self.func_ref(variant);
        let fast_call = self.fast_call_enter()?;
        self.sync_line()?;
        let call = self.builder.ins().call(reference, &values);
        self.fast_call_leave(fast_call)?;
        let result = self
            .builder
            .inst_results(call)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: multi-return call returned no value")
            })?;
        self.scratch_release(mark)?;

        let exceptional = self.builder.create_block();
        let check = self.builder.create_block();
        let success = self.builder.create_block();
        let fallback = self.builder.create_block();
        let after = self.builder.create_block();

        let failed = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, result, YIELD_ERROR_TAG);
        self.builder
            .ins()
            .brif(failed, exceptional, &[], check, &[]);

        // Exception path: unregister the scope and clear partial writes before
        // routing to the enclosing target, exactly like a normal call's
        // exceptional branch.
        self.switch_to(exceptional);
        self.close_scope(scope);
        self.clear_stack_array(out_slot, arity)?;
        self.sync_line()?;
        let target = self.exc_target;
        self.emit_jump_exc_target(target)?;

        self.switch_to(check);
        let succeeded = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, result, MULTI_RETURN_SUCCESS_TAG);
        self.builder
            .ins()
            .brif(succeeded, success, &[], fallback, &[]);

        // Matching tuple/list return: bind every Name/Cell target left to
        // right from the out-buffer, then release the scope and wipe the
        // slots so stale values cannot be conservatively retained.
        self.switch_to(success);
        for (index, target) in targets.iter().enumerate() {
            let offset = i32::try_from(index * 8).map_err(|_| {
                CodegenError::new("internal error: multi-return slot offset out of range")
            })?;
            let element = self.builder.ins().stack_load(types::I64, out_slot, offset);
            match target {
                UnpackTarget::Name(local) => {
                    let var = self.local_var(*local)?;
                    self.define_var(var, element)?;
                }
                UnpackTarget::Cell(local) => {
                    let var = self.local_var(*local)?;
                    let cell = self.builder.use_var(var);
                    let id = self.runtime.cell_set;
                    self.call_void(id, &[cell, element]);
                }
                _ => {
                    return Err(CodegenError::new("internal error: filtered unpack target"));
                }
            }
        }
        self.close_scope(scope);
        self.clear_stack_array(out_slot, arity)?;
        if !self.terminated {
            self.jump(after);
        }

        // Any other normal return (scalar, `None`, wrong-length tuple/list,
        // non-sequence) keeps CPython's exact unpack errors and evaluation
        // path. Root the returned value before popping the scope, then drop
        // the out-buffer so no stale scope range survives into the fallback.
        self.switch_to(fallback);
        let holder = self.temp_var()?;
        self.define_var(holder, result)?;
        let rooted = self.builder.use_var(holder);
        self.close_scope(scope);
        self.clear_stack_array(out_slot, arity)?;
        self.lower_unpack_fast(targets, rooted)?;
        if !self.terminated {
            self.jump(after);
        }
        self.switch_to(after);
        Ok(())
    }

    /// Bind one already-extracted element to a target. Nested targets recurse;
    /// attribute and subscript receivers are evaluated here, after the source
    /// and after every earlier target, matching Python's store order.
    fn bind_unpack_target(
        &mut self,
        target: &'a UnpackTarget,
        value: Value,
    ) -> Result<(), CodegenError> {
        match target {
            UnpackTarget::Name(id) | UnpackTarget::Cell(id) => {
                let var = self.local_var(*id)?;
                if matches!(target, UnpackTarget::Cell(_)) {
                    let cell = self.builder.use_var(var);
                    let id = self.runtime.cell_set;
                    self.call_void(id, &[cell, value]);
                } else {
                    self.define_var(var, value)?;
                }
            }
            UnpackTarget::Global { module, name } => {
                // `global name`: the element has no receiver to evaluate and
                // no local slot to fill, so it goes straight into the runtime
                // global table of the module.
                let module_args = self.module_name_args(module)?;
                let name_args = self.module_name_args(name)?;
                let mark = self.scratch_mark();
                self.scratch_push(value)?;
                let id = self.runtime.global_set;
                let _ = self.call_rt(
                    id,
                    &[
                        module_args.0,
                        module_args.1,
                        name_args.0,
                        name_args.1,
                        value,
                    ],
                )?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
            }
            UnpackTarget::Attr { object, name } => {
                // Park the element while the receiver expression runs: the
                // calls it may make can trigger a collection or raise.
                let value_holder = self.temp_var()?;
                self.define_var(value_holder, value)?;
                let object = self.lower_expr(object)?;
                let object_holder = self.temp_var()?;
                self.define_var(object_holder, object)?;

                let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
                let object = self.builder.use_var(object_holder);
                let value = self.builder.use_var(value_holder);
                let cache = self.site_cache()?;
                let id = self.runtime.setattr_ic;
                let _ = self.call_rt(id, &[object, name_ptr, name_len, value, cache])?;
                self.emit_exc_check()?;
            }
            UnpackTarget::Subscript { object, index } => {
                // Python evaluates the receiver, then the index, both after the
                // element was extracted.
                let value_holder = self.temp_var()?;
                self.define_var(value_holder, value)?;
                let object = self.lower_expr(object)?;
                let object_holder = self.temp_var()?;
                self.define_var(object_holder, object)?;
                let index = self.lower_expr(index)?;
                let index_holder = self.temp_var()?;
                self.define_var(index_holder, index)?;

                let object = self.builder.use_var(object_holder);
                let index = self.builder.use_var(index_holder);
                let value = self.builder.use_var(value_holder);
                let _ = self.call_rt(self.runtime.subscript_set, &[object, index, value])?;
                self.emit_exc_check()?;
            }
            UnpackTarget::Nested(targets) => {
                self.bind_unpack(targets.as_slice(), value)?;
            }
            // The element is the fresh middle list; bind it like any other
            // value (the frontend only allows a name, attribute or subscript).
            UnpackTarget::Star(target) => {
                self.bind_unpack_target(target, value)?;
            }
        }
        Ok(())
    }

    /// Append the element (or key/value pair) of a matched comprehension.
    fn emit_comp_element(
        &mut self,
        result_var: Variable,
        emit: CompEmit<'a>,
    ) -> Result<(), CodegenError> {
        match emit {
            CompEmit::List(element) => {
                let value = self.lower_expr(element)?;
                let result = self.builder.use_var(result_var);
                let _ = self.call_rt(self.runtime.list_append, &[result, value])?;
                self.emit_exc_check()?;
            }
            CompEmit::Set(element) => {
                let value = self.lower_expr(element)?;
                let result = self.builder.use_var(result_var);
                let _ = self.call_rt(self.runtime.set_add, &[result, value])?;
                self.emit_exc_check()?;
            }
            CompEmit::Dict(key, value) => {
                // Python evaluates the key before the value.
                let key = self.lower_expr(key)?;
                // The key is a fresh heap value held only in a register while
                // the value expression runs (and may allocate and collect):
                // keep it in a scratch root.
                let mark = self.scratch_mark();
                self.scratch_push(key)?;
                let value = self.lower_expr(value)?;
                let result = self.builder.use_var(result_var);
                let _ = self.call_rt(self.runtime.dict_set, &[result, key, value])?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
            }
        }
        Ok(())
    }

    fn lower_try(
        &mut self,
        body: &'a [Stmt],
        handlers: &'a [Handler],
        else_body: &'a [Stmt],
        finally_body: &'a [Stmt],
    ) -> Result<(), CodegenError> {
        let outer_exc = self.exc_target;
        let outer_handler_depth = self.capture_handler_depth()?;
        let after = self.builder.create_block();
        let has_finally = !finally_body.is_empty();
        let has_handlers = !handlers.is_empty();

        // Register the `finally` before lowering anything else so that every
        // return/break/continue/exception inside the region finds it.
        let cleanup = if has_finally {
            let finally_entry = self.builder.create_block();
            let action_var = self.temp_var()?;
            let zero = self.tagged_int(0);
            self.builder.def_var(action_var, zero);
            let pending_root = self.temp_var()?;
            let none = self.none();
            // Tagged `None`: only an exception entry parks a real value.
            self.define_var(pending_root, none)?;
            let id = self.cleanup_infos.len();
            let break_loop = self.loops.len().checked_sub(1);
            self.cleanup_infos.push(CleanupInfo {
                finally_entry,
                action_var,
                break_loop,
                outer_exc,
                pending_root,
                handler_depth: outer_handler_depth,
            });
            self.cleanups.push(id);
            Some(id)
        } else {
            None
        };

        let dispatch = if has_handlers {
            Some(self.builder.create_block())
        } else {
            None
        };
        let inner_exc = match (dispatch, cleanup) {
            (Some(handler), _) => ExcTarget::Handler(handler, outer_handler_depth),
            (None, Some(id)) => ExcTarget::Cleanup(id),
            (None, None) => outer_exc,
        };
        let handler_exc = match cleanup {
            Some(id) => ExcTarget::Cleanup(id),
            None => outer_exc,
        };

        // `try` body.
        self.exc_target = inner_exc;
        self.lower_stmts(body)?;
        // Exception dispatch below runs runtime helpers from the `try` line;
        // do not publish that line over the raise/call site recorded by the
        // body (traceback line numbers and `frame_is_raise_site` rely on it).
        self.current_line = 0;
        if !self.terminated {
            if else_body.is_empty() {
                self.emit_finally_normal(cleanup, after)?;
            } else {
                let else_block = self.builder.create_block();
                self.jump(else_block);
                self.switch_to(else_block);
                // Exceptions in `else` bypass this statement's handlers.
                self.exc_target = handler_exc;
                self.lower_stmts(else_body)?;
                if !self.terminated {
                    self.emit_finally_normal(cleanup, after)?;
                }
            }
        }

        // `except` dispatch.
        let dispatch_line = self.current_line;
        if let Some(dispatch) = dispatch {
            self.switch_to(dispatch);
            self.exc_target = handler_exc;
            // Dispatch and handler entry run runtime helpers that can observe
            // the catching frame's line. Publishing the `try` line here would
            // overwrite the raise site's line and make the exception look like
            // it was raised in the `try` header, adding a spurious traceback
            // entry; keep the line at whatever the failing statement set.
            self.current_line = 0;

            let pending_id = self.runtime.exc_pending;
            let pending = self.call_rt(pending_id, &[])?;
            let has_exception = self.builder.ins().icmp_imm(IntCC::NotEqual, pending, 0);
            let matched = self.builder.create_block();
            self.builder
                .ins()
                .brif(has_exception, matched, &[], after, &[]);
            self.switch_to(matched);

            let unmatched = self.builder.create_block();
            for (position, handler) in handlers.iter().enumerate() {
                let handler_block = self.builder.create_block();
                let next_handler = if position + 1 == handlers.len() {
                    unmatched
                } else {
                    self.builder.create_block()
                };
                match (handler.exc, handler.exc_expr.as_ref()) {
                    (None, None) => {
                        // Bare `except:` catches everything; the frontend
                        // guarantees it is the last arm.
                        self.jump(handler_block);
                    }
                    (Some(kind), _) => {
                        // The runtime owns the complete CPython parent
                        // chain (`ArithmeticError` catches `ZeroDivisionError`,
                        // `ImportError` catches `ModuleNotFoundError`,
                        // `OSError` catches every OS subclass, ...), so every
                        // handler tag — not a hand-picked subset — is resolved
                        // there. `hydro_exc_matches` returns 0 when nothing is
                        // pending, and tags are concrete `ExcKind::tag()`
                        // values.
                        let tag = self.builder.ins().iconst(types::I32, kind.tag() as i64);
                        let id = self.runtime.exc_matches;
                        let caught = self.call_rt(id, &[tag])?;
                        let matches = self.builder.ins().icmp_imm(IntCC::NotEqual, caught, 0);
                        self.builder
                            .ins()
                            .brif(matches, handler_block, &[], next_handler, &[]);
                    }
                    // `except <expr>:` — the matched class (or tuple of
                    // classes) is a runtime value. CPython evaluates the arm's
                    // expression only when an exception reaches it, so the
                    // matcher runs here, in source order. The pending flag
                    // marks the exception being dispatched, so it is cleared
                    // while the matcher runs (otherwise its own runtime checks
                    // would mistake it for a fresh failure); the parked value
                    // is restored before branching so the remaining arms and
                    // the handler entry still see it.
                    //
                    // Matching goes through `hydro_exc_matches_value`, which
                    // walks the same CPython hierarchy as `hydro_exc_matches`
                    // and rejects operands that cannot catch
                    // (`except SomeObject:`, `except "spam":`, or an exception
                    // *instance*) with CPython's `TypeError`. A matcher that
                    // raises replaces the exception being dispatched: the
                    // parked value is not restored, so the error propagates to
                    // the enclosing target instead of being swallowed.
                    (None, Some(expr)) => {
                        let value_id = self.runtime.exc_value;
                        let exception = self.call_rt(value_id, &[])?;
                        let parked = self.temp_var()?;
                        self.define_var(parked, exception)?;
                        let clear_id = self.runtime.exc_clear;
                        self.call_rt(clear_id, &[])?;
                        self.current_line = expr.line;
                        let matcher = self.lower_expr(expr)?;
                        self.current_line = 0;
                        // A matcher expression that raised (an undefined
                        // name, a failing call) replaces the exception being
                        // dispatched; propagate it unchanged.
                        let pending_id = self.runtime.exc_pending;
                        let pending = self.call_rt(pending_id, &[])?;
                        let eval_failed = self.builder.ins().icmp_imm(IntCC::NotEqual, pending, 0);
                        let match_block = self.builder.create_block();
                        self.builder
                            .ins()
                            .brif(eval_failed, unmatched, &[], match_block, &[]);
                        self.switch_to(match_block);
                        let exception = self.builder.use_var(parked);
                        let matcher_id = self.runtime.exc_matches_value;
                        let caught = self.call_rt(matcher_id, &[exception, matcher])?;
                        let matches = self.builder.ins().icmp_imm(IntCC::NotEqual, caught, 0);
                        let pending = self.call_rt(pending_id, &[])?;
                        let failed = self.builder.ins().icmp_imm(IntCC::NotEqual, pending, 0);
                        let restore = self.builder.create_block();
                        let dispatch = self.builder.create_block();
                        self.builder
                            .ins()
                            .brif(failed, unmatched, &[], restore, &[]);
                        self.switch_to(restore);
                        let exception = self.builder.use_var(parked);
                        self.emit_reraise(exception)?;
                        self.jump(dispatch);
                        self.switch_to(dispatch);
                        self.builder
                            .ins()
                            .brif(matches, handler_block, &[], next_handler, &[]);
                    }
                }

                self.switch_to(handler_block);
                // Always capture the exception object before clearing the
                // pending flag: bare `raise` must re-raise this object.
                let exc_var = self.temp_var()?;
                let value_id = self.runtime.exc_value;
                let value = self.call_rt(value_id, &[])?;
                self.define_var(exc_var, value)?;
                if let Some(binding) = handler.binding {
                    let binding_var = self.local_var(binding)?;
                    if handler.binding_cell {
                        let cell = self.builder.use_var(binding_var);
                        let id = self.runtime.cell_set;
                        self.call_void(id, &[cell, value]);
                    } else {
                        self.define_var(binding_var, value)?;
                    }
                }
                let clear_id = self.runtime.exc_clear;
                self.call_rt(clear_id, &[])?;
                // Implicit chaining: exceptions raised in this arm record the
                // handled exception as their `context`.
                let push_id = self.runtime.exc_handler_push;
                self.call_rt(push_id, &[value])?;
                self.shift_handler_depth(1);
                self.exc_target = handler_exc;
                let previous_exc = self.current_exc.replace(exc_var);
                let lowered = self.lower_stmts(handler.body.as_slice());
                self.current_exc = previous_exc;
                lowered?;
                if !self.terminated {
                    let pop_id = self.runtime.exc_handler_pop;
                    self.call_rt(pop_id, &[])?;
                    self.shift_handler_depth(-1);
                    self.emit_finally_normal(cleanup, after)?;
                }

                self.switch_to(next_handler);
            }

            // No handler matched: propagate to the enclosing target.
            let target = self.exc_target;
            self.emit_jump_exc_target(target)?;
        }
        if dispatch.is_some() {
            self.current_line = dispatch_line;
        }

        if let Some(id) = cleanup {
            let popped = self.cleanups.pop();
            if popped != Some(id) {
                return Err(CodegenError::new(
                    "internal error: try cleanup stack is unbalanced",
                ));
            }
            let info = self.cleanup_info(id)?;
            let saved_current = self.current_exc;

            // Exceptions raised (or re-raised) by the `finally` body replace
            // the in-flight exception and propagate to the outer target.
            self.exc_target = info.outer_exc;
            self.suppress_pending += 1;
            self.switch_to(info.finally_entry);
            // A bare `raise` in this body re-raises the exception parked in
            // this cleanup's slot (or falls back to RuntimeError when the
            // body was entered normally and the slot is `None`).
            self.finally_slots.push(info.pending_root);
            // Every entry into the body pushed a handler context (the
            // in-flight exception or a `None` marker); the body-completion
            // pop below balances it.
            let lowered = self.lower_stmts(finally_body);
            if self.finally_slots.pop() != Some(info.pending_root) {
                return Err(CodegenError::new(
                    "internal error: finally slot stack is unbalanced",
                ));
            }
            lowered?;
            self.suppress_pending -= 1;
            self.current_exc = saved_current;

            if !self.terminated {
                let pop_id = self.runtime.exc_handler_pop;
                self.call_rt(pop_id, &[])?;
                self.shift_handler_depth(-1);
                let dispatch_block = self.builder.create_block();
                self.jump(dispatch_block);
                self.switch_to(dispatch_block);
                self.emit_action_dispatch(id, after)?;
            }

            self.switch_to(after);
            self.exc_target = outer_exc;
            return Ok(());
        }

        self.switch_to(after);
        self.exc_target = outer_exc;
        Ok(())
    }

    /// Lower `try: ... except* ...: ...` (PEP 654).
    ///
    /// Mirrors CPython's `codegen_try_star_except`. The caught exception is
    /// kept as the original (`orig`); each clause asks the runtime for the
    /// subset its matcher selects and runs its body on that subset. Exceptions
    /// raised by a clause body are collected instead of propagated, so every
    /// later clause still runs. After the last clause the runtime merges the
    /// collected exceptions with the re-raised sub-groups and the unhandled
    /// remainder; the result (if any) is raised and routed through this
    /// statement's `finally`/outer target.
    ///
    /// The runtime session is opaque: `exc_star_begin` returns a tagged token,
    /// `exc_star_match` advances the remainder and returns the clause's share,
    /// `exc_star_raised` records a clause-body exception and `exc_star_finish`
    /// closes the session and returns the exception to re-raise (or `None`).
    fn lower_try_star(
        &mut self,
        body: &'a [Stmt],
        handlers: &'a [Handler],
        else_body: &'a [Stmt],
        finally_body: &'a [Stmt],
    ) -> Result<(), CodegenError> {
        if handlers.is_empty() {
            return Err(CodegenError::new(
                "internal error: except* requires at least one clause",
            ));
        }
        let outer_exc = self.exc_target;
        let outer_handler_depth = self.capture_handler_depth()?;
        let after = self.builder.create_block();
        let has_finally = !finally_body.is_empty();

        // `finally` registration matches `lower_try`: every
        // return/break/continue/exception inside the region finds it.
        let cleanup = if has_finally {
            let finally_entry = self.builder.create_block();
            let action_var = self.temp_var()?;
            let zero = self.tagged_int(0);
            self.builder.def_var(action_var, zero);
            let pending_root = self.temp_var()?;
            let none = self.none();
            self.define_var(pending_root, none)?;
            let id = self.cleanup_infos.len();
            let break_loop = self.loops.len().checked_sub(1);
            self.cleanup_infos.push(CleanupInfo {
                finally_entry,
                action_var,
                break_loop,
                outer_exc,
                pending_root,
                handler_depth: outer_handler_depth,
            });
            self.cleanups.push(id);
            Some(id)
        } else {
            None
        };

        let dispatch = self.builder.create_block();
        // Everything the clauses (or the final re-raise) produce propagates
        // through the `finally` when one exists.
        let handler_exc = match cleanup {
            Some(id) => ExcTarget::Cleanup(id),
            None => outer_exc,
        };
        // Body exceptions always reach the star dispatch, even with a
        // `finally`: the clauses see them before the cleanup runs.
        let inner_exc = ExcTarget::Handler(dispatch, outer_handler_depth);

        // `try` body.
        self.exc_target = inner_exc;
        self.lower_stmts(body)?;
        // The `except*` dispatch helpers run from the `try` line; keep the
        // line of the actual raise/call site current.
        self.current_line = 0;
        if !self.terminated {
            if else_body.is_empty() {
                self.emit_finally_normal(cleanup, after)?;
            } else {
                let else_block = self.builder.create_block();
                self.jump(else_block);
                self.switch_to(else_block);
                // Exceptions in `else` bypass this statement's clauses.
                self.exc_target = handler_exc;
                self.lower_stmts(else_body)?;
                if !self.terminated {
                    self.emit_finally_normal(cleanup, after)?;
                }
            }
        }

        // `except*` dispatch.
        self.switch_to(dispatch);
        self.exc_target = handler_exc;

        let value_id = self.runtime.exc_value;
        let orig = self.call_rt(value_id, &[])?;
        // Root the original while the session is open; the runtime state roots
        // it again, but this slot covers the gap before `begin` runs.
        let orig_var = self.temp_var()?;
        self.define_var(orig_var, orig)?;
        let clear_id = self.runtime.exc_clear;
        self.call_rt(clear_id, &[])?;
        let token_var = self.temp_var()?;
        let begin_id = self.runtime.exc_star_begin;
        let orig = self.builder.use_var(orig_var);
        let token = self.call_rt(begin_id, &[orig])?;
        self.define_var(token_var, token)?;

        let finish = self.builder.create_block();
        for (position, handler) in handlers.iter().enumerate() {
            let next_handler = if position + 1 == handlers.len() {
                finish
            } else {
                self.builder.create_block()
            };
            let clause_block = self.builder.create_block();
            let matcher = match (handler.exc, handler.exc_expr.as_ref()) {
                (Some(kind), _) => {
                    let tag = self.builder.ins().iconst(types::I32, kind.tag() as i64);
                    let class_id = self.runtime.exception_class;
                    self.call_rt(class_id, &[tag])?
                }
                (None, Some(expr)) => self.lower_expr(expr)?,
                (None, None) => {
                    return Err(CodegenError::new(
                        "internal error: bare except* clause has no matcher",
                    ));
                }
            };
            // A matcher expression that raised replaces the exception being
            // dispatched and propagates unchanged.
            self.emit_exc_check()?;
            let token = self.builder.use_var(token_var);
            let match_id = self.runtime.exc_star_match;
            let matched = self.call_rt(match_id, &[token, matcher])?;
            // An invalid matcher (`except* ExceptionGroup`, a non-class, a
            // tuple with a non-class) raises `TypeError`; propagate it.
            self.emit_exc_check()?;
            let is_none = self.builder.ins().icmp_imm(IntCC::Equal, matched, NONE_TAG);
            self.builder
                .ins()
                .brif(is_none, next_handler, &[], clause_block, &[]);

            self.switch_to(clause_block);
            let match_var = self.temp_var()?;
            self.define_var(match_var, matched)?;
            if let Some(binding) = handler.binding {
                let binding_var = self.local_var(binding)?;
                if handler.binding_cell {
                    let cell = self.builder.use_var(binding_var);
                    let id = self.runtime.cell_set;
                    self.call_void(id, &[cell, matched]);
                } else {
                    self.define_var(binding_var, matched)?;
                }
            }
            // The clause runs with the selected sub-group as the handled
            // exception (`sys.exc_info()` and bare `raise` observe it).
            let push_id = self.runtime.exc_handler_push;
            self.call_rt(push_id, &[matched])?;
            self.shift_handler_depth(1);

            let raised = self.builder.create_block();
            self.exc_target = ExcTarget::Handler(raised, outer_handler_depth);
            let previous_exc = self.current_exc.replace(match_var);
            let lowered = self.lower_stmts(handler.body.as_slice());
            self.current_exc = previous_exc;
            lowered?;
            if !self.terminated {
                let pop_id = self.runtime.exc_handler_pop;
                self.call_rt(pop_id, &[])?;
                self.shift_handler_depth(-1);
                self.jump(next_handler);
            }

            // A clause-body exception is collected for the final re-raise.
            self.switch_to(raised);
            self.exc_target = handler_exc;
            let token = self.builder.use_var(token_var);
            let raised_id = self.runtime.exc_star_raised;
            self.call_rt(raised_id, &[token])?;
            self.jump(next_handler);

            self.switch_to(next_handler);
        }

        // After the last clause: merge and re-raise the remainder. The final
        // loop iteration already switched to `finish`.
        self.exc_target = handler_exc;
        let token = self.builder.use_var(token_var);
        let finish_id = self.runtime.exc_star_finish;
        let remainder = self.call_rt(finish_id, &[token])?;
        self.emit_exc_check()?;
        let done = self.builder.create_block();
        let reraise = self.builder.create_block();
        let is_none = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, remainder, NONE_TAG);
        self.builder.ins().brif(is_none, done, &[], reraise, &[]);

        self.switch_to(reraise);
        self.emit_reraise(remainder)?;
        let target = handler_exc;
        self.emit_jump_exc_target(target)?;

        self.switch_to(done);
        self.emit_finally_normal(cleanup, after)?;

        if let Some(id) = cleanup {
            let popped = self.cleanups.pop();
            if popped != Some(id) {
                return Err(CodegenError::new(
                    "internal error: try cleanup stack is unbalanced",
                ));
            }
            let info = self.cleanup_info(id)?;
            let saved_current = self.current_exc;

            self.exc_target = info.outer_exc;
            self.suppress_pending += 1;
            self.switch_to(info.finally_entry);
            self.finally_slots.push(info.pending_root);
            let lowered = self.lower_stmts(finally_body);
            if self.finally_slots.pop() != Some(info.pending_root) {
                return Err(CodegenError::new(
                    "internal error: finally slot stack is unbalanced",
                ));
            }
            lowered?;
            self.suppress_pending -= 1;
            self.current_exc = saved_current;

            if !self.terminated {
                let pop_id = self.runtime.exc_handler_pop;
                self.call_rt(pop_id, &[])?;
                self.shift_handler_depth(-1);
                let dispatch_block = self.builder.create_block();
                self.jump(dispatch_block);
                self.switch_to(dispatch_block);
                self.emit_action_dispatch(id, after)?;
            }

            self.switch_to(after);
            self.exc_target = outer_exc;
            return Ok(());
        }

        self.switch_to(after);
        self.exc_target = outer_exc;
        Ok(())
    }

    fn lower_raise(
        &mut self,
        exc: Option<ExcKind>,
        msg: Option<&'a Expr>,
        cause: Option<&'a Expr>,
    ) -> Result<(), CodegenError> {
        match exc {
            Some(kind) => {
                // Python evaluates the exception expression before the
                // `from` cause; an exception raised while evaluating either
                // one propagates through the normal exception path.
                let mark = self.scratch_mark();
                let message = match msg {
                    Some(expr) => {
                        let value = self.lower_expr(expr)?;
                        self.scratch_push(value)?;
                        value
                    }
                    None => self.none(),
                };
                let tag = self.builder.ins().iconst(types::I32, kind.tag() as i64);
                match cause {
                    Some(expr) => {
                        let cause = self.lower_expr(expr)?;
                        self.scratch_push(cause)?;
                        let id = self.runtime.raise_from;
                        self.call_rt(id, &[tag, message, cause])?;
                    }
                    None => {
                        let id = self.runtime.raise;
                        self.call_rt(id, &[tag, message])?;
                    }
                }
                self.scratch_release(mark)?;
                let target = self.exc_target;
                self.emit_jump_exc_target(target)?;
            }
            None => {
                if let Some(expr) = msg {
                    // `raise <value>`: the expression evaluates to an
                    // exception object. As with a kind/message raise, the
                    // explicit cause is evaluated after the exception value.
                    let mark = self.scratch_mark();
                    let value = self.lower_expr(expr)?;
                    self.scratch_push(value)?;
                    match cause {
                        Some(expr) => {
                            let cause = self.lower_expr(expr)?;
                            self.scratch_push(cause)?;
                            let id = self.runtime.raise_value_from;
                            self.call_rt(id, &[value, cause])?;
                        }
                        None => {
                            let id = self.runtime.raise_value;
                            self.call_rt(id, &[value])?;
                        }
                    }
                    self.scratch_release(mark)?;
                    let target = self.exc_target;
                    self.emit_jump_exc_target(target)?;
                    return Ok(());
                }
                if cause.is_some() {
                    return Err(CodegenError::new(
                        "invalid IR: bare raise cannot have an explicit cause",
                    ));
                }
                // A `finally` body entered by an exception sees that
                // in-flight exception as its innermost exception state, so a
                // bare `raise` there re-raises it — even when an enclosing
                // `except` arm is still handling an earlier exception
                // (`test_finally_reraise`). Every other entry (normal
                // completion, return, break, continue) parks `None`, and the
                // enclosing handler is the next candidate.
                if let Some(slot) = self.finally_slots.last().copied() {
                    let value = self.builder.use_var(slot);
                    let none = self.none();
                    let has_value = self.builder.ins().icmp(IntCC::NotEqual, value, none);
                    let parked = self.builder.create_block();
                    let fallback = self.builder.create_block();
                    self.builder
                        .ins()
                        .brif(has_value, parked, &[], fallback, &[]);

                    self.switch_to(parked);
                    self.emit_reraise(value)?;
                    let target = self.exc_target;
                    self.emit_jump_exc_target(target)?;

                    self.switch_to(fallback);
                    if let Some(exc_var) = self.current_exc {
                        // The `finally` completed normally inside an
                        // `except` arm: that arm's exception is handled.
                        let value = self.builder.use_var(exc_var);
                        self.emit_reraise(value)?;
                        let target = self.exc_target;
                        self.emit_jump_exc_target(target)?;
                    } else {
                        self.lower_bare_raise_fallback()?;
                    }
                } else if let Some(exc_var) = self.current_exc {
                    // Bare raise inside an `except` arm re-raises the handled
                    // exception object, preserving type, message and location.
                    let value = self.builder.use_var(exc_var);
                    self.emit_reraise(value)?;
                    let target = self.exc_target;
                    self.emit_jump_exc_target(target)?;
                } else {
                    self.lower_bare_raise_fallback()?;
                }
            }
        }
        Ok(())
    }

    /// Bare `raise` without a lexical handler context: propagate a pending
    /// exception, then re-raise the thread's handled exception (CPython's
    /// `tstate->exc_info->exc_value`, which a function called from an `except`
    /// arm also observes), and otherwise raise `RuntimeError`.
    fn lower_bare_raise_fallback(&mut self) -> Result<(), CodegenError> {
        let pending_id = self.runtime.exc_pending;
        let pending = self.call_rt(pending_id, &[])?;
        let has_exception = self.builder.ins().icmp_imm(IntCC::NotEqual, pending, 0);
        let propagate = self.builder.create_block();
        let check_handled = self.builder.create_block();
        self.builder
            .ins()
            .brif(has_exception, propagate, &[], check_handled, &[]);

        self.switch_to(propagate);
        let target = self.exc_target;
        self.emit_jump_exc_target(target)?;

        self.switch_to(check_handled);
        let handled_id = self.runtime.exc_handled;
        let handled = self.call_rt(handled_id, &[])?;
        let none = self.none();
        let has_handled = self.builder.ins().icmp(IntCC::NotEqual, handled, none);
        let reraise = self.builder.create_block();
        let missing = self.builder.create_block();
        self.builder
            .ins()
            .brif(has_handled, reraise, &[], missing, &[]);

        self.switch_to(reraise);
        self.emit_reraise(handled)?;
        let target = self.exc_target;
        self.emit_jump_exc_target(target)?;

        self.switch_to(missing);
        let message = self.str_const("No active exception to reraise")?;
        let tag = self
            .builder
            .ins()
            .iconst(types::I32, ExcKind::RuntimeError.tag() as i64);
        let id = self.runtime.raise;
        self.call_rt(id, &[tag, message])?;
        let target = self.exc_target;
        self.emit_jump_exc_target(target)?;
        Ok(())
    }

    fn lower_expr(&mut self, expr: &'a Expr) -> Result<Value, CodegenError> {
        match &expr.kind {
            ExprKind::Const(value) => self.lower_const(value),
            ExprKind::Local(id) => {
                let var = self.local_var(*id)?;
                Ok(self.builder.use_var(var))
            }
            ExprKind::CellGet(id) => {
                let var = self.local_var(*id)?;
                let cell = self.builder.use_var(var);
                let id = self.runtime.cell_get;
                self.call_rt(id, &[cell])
            }
            ExprKind::CellSet { target, value } => {
                let mark = self.scratch_mark();
                let value = self.lower_expr(value)?;
                self.scratch_push(value)?;
                let var = self.local_var(*target)?;
                let cell = self.builder.use_var(var);
                let id = self.runtime.cell_set;
                self.call_void(id, &[cell, value]);
                self.scratch_release(mark)?;
                Ok(value)
            }
            ExprKind::NamedExpr { target, value } => {
                // The value is evaluated first, then stored in the local; the
                // local is a GC root via `declare_var`, so the value stays
                // reachable while it is also the expression result.
                let var = self.local_var(*target)?;
                let value = self.lower_expr(value)?;
                self.define_var(var, value)?;
                Ok(value)
            }
            ExprKind::GlobalSet {
                module,
                name,
                value,
            } => {
                // Store into the runtime global table and yield the stored
                // value, so an assignment expression to a `global` name has
                // the value of its right-hand side.
                let module_args = self.module_name_args(module)?;
                let name_args = self.module_name_args(name)?;
                let mark = self.scratch_mark();
                let value = self.lower_expr(value)?;
                self.scratch_push(value)?;
                let id = self.runtime.global_set;
                let _ = self.call_rt(
                    id,
                    &[
                        module_args.0,
                        module_args.1,
                        name_args.0,
                        name_args.1,
                        value,
                    ],
                )?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                Ok(value)
            }
            // Internal string accumulator; the frontend only emits these for
            // a local it proved to be a pure `s += ...` accumulator.
            ExprKind::StrBuilderNew { init } => {
                let mark = self.scratch_mark();
                let init = self.lower_expr(init)?;
                self.scratch_push(init)?;
                let id = self.runtime.str_builder_new;
                let result = self.call_rt(id, &[init])?;
                self.scratch_release(mark)?;
                Ok(result)
            }
            ExprKind::StrBuilderAppend { builder, value } => {
                // `s += rhs` evaluates the right-hand side before reading the
                // target. Appending may raise (`TypeError`, `__radd__`), so
                // the result is exception-checked. Both operands stay rooted
                // while the other one is evaluated and during the call.
                let mark = self.scratch_mark();
                let value = self.lower_expr(value)?;
                self.scratch_push(value)?;
                let builder = self.lower_expr(builder)?;
                self.scratch_push(builder)?;
                let id = self.runtime.str_builder_append;
                let result = self.call_rt(id, &[builder, value])?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            ExprKind::StrBuilderFinish { builder } => {
                let mark = self.scratch_mark();
                let builder = self.lower_expr(builder)?;
                self.scratch_push(builder)?;
                let id = self.runtime.str_builder_finish;
                let result = self.call_rt(id, &[builder])?;
                self.scratch_release(mark)?;
                Ok(result)
            }
            ExprKind::Bin { op, lhs, rhs } => {
                // Fuse an f-string `... + ...` chain into one native string
                // builder only when it carries at least one static format
                // field; ordinary string addition and every unsupported shape
                // keep the exact existing lowering.
                if matches!(op, BinOp::Add) && expr.ty == Type::Str {
                    if let Some(result) = self.lower_fstring_chain(lhs, rhs)? {
                        return Ok(result);
                    }
                }
                // Both operands are evaluated left to right before the
                // operation itself, as in Python. The left operand is a root
                // while the right one runs, and both stay in the frame while
                // the runtime operator may allocate.
                let lhs_ty = lhs.ty;
                let rhs_ty = rhs.ty;
                let both_static_int = lhs_ty == Type::Int && rhs_ty == Type::Int;
                if !both_static_int {
                    match op {
                        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                            return self.lower_fused_top_op(*op, lhs, rhs);
                        }
                        BinOp::Pow => {
                            if let Some(exponent) = fused_pow_exponent(rhs) {
                                let fused = self.lower_fused_pow(lhs, exponent)?;
                                return self.finish_fused(fused);
                            }
                        }
                        _ => {}
                    }
                }
                // Both operands already rooted by their own frame slot or by
                // the interned/global constant tables need no scratch copies:
                // their evaluation cannot rebind or collect them away, and
                // fresh heap operands keep the conservative scratch roots.
                let const_arith = int_const_arith_delta(*op, lhs, rhs);
                let root_operands = !(expr_is_rooted_simple(lhs) && expr_is_rooted_simple(rhs));
                let mark = self.scratch_mark();
                let lhs = self.lower_expr(lhs)?;
                if root_operands {
                    self.scratch_push(lhs)?;
                }
                let rhs = self.lower_expr(rhs)?;
                if root_operands {
                    self.scratch_push(rhs)?;
                }
                // The checked tagged-int fast paths are only *specialisations*
                // of the dynamic operator: both guard that every operand is a
                // tagged immediate and branch to `hydro_binop` otherwise, so
                // they are exact for `Any` operands too. List elements and
                // other untyped reads are `Any`, and this avoids the full
                // runtime dispatcher on the hot `previous[j] + 1` shape.
                let binop_id = self.runtime.binop;
                let result = if lhs_ty == Type::Int && rhs_ty == Type::Int {
                    match op {
                        // The tagged-int fast path is only exact when the
                        // result stays an `int`; other results (e.g. `/`)
                        // go through the runtime operator.
                        BinOp::Add | BinOp::Sub | BinOp::Mul if expr.ty == Type::Int => {
                            if let Some((base_is_rhs, delta)) = const_arith {
                                let base = if base_is_rhs { rhs } else { lhs };
                                self.lower_guarded_int_const_arith(
                                    *op, lhs, rhs, base, delta, binop_id,
                                )?
                            } else {
                                self.lower_int_arith(*op, lhs, rhs)?
                            }
                        }
                        // `int % int` always yields an `int`, so the guarded
                        // fast path is exact regardless of the static result
                        // annotation.
                        BinOp::Mod => self.lower_int_arith(*op, lhs, rhs)?,
                        BinOp::Eq | BinOp::Ne => self.lower_equality(*op, lhs, rhs)?,
                        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                            self.lower_int_comparison(*op, lhs, rhs)?
                        }
                        _ => self.lower_binop(*op, lhs, rhs)?,
                    }
                } else {
                    match op {
                        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Mod => {
                            if let Some((base_is_rhs, delta)) = const_arith {
                                let base = if base_is_rhs { rhs } else { lhs };
                                self.lower_guarded_int_const_arith(
                                    *op, lhs, rhs, base, delta, binop_id,
                                )?
                            } else {
                                self.lower_int_arith(*op, lhs, rhs)?
                            }
                        }
                        BinOp::Eq | BinOp::Ne => self.lower_equality(*op, lhs, rhs)?,
                        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                            self.lower_int_comparison(*op, lhs, rhs)?
                        }
                        _ => self.lower_binop(*op, lhs, rhs)?,
                    }
                };
                if root_operands {
                    self.scratch_release(mark)?;
                }
                Ok(result)
            }
            ExprKind::Un { op, operand } => {
                let mark = self.scratch_mark();
                let operand = self.lower_expr(operand)?;
                self.scratch_push(operand)?;
                let code = self.builder.ins().iconst(types::I32, op.code() as i64);
                let id = self.runtime.unop;
                let result = self.call_rt(id, &[code, operand])?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            ExprKind::BoolOp { op, lhs, rhs } => self.lower_boolop(*op, lhs, rhs),
            ExprKind::IfExp { test, then, orelse } => self.lower_ifexp(test, then, orelse),
            ExprKind::List(items) => {
                let id = self.runtime.list_new;
                self.lower_items_literal(items, "list literal", id)
            }
            ExprKind::Tuple(items) => {
                let id = self.runtime.tuple_new;
                self.lower_items_literal(items, "tuple literal", id)
            }
            ExprKind::Set(items) => {
                let id = self.runtime.set_new;
                self.lower_items_literal(items, "set literal", id)
            }
            ExprKind::Template {
                strings,
                interpolations,
            } => {
                // PEP 750: build each `Interpolation` in source order, then
                // the `Template`. Every intermediate value stays rooted while
                // later interpolations allocate.
                let mark = self.scratch_mark();
                let mut string_values = Vec::with_capacity(strings.len());
                for text in strings {
                    let value = self.str_const(text)?;
                    self.scratch_push(value)?;
                    string_values.push(value);
                }
                let mut interpolation_values = Vec::with_capacity(interpolations.len());
                for interpolation in interpolations {
                    let iter_mark = self.scratch_mark();
                    let value = self.lower_expr(&interpolation.value)?;
                    self.scratch_push(value)?;
                    let format_spec = match &interpolation.format_spec {
                        Some(spec) => {
                            let spec = self.lower_expr(spec)?;
                            self.scratch_push(spec)?;
                            spec
                        }
                        None => self.none(),
                    };
                    let (expression_ptr, expression_len) =
                        self.static_bytes(interpolation.expression.as_bytes())?;
                    let conversion = self
                        .builder
                        .ins()
                        .iconst(types::I32, i64::from(interpolation.conversion));
                    let self_documenting = self.builder.ins().iconst(
                        types::I32,
                        i64::from(u8::from(interpolation.self_documenting)),
                    );
                    let id = self.runtime.interpolation_new;
                    let result = self.call_rt(
                        id,
                        &[
                            value,
                            expression_ptr,
                            expression_len,
                            conversion,
                            format_spec,
                            self_documenting,
                        ],
                    )?;
                    self.scratch_release(iter_mark)?;
                    self.scratch_push(result)?;
                    self.emit_exc_check()?;
                    interpolation_values.push(result);
                }
                let strings_slot =
                    self.stack_array_slot(string_values.len(), "template strings")?;
                for (index, value) in string_values.iter().enumerate() {
                    self.builder
                        .ins()
                        .stack_store(*value, strings_slot, (index * 8) as i32);
                }
                let interpolations_slot =
                    self.stack_array_slot(interpolation_values.len(), "template interpolations")?;
                for (index, value) in interpolation_values.iter().enumerate() {
                    self.builder
                        .ins()
                        .stack_store(*value, interpolations_slot, (index * 8) as i32);
                }
                let strings_ptr = self.builder.ins().stack_addr(self.ptr_ty, strings_slot, 0);
                let strings_len = self
                    .builder
                    .ins()
                    .iconst(self.ptr_ty, string_values.len() as i64);
                let interpolations_ptr =
                    self.builder
                        .ins()
                        .stack_addr(self.ptr_ty, interpolations_slot, 0);
                let interpolations_len = self
                    .builder
                    .ins()
                    .iconst(self.ptr_ty, interpolation_values.len() as i64);
                let strings_scope = self.open_scope(strings_ptr, string_values.len())?;
                let interpolations_scope =
                    self.open_scope(interpolations_ptr, interpolation_values.len())?;
                let id = self.runtime.template_new;
                let result = self.call_rt(
                    id,
                    &[
                        strings_len,
                        strings_ptr,
                        interpolations_len,
                        interpolations_ptr,
                    ],
                )?;
                self.close_scope(interpolations_scope);
                self.close_scope(strings_scope);
                self.clear_stack_array(interpolations_slot, interpolation_values.len())?;
                self.clear_stack_array(strings_slot, string_values.len())?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            ExprKind::Dict(pairs) => {
                let mark = self.scratch_mark();
                let mut keys = Vec::with_capacity(pairs.len());
                let mut values = Vec::with_capacity(pairs.len());
                // Python evaluates each key before its value, pairs in source
                // order; duplicate keys are resolved by the runtime. Earlier
                // elements stay rooted in the scratch region while later ones
                // may allocate.
                for (key, value) in pairs {
                    let key = self.lower_expr(key)?;
                    self.scratch_push(key)?;
                    let value = self.lower_expr(value)?;
                    self.scratch_push(value)?;
                    keys.push(key);
                    values.push(value);
                }
                let key_slot = self.stack_array_slot(pairs.len(), "dict literal keys")?;
                let value_slot = self.stack_array_slot(pairs.len(), "dict literal values")?;
                for (index, (key, value)) in keys.iter().zip(&values).enumerate() {
                    self.builder
                        .ins()
                        .stack_store(*key, key_slot, (index * 8) as i32);
                    self.builder
                        .ins()
                        .stack_store(*value, value_slot, (index * 8) as i32);
                }
                let keys_ptr = self.builder.ins().stack_addr(self.ptr_ty, key_slot, 0);
                let values_ptr = self.builder.ins().stack_addr(self.ptr_ty, value_slot, 0);
                let argc = self.builder.ins().iconst(self.ptr_ty, pairs.len() as i64);
                let keys_scope = self.open_scope(keys_ptr, pairs.len())?;
                let values_scope = self.open_scope(values_ptr, pairs.len())?;
                let id = self.runtime.dict_new;
                let result = self.call_rt(id, &[argc, keys_ptr, values_ptr])?;
                self.close_scope(values_scope);
                self.close_scope(keys_scope);
                self.clear_stack_array(value_slot, pairs.len())?;
                self.clear_stack_array(key_slot, pairs.len())?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            ExprKind::ListComp { element, clauses } => {
                self.lower_comprehension(clauses.as_slice(), CompEmit::List(element))
            }
            ExprKind::SetComp { element, clauses } => {
                self.lower_comprehension(clauses.as_slice(), CompEmit::Set(element))
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => self.lower_comprehension(clauses.as_slice(), CompEmit::Dict(key, value)),
            ExprKind::Subscript { object, index } => {
                // Guarded inline fast paths for list/str indexing; every
                // non-matching shape falls back to the unchanged runtime
                // subscript, so semantics stay exact.
                let object_ty = object.ty;
                let view = match &object.kind {
                    ExprKind::Local(id) => self.fast_view_for(*id),
                    _ => None,
                };
                let mark = self.scratch_mark();
                let object = self.lower_expr(object)?;
                self.scratch_push(object)?;
                let index = self.lower_expr(index)?;
                self.scratch_push(index)?;
                let result = self.lower_subscript_fast(object, index, object_ty, view)?;
                self.scratch_release(mark)?;
                Ok(result)
            }
            ExprKind::Slice {
                object,
                start,
                stop,
                step,
            } => {
                // Python evaluates the sliced object before the bounds, then
                // the bounds in source order (start, stop, step). Every
                // evaluated operand stays rooted until the call returns.
                let object_ty = object.ty;
                let mark = self.scratch_mark();
                let object = self.lower_expr(object)?;
                self.scratch_push(object)?;
                let start = match start {
                    Some(start) => {
                        let value = self.lower_expr(start)?;
                        self.scratch_push(value)?;
                        value
                    }
                    None => self.none(),
                };
                let stop = match stop {
                    Some(stop) => {
                        let value = self.lower_expr(stop)?;
                        self.scratch_push(value)?;
                        value
                    }
                    None => self.none(),
                };
                let step = match step {
                    Some(step) => {
                        let value = self.lower_expr(step)?;
                        self.scratch_push(value)?;
                        value
                    }
                    None => self.none(),
                };
                let id = match object_ty {
                    Type::List => self.runtime.list_slice,
                    Type::Tuple => self.runtime.tuple_slice,
                    _ => self.runtime.slice,
                };
                let result = self.call_rt(id, &[object, start, stop, step])?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            ExprKind::ModuleCall {
                module,
                function,
                args,
                keywords,
            } => self.lower_module_call(module, function, args, keywords),
            ExprKind::ModuleRef { module } => self.lower_module_ref(module),
            ExprKind::ExtensionModuleRef { module, path } => {
                self.lower_extension_module_ref(module, path)
            }
            ExprKind::DeferredImport {
                module,
                member,
                path,
            } => self.lower_deferred_import(module, member.as_deref(), path.as_deref()),
            ExprKind::GlobalGet { module, name } => self.lower_global_get(module, name),
            ExprKind::ModuleAttr { module, name } => self.lower_module_attr(module, name),
            ExprKind::ExtensionAttr { path, member } => self.lower_extension_attr(path, member),
            ExprKind::GetAttr { object, name } => self.lower_getattr(object, name),
            ExprKind::MethodCall {
                object,
                method,
                args,
                star,
                keywords,
                double_star,
            } => self.lower_method_call(
                object,
                method,
                args,
                star.as_deref(),
                keywords,
                double_star.as_deref(),
            ),
            ExprKind::FunctionRef(id) => {
                let defines = self.is_lambda_with_defaults(*id);
                self.lower_function_ref(*id, defines)
            }
            ExprKind::BuiltinRef(builtin) => self.lower_builtin_ref(*builtin),
            ExprKind::ExceptionClass(kind) => {
                let tag = self.builder.ins().iconst(types::I32, kind.tag() as i64);
                let id = self.runtime.exception_class;
                let class = self.call_rt(id, &[tag])?;
                self.emit_exc_check()?;
                Ok(class)
            }
            ExprKind::IndirectCall { callee, args, star } => {
                self.lower_indirect_call(callee, args, star.as_deref(), false)
            }
            ExprKind::Call { callee, args } => self.lower_call(callee, args),
            ExprKind::CallFull {
                callee,
                args,
                star,
                keywords,
                double_star,
            } => self.lower_call_full(
                callee,
                args,
                star.as_deref(),
                keywords,
                double_star.as_deref(),
            ),
            ExprKind::CallKw {
                callee,
                args,
                keywords,
            } => self.lower_call_kw(callee, args, keywords),
            ExprKind::ClassCall {
                class,
                init,
                args,
                dynamic_kwargs,
                param_names,
                kwarg_index,
                class_name,
            } => self.lower_class_call(
                class,
                *init,
                args,
                dynamic_kwargs.as_deref(),
                param_names,
                *kwarg_index,
                class_name,
            ),
            ExprKind::DeferredCall { callee, args } => {
                self.lower_deferred_call(callee.as_deref(), args)
            }
            ExprKind::Await { value } => {
                if let ExprKind::IndirectCall { callee, args, star } = &value.kind {
                    if let ExprKind::GetAttr { object, name } = &callee.kind {
                        if name == "__anext__" && args.is_empty() && star.is_none() {
                            return self.lower_method_call(
                                object,
                                "\u{0}hydro_anext_await",
                                &[],
                                None,
                                &[],
                                None,
                            );
                        }
                    }
                }
                if let Some(result) = self.lower_awaited_call(value)? {
                    return Ok(result);
                }
                let mark = self.scratch_mark();
                let value = self.lower_expr(value)?;
                self.scratch_push(value)?;
                let id = self.runtime.await_value;
                let result = self.call_rt(id, &[value])?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            ExprKind::Yield { value } => {
                // A local slot or interned/global constant already roots the
                // yielded value; only a freshly computed expression needs a
                // scratch root across `hydro_yield_checked`.
                let needs_root = value
                    .as_ref()
                    .is_some_and(|expr| !expr_is_rooted_simple(expr));
                let mark = if needs_root {
                    Some(self.scratch_mark())
                } else {
                    None
                };
                let value = match value {
                    Some(expr) => {
                        let value = self.lower_expr(expr)?;
                        if needs_root {
                            self.scratch_push(value)?;
                        }
                        value
                    }
                    None => self.none(),
                };
                // Returns the value passed to the resume that continues the
                // generator (`send(value)`, or `None` for `next`).
                let id = self.runtime.yield_value;
                let sent = self.call_rt(id, &[value])?;
                if let Some(mark) = mark {
                    self.scratch_release(mark)?;
                }
                self.emit_yield_error_check(sent)
            }
            ExprKind::YieldFrom { value } => {
                let mark = self.scratch_mark();
                let value = self.lower_expr(value)?;
                self.scratch_push(value)?;
                // Delegates iteration; the result is the delegate's return
                // value (or `None` for a plain iterator).
                let id = self.runtime.yield_from;
                let result = self.call_rt(id, &[value])?;
                self.scratch_release(mark)?;
                self.emit_exc_check()?;
                Ok(result)
            }
        }
    }

    fn lower_binop(&mut self, op: BinOp, lhs: Value, rhs: Value) -> Result<Value, CodegenError> {
        let code = self.builder.ins().iconst(types::I32, op.code() as i64);
        let id = self.runtime.binop;
        let result = self.call_rt(id, &[code, lhs, rhs])?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower an augmented-assignment operator. The runtime tries the left
    /// operand's `__i<op>__` method and then falls back to the ordinary
    /// binary operator, matching CPython's in-place protocol.
    fn lower_inplace_binop(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs: Value,
    ) -> Result<Value, CodegenError> {
        let code = self.builder.ins().iconst(types::I32, op.code() as i64);
        let id = self.runtime.inplace_binop;
        let result = self.call_rt(id, &[code, lhs, rhs])?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Guards one already-evaluated tagged value as a fused leaf operand.
    ///
    /// Plain heap floats and tagged integers enter the fast path; every other
    /// value stays slow and keeps the original boxed operand for the generic
    /// fallback.
    fn fused_guard_boxed(
        &mut self,
        value: Value,
        needs_root: bool,
    ) -> Result<FusedResult, CodegenError> {
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I8);
        self.builder.append_block_param(join, types::F64);
        self.builder.append_block_param(join, types::I8);
        let float_check = self.builder.create_block();
        let non_float = self.builder.create_block();
        let int_block = self.builder.create_block();
        let slow_block = self.builder.create_block();

        // Float-heavy leaves are the hot case: test the heap tag first and
        // inspect the object kind without recomputing the tag. A heap object
        // of another kind joins with `fast_ok = 0`, so it takes the generic
        // path; only non-heap values dispatch to the non-float blocks, where
        // a tagged integer takes the integer fast path and everything else
        // stays slow.
        let tag = self.builder.ins().band_imm(value, TAG_MASK);
        let heap_tag = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_HEAP);
        self.builder
            .ins()
            .brif(heap_tag, float_check, &[], non_float, &[]);

        self.switch_to(float_check);
        let ptr = self.builder.ins().band_imm(value, !TAG_MASK);
        let kind = self.load_kind(ptr, OBJ_KIND_OFFSET);
        let is_float = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_FLOAT));
        // Speculatively read the payload as an f64 for every heap object so
        // the float fast path needs only the heap-tag branch and the kind
        // compare, with no second branch/join. Every payload block is at
        // least 8 bytes and 8-byte aligned, so the load is always safe.
        // Non-floats join with `fast_ok = is_float = 0`: the combined fast
        // condition requires both operands' fast_ok flags, and slow paths
        // materialise from the original boxed `value`, so the arbitrary
        // loaded bits never affect non-float semantics.
        let data = self.load_word(ptr, OBJ_DATA_OFFSET);
        let float_value = self
            .builder
            .ins()
            .load(types::F64, MemFlags::new(), data, 0);
        let one = self.builder.ins().iconst(types::I8, 1);
        let zero = self.builder.ins().iconst(types::I8, 0);
        let flag = self.builder.ins().select(is_float, one, zero);
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(flag),
                ir::BlockArg::from(float_value),
                ir::BlockArg::from(flag),
            ],
        );
        self.terminated = true;

        self.switch_to(non_float);
        let tagged_int = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
        self.builder
            .ins()
            .brif(tagged_int, int_block, &[], slow_block, &[]);

        self.switch_to(int_block);
        let payload = self.untag_int(value);
        let int_float = self.builder.ins().fcvt_from_sint(types::F64, payload);
        let ok = self.builder.ins().iconst(types::I8, 1);
        let not_float = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(ok),
                ir::BlockArg::from(int_float),
                ir::BlockArg::from(not_float),
            ],
        );
        self.terminated = true;

        self.switch_to(slow_block);
        let not_ok = self.builder.ins().iconst(types::I8, 0);
        let zero = self.builder.ins().f64const(0.0);
        let not_float = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(not_ok),
                ir::BlockArg::from(zero),
                ir::BlockArg::from(not_float),
            ],
        );
        self.terminated = true;

        self.switch_to(join);
        let (fast_ok, fast_val, is_float) = {
            let params = self.builder.block_params(join);
            if params.len() != 3 {
                return Err(CodegenError::new(
                    "internal error: fused operand join has wrong arity",
                ));
            }
            (params[0], params[1], params[2])
        };
        Ok(FusedResult {
            fast_ok,
            fast_val,
            is_float,
            boxed: value,
            origin: FusedOrigin::Leaf,
            needs_root,
        })
    }

    fn lower_fused_leaf(&mut self, expr: &'a Expr) -> Result<FusedResult, CodegenError> {
        if let ExprKind::Const(constant) = &expr.kind {
            match constant {
                Const::Float(value) => {
                    let fast_val = self.builder.ins().f64const(*value);
                    let fast_ok = self.builder.ins().iconst(types::I8, 1);
                    let is_float = self.builder.ins().iconst(types::I8, 1);
                    let boxed = self.none();
                    return Ok(FusedResult {
                        fast_ok,
                        fast_val,
                        is_float,
                        boxed,
                        origin: FusedOrigin::ConstFloat(*value),
                        needs_root: false,
                    });
                }
                Const::Int(value) if (TAGGED_INT_MIN..=TAGGED_INT_MAX).contains(value) => {
                    let fast_val = self.builder.ins().f64const(*value as f64);
                    let fast_ok = self.builder.ins().iconst(types::I8, 1);
                    let is_float = self.builder.ins().iconst(types::I8, 0);
                    let boxed = self.tagged_int(value.wrapping_shl(3));
                    return Ok(FusedResult {
                        fast_ok,
                        fast_val,
                        is_float,
                        boxed,
                        origin: FusedOrigin::Leaf,
                        needs_root: false,
                    });
                }
                _ => {}
            }
        }
        let value = self.lower_expr(expr)?;
        self.fused_guard_boxed(value, true)
    }

    fn lower_fused(&mut self, expr: &'a Expr) -> Result<FusedResult, CodegenError> {
        if let Some(argument) = math_sqrt_argument(expr) {
            return self.lower_fused_sqrt(argument);
        }
        if let ExprKind::Bin { op, lhs, rhs } = &expr.kind {
            let both_static_int = lhs.ty == Type::Int && rhs.ty == Type::Int;
            if !both_static_int {
                match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                        return self.lower_fused_op(*op, lhs, rhs);
                    }
                    BinOp::Pow => {
                        if let Some(exponent) = fused_pow_exponent(rhs) {
                            return self.lower_fused_pow(lhs, exponent);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.lower_fused_leaf(expr)
    }

    /// Top-level guarded arithmetic: when the whole tree is pure local/
    /// constant `+`/`-`/`*`/`/` arithmetic with a float-capable operand at
    /// every operator, lower all leaves once, check they are plain heap
    /// floats in one straight-line guard chain, and compute the entire tree
    /// in unboxed `f64` registers before boxing the single final result.
    /// Any failed guard (int, bool, subclass, instance, mixed value) or a
    /// zero divisor falls into the existing guarded/generic lowering, which
    /// preserves exact int fast paths, reflected methods, errors and NaN or
    /// signed-zero IEEE behavior. Non-pure trees keep the existing lowering.
    fn lower_fused_top_op(
        &mut self,
        op: BinOp,
        lhs_expr: &'a Expr,
        rhs_expr: &'a Expr,
    ) -> Result<Value, CodegenError> {
        if let Some((leaves, tree)) = flat_float_plan(op, lhs_expr, rhs_expr) {
            return self.lower_flat_float_tree(op, lhs_expr, rhs_expr, &leaves, &tree);
        }
        let fused = self.lower_fused_op(op, lhs_expr, rhs_expr)?;
        self.finish_fused(fused)
    }

    /// Emits the straight-line all-float fast path for a pure arithmetic
    /// tree and an exact generic fallback block. Leaf local reads return the
    /// same values in both paths (no leaf can call or rebind anything), so
    /// the fallback can re-lower the original expressions directly.
    fn lower_flat_float_tree(
        &mut self,
        op: BinOp,
        lhs_expr: &'a Expr,
        rhs_expr: &'a Expr,
        leaves: &[FlatFloatLeaf],
        tree: &FlatFloatNode,
    ) -> Result<Value, CodegenError> {
        let fallback = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);

        let mut values = Vec::with_capacity(leaves.len());
        for leaf in leaves {
            match leaf {
                FlatFloatLeaf::Local(id) => {
                    let var = self.local_var(*id)?;
                    let value = self.builder.use_var(var);
                    let tag = self.builder.ins().band_imm(value, TAG_MASK);
                    let is_heap = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_HEAP);
                    let heap_block = self.builder.create_block();
                    self.builder
                        .ins()
                        .brif(is_heap, heap_block, &[], fallback, &[]);
                    self.switch_to(heap_block);
                    let ptr = self.builder.ins().band_imm(value, !TAG_MASK);
                    let kind = self.load_kind(ptr, OBJ_KIND_OFFSET);
                    let is_float =
                        self.builder
                            .ins()
                            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_FLOAT));
                    let float_block = self.builder.create_block();
                    self.builder
                        .ins()
                        .brif(is_float, float_block, &[], fallback, &[]);
                    self.switch_to(float_block);
                    // Every heap payload block is at least 8 bytes and
                    // 8-byte aligned; the kind check above rejects every
                    // non-float before the payload is read.
                    let data = self.load_word(ptr, OBJ_DATA_OFFSET);
                    let float_val = self
                        .builder
                        .ins()
                        .load(types::F64, MemFlags::new(), data, 0);
                    values.push(float_val);
                }
                FlatFloatLeaf::Value(value) => {
                    values.push(self.builder.ins().f64const(*value));
                }
            }
        }

        let result = self.emit_flat_float_node(tree, &values, fallback)?;
        let id = self.runtime.float_new;
        let boxed = self.call_rt(id, &[result])?;
        self.builder.ins().jump(join, &[ir::BlockArg::from(boxed)]);
        self.terminated = true;

        self.switch_to(fallback);
        let slow_mark = self.scratch_mark();
        let fused = self.lower_fused_op(op, lhs_expr, rhs_expr)?;
        let slow_value = self.finish_fused(fused)?;
        self.scratch_release(slow_mark)?;
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(slow_value)]);
        self.terminated = true;

        self.switch_to(join);
        self.block_param(join)
    }

    /// Evaluates a flat arithmetic node in `f64`, branching to `fallback`
    /// when a division divisor is zero (including `-0.0`) so the runtime
    /// reports Python's exact ZeroDivisionError.
    fn emit_flat_float_node(
        &mut self,
        node: &FlatFloatNode,
        values: &[Value],
        fallback: Block,
    ) -> Result<Value, CodegenError> {
        match node {
            FlatFloatNode::Leaf(index) => values
                .get(*index)
                .copied()
                .ok_or_else(|| CodegenError::new("internal error: missing flat float leaf")),
            FlatFloatNode::Bin { op, lhs, rhs } => {
                let left = self.emit_flat_float_node(lhs.as_ref(), values, fallback)?;
                let right = self.emit_flat_float_node(rhs.as_ref(), values, fallback)?;
                match op {
                    BinOp::Add => Ok(self.builder.ins().fadd(left, right)),
                    BinOp::Sub => Ok(self.builder.ins().fsub(left, right)),
                    BinOp::Mul => Ok(self.builder.ins().fmul(left, right)),
                    BinOp::Div => {
                        let zero = self.builder.ins().f64const(0.0);
                        let nonzero = self.builder.ins().fcmp(FloatCC::NotEqual, right, zero);
                        let divide_block = self.builder.create_block();
                        self.builder
                            .ins()
                            .brif(nonzero, divide_block, &[], fallback, &[]);
                        self.switch_to(divide_block);
                        Ok(self.builder.ins().fdiv(left, right))
                    }
                    _ => Err(CodegenError::new(
                        "internal error: non-arithmetic flat float operator",
                    )),
                }
            }
        }
    }

    fn lower_fused_op(
        &mut self,
        op: BinOp,
        lhs_expr: &'a Expr,
        rhs_expr: &'a Expr,
    ) -> Result<FusedResult, CodegenError> {
        let mark = self.scratch_mark();
        let lhs = self.lower_fused(lhs_expr)?;
        // A local read already lives in its shadow-frame slot, and nothing in
        // a pure arithmetic RHS can rebind it, so no scratch push is needed.
        let lhs_rooted =
            matches!(&lhs_expr.kind, ExprKind::Local(_)) && expr_is_pure_arith_reads(rhs_expr);
        if lhs.needs_root && !lhs_rooted {
            self.scratch_push(lhs.boxed)?;
        }
        let rhs = self.lower_fused(rhs_expr)?;
        let result = self.lower_fused_combine(op, lhs, rhs, FusedCombineMode::Binary)?;
        self.scratch_release(mark)?;
        Ok(result)
    }

    fn fused_fast_condition(&mut self, op: BinOp, lhs: FusedResult, rhs: FusedResult) -> Value {
        // `fast_ok` and `is_float` are I8 0/1 flags, so the boolean
        // combination needs no compare-to-zero normalisation.
        let both_ok = self.builder.ins().band(lhs.fast_ok, rhs.fast_ok);
        let any_float = self.builder.ins().bor(lhs.is_float, rhs.is_float);
        let mut fast = self.builder.ins().band(both_ok, any_float);
        if op == BinOp::Div {
            let zero = self.builder.ins().f64const(0.0);
            let nonzero = self
                .builder
                .ins()
                .fcmp(FloatCC::NotEqual, rhs.fast_val, zero);
            fast = self.builder.ins().band(fast, nonzero);
        }
        fast
    }

    /// Materialises a staged operand as a boxed tagged value.
    ///
    /// Leaf values are already boxed. A computed fast value allocates here
    /// (only ever in a slow fallback block); a computed slow value keeps its
    /// generic result. A float literal resolves its interned object only here.
    fn materialize_fused(&mut self, result: FusedResult) -> Result<Value, CodegenError> {
        match result.origin {
            FusedOrigin::Leaf => Ok(result.boxed),
            FusedOrigin::ConstFloat(value) => {
                let float = self.builder.ins().f64const(value);
                let id = self.runtime.const_float;
                self.call_rt(id, &[float])
            }
            FusedOrigin::Computed => {
                let fast_block = self.builder.create_block();
                let slow_block = self.builder.create_block();
                let join = self.builder.create_block();
                self.builder.append_block_param(join, types::I64);
                self.builder
                    .ins()
                    .brif(result.fast_ok, fast_block, &[], slow_block, &[]);
                self.switch_to(fast_block);
                let id = self.runtime.float_new;
                let boxed = self.call_rt(id, &[result.fast_val])?;
                self.builder.ins().jump(join, &[ir::BlockArg::from(boxed)]);
                self.terminated = true;
                self.switch_to(slow_block);
                self.builder
                    .ins()
                    .jump(join, &[ir::BlockArg::from(result.boxed)]);
                self.terminated = true;
                self.switch_to(join);
                self.block_param(join)
            }
        }
    }

    fn lower_fused_combine(
        &mut self,
        op: BinOp,
        lhs: FusedResult,
        rhs: FusedResult,
        mode: FusedCombineMode,
    ) -> Result<FusedResult, CodegenError> {
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I8);
        self.builder.append_block_param(join, types::F64);
        self.builder.append_block_param(join, types::I8);
        self.builder.append_block_param(join, types::I64);
        let fast_block = self.builder.create_block();
        let slow_block = self.builder.create_block();
        let condition = self.fused_fast_condition(op, lhs, rhs);
        self.builder
            .ins()
            .brif(condition, fast_block, &[], slow_block, &[]);

        self.switch_to(fast_block);
        let fast_val = match op {
            BinOp::Add => self.builder.ins().fadd(lhs.fast_val, rhs.fast_val),
            BinOp::Sub => self.builder.ins().fsub(lhs.fast_val, rhs.fast_val),
            BinOp::Mul => self.builder.ins().fmul(lhs.fast_val, rhs.fast_val),
            BinOp::Div => self.builder.ins().fdiv(lhs.fast_val, rhs.fast_val),
            _ => {
                return Err(CodegenError::new(
                    "internal error: non-arithmetic fused operator",
                ));
            }
        };
        let ok = self.builder.ins().iconst(types::I8, 1);
        let float_flag = self.builder.ins().iconst(types::I8, 1);
        let none = self.none();
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(ok),
                ir::BlockArg::from(fast_val),
                ir::BlockArg::from(float_flag),
                ir::BlockArg::from(none),
            ],
        );
        self.terminated = true;

        self.switch_to(slow_block);
        // Root the original boxed operands before materialising either one;
        // materialisation of a computed fast operand allocates a float and
        // can collect. The scratch slots are released inside this cold block
        // so the hot fast/join path pays no clearing stores.
        let slow_mark = self.scratch_mark();
        if lhs.needs_root {
            self.scratch_push(lhs.boxed)?;
        }
        if rhs.needs_root {
            self.scratch_push(rhs.boxed)?;
        }
        let lhs_box = self.materialize_fused(lhs)?;
        self.scratch_push(lhs_box)?;
        let rhs_box = self.materialize_fused(rhs)?;
        self.scratch_push(rhs_box)?;
        let slow_val = match mode {
            FusedCombineMode::Binary => match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul => {
                    self.lower_int_arith(op, lhs_box, rhs_box)?
                }
                BinOp::Div => self.lower_binop(op, lhs_box, rhs_box)?,
                _ => {
                    return Err(CodegenError::new(
                        "internal error: non-arithmetic fused operator",
                    ));
                }
            },
            FusedCombineMode::Inplace => match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul => {
                    self.lower_inplace_int_arith(op, lhs_box, rhs_box)?
                }
                _ => self.lower_inplace_binop(op, lhs_box, rhs_box)?,
            },
        };
        self.scratch_release(slow_mark)?;
        let not_ok = self.builder.ins().iconst(types::I8, 0);
        let zero = self.builder.ins().f64const(0.0);
        let not_float = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(not_ok),
                ir::BlockArg::from(zero),
                ir::BlockArg::from(not_float),
                ir::BlockArg::from(slow_val),
            ],
        );
        self.terminated = true;

        self.switch_to(join);
        let (fast_ok, fast_val, is_float, boxed) = {
            let params = self.builder.block_params(join);
            if params.len() != 4 {
                return Err(CodegenError::new(
                    "internal error: fused result join has wrong arity",
                ));
            }
            (params[0], params[1], params[2], params[3])
        };
        Ok(FusedResult {
            fast_ok,
            fast_val,
            is_float,
            boxed,
            origin: FusedOrigin::Computed,
            needs_root: true,
        })
    }

    /// `math.sqrt(x)` as an unboxed operand.
    ///
    /// The fast branch takes a plain float or tagged int that is not negative
    /// (NaN compares false and takes the slow branch too) while no `math`
    /// attribute is overridden; everything else calls the module function,
    /// which raises the domain error or converts the operand.
    fn lower_fused_sqrt(&mut self, argument: &'a Expr) -> Result<FusedResult, CodegenError> {
        let base = self.lower_fused(argument)?;
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I8);
        self.builder.append_block_param(join, types::F64);
        self.builder.append_block_param(join, types::I8);
        self.builder.append_block_param(join, types::I64);
        let fast_block = self.builder.create_block();
        let slow_block = self.builder.create_block();

        let zero = self.builder.ins().f64const(0.0);
        let in_domain = self
            .builder
            .ins()
            .fcmp(FloatCC::GreaterThanOrEqual, base.fast_val, zero);
        let overrides = self.data_addr(self.runtime.attribute_overrides);
        let overrides = self.load_word(overrides, 0);
        let overrides = self
            .builder
            .ins()
            .band_imm(overrides, hydro_runtime::abi::OVERRIDE_MATH as i64);
        let no_override = self.builder.ins().icmp_imm(IntCC::Equal, overrides, 0);
        let condition = self.builder.ins().band(base.fast_ok, in_domain);
        let condition = self.builder.ins().band(condition, no_override);
        self.builder
            .ins()
            .brif(condition, fast_block, &[], slow_block, &[]);

        self.switch_to(fast_block);
        let root = self.builder.ins().sqrt(base.fast_val);
        let yes = self.builder.ins().iconst(types::I8, 1);
        let none = self.none();
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(yes),
                ir::BlockArg::from(root),
                ir::BlockArg::from(yes),
                ir::BlockArg::from(none),
            ],
        );
        self.terminated = true;

        self.switch_to(slow_block);
        let mark = self.scratch_mark();
        if base.needs_root {
            self.scratch_push(base.boxed)?;
        }
        let argument_base = self.scratch_mark();
        let boxed = self.materialize_fused(base)?;
        self.scratch_push(boxed)?;
        let (module_ptr, module_len) = self.static_bytes(b"math")?;
        let (function_ptr, function_len) = self.static_bytes(b"sqrt")?;
        let argc = self.builder.ins().iconst(self.ptr_ty, 1);
        let argv = self.scratch_array_ptr(argument_base, 1)?;
        let id = self.runtime.module_call;
        let slow_val = self.call_rt(
            id,
            &[
                module_ptr,
                module_len,
                function_ptr,
                function_len,
                argc,
                argv,
            ],
        )?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        let no = self.builder.ins().iconst(types::I8, 0);
        let zero = self.builder.ins().f64const(0.0);
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(no),
                ir::BlockArg::from(zero),
                ir::BlockArg::from(no),
                ir::BlockArg::from(slow_val),
            ],
        );
        self.terminated = true;

        self.switch_to(join);
        let params = self.builder.block_params(join);
        let [fast_ok, fast_val, is_float, boxed] = *params else {
            return Err(CodegenError::new(
                "internal error: fused sqrt join has wrong arity",
            ));
        };
        Ok(FusedResult {
            fast_ok,
            fast_val,
            is_float,
            boxed,
            origin: FusedOrigin::Computed,
            needs_root: true,
        })
    }

    fn lower_fused_pow(
        &mut self,
        base_expr: &'a Expr,
        exponent: FusedPowExp,
    ) -> Result<FusedResult, CodegenError> {
        let base = self.lower_fused(base_expr)?;

        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I8);
        self.builder.append_block_param(join, types::F64);
        self.builder.append_block_param(join, types::I8);
        self.builder.append_block_param(join, types::I64);
        let fast_join = self.builder.create_block();
        self.builder.append_block_param(fast_join, types::F64);
        let fast_entry = self.builder.create_block();
        let slow_block = self.builder.create_block();

        let can_fast = match exponent {
            FusedPowExp::SquareInt => self.builder.ins().band(base.fast_ok, base.is_float),
            FusedPowExp::SqrtHalf | FusedPowExp::SquareFloat => base.fast_ok,
        };
        self.builder
            .ins()
            .brif(can_fast, fast_entry, &[], slow_block, &[]);

        self.switch_to(fast_entry);
        match exponent {
            FusedPowExp::SqrtHalf => {
                let x = base.fast_val;
                let zero = self.builder.ins().f64const(0.0);
                let neg_inf = self.builder.ins().f64const(f64::NEG_INFINITY);
                let inf = self.builder.ins().f64const(f64::INFINITY);
                let lt_zero = self.builder.ins().fcmp(FloatCC::LessThan, x, zero);
                let negative_block = self.builder.create_block();
                let non_negative_block = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(lt_zero, negative_block, &[], non_negative_block, &[]);
                self.switch_to(negative_block);
                let is_neg_inf = self.builder.ins().fcmp(FloatCC::Equal, x, neg_inf);
                self.builder.ins().brif(
                    is_neg_inf,
                    fast_join,
                    &[ir::BlockArg::from(inf)],
                    slow_block,
                    &[],
                );
                self.switch_to(non_negative_block);
                let is_zero = self.builder.ins().fcmp(FloatCC::Equal, x, zero);
                let sqrt_block = self.builder.create_block();
                let zero_result = self.builder.ins().f64const(0.0);
                self.builder.ins().brif(
                    is_zero,
                    fast_join,
                    &[ir::BlockArg::from(zero_result)],
                    sqrt_block,
                    &[],
                );
                self.switch_to(sqrt_block);
                let root = self.builder.ins().sqrt(x);
                self.builder
                    .ins()
                    .jump(fast_join, &[ir::BlockArg::from(root)]);
                self.terminated = true;
            }
            FusedPowExp::SquareFloat | FusedPowExp::SquareInt => {
                let x = base.fast_val;
                let result = self.builder.ins().fmul(x, x);
                let neg_inf = self.builder.ins().f64const(f64::NEG_INFINITY);
                let inf = self.builder.ins().f64const(f64::INFINITY);
                let finite_neg = self.builder.ins().fcmp(FloatCC::GreaterThan, x, neg_inf);
                let finite_pos = self.builder.ins().fcmp(FloatCC::LessThan, x, inf);
                let finite = self.builder.ins().band(finite_neg, finite_pos);
                let result_pos_inf = self.builder.ins().fcmp(FloatCC::Equal, result, inf);
                let result_neg_inf = self.builder.ins().fcmp(FloatCC::Equal, result, neg_inf);
                let result_inf = self.builder.ins().bor(result_pos_inf, result_neg_inf);
                let overflow = self.builder.ins().band(finite, result_inf);
                self.builder.ins().brif(
                    overflow,
                    slow_block,
                    &[],
                    fast_join,
                    &[ir::BlockArg::from(result)],
                );
            }
        }
        self.terminated = true;

        self.switch_to(fast_join);
        let fast_value = self.block_param(fast_join)?;
        let ok = self.builder.ins().iconst(types::I8, 1);
        let float_flag = self.builder.ins().iconst(types::I8, 1);
        let none = self.none();
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(ok),
                ir::BlockArg::from(fast_value),
                ir::BlockArg::from(float_flag),
                ir::BlockArg::from(none),
            ],
        );
        self.terminated = true;

        self.switch_to(slow_block);
        let slow_mark = self.scratch_mark();
        if base.needs_root {
            self.scratch_push(base.boxed)?;
        }
        let base_box = self.materialize_fused(base)?;
        self.scratch_push(base_box)?;
        let exp_box = match exponent {
            FusedPowExp::SqrtHalf => {
                let exp = self.builder.ins().f64const(0.5);
                let id = self.runtime.const_float;
                self.call_rt(id, &[exp])?
            }
            FusedPowExp::SquareFloat => {
                let exp = self.builder.ins().f64const(2.0);
                let id = self.runtime.const_float;
                self.call_rt(id, &[exp])?
            }
            FusedPowExp::SquareInt => self.tagged_int(2_i64 << INT_TAG_SHIFT),
        };
        self.scratch_push(exp_box)?;
        let slow_val = self.lower_binop(BinOp::Pow, base_box, exp_box)?;
        self.scratch_release(slow_mark)?;
        let not_ok = self.builder.ins().iconst(types::I8, 0);
        let zero = self.builder.ins().f64const(0.0);
        let not_float = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().jump(
            join,
            &[
                ir::BlockArg::from(not_ok),
                ir::BlockArg::from(zero),
                ir::BlockArg::from(not_float),
                ir::BlockArg::from(slow_val),
            ],
        );
        self.terminated = true;

        self.switch_to(join);
        let (fast_ok, fast_val, is_float, boxed) = {
            let params = self.builder.block_params(join);
            if params.len() != 4 {
                return Err(CodegenError::new(
                    "internal error: fused result join has wrong arity",
                ));
            }
            (params[0], params[1], params[2], params[3])
        };
        Ok(FusedResult {
            fast_ok,
            fast_val,
            is_float,
            boxed,
            origin: FusedOrigin::Computed,
            needs_root: true,
        })
    }

    /// Boxes a top-level fused result: the fast branch allocates one plain
    /// float; the slow branch forwards its already-boxed generic result.
    fn finish_fused(&mut self, result: FusedResult) -> Result<Value, CodegenError> {
        match result.origin {
            FusedOrigin::Leaf => Ok(result.boxed),
            FusedOrigin::ConstFloat(value) => {
                let float = self.builder.ins().f64const(value);
                let id = self.runtime.const_float;
                self.call_rt(id, &[float])
            }
            FusedOrigin::Computed => {
                let fast_block = self.builder.create_block();
                let slow_block = self.builder.create_block();
                let join = self.builder.create_block();
                self.builder.append_block_param(join, types::I64);
                self.builder
                    .ins()
                    .brif(result.fast_ok, fast_block, &[], slow_block, &[]);
                self.switch_to(fast_block);
                let id = self.runtime.float_new;
                let boxed = self.call_rt(id, &[result.fast_val])?;
                self.builder.ins().jump(join, &[ir::BlockArg::from(boxed)]);
                self.terminated = true;
                self.switch_to(slow_block);
                self.builder
                    .ins()
                    .jump(join, &[ir::BlockArg::from(result.boxed)]);
                self.terminated = true;
                self.switch_to(join);
                self.block_param(join)
            }
        }
    }

    fn lower_fused_aug_assign(
        &mut self,
        var: Variable,
        op: BinOp,
        value: &'a Expr,
    ) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let rhs = self.lower_fused(value)?;
        let lhs_value = self.builder.use_var(var);
        let lhs = self.fused_guard_boxed(lhs_value, true)?;
        // Both operands are materialised and rooted inside the combine's slow
        // block; the hot fast path needs no scratch roots and the combine
        // releases its own before joining.
        let combined = self.lower_fused_combine(op, lhs, rhs, FusedCombineMode::Inplace)?;
        self.scratch_release(mark)?;
        self.finish_fused(combined)
    }

    /// Recover the payload of a tagged integer (`v >> 3`, arithmetic shift).
    fn untag_int(&mut self, value: Value) -> Value {
        self.builder.ins().sshr_imm(value, INT_TAG_SHIFT)
    }

    /// Condition: `true` when `value` is a tagged `int` with a non-negative
    /// payload. Bools carry the special tag, so they take the generic path.
    fn tagged_non_negative_int(&mut self, value: Value) -> Value {
        let tag = self.builder.ins().band_imm(value, TAG_MASK);
        let is_int = self.builder.ins().icmp_imm(IntCC::Equal, tag, 0);
        let non_negative = self
            .builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, value, 0);
        self.builder.ins().band(is_int, non_negative)
    }

    /// Condition: `true` when neither operand needs the dynamic operator.
    ///
    /// Shared guard for the tagged-int fast paths. Both operands must be
    /// tagged `int` payloads: a promoted `BigInt` lives at the heap tag
    /// (`0b010`) and the special immediates (`None`, `True`, `False`) at
    /// `0b001`, so neither may be shifted as a number.
    fn int_operands_tagged(&mut self, lhs: Value, rhs: Value) -> Value {
        // Both tags are 000 exactly when the bitwise OR of their low three
        // bits is zero (valid tags are 000/001/010; one OR + one mask saves a
        // compare and a band over the separate-tag form).
        let combined = self.builder.ins().bor(lhs, rhs);
        let tag = self.builder.ins().band_imm(combined, TAG_MASK);
        self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT)
    }

    /// `int op int` for `+`, `-`, `*` and `%` with tagged-int operands.
    /// Untags, checks overflow and the tagged-immediate range (and for `%`
    /// guards a zero divisor and applies Python's floor-sign correction),
    /// then retags; a heap operand, zero divisor, or out-of-range result
    /// branches to `hydro_binop`, whose `value::int_result` promotes to a
    /// heap `BigInt` or raises the exact runtime error.
    fn lower_int_arith(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs: Value,
    ) -> Result<Value, CodegenError> {
        let slow_id = self.runtime.binop;
        self.lower_guarded_int_arith(op, lhs, rhs, slow_id)
    }

    /// Guarded tagged-int fast path for an in-place arithmetic operator on a
    /// statically-`int` target with an `Any` right side. Both tagged operands
    /// use the same checked fast path as [`Self::lower_int_arith`];
    /// heap/BigInt/other operands, a zero modulo divisor, and out-of-range
    /// results fall back to `hydro_inplace_binop` so CPython's in-place
    /// protocol is preserved.
    fn lower_inplace_int_arith(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs: Value,
    ) -> Result<Value, CodegenError> {
        let slow_id = self.runtime.inplace_binop;
        self.lower_guarded_int_arith(op, lhs, rhs, slow_id)
    }

    /// Tagged-int `+`/`-` with a compile-time integer constant operand.
    ///
    /// A tagged operand's low three bits are zero, so the result is computed
    /// by adding the tagged delta directly (for example `i += 1` adds `8`).
    /// One signed bound check catches both underflow and overflow out of the
    /// tagged range; a non-int operand or out-of-range result branches to the
    /// same runtime fallback as the general int path, preserving heap
    /// `BigInt`, bool-special and user-protocol behavior. `base` is the
    /// non-constant operand; `lhs`/`rhs` retain the original order for the
    /// slow runtime operator.
    fn lower_guarded_int_const_arith(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs: Value,
        base: Value,
        delta: i64,
        slow_id: FuncId,
    ) -> Result<Value, CodegenError> {
        if !matches!(op, BinOp::Add | BinOp::Sub) {
            return self.lower_guarded_int_arith(op, lhs, rhs, slow_id);
        }
        let fast_block = self.builder.create_block();
        let slow_block = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);

        let tag = self.builder.ins().band_imm(base, TAG_MASK);
        let is_int = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
        // Both operands are multiples of 8 (tagged immediates), so signed
        // overflow past i64 is exactly overflow past the tagged range:
        // checked add computes the tagged result and its range test in one
        // operation without a constant boundary load.
        let delta_value = self.builder.ins().iconst(types::I64, delta);
        let (sum, overflowed) = self.builder.ins().sadd_overflow(base, delta_value);
        let in_range = self.builder.ins().icmp_imm(IntCC::Equal, overflowed, 0);
        let ok = self.builder.ins().band(is_int, in_range);
        self.builder
            .ins()
            .brif(ok, fast_block, &[], slow_block, &[]);

        self.switch_to(fast_block);
        self.builder.ins().jump(join, &[ir::BlockArg::from(sum)]);
        self.terminated = true;

        self.switch_to(slow_block);
        // The fallback may invoke user code (`__iadd__`/`__add__`) or promote
        // to a heap BigInt, so root both operands immediately before the call.
        let mark = self.scratch_mark();
        self.scratch_push(lhs)?;
        self.scratch_push(rhs)?;
        let code = self.builder.ins().iconst(types::I32, op.code() as i64);
        let slow_value = self.call_rt(slow_id, &[code, lhs, rhs])?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(slow_value)]);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: int arith join has no parameter"))
    }

    /// Shared checked tagged-int arithmetic path with a configurable runtime
    /// fallback (`hydro_binop` or `hydro_inplace_binop`).
    fn lower_guarded_int_arith(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs: Value,
        slow_id: FuncId,
    ) -> Result<Value, CodegenError> {
        if !matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Mod) {
            return Err(CodegenError::new(
                "internal error: non-arithmetic operator on the int fast path",
            ));
        }
        // Guard before untagging.
        let operands_tagged = self.int_operands_tagged(lhs, rhs);

        let fast_block = self.builder.create_block();
        let slow_block = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder
            .ins()
            .brif(operands_tagged, fast_block, &[], slow_block, &[]);

        self.switch_to(fast_block);
        let fast_arg = match op {
            BinOp::Mod => {
                let a = self.untag_int(lhs);
                let b = self.untag_int(rhs);
                // A zero divisor must raise through the runtime operator.
                let nonzero_divisor = self.builder.ins().icmp_imm(IntCC::NotEqual, b, 0);
                let remainder_block = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(nonzero_divisor, remainder_block, &[], slow_block, &[]);
                self.switch_to(remainder_block);
                // Cranelift `srem` is truncating like Rust `%`; Python's
                // floor-modulo remainder takes the divisor's sign, so adjust
                // when the truncating remainder is nonzero and the signs
                // differ. |result| < |b| <= 2^60, so the result always fits
                // the tagged-immediate range and never needs promotion.
                let remainder = self.builder.ins().srem(a, b);
                let nonzero = self.builder.ins().icmp_imm(IntCC::NotEqual, remainder, 0);
                let different_signs = self.builder.ins().bxor(remainder, b);
                let different_signs =
                    self.builder
                        .ins()
                        .icmp_imm(IntCC::SignedLessThan, different_signs, 0);
                let adjust = self.builder.ins().band(nonzero, different_signs);
                let corrected = self.builder.ins().iadd(remainder, b);
                let result = self.builder.ins().select(adjust, corrected, remainder);
                let tagged = self.builder.ins().ishl_imm(result, INT_TAG_SHIFT);
                [ir::BlockArg::from(tagged)]
            }
            _ => {
                // Tagged values are `payload << 3`, so for `+`/`-` adding/subtracting
                // the operands directly yields the tagged result. Signed overflow out
                // of i64 is exactly overflow out of the tagged immediate range (the
                // multiples of 8 in i64 cover both tagged bounds), so a checked
                // add/sub replaces untag, range and retag. Multiplication still
                // untags and rechecks both i64 and tagged-range overflow.
                let (result, in_range, needs_retag) = match op {
                    BinOp::Add => {
                        let (result, overflowed) = self.builder.ins().sadd_overflow(lhs, rhs);
                        let ok = self.builder.ins().icmp_imm(IntCC::Equal, overflowed, 0);
                        (result, ok, false)
                    }
                    BinOp::Sub => {
                        let (result, overflowed) = self.builder.ins().ssub_overflow(lhs, rhs);
                        let ok = self.builder.ins().icmp_imm(IntCC::Equal, overflowed, 0);
                        (result, ok, false)
                    }
                    BinOp::Mul => {
                        let a = self.untag_int(lhs);
                        let b = self.untag_int(rhs);
                        let (result, overflowed) = self.builder.ins().smul_overflow(a, b);
                        let no_i64_overflow =
                            self.builder.ins().icmp_imm(IntCC::Equal, overflowed, 0);
                        let shifted = self.builder.ins().iadd_imm(result, TAGGED_INT_OFFSET);
                        let spans = TAGGED_INT_SPAN;
                        let tagged_range = self.builder.ins().icmp_imm(
                            IntCC::UnsignedLessThanOrEqual,
                            shifted,
                            spans,
                        );
                        let ok = self.builder.ins().band(no_i64_overflow, tagged_range);
                        (result, ok, true)
                    }
                    _ => unreachable!("operator was checked above"),
                };

                let retag_block = self.builder.create_block();
                // Out-of-range results join the heap-guard slow path, so the runtime
                // promotion (`value::int_result`) is the single authority for values
                // that do not fit a tagged immediate.
                self.builder
                    .ins()
                    .brif(in_range, retag_block, &[], slow_block, &[]);

                self.switch_to(retag_block);
                let tagged = if needs_retag {
                    self.builder.ins().ishl_imm(result, INT_TAG_SHIFT)
                } else {
                    result
                };
                [ir::BlockArg::from(tagged)]
            }
        };
        self.builder.ins().jump(join, &fast_arg);
        self.terminated = true;

        // Reached from the heap guard and from the overflow check. It sees the
        // original tagged operands and returns either a tagged int or a heap
        // `BigInt`, so the join is a single `i64` value assignable to the
        // statically-`int` target.
        self.switch_to(slow_block);
        // A heap/BigInt operand or an i64 overflow reaches the runtime
        // operator, which may allocate or invoke user code; root both live
        // operands for that call (the fast path pays no stores).
        let mark = self.scratch_mark();
        self.scratch_push(lhs)?;
        self.scratch_push(rhs)?;
        let code = self.builder.ins().iconst(types::I32, op.code() as i64);
        let slow_value = self.call_rt(slow_id, &[code, lhs, rhs])?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        let slow_arg = [ir::BlockArg::from(slow_value)];
        self.builder.ins().jump(join, &slow_arg);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: int arith join has no parameter"))
    }

    /// `a == b` / `a != b` with inline fast paths for tagged ints and plain
    /// strings. Strings compare identity first, then byte length and the single
    /// byte of one-character strings (the shape produced by string indexing,
    /// which is served from the Latin-1 cache with no allocation). Everything
    /// else, including str subclasses with an overridden `__eq__`, takes the
    /// runtime operator unchanged.
    fn lower_equality(&mut self, op: BinOp, lhs: Value, rhs: Value) -> Result<Value, CodegenError> {
        let is_eq = op == BinOp::Eq;
        let condition_code = if is_eq { IntCC::Equal } else { IntCC::NotEqual };
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        let slow = self.builder.create_block();

        let int_guard = self.int_operands_tagged(lhs, rhs);
        let int_fast = self.builder.create_block();
        let non_int = self.builder.create_block();
        self.builder
            .ins()
            .brif(int_guard, int_fast, &[], non_int, &[]);

        self.switch_to(int_fast);
        let a = self.untag_int(lhs);
        let b = self.untag_int(rhs);
        let condition = self.builder.ins().icmp(condition_code, a, b);
        let truthy = self.builder.ins().iconst(types::I64, TRUE_TAG);
        let falsy = self.builder.ins().iconst(types::I64, FALSE_TAG);
        let result = self.builder.ins().select(condition, truthy, falsy);
        self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
        self.terminated = true;

        // Non-int: only plain heap floats and plain strings enter their
        // inline paths; everything else uses the runtime operator.
        self.switch_to(non_int);
        let lhs_heap = self.is_heap_value(lhs);
        let rhs_heap = self.is_heap_value(rhs);
        let both_heap = self.builder.ins().band(lhs_heap, rhs_heap);
        let float_dispatch = self.builder.create_block();
        self.builder
            .ins()
            .brif(both_heap, float_dispatch, &[], slow, &[]);

        self.switch_to(float_dispatch);
        let float_lhs_ptr = self.builder.ins().band_imm(lhs, !TAG_MASK);
        let float_rhs_ptr = self.builder.ins().band_imm(rhs, !TAG_MASK);
        let float_lhs_kind = self.load_kind(float_lhs_ptr, OBJ_KIND_OFFSET);
        let float_rhs_kind = self.load_kind(float_rhs_ptr, OBJ_KIND_OFFSET);
        let float_lhs_is_float =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, float_lhs_kind, i64::from(KIND_FLOAT));
        let float_rhs_is_float =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, float_rhs_kind, i64::from(KIND_FLOAT));
        let both_float = self
            .builder
            .ins()
            .band(float_lhs_is_float, float_rhs_is_float);
        let float_fast = self.builder.create_block();
        let str_dispatch = self.builder.create_block();
        self.builder
            .ins()
            .brif(both_float, float_fast, &[], str_dispatch, &[]);

        self.switch_to(float_fast);
        let float_lhs_data = self.load_word(float_lhs_ptr, OBJ_DATA_OFFSET);
        let float_rhs_data = self.load_word(float_rhs_ptr, OBJ_DATA_OFFSET);
        let float_lhs_value =
            self.builder
                .ins()
                .load(types::F64, MemFlags::new(), float_lhs_data, 0);
        let float_rhs_value =
            self.builder
                .ins()
                .load(types::F64, MemFlags::new(), float_rhs_data, 0);
        let float_code = if is_eq {
            FloatCC::Equal
        } else {
            FloatCC::NotEqual
        };
        let float_condition = self
            .builder
            .ins()
            .fcmp(float_code, float_lhs_value, float_rhs_value);
        let float_truthy = self.builder.ins().iconst(types::I64, TRUE_TAG);
        let float_falsy = self.builder.ins().iconst(types::I64, FALSE_TAG);
        let float_result = self
            .builder
            .ins()
            .select(float_condition, float_truthy, float_falsy);
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(float_result)]);
        self.terminated = true;

        self.switch_to(str_dispatch);
        let lhs_ptr = self.builder.ins().band_imm(lhs, !TAG_MASK);
        let rhs_ptr = self.builder.ins().band_imm(rhs, !TAG_MASK);
        let lhs_kind = self.load_kind(lhs_ptr, OBJ_KIND_OFFSET);
        let rhs_kind = self.load_kind(rhs_ptr, OBJ_KIND_OFFSET);
        let lhs_is_str = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, lhs_kind, i64::from(KIND_STR));
        let rhs_is_str = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, rhs_kind, i64::from(KIND_STR));
        let both_str = self.builder.ins().band(lhs_is_str, rhs_is_str);
        let str_fast = self.builder.create_block();
        let len_check_block = self.builder.create_block();
        let byte_block = self.builder.create_block();
        let true_block = self.builder.create_block();
        let false_block = self.builder.create_block();
        self.builder.ins().brif(both_str, str_fast, &[], slow, &[]);

        self.switch_to(str_fast);
        // Pointer identity is enough for immutable strings and is the common
        // hit for cached one-character strings.
        let same_ptr = self.builder.ins().icmp(IntCC::Equal, lhs, rhs);
        self.builder
            .ins()
            .brif(same_ptr, true_block, &[], len_check_block, &[]);

        self.switch_to(len_check_block);
        let lhs_len = self.load_word(lhs_ptr, OBJ_FAST_LEN_OFFSET);
        let rhs_len = self.load_word(rhs_ptr, OBJ_FAST_LEN_OFFSET);
        let same_len = self.builder.ins().icmp(IntCC::Equal, lhs_len, rhs_len);
        let len_equal_block = self.builder.create_block();
        self.builder
            .ins()
            .brif(same_len, len_equal_block, &[], false_block, &[]);

        self.switch_to(len_equal_block);
        let is_one = self.builder.ins().icmp_imm(IntCC::Equal, lhs_len, 1);
        let is_zero = self.builder.ins().icmp_imm(IntCC::Equal, lhs_len, 0);
        let not_one = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_one, byte_block, &[], not_one, &[]);
        self.switch_to(not_one);
        // Two empty strings are equal; longer equal-length strings use the
        // runtime content comparison.
        self.builder.ins().brif(is_zero, true_block, &[], slow, &[]);

        self.switch_to(byte_block);
        let lhs_ptr_data = self.load_word(lhs_ptr, OBJ_FAST_PTR_OFFSET);
        let rhs_ptr_data = self.load_word(rhs_ptr, OBJ_FAST_PTR_OFFSET);
        let lhs_byte = self.load_byte_u64(lhs_ptr_data, 0);
        let rhs_byte = self.load_byte_u64(rhs_ptr_data, 0);
        let same_byte = self.builder.ins().icmp(IntCC::Equal, lhs_byte, rhs_byte);
        self.builder
            .ins()
            .brif(same_byte, true_block, &[], false_block, &[]);

        // true_block / false_block produce the Eq/Ne result directly.
        let eq_truth = if is_eq { TRUE_TAG } else { FALSE_TAG };
        let eq_false = if is_eq { FALSE_TAG } else { TRUE_TAG };
        self.switch_to(true_block);
        let truth_val = self.builder.ins().iconst(types::I64, eq_truth);
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(truth_val)]);
        self.terminated = true;
        self.switch_to(false_block);
        let false_val = self.builder.ins().iconst(types::I64, eq_false);
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(false_val)]);
        self.terminated = true;

        self.switch_to(slow);
        let code = self.builder.ins().iconst(types::I32, op.code() as i64);
        let slow_value = self.call_rt(self.runtime.binop, &[code, lhs, rhs])?;
        self.emit_exc_check()?;
        if !self.terminated {
            self.builder
                .ins()
                .jump(join, &[ir::BlockArg::from(slow_value)]);
            self.terminated = true;
        }

        self.switch_to(join);
        self.block_param(join)
    }

    /// `int cmp int` for the six comparison operators.
    ///
    /// Ordering comparisons on two tagged immediates would already be exact
    /// (the payload encoding is monotonic), but untagging keeps the rule
    /// simple: compare payloads, then materialize the `True`/`False`
    /// sentinels. A heap operand (a promoted `BigInt` held in a statically
    /// `int` local) instead branches to `hydro_binop`, since its pointer must
    /// not be untagged.
    fn lower_int_comparison(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs: Value,
    ) -> Result<Value, CodegenError> {
        let (condition_code, float_code) = match op {
            BinOp::Eq => (IntCC::Equal, FloatCC::Equal),
            BinOp::Ne => (IntCC::NotEqual, FloatCC::NotEqual),
            BinOp::Lt => (IntCC::SignedLessThan, FloatCC::LessThan),
            BinOp::Le => (IntCC::SignedLessThanOrEqual, FloatCC::LessThanOrEqual),
            BinOp::Gt => (IntCC::SignedGreaterThan, FloatCC::GreaterThan),
            BinOp::Ge => (IntCC::SignedGreaterThanOrEqual, FloatCC::GreaterThanOrEqual),
            _ => {
                return Err(CodegenError::new(
                    "internal error: non-comparison operator on the int fast path",
                ));
            }
        };
        let operands_tagged = self.int_operands_tagged(lhs, rhs);

        let fast_block = self.builder.create_block();
        let slow_block = self.builder.create_block();
        let non_int = self.builder.create_block();
        let heap_dispatch = self.builder.create_block();
        let float_block = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder
            .ins()
            .brif(operands_tagged, fast_block, &[], non_int, &[]);

        self.switch_to(fast_block);
        let a = self.untag_int(lhs);
        let b = self.untag_int(rhs);
        let condition = self.builder.ins().icmp(condition_code, a, b);
        // `True` is 17 and `False` is 9 in the runtime's special immediates
        // (`value::TRUE` / `value::FALSE`); both are plain constants.
        let truthy = self.builder.ins().iconst(types::I64, TRUE_TAG);
        let falsy = self.builder.ins().iconst(types::I64, FALSE_TAG);
        let result = self.builder.ins().select(condition, truthy, falsy);
        let fast_arg = [ir::BlockArg::from(result)];
        self.builder.ins().jump(join, &fast_arg);
        self.terminated = true;

        // Non-int: only two plain heap floats enter the inline path.
        self.switch_to(non_int);
        let lhs_heap = self.is_heap_value(lhs);
        let rhs_heap = self.is_heap_value(rhs);
        let both_heap = self.builder.ins().band(lhs_heap, rhs_heap);
        self.builder
            .ins()
            .brif(both_heap, heap_dispatch, &[], slow_block, &[]);

        self.switch_to(heap_dispatch);
        let float_lhs_ptr = self.builder.ins().band_imm(lhs, !TAG_MASK);
        let float_rhs_ptr = self.builder.ins().band_imm(rhs, !TAG_MASK);
        let float_lhs_kind = self.load_kind(float_lhs_ptr, OBJ_KIND_OFFSET);
        let float_rhs_kind = self.load_kind(float_rhs_ptr, OBJ_KIND_OFFSET);
        let float_lhs_is_float =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, float_lhs_kind, i64::from(KIND_FLOAT));
        let float_rhs_is_float =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, float_rhs_kind, i64::from(KIND_FLOAT));
        let both_float = self
            .builder
            .ins()
            .band(float_lhs_is_float, float_rhs_is_float);
        self.builder
            .ins()
            .brif(both_float, float_block, &[], slow_block, &[]);

        self.switch_to(float_block);
        let float_lhs_data = self.load_word(float_lhs_ptr, OBJ_DATA_OFFSET);
        let float_rhs_data = self.load_word(float_rhs_ptr, OBJ_DATA_OFFSET);
        let float_lhs_value =
            self.builder
                .ins()
                .load(types::F64, MemFlags::new(), float_lhs_data, 0);
        let float_rhs_value =
            self.builder
                .ins()
                .load(types::F64, MemFlags::new(), float_rhs_data, 0);
        let float_condition = self
            .builder
            .ins()
            .fcmp(float_code, float_lhs_value, float_rhs_value);
        let float_truthy = self.builder.ins().iconst(types::I64, TRUE_TAG);
        let float_falsy = self.builder.ins().iconst(types::I64, FALSE_TAG);
        let float_result = self
            .builder
            .ins()
            .select(float_condition, float_truthy, float_falsy);
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(float_result)]);
        self.terminated = true;

        // Both inputs are integers, so the runtime comparison returns the same
        // `True`/`False` sentinels as the fast path; checking the pending
        // exception keeps a malformed heap operand from being silently
        // ignored.
        self.switch_to(slow_block);
        let code = self.builder.ins().iconst(types::I32, op.code() as i64);
        let id = self.runtime.binop;
        let slow_value = self.call_rt(id, &[code, lhs, rhs])?;
        self.emit_exc_check()?;
        let slow_arg = [ir::BlockArg::from(slow_value)];
        self.builder.ins().jump(join, &slow_arg);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: int comparison join has no parameter")
            })
    }

    /// Lower `lhs and rhs` / `lhs or rhs` to the value of the deciding
    /// operand.
    ///
    /// A `BoolOp` nested on the left of another one has its result tested by
    /// the parent. Lowering it to a value and then calling `hydro_truthy` on
    /// that value would test an operand the inner chain already tested, so the
    /// inner tree is instead walked with the parent's continuations as its
    /// truthiness targets (see [`Self::lower_boolop_test`]). Every operand is
    /// evaluated and tested at most once, in source order.
    fn lower_boolop(
        &mut self,
        op: BoolOp,
        lhs: &'a Expr,
        rhs: &'a Expr,
    ) -> Result<Value, CodegenError> {
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        // Target for the right operand. It takes a parameter like every other
        // chain target so a tested operand can jump to it uniformly; the value
        // is dropped because it is not the result.
        let rhs_block = self.builder.create_block();
        self.builder.append_block_param(rhs_block, types::I64);

        // `and` continues to its right operand when the left one is truthy and
        // yields the tested value when it is falsy; `or` does the opposite.
        let (truthy_target, falsy_target) = match op {
            BoolOp::And => (rhs_block, join),
            BoolOp::Or => (join, rhs_block),
        };
        self.lower_boolop_test(lhs, truthy_target, falsy_target)?;

        self.switch_to(rhs_block);
        let rhs_value = self.lower_expr(rhs)?;
        let rhs_arg = [ir::BlockArg::from(rhs_value)];
        self.builder.ins().jump(join, &rhs_arg);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: BoolOp result block has no parameter")
            })
    }

    /// Lower `expr` as the left operand of a boolean chain whose truthiness
    /// selects between `truthy_target` and `falsy_target`.
    ///
    /// Both targets take one block parameter: the value of the operand that
    /// decided the branch, which is the value the enclosing chain yields on
    /// that branch (a target for an operand that is not the chain's result
    /// simply ignores it). A nested `BoolOp` is walked recursively so that its
    /// own short-circuit exits jump directly to the parent's targets instead of
    /// materialising a value the parent would test a second time. The current
    /// block is terminated when this returns.
    fn lower_boolop_test(
        &mut self,
        expr: &'a Expr,
        truthy_target: Block,
        falsy_target: Block,
    ) -> Result<(), CodegenError> {
        let ExprKind::BoolOp { op, lhs, rhs } = &expr.kind else {
            let value = self.lower_expr(expr)?;
            let condition = self.truthy_cond_typed(expr, value)?;
            let value_arg = [ir::BlockArg::from(value)];
            self.builder.ins().brif(
                condition,
                truthy_target,
                &value_arg,
                falsy_target,
                &value_arg,
            );
            return Ok(());
        };
        // Right operand of this node: reached only when the left one does not
        // already decide the outcome.
        let rhs_block = self.builder.create_block();
        self.builder.append_block_param(rhs_block, types::I64);
        match op {
            // `lhs and rhs`: truthy lhs evaluates rhs, falsy lhs is the node's
            // (falsy) result.
            BoolOp::And => self.lower_boolop_test(lhs, rhs_block, falsy_target)?,
            // `lhs or rhs`: falsy lhs evaluates rhs, truthy lhs is the node's
            // (truthy) result.
            BoolOp::Or => self.lower_boolop_test(lhs, truthy_target, rhs_block)?,
        }
        self.switch_to(rhs_block);
        self.lower_boolop_test(rhs, truthy_target, falsy_target)
    }

    /// Lower `then if test else orelse`.
    ///
    /// Only the selected branch is evaluated: the test drives a `brif` into
    /// two blocks whose values meet in a single result block parameter, the
    /// same shape as [`Self::lower_boolop`].
    fn lower_ifexp(
        &mut self,
        test: &'a Expr,
        then: &'a Expr,
        orelse: &'a Expr,
    ) -> Result<Value, CodegenError> {
        let condition = self.lower_condition(test)?;
        let then_block = self.builder.create_block();
        let else_block = self.builder.create_block();
        let after = self.builder.create_block();
        self.builder.append_block_param(after, types::I64);
        self.builder
            .ins()
            .brif(condition, then_block, &[], else_block, &[]);

        self.switch_to(then_block);
        let then_value = self.lower_expr(then)?;
        let then_arg = [ir::BlockArg::from(then_value)];
        self.builder.ins().jump(after, &then_arg);
        self.terminated = true;

        self.switch_to(else_block);
        let else_value = self.lower_expr(orelse)?;
        let else_arg = [ir::BlockArg::from(else_value)];
        self.builder.ins().jump(after, &else_arg);
        self.terminated = true;

        self.switch_to(after);
        self.builder
            .block_params(after)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: conditional expression result has no parameter")
            })
    }

    /// Lower `object.method(args..., name=value...)` or
    /// `object.method(*star, name=value...)` to a dynamic method call.
    ///
    /// Python evaluates the receiver, then the positional arguments (or the
    /// starred operand), then the keyword values, each left to right. Every
    /// evaluated operand is parked in the precise root frame while later
    /// operands run; the argument buffers are registered as GC scopes for the
    /// runtime call. Calls without keywords keep using `hydro_method`; calls with
    /// keywords use `hydro_method_kw`; a starred operand uses `hydro_method_star`,
    /// which flattens it into positional arguments.
    fn lower_method_call(
        &mut self,
        object: &'a Expr,
        method: &str,
        args: &'a [Expr],
        star: Option<&'a Expr>,
        keywords: &'a [(String, Expr)],
        double_star: Option<&'a Expr>,
    ) -> Result<Value, CodegenError> {
        // `list.append(item)` on a statically `list`-typed receiver is a hot
        // operation. It has the exact shape of the comprehension builder, so
        // call that ABI directly instead of materialising the method name,
        // copying the argument vector and walking the generic receiver
        // dispatcher. The runtime still rejects a non-list at the boundary.
        if object.ty == Type::List
            && method == "append"
            && args.len() == 1
            && star.is_none()
            && keywords.is_empty()
            && double_star.is_none()
        {
            let mark = self.scratch_mark();
            let receiver = self.lower_expr(object)?;
            self.scratch_push(receiver)?;
            let value = self.lower_expr(&args[0])?;
            self.scratch_push(value)?;
            let result = self.call_rt(self.runtime.list_append, &[receiver, value])?;
            self.scratch_release(mark)?;
            self.emit_exc_check()?;
            return Ok(result);
        }
        // `dict.get(key[, default])` on a statically `dict`-typed receiver
        // takes a direct runtime fast path for plain dicts; subclass receivers
        // still fall back to the dynamic method call inside the runtime.
        if object.ty == Type::Dict
            && method == "get"
            && (args.len() == 1 || args.len() == 2)
            && star.is_none()
            && keywords.is_empty()
            && double_star.is_none()
        {
            return self.lower_dict_get_static(object, args);
        }
        // Evaluate every operand left to right, rooting each one directly in
        // the contiguous scratch region of the precise root frame so a later
        // argument's allocation cannot collect an earlier one. The runtime
        // reads argv/kw_argv straight from those roots, so no stack copy or
        // dynamic GC scope is needed.
        let mark = self.scratch_mark();
        let receiver = self.lower_expr(object)?;
        self.scratch_push(receiver)?;
        let arg_base = mark + 1;
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
        }
        // The starred operand is evaluated after the positional arguments and
        // before the keywords, matching its position in the call.
        let star_value = match star {
            Some(star) => {
                let value = self.lower_expr(star)?;
                self.scratch_push(value)?;
                Some(value)
            }
            None => None,
        };
        let kw_base = arg_base + args.len() + usize::from(star_value.is_some());
        for (keyword, value) in keywords {
            // Names are tagged strings, like every other ABI value, and are
            // materialised before the value to preserve left-to-right order.
            let keyword = self.str_const(keyword)?;
            self.scratch_push(keyword)?;
            let value = self.lower_expr(value)?;
            self.scratch_push(value)?;
        }
        // `**mapping` is evaluated last.
        let double_star_value = match double_star {
            Some(mapping) => {
                let value = self.lower_expr(mapping)?;
                self.scratch_push(value)?;
                Some(value)
            }
            None => None,
        };

        let pairs = keywords
            .len()
            .checked_mul(2)
            .ok_or_else(|| CodegenError::new("method call: too many keyword arguments"))?;
        let (name, name_len) = self.static_bytes(method.as_bytes())?;
        let argc = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let argv = self.scratch_array_ptr(arg_base, args.len())?;
        let kwargc = self
            .builder
            .ins()
            .iconst(self.ptr_ty, keywords.len() as i64);
        let kw_argv = self.scratch_array_ptr(kw_base, pairs)?;

        let result = if star_value.is_some() || double_star_value.is_some() {
            // Runtime flattener: `*star` is appended to the positional
            // arguments, `**mapping` is merged into the keyword buffer and a
            // duplicate key is a `TypeError` raised by the runtime.
            let star_operand = match star_value {
                Some(value) => value,
                None => self.none(),
            };
            let map_operand = match double_star_value {
                Some(value) => value,
                None => self.none(),
            };
            let id = self.runtime.method_star_kw;
            self.call_rt(
                id,
                &[
                    receiver,
                    name,
                    name_len,
                    argc,
                    argv,
                    star_operand,
                    kwargc,
                    kw_argv,
                    map_operand,
                ],
            )
        } else if keywords.is_empty() {
            let id = self.runtime.method;
            self.call_rt(id, &[receiver, name, name_len, argc, argv])
        } else {
            let id = self.runtime.method_kw;
            self.call_rt(id, &[receiver, name, name_len, argc, argv, kwargc, kw_argv])
        };
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower `dict.get(key)` / `dict.get(key, default)` for a receiver
    /// statically typed `dict`. Evaluates the receiver, then the positional
    /// arguments left to right, rooting each in the scratch region, and calls
    /// the runtime fast path. Any non-plain-dict receiver falls back inside the
    /// runtime to the dynamic method call with the same evaluation order.
    fn lower_dict_get_static(
        &mut self,
        object: &'a Expr,
        args: &'a [Expr],
    ) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let receiver = self.lower_expr(object)?;
        self.scratch_push(receiver)?;
        let key = self.lower_expr(&args[0])?;
        self.scratch_push(key)?;
        let (default, has_default) = if args.len() == 2 {
            let default = self.lower_expr(&args[1])?;
            self.scratch_push(default)?;
            (default, 1i64)
        } else {
            (self.none(), 0i64)
        };
        let has_default = self.builder.ins().iconst(types::I64, has_default);
        let result = self.call_rt(
            self.runtime.dict_get_method,
            &[receiver, key, default, has_default],
        );
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower `f(args..., *star, kw=value..., **double_star)` through a
    /// function value with `hydro_call_star_kw`.
    ///
    /// Python's order is preserved: callee, positional operands, the starred
    /// operand, each named keyword value, then the `**mapping`. The runtime
    /// flattens the starred operand, merges the keywords and raises `TypeError`
    /// for a non-mapping `**` operand, a non-`str` key or a key bound twice.
    fn lower_call_full(
        &mut self,
        callee: &'a Expr,
        args: &'a [Expr],
        star: Option<&'a Expr>,
        keywords: &'a [(String, Expr)],
        double_star: Option<&'a Expr>,
    ) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let callee_value = self.lower_expr(callee)?;
        self.scratch_push(callee_value)?;
        let arg_base = mark + 1;
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
        }
        let star_value = match star {
            Some(star) => {
                let value = self.lower_expr(star)?;
                self.scratch_push(value)?;
                Some(value)
            }
            None => None,
        };
        let kw_base = arg_base + args.len() + usize::from(star_value.is_some());
        for (keyword, value) in keywords {
            let keyword = self.str_const(keyword)?;
            self.scratch_push(keyword)?;
            let value = self.lower_expr(value)?;
            self.scratch_push(value)?;
        }
        let map_value = match double_star {
            Some(mapping) => {
                let value = self.lower_expr(mapping)?;
                self.scratch_push(value)?;
                Some(value)
            }
            None => None,
        };
        let star_operand = match star_value {
            Some(value) => value,
            None => self.none(),
        };
        let map_operand = match map_value {
            Some(value) => value,
            None => self.none(),
        };

        let pairs = keywords
            .len()
            .checked_mul(2)
            .ok_or_else(|| CodegenError::new("call: too many keyword arguments"))?;
        let argc = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let kwargc = self
            .builder
            .ins()
            .iconst(self.ptr_ty, keywords.len() as i64);
        let argv = self.scratch_array_ptr(arg_base, args.len())?;
        let kw_argv = self.scratch_array_ptr(kw_base, pairs)?;
        let id = self.runtime.call_star_kw;
        let result = self.call_rt(
            id,
            &[
                callee_value,
                argc,
                argv,
                star_operand,
                kwargc,
                kw_argv,
                map_operand,
            ],
        );
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower `module.function(args...)` to `hydro_module_call`, or to
    /// `hydro_module_call_kw` when the spec keeps keyword names
    /// (`functools.partial`'s `**kwargs`).
    ///
    /// Python evaluates the arguments left to right before the call; each
    /// evaluated operand is parked in the precise root frame while later ones
    /// run, and the compiled argument buffers are registered as scopes for the
    /// call. Module and function names are materialized in byte slots.
    /// Keyword names are constant strings in the IR and become string values,
    /// so the runtime consumes one uniform `[name, value, ...]` buffer.
    fn lower_module_call(
        &mut self,
        module: &str,
        function: &str,
        args: &'a [Expr],
        keywords: &'a [(String, Expr)],
    ) -> Result<Value, CodegenError> {
        if keywords.is_empty() {
            if let Some(value) = self.try_lower_math_fast_path(module, function, args)? {
                return Ok(value);
            }
            if module == "builtins" && function == "setattr" && args.len() == 3 {
                return self.lower_builtin_setattr(&args[0], &args[1], &args[2]);
            }
        }
        // Evaluate all operands up front, rooting each in the contiguous
        // scratch region; the runtime reads the argument buffers straight from
        // those permanent root slots.
        let mark = self.scratch_mark();
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
        }
        let pairs = keywords
            .len()
            .checked_mul(2)
            .ok_or_else(|| CodegenError::new("module call: too many keyword arguments"))?;
        let kw_base = mark + args.len();
        for (name, value) in keywords {
            let name = self.str_const(name)?;
            self.scratch_push(name)?;
            let value = self.lower_expr(value)?;
            self.scratch_push(value)?;
        }

        let (module_ptr, module_len) = self.static_bytes(module.as_bytes())?;
        let (function_ptr, function_len) = self.static_bytes(function.as_bytes())?;
        let argc = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let argv = self.scratch_array_ptr(mark, args.len())?;
        let kw_argv = self.scratch_array_ptr(kw_base, pairs)?;
        let result = if keywords.is_empty() {
            let id = self.runtime.module_call;
            self.call_rt(
                id,
                &[
                    module_ptr,
                    module_len,
                    function_ptr,
                    function_len,
                    argc,
                    argv,
                ],
            )
        } else {
            let kwargc = self
                .builder
                .ins()
                .iconst(self.ptr_ty, keywords.len() as i64);
            let id = self.runtime.module_call_kw;
            self.call_rt(
                id,
                &[
                    module_ptr,
                    module_len,
                    function_ptr,
                    function_len,
                    argc,
                    argv,
                    kwargc,
                    kw_argv,
                ],
            )
        };
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lowers `setattr(object, name, value)` for the `builtins` module call
    /// shape: operands evaluate left to right and stay rooted across the
    /// direct runtime entry, which validates the name and honors a
    /// `builtins.setattr` override. A constant name skips materialising the
    /// interned string value.
    fn lower_builtin_setattr(
        &mut self,
        object: &'a Expr,
        name: &'a Expr,
        value: &'a Expr,
    ) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let object_value = self.lower_expr(object)?;
        self.scratch_push(object_value)?;
        if let ExprKind::Const(Const::Str(attr)) = &name.kind {
            let new_value = self.lower_expr(value)?;
            self.scratch_push(new_value)?;
            let (name_ptr, name_len) = self.static_bytes(attr.as_bytes())?;
            let id = self.runtime.builtin_setattr_bytes;
            let result = self.call_rt(id, &[object_value, name_ptr, name_len, new_value]);
            self.scratch_release(mark)?;
            let result = result?;
            self.emit_exc_check()?;
            return Ok(result);
        }
        let name_value = self.lower_expr(name)?;
        self.scratch_push(name_value)?;
        let new_value = self.lower_expr(value)?;
        self.scratch_push(new_value)?;
        let id = self.runtime.builtin_setattr;
        let result = self.call_rt(id, &[object_value, name_value, new_value]);
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Recognizes the statically-`int` `math` patterns that skip the module
    /// bridge: `math.floor(math.sqrt(x))` and `math.sqrt(x)`.
    fn try_lower_math_fast_path(
        &mut self,
        module: &str,
        function: &str,
        args: &'a [Expr],
    ) -> Result<Option<Value>, CodegenError> {
        if module != "math" || args.len() != 1 {
            return Ok(None);
        }
        match function {
            "sqrt" if args[0].ty == Type::Int => self.lower_int_sqrt(&args[0]).map(Some),
            "sqrt" => {
                let root = self.lower_fused_sqrt(&args[0])?;
                self.finish_fused(root).map(Some)
            }
            "floor" => {
                let ExprKind::ModuleCall {
                    module: inner_module,
                    function: inner_function,
                    args: inner_args,
                    keywords: inner_keywords,
                } = &args[0].kind
                else {
                    return Ok(None);
                };
                if inner_module.as_str() != "math"
                    || inner_function.as_str() != "sqrt"
                    || !inner_keywords.is_empty()
                    || inner_args.len() != 1
                    || inner_args[0].ty != Type::Int
                {
                    return Ok(None);
                }
                self.lower_int_floor_sqrt(&inner_args[0]).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Lowers `math.floor(math.sqrt(x))` for a statically `int` `x` to an
    /// unboxed `f64` sqrt/floor and a direct integer retag.
    ///
    /// The fast branch requires a tagged non-negative int; negatives, bools
    /// and promoted `BigInt`s fall back to `hydro_math_floor_sqrt_int`, which
    /// reproduces the generic path (including the domain `ValueError`).
    fn lower_int_floor_sqrt(&mut self, arg: &'a Expr) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let value = self.lower_expr(arg)?;
        self.scratch_push(value)?;
        let fast_cond = self.tagged_non_negative_int(value);

        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.ins().brif(fast_cond, fast, &[], slow, &[]);

        self.switch_to(fast);
        let n = self.untag_int(value);
        let x = self.builder.ins().fcvt_from_sint(types::F64, n);
        let root = self.builder.ins().sqrt(x);
        let floored = self.builder.ins().floor(root);
        let truncated = self.builder.ins().fcvt_to_sint(types::I64, floored);
        // `sqrt` of a tagged int is at most `2^30`, so the floor result always
        // fits the tagged immediate range.
        let tagged = self.builder.ins().ishl_imm(truncated, INT_TAG_SHIFT);
        self.builder.ins().jump(join, &[ir::BlockArg::from(tagged)]);
        self.terminated = true;

        self.switch_to(slow);
        let id = self.runtime.math_floor_sqrt_int;
        let fallback = self.call_rt(id, &[value])?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        self.builder
            .ins()
            .jump(join, &[ir::BlockArg::from(fallback)]);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: math fast path join has no parameter")
            })
    }

    /// Lowers `math.sqrt(x)` for a statically `int` `x` to an unboxed `f64`
    /// sqrt plus one `hydro_float_new` allocation.
    ///
    /// The fast branch requires a tagged non-negative int; everything else
    /// keeps the generic `hydro_module_call` path, which boxes the float and
    /// raises the same errors.
    fn lower_int_sqrt(&mut self, arg: &'a Expr) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let value = self.lower_expr(arg)?;
        self.scratch_push(value)?;
        // The fallback passes the value through the ordinary argv pointer.
        let argv_slot = self.stack_array_slot(1, "math.sqrt argument")?;
        self.builder.ins().stack_store(value, argv_slot, 0);
        let fast_cond = self.tagged_non_negative_int(value);

        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.ins().brif(fast_cond, fast, &[], slow, &[]);

        self.switch_to(fast);
        let n = self.untag_int(value);
        let x = self.builder.ins().fcvt_from_sint(types::F64, n);
        let root = self.builder.ins().sqrt(x);
        let id = self.runtime.float_new;
        let boxed = self.call_rt(id, &[root])?;
        self.builder.ins().jump(join, &[ir::BlockArg::from(boxed)]);
        self.terminated = true;

        self.switch_to(slow);
        let (module_ptr, module_len) = self.static_bytes(b"math")?;
        let (function_ptr, function_len) = self.static_bytes(b"sqrt")?;
        let argc = self.builder.ins().iconst(self.ptr_ty, 1);
        let argv = self.builder.ins().stack_addr(self.ptr_ty, argv_slot, 0);
        let scope = self.open_scope(argv, 1)?;
        let id = self.runtime.module_call;
        let result = self.call_rt(
            id,
            &[
                module_ptr,
                module_len,
                function_ptr,
                function_len,
                argc,
                argv,
            ],
        )?;
        self.close_scope(scope);
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
        self.terminated = true;

        self.switch_to(join);
        // The fallback's argument buffer is dead on both paths; clear it so
        // the conservative stack scan cannot retain the operand.
        self.clear_stack_array(argv_slot, 1)?;
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: math fast path join has no parameter")
            })
    }

    /// Lower `module` used as a value to `hydro_module_value`.
    ///
    /// The runtime returns (and caches) the module object for the builtin
    /// module name; names are materialized in a byte slot like every other
    /// module ABI call.
    fn lower_module_ref(&mut self, module: &str) -> Result<Value, CodegenError> {
        let (name_ptr, name_len) = self.static_bytes(module.as_bytes())?;
        let id = self.runtime.module_value;
        let result = self.call_rt(id, &[name_ptr, name_len])?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower an extension module used as a value to
    /// `hydro_extension_module_value(name, path)`.
    fn lower_extension_module_ref(
        &mut self,
        module: &str,
        path: &str,
    ) -> Result<Value, CodegenError> {
        let (name_ptr, name_len) = self.static_bytes(module.as_bytes())?;
        let (path_ptr, path_len) = self.static_bytes(path.as_bytes())?;
        let id = self.runtime.extension_module_value;
        let result = self.call_rt(id, &[name_ptr, name_len, path_ptr, path_len])?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower a name bound by an import that was not linked at compile time to
    /// `hydro_deferred_import`.
    ///
    /// The helper resolves the name from the runtime module registry and raises
    /// `ModuleNotFoundError` or `ImportError` when it is unavailable, so a
    /// module-level `try` body runs its handler and a function-local import
    /// fails only when its binding is read. `path` is the shared object of a
    /// compiled extension, which the runtime materialises lazily.
    fn lower_deferred_import(
        &mut self,
        module: &str,
        member: Option<&str>,
        path: Option<&str>,
    ) -> Result<Value, CodegenError> {
        let (module_ptr, module_len) = self.module_name_args(module)?;
        // An empty member means the binding is a module alias; the ABI treats
        // a zero length as "no member".
        let (member_ptr, member_len) = self.module_name_args(member.unwrap_or(""))?;
        // An empty path means the import does not name a compiled extension.
        let (path_ptr, path_len) = self.module_name_args(path.unwrap_or(""))?;
        let id = self.runtime.deferred_import;
        let result = self.call_rt(
            id,
            &[
                module_ptr, module_len, member_ptr, member_len, path_ptr, path_len,
            ],
        )?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower a module-global read.
    ///
    /// The binding's storage slot is resolved once by `hydro_global_get_cell`
    /// and read directly afterwards. A deleted binding (`SLOT_MISSING`) and a
    /// module with a live `globals()` view keep taking the runtime call.
    fn lower_global_get(&mut self, module: &str, name: &str) -> Result<Value, CodegenError> {
        let cell = self
            .static_data
            .global_cell(&mut *self.module, module, name)?;
        let cell = self.data_addr(cell);
        let resolved = self.builder.create_block();
        let bound = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);

        let slot = self.load_word(cell, 0);
        self.builder.ins().brif(slot, resolved, &[], slow, &[]);

        self.switch_to(resolved);
        let view = self.load_byte_u64(slot, hydro_runtime::abi::GLOBAL_SLOT_VIEW_OFFSET as i32);
        self.builder.ins().brif(view, slow, &[], bound, &[]);

        self.switch_to(bound);
        let value = self.load_word(slot, 0);
        let missing =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, value, hydro_runtime::abi::SLOT_MISSING);
        self.builder
            .ins()
            .brif(missing, slow, &[], join, &[ir::BlockArg::from(value)]);
        self.terminated = true;

        self.switch_to(slow);
        let (module_ptr, module_len) = self.module_name_args(module)?;
        let (name_ptr, name_len) = self.module_name_args(name)?;
        let id = self.runtime.global_get_cell;
        let result = self.call_rt(id, &[module_ptr, module_len, name_ptr, name_len, cell])?;
        self.emit_exc_check()?;
        self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: global join has no parameter"))
    }

    /// Lower a module-global store to `hydro_global_set`, which returns `None`.
    fn lower_global_set(
        &mut self,
        module: &str,
        name: &str,
        value: &'a Expr,
    ) -> Result<Value, CodegenError> {
        let module_args = self.module_name_args(module)?;
        let name_args = self.module_name_args(name)?;
        let mark = self.scratch_mark();
        let value = match &value.kind {
            ExprKind::FunctionRef(id) if self.is_definition_of(module, name, value) => {
                self.lower_function_ref(*id, true)?
            }
            _ => self.lower_expr(value)?,
        };
        self.scratch_push(value)?;
        let id = self.runtime.global_set;
        let result = self.call_rt(
            id,
            &[
                module_args.0,
                module_args.1,
                name_args.0,
                name_args.1,
                value,
            ],
        )?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Materializes one module/global name in a byte slot and returns the
    /// `(pointer, length)` pair expected by the module/global ABI calls.
    fn module_name_args(&mut self, name: &str) -> Result<(Value, Value), CodegenError> {
        self.static_bytes(name.as_bytes())
    }

    /// Lower `module.name` to `hydro_module_get` (constant or native function
    /// value).
    fn lower_module_attr(&mut self, module: &str, name: &str) -> Result<Value, CodegenError> {
        let (module_ptr, module_len) = self.static_bytes(module.as_bytes())?;
        let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
        let id = self.runtime.module_get;
        let result = self.call_rt(id, &[module_ptr, module_len, name_ptr, name_len])?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower `ext.member(args...)` for a compiled CPython extension module to
    /// `hydro_extension_call`.
    ///
    /// Python evaluates the arguments left to right before the call; each
    /// value is stored into an 8-byte-aligned stack array immediately so that
    /// a collection triggered by a later allocation cannot observe a stale
    /// value. The shared-object path and the member name are materialized in
    /// byte slots, like `hydro_module_call`. Keyword arguments never reach the
    /// IR: the frontend rejects them for extension members.
    fn lower_extension_call(
        &mut self,
        path: &str,
        member: &str,
        args: &'a [Expr],
    ) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
        }

        let (path_ptr, path_len) = self.static_bytes(path.as_bytes())?;
        let (member_ptr, member_len) = self.static_bytes(member.as_bytes())?;
        let argc = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let argv = self.scratch_array_ptr(mark, args.len())?;
        let id = self.runtime.extension_call;
        let result = self.call_rt(
            id,
            &[path_ptr, path_len, member_ptr, member_len, argc, argv],
        );
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower `ext.name` for a compiled CPython extension module to
    /// `hydro_extension_get` (constant or callable value).
    fn lower_extension_attr(&mut self, path: &str, member: &str) -> Result<Value, CodegenError> {
        let (path_ptr, path_len) = self.static_bytes(path.as_bytes())?;
        let (member_ptr, member_len) = self.static_bytes(member.as_bytes())?;
        let id = self.runtime.extension_get;
        let result = self.call_rt(id, &[path_ptr, path_len, member_ptr, member_len])?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower `object.name` to `hydro_getattr`: the receiver is evaluated first,
    /// then the runtime resolves the data attribute by receiver kind.
    fn lower_getattr(&mut self, object: &'a Expr, name: &str) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let object = self.lower_expr(object)?;
        self.scratch_push(object)?;
        if name.starts_with("__") {
            // Special names have their own lookup rules and are never cached.
            let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
            let id = self.runtime.getattr;
            let result = self.call_rt(id, &[object, name_ptr, name_len])?;
            self.scratch_release(mark)?;
            self.emit_exc_check()?;
            return Ok(result);
        }
        let result = self.lower_cached_getattr(object, name);
        self.scratch_release(mark)?;
        result
    }

    /// Address of a new zero-initialised inline cache for this site.
    fn site_cache(&mut self) -> Result<Value, CodegenError> {
        let id = self.static_data.site_cache(&mut *self.module)?;
        Ok(self.data_addr(id))
    }

    /// Reads `object.name` through an inline cache: an instance of the cached
    /// class, under the cached class epoch and with purely inline attributes,
    /// answers with three compares and a load. Everything else, including an
    /// unset slot, takes `hydro_getattr_ic`, which also fills the cache.
    fn lower_cached_getattr(&mut self, object: Value, name: &str) -> Result<Value, CodegenError> {
        let is_instance = self.builder.create_block();
        let same_class = self.builder.create_block();
        let load = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);

        let cache = self.site_cache()?;
        let heap = self.is_heap_value(object);
        self.builder.ins().brif(heap, is_instance, &[], slow, &[]);

        self.switch_to(is_instance);
        let object_ptr = self.builder.ins().band_imm(object, !TAG_MASK);
        let kind = self.load_kind(object_ptr, OBJ_KIND_OFFSET);
        let instance = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_INSTANCE));
        self.builder
            .ins()
            .brif(instance, same_class, &[], slow, &[]);

        self.switch_to(same_class);
        let payload = self.load_word(object_ptr, OBJ_DATA_OFFSET);
        let class = self.load_word(payload, INSTANCE_CLASS_OFFSET);
        // Another thread may fill the cache: the class is loaded first and
        // published last, so a match makes the following loads current.
        let cached_class = self.load_word(cache, 0);
        let class_differs = self.builder.ins().bxor(class, cached_class);
        let epoch_addr = self.data_addr(self.runtime.class_epoch);
        let epoch = self.load_word(epoch_addr, 0);
        let cached_epoch = self.load_word(cache, 8);
        let epoch_differs = self.builder.ins().bxor(epoch, cached_epoch);
        let generic = self.load_word(payload, INSTANCE_GENERIC_OFFSET);
        let differs = self.builder.ins().bor(class_differs, epoch_differs);
        let differs = self.builder.ins().bor(differs, generic);
        self.builder.ins().brif(differs, slow, &[], load, &[]);

        self.switch_to(load);
        let offset = self.load_word(cache, 16);
        let slot = self.builder.ins().iadd(payload, offset);
        let value = self.load_word(slot, 0);
        let set = self
            .builder
            .ins()
            .icmp_imm(IntCC::NotEqual, value, INLINE_ATTR_UNSET);
        self.builder
            .ins()
            .brif(set, join, &[ir::BlockArg::from(value)], slow, &[]);
        self.terminated = true;

        self.switch_to(slow);
        let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
        let id = self.runtime.getattr_ic;
        let result = self.call_rt(id, &[object, name_ptr, name_len, cache])?;
        self.emit_exc_check()?;
        self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: attribute join has no parameter"))
    }

    /// Lower `getattr(object, name[, default])`.
    ///
    /// Constant names stay on a direct byte-name runtime entry; dynamic names
    /// pass the tagged string to `hydro_builtin_getattr`. Both entries honor a
    /// `builtins.getattr` attribute override and answer plain-instance misses
    /// with a supplied default without allocating an exception.
    fn lower_getattr_builtin(&mut self, args: &'a [Expr]) -> Result<Value, CodegenError> {
        if args.len() != 2 && args.len() != 3 {
            return Err(CodegenError::new(format!(
                "builtin getattr expects 2 or 3 arguments, got {}",
                args.len()
            )));
        }
        let has_default = args.len() == 3;
        let mark = self.scratch_mark();
        let object = self.lower_expr(&args[0])?;
        self.scratch_push(object)?;
        if let ExprKind::Const(Const::Str(name)) = &args[1].kind {
            let default = if has_default {
                let value = self.lower_expr(&args[2])?;
                self.scratch_push(value)?;
                value
            } else {
                self.none()
            };
            let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
            let flag = self
                .builder
                .ins()
                .iconst(types::I32, i64::from(has_default));
            let id = self.runtime.builtin_getattr_bytes;
            let result = self.call_rt(id, &[object, name_ptr, name_len, default, flag]);
            self.scratch_release(mark)?;
            let result = result?;
            self.emit_exc_check()?;
            return Ok(result);
        }
        let name = self.lower_expr(&args[1])?;
        self.scratch_push(name)?;
        let default = if has_default {
            let value = self.lower_expr(&args[2])?;
            self.scratch_push(value)?;
            value
        } else {
            self.none()
        };
        let flag = self
            .builder
            .ins()
            .iconst(types::I32, i64::from(has_default));
        let id = self.runtime.builtin_getattr;
        let result = self.call_rt(id, &[object, name, default, flag]);
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower `hasattr(object, name)`.
    ///
    /// Constant names use the direct `hydro_hasattr` byte-name entry; dynamic
    /// names pass the tagged value to `hydro_builtin_hasattr` so non-string
    /// names raise the builtin's own `TypeError` and overrides see the string.
    fn lower_hasattr_builtin(&mut self, args: &'a [Expr]) -> Result<Value, CodegenError> {
        if args.len() != 2 {
            return Err(CodegenError::new(format!(
                "builtin hasattr expects 2 arguments, got {}",
                args.len()
            )));
        }
        let [object, name] = args else { unreachable!() };
        let mark = self.scratch_mark();
        let object = self.lower_expr(object)?;
        self.scratch_push(object)?;
        if let ExprKind::Const(Const::Str(name)) = &name.kind {
            let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
            let id = self.runtime.hasattr;
            let result = self.call_rt(id, &[object, name_ptr, name_len])?;
            self.scratch_release(mark)?;
            self.emit_exc_check()?;
            return Ok(result);
        }
        let name = self.lower_expr(name)?;
        self.scratch_push(name)?;
        let id = self.runtime.builtin_hasattr;
        let result = self.call_rt(id, &[object, name]);
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower a list/tuple/set literal: the elements are evaluated left-to-right
    /// into an 8-byte-aligned stack array, then handed to the runtime
    /// constructor `id` as `(argc, argv)`.
    fn lower_items_literal(
        &mut self,
        items: &'a [Expr],
        _what: &str,
        id: FuncId,
    ) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        for item in items {
            let value = self.lower_expr(item)?;
            self.scratch_push(value)?;
        }
        let items_ptr = self.scratch_array_ptr(mark, items.len())?;
        let argc = self.builder.ins().iconst(self.ptr_ty, items.len() as i64);
        let result = self.call_rt(id, &[argc, items_ptr]);
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Create an 8-byte-aligned stack slot that can hold `count` tagged values
    /// (at least one slot, so the address is valid even for empty literals).
    fn stack_array_slot(&mut self, count: usize, what: &str) -> Result<StackSlot, CodegenError> {
        let bytes = count
            .checked_mul(8)
            .ok_or_else(|| CodegenError::new(format!("{what}: too many elements")))?;
        let bytes = bytes.max(8);
        if bytes > i32::MAX as usize {
            return Err(CodegenError::new(format!("{what}: too large")));
        }
        let size = bytes as u32;
        let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            size,
            3,
        ));
        Ok(slot)
    }

    fn lower_const(&mut self, value: &Const) -> Result<Value, CodegenError> {
        match value {
            Const::Int(value) => Ok(self.tagged_int(value.wrapping_shl(3))),
            Const::Bool(true) => Ok(self.tagged_int(TRUE_TAG)),
            Const::Bool(false) => Ok(self.tagged_int(FALSE_TAG)),
            Const::None => Ok(self.none()),
            Const::NotImplemented => Ok(self.tagged_int(NOT_IMPLEMENTED_TAG)),
            // `...` materialises the distinct `Ellipsis` singleton.
            Const::Ellipsis => Ok(self.tagged_int(ELLIPSIS_TAG)),
            Const::Float(value) => {
                let float = self.builder.ins().f64const(*value);
                let id = self.runtime.const_float;
                self.call_rt(id, &[float])
            }
            Const::Complex { real, imag } => {
                let real = self.builder.ins().f64const(*real);
                let imag = self.builder.ins().f64const(*imag);
                let id = self.runtime.complex_new;
                self.call_rt(id, &[real, imag])
            }
            Const::Str(text) => self.str_const(text),
            Const::BigInt(text) => self.bigint_const(text),
            Const::Bytes(bytes) => self.bytes_const(bytes),
            Const::Global { module, name } => self.lower_global_get(module, name),
            Const::Tuple(items) => {
                let mark = self.scratch_mark();
                for item in items {
                    let value = self.lower_const(item)?;
                    self.scratch_push(value)?;
                }
                let ptr = self.scratch_array_ptr(mark, items.len())?;
                let len = self.builder.ins().iconst(self.ptr_ty, items.len() as i64);
                let id = self.runtime.tuple_new;
                let result = self.call_rt(id, &[len, ptr])?;
                self.scratch_release(mark)?;
                Ok(result)
            }
        }
    }

    /// User-visible name of a function value: the `def` name without the
    /// qualified prefix Hydro uses for diagnostics (`deco.apply.wrapper` ->
    /// `wrapper`, `C.method` -> `method`). `function.__name__` reports this.
    fn value_name(name: &str) -> &str {
        name.rsplit('.').next().unwrap_or(name)
    }

    /// The source docstring of a generated definition: the leading string
    /// expression statement of the body, after the synthetic `CellInit`
    /// prologue the frontend prepends for captured locals. CPython only treats
    /// a string as a docstring when it is the first statement, so anything
    /// else (including an undocumented body) yields `None`.
    fn function_docstring(function: &Function) -> Option<&str> {
        // Every generated definition carries a synthetic leading `Pass`
        // marker whose line is its `def` line (for `co_firstlineno`); skip it
        // along with the CellInit prologue.
        let mut statements = function.body.iter().skip_while(|statement| {
            matches!(&statement.kind, StmtKind::CellInit { .. } | StmtKind::Pass)
        });
        let statement = statements.next()?;
        match &statement.kind {
            StmtKind::Expr(expression) => match &expression.kind {
                ExprKind::Const(Const::Str(text)) => Some(text.as_str()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `value` is the function of a `def name` statement that binds
    /// `module.name`, rather than a later reference to it or an import.
    fn is_definition_of(&self, module: &str, name: &str, value: &Expr) -> bool {
        let ExprKind::FunctionRef(id) = &value.kind else {
            return false;
        };
        let function = self.program.functions.get(*id as usize);
        function.is_some_and(|function| function.name == name)
            && self.program.module_of(*id) == module
    }

    /// Whether function `id` is a lambda whose defaults are evaluated where it
    /// appears. A lambda cannot be referenced from anywhere else.
    fn is_lambda_with_defaults(&self, id: FunctionId) -> bool {
        let function = self.program.functions.get(id as usize);
        function.is_some_and(|function| {
            Self::value_name(&function.name) == "<lambda>"
                && function
                    .params
                    .iter()
                    .any(|param| param.default_expr.is_some())
        })
    }

    /// Lower a reference to a program function to a first-class function
    /// value via `hydro_function_new(wrapper, arity, name, name_len, flags)`.
    ///
    /// `defines` marks the place where the definition itself runs: it creates
    /// a new function with newly evaluated defaults each time, as in a loop.
    fn lower_function_ref(&mut self, id: FunctionId, defines: bool) -> Result<Value, CodegenError> {
        let program = self.program;
        let function = program
            .functions
            .get(id as usize)
            .ok_or_else(|| CodegenError::new(format!("reference to unknown function id {id}")))?;
        if function.capture_count != 0 {
            return Err(CodegenError::new(format!(
                "internal error: function '{}' has captures and needs a closure value",
                function.name
            )));
        }
        let wrapper = *self.wrappers.get(&id).ok_or_else(|| {
            CodegenError::new(format!(
                "reference to undeclared wrapper for function id {id}"
            ))
        })?;
        let reference = self.func_ref(wrapper);
        let wrapper_address = self.builder.ins().func_addr(self.ptr_ty, reference);
        let wrapper_address = self.pointer_to_i64(wrapper_address);
        let arity = self
            .builder
            .ins()
            .iconst(self.ptr_ty, function.call_arity() as i64);
        let (name, name_len) = self.static_bytes(Self::value_name(&function.name).as_bytes())?;
        let flags = self.function_flags(id, function);
        // A `def` creates one function object in CPython; every later
        // reference to the name loads that same object. Consult the process
        // cache first so `f is f` holds, attribute writes persist and default
        // expressions are evaluated once. The key is unique to this program's
        // source and function id; the wrapper check inside the runtime keeps a
        // recompiled program from reusing a stale value.
        let key = format!("\0hydro.fn\0{}\0{}", self.program.source_name, id);
        let (key_ptr, key_len) = self.static_bytes(key.as_bytes())?;
        let cached = if defines {
            self.none()
        } else {
            self.call_rt(
                self.runtime.function_cache_get,
                &[key_ptr, key_len, wrapper_address],
            )?
        };
        let result_var = self.temp_var()?;
        let cached_block = self.builder.create_block();
        let create_block = self.builder.create_block();
        let join_block = self.builder.create_block();
        let missing = self.builder.ins().icmp_imm(IntCC::Equal, cached, NONE_TAG);
        self.builder
            .ins()
            .brif(missing, create_block, &[], cached_block, &[]);

        self.switch_to(cached_block);
        self.define_var(result_var, cached)?;
        self.jump(join_block);

        self.switch_to(create_block);
        let call_id = self.runtime.function_new;
        let result = self.call_rt(call_id, &[wrapper_address, arity, name, name_len, flags])?;
        // Metadata attachment allocates (defaults, trampoline registration);
        // keep the new function object rooted across it.
        let holder = self.temp_var()?;
        self.define_var(holder, result)?;
        self.emit_exc_check()?;
        let result = self.builder.use_var(holder);
        let result = self.attach_function_signature(result, function, id)?;
        let result = self.call_rt(self.runtime.function_cache_put, &[key_ptr, key_len, result])?;
        self.define_var(result_var, result)?;
        self.jump(join_block);

        self.switch_to(join_block);
        let result = self.builder.use_var(result_var);
        Ok(result)
    }

    /// Attaches full parameter metadata and the full-argv trampoline to a
    /// generated function value for runtime keyword binding.
    fn attach_function_signature(
        &mut self,
        value: Value,
        function: &'a Function,
        id: FunctionId,
    ) -> Result<Value, CodegenError> {
        self.attach_signature(value, function, id, None)
    }

    /// Attaches metadata to a closure value.
    ///
    /// A closure's leading parameters are its captures: they are supplied by
    /// the function value, never by the caller. The runtime binder must
    /// therefore see them as non-bindable slots that already carry a value.
    /// They are encoded as keyword-only parameters whose name is a NUL-prefixed
    /// sentinel (never a valid Python identifier, so no keyword can target
    /// them) and whose default is the captured value. Their position still
    /// matches the full-argv trampoline, which forwards captures followed by
    /// the user-visible parameters; the binder fills the capture slots from
    /// their defaults and binds only the trailing user parameters.
    fn attach_closure_signature(
        &mut self,
        value: Value,
        function: &'a Function,
        id: FunctionId,
        capture_values: &[Value],
    ) -> Result<Value, CodegenError> {
        self.attach_signature(value, function, id, Some(capture_values))
    }

    /// Shared implementation of [`Self::attach_function_signature`] and
    /// [`Self::attach_closure_signature`].
    fn attach_signature(
        &mut self,
        value: Value,
        function: &'a Function,
        id: FunctionId,
        captures: Option<&[Value]>,
    ) -> Result<Value, CodegenError> {
        let full_wrapper = *self.full_wrappers.get(&id).ok_or_else(|| {
            CodegenError::new(format!("full wrapper for function {id} was not declared"))
        })?;
        // The function object is an operand of `function_meta`; root it while
        // the parameter defaults are evaluated.
        let mark = self.scratch_mark();
        self.scratch_push(value)?;
        // CPython stamps a freshly defined function with its defining
        // module's `__name__`. Do it here, before the value is cached or
        // bound, so `f.__globals__` resolves the module even for a nested
        // function that no namespace holds. Cache hits keep the module the
        // first created value carried.
        let program: &'a Program = self.program;
        let module: &'a str = program.module_of(id);
        if !module.is_empty() {
            let (module_ptr, module_len) = self.static_bytes(module.as_bytes())?;
            let call_id = self.runtime.function_set_module;
            self.call_rt(call_id, &[value, module_ptr, module_len])?;
        }
        // The leading string statement of the definition is the function's
        // `__doc__`. It lives in the IR body, so attach it here where both
        // named functions and closures publish their metadata; the value is
        // rooted above while the runtime allocates the docstring.
        if let Some(doc) = Self::function_docstring(function) {
            let (doc_ptr, doc_len) = self.static_bytes(doc.as_bytes())?;
            let id = self.runtime.function_set_doc;
            self.call_void(id, &[value, doc_ptr, doc_len]);
        }
        let reference = self.func_ref(full_wrapper);
        let address = self.builder.ins().func_addr(self.ptr_ty, reference);
        let address = self.pointer_to_i64(address);
        let count = function.params.len();
        let names = self.stack_array_slot(count * 2, "function parameter names")?;
        let kinds = self.stack_array_slot(count, "function parameter kinds")?;
        let defaults = self.stack_array_slot(count, "function parameter defaults")?;
        let flags = self.stack_array_slot(count, "function parameter default flags")?;
        for (index, param) in function.params.iter().enumerate() {
            // A capture slot: the closure already carries the value, so it is
            // hidden from keyword binding and pre-filled from the captured
            // local. `function.capture_count` leading parameters are captures.
            let capture = captures.and_then(|values| {
                if index < function.capture_count {
                    values.get(index).copied()
                } else {
                    None
                }
            });
            // The name is not a valid Python identifier, so a caller cannot
            // target a capture even through `**{"..."}` without spelling the
            // NUL-prefixed sentinel explicitly.
            let capture_name = capture.map(|_| format!("\u{0}capture:{}", param.name));
            let name_bytes = match &capture_name {
                Some(name) => name.as_bytes(),
                None => param.name.as_bytes(),
            };
            let kind_tag = if capture.is_some() {
                ParamKind::KwOnly.abi_tag()
            } else {
                param.kind.abi_tag()
            };
            let (name_ptr, name_len) = self.static_bytes(name_bytes)?;
            let name_ptr = self.pointer_to_i64(name_ptr);
            let name_len = self.pointer_to_i64(name_len);
            self.builder
                .ins()
                .stack_store(name_ptr, names, (index * 16) as i32);
            let len = name_len;
            self.builder
                .ins()
                .stack_store(len, names, (index * 16 + 8) as i32);
            let kind = self.builder.ins().iconst(types::I64, kind_tag);
            self.builder
                .ins()
                .stack_store(kind, kinds, (index * 8) as i32);
            let default = match capture {
                Some(value) => Some(value),
                None => match &param.default_expr {
                    Some(expression) => Some(self.lower_expr(expression)?),
                    None => match &param.default {
                        Some(default) => Some(self.lower_const(default)?),
                        None => None,
                    },
                },
            };
            match default {
                Some(value) => {
                    self.scratch_push(value)?;
                    self.builder
                        .ins()
                        .stack_store(value, defaults, (index * 8) as i32);
                    let one = self.builder.ins().iconst(types::I64, 1);
                    self.builder
                        .ins()
                        .stack_store(one, flags, (index * 8) as i32);
                }
                None => {
                    let zero = self.builder.ins().iconst(types::I64, 0);
                    self.builder
                        .ins()
                        .stack_store(zero, defaults, (index * 8) as i32);
                    self.builder
                        .ins()
                        .stack_store(zero, flags, (index * 8) as i32);
                }
            }
        }
        let count_value = self.builder.ins().iconst(self.ptr_ty, count as i64);
        let names_ptr = self.builder.ins().stack_addr(self.ptr_ty, names, 0);
        let kinds_ptr = self.builder.ins().stack_addr(self.ptr_ty, kinds, 0);
        let defaults_ptr = self.builder.ins().stack_addr(self.ptr_ty, defaults, 0);
        let flags_ptr = self.builder.ins().stack_addr(self.ptr_ty, flags, 0);
        let id = self.runtime.function_meta;
        // `defaults` is the only buffer with tagged entries; `names`, `kinds`
        // and `flags` hold raw metadata words.
        let defaults_scope = self.open_scope(defaults_ptr, count)?;
        let _ = self.call_rt(
            id,
            &[
                value,
                address,
                count_value,
                names_ptr,
                kinds_ptr,
                defaults_ptr,
                flags_ptr,
            ],
        )?;
        self.close_scope(defaults_scope);
        self.clear_stack_array(defaults, count)?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        Ok(value)
    }

    fn attach_function_params(
        &mut self,
        value: Value,
        function: &Function,
    ) -> Result<Value, CodegenError> {
        if function.has_dynamic_signature() {
            return Ok(value);
        }
        let names: Vec<&str> = function.params[function.capture_count..]
            .iter()
            .filter(|param| param.kind == ParamKind::Positional)
            .map(|param| param.name.as_str())
            .collect();
        if names.is_empty() {
            return Ok(value);
        }
        let slots = names
            .len()
            .checked_mul(2)
            .ok_or_else(|| CodegenError::new("function: too many parameters"))?;
        let names_slot = self.stack_array_slot(slots, "function parameter names")?;
        for (index, name) in names.iter().enumerate() {
            let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
            // Both words are `i64`: the ABI buffer layout is fixed-width even
            // on a 32-bit target.
            let name_ptr = self.pointer_to_i64(name_ptr);
            let name_len = self.pointer_to_i64(name_len);
            self.builder
                .ins()
                .stack_store(name_ptr, names_slot, (index * 16) as i32);
            self.builder
                .ins()
                .stack_store(name_len, names_slot, (index * 16 + 8) as i32);
        }
        let count = self.builder.ins().iconst(self.ptr_ty, names.len() as i64);
        let names_ptr = self.builder.ins().stack_addr(self.ptr_ty, names_slot, 0);
        let id = self.runtime.function_params;
        self.call_rt(id, &[value, count, names_ptr])
    }

    /// Lower a reference to a builtin function to a first-class function
    /// value via `hydro_builtin_function(name, name_len)`.
    fn lower_builtin_ref(&mut self, builtin: Builtin) -> Result<Value, CodegenError> {
        let (name, name_len) = self.static_bytes(builtin.name().as_bytes())?;
        let id = self.runtime.builtin_function;
        let result = self.call_rt(id, &[name, name_len])?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Whether a local-table name is visible to Python introspection.
    ///
    /// Compiler-private slots (hidden temporaries, unpack targets, loop
    /// temporaries, `with` state) start with `$`, which cannot appear in a
    /// Python identifier; they never show up in `locals()`/`dir()`.
    fn is_visible_local_name(name: &str) -> bool {
        let mut chars = name.chars();
        match chars.next() {
            Some(first) if first == '_' || first.is_alphabetic() => {}
            _ => return false,
        }
        chars.all(|c| c == '_' || c.is_alphanumeric())
    }

    /// Visible `(name, local id)` pairs of the current frame, in slot order
    /// with the first binding of a duplicated name kept.
    fn visible_locals(&self) -> Vec<(String, LocalId)> {
        let mut seen = std::collections::HashSet::new();
        let mut locals = Vec::new();
        for (index, local) in self.locals.iter().enumerate() {
            if !Self::is_visible_local_name(&local.name) {
                continue;
            }
            if !seen.insert(local.name.clone()) {
                continue;
            }
            locals.push((local.name.clone(), index as LocalId));
        }
        locals
    }

    /// Materialise a constant `str` for a name or key.
    fn materialize_str(&mut self, text: &str) -> Result<Value, CodegenError> {
        let (ptr, len) = self.static_bytes(text.as_bytes())?;
        let id = self.runtime.str_new;
        let value = self.call_rt(id, &[ptr, len])?;
        self.emit_exc_check()?;
        Ok(value)
    }

    /// Build the `dict` a direct `locals()` (or zero-argument `vars()`) call
    /// returns from the live local slots.
    ///
    /// The dict is parked in a rooted temporary and filled one entry at a
    /// time; each key is allocated immediately before `hydro_dict_set`, so no
    /// allocation can leave an untraced key behind.
    fn lower_locals_dict(&mut self) -> Result<Value, CodegenError> {
        // In a module body CPython's `locals()` is the module namespace, not
        // the frame's local slots. Imported bindings live in the runtime global
        // table (they are not local variables), so `globals()` is the mapping
        // `__init__.py` files inspect (`__locals = locals(); __locals[name]`).
        if is_module_body_name(self.name) {
            let module = self.materialize_str(self.module_name)?;
            return self.lower_builtin_values(Builtin::Globals, &[module]);
        }
        let empty_slot = self.stack_array_slot(0, "locals()")?;
        let empty_ptr = self.builder.ins().stack_addr(self.ptr_ty, empty_slot, 0);
        let zero = self.builder.ins().iconst(self.ptr_ty, 0);
        let dict = self.call_rt(self.runtime.dict_new, &[zero, empty_ptr, empty_ptr])?;
        let holder = self.temp_var()?;
        self.define_var(holder, dict)?;
        self.emit_exc_check()?;
        let visible: Vec<(String, LocalId)> = self
            .visible_locals()
            .into_iter()
            .filter(|(_, id)| self.assigned_locals.contains(id))
            .collect();
        for (name, id) in visible {
            let value = self.builder.use_var(self.local_var(id)?);
            let key = self.materialize_str(&name)?;
            let dict = self.builder.use_var(holder);
            self.call_rt(self.runtime.dict_set, &[dict, key, value])?;
            self.emit_exc_check()?;
        }
        Ok(self.builder.use_var(holder))
    }

    /// Build the sorted name `list` a zero-argument `dir()` call returns from
    /// the current frame's visible locals.
    fn lower_local_names_list(&mut self) -> Result<Value, CodegenError> {
        let empty_slot = self.stack_array_slot(0, "dir()")?;
        let empty_ptr = self.builder.ins().stack_addr(self.ptr_ty, empty_slot, 0);
        let zero = self.builder.ins().iconst(self.ptr_ty, 0);
        let list = self.call_rt(self.runtime.list_new, &[zero, empty_ptr])?;
        let holder = self.temp_var()?;
        self.define_var(holder, list)?;
        self.emit_exc_check()?;
        let mut names: Vec<String> = self
            .visible_locals()
            .into_iter()
            .filter(|(_, id)| self.assigned_locals.contains(id))
            .map(|(name, _)| name)
            .collect();
        names.sort_unstable();
        for name in names {
            let item = self.materialize_str(&name)?;
            let list = self.builder.use_var(holder);
            self.call_rt(self.runtime.list_append, &[list, item])?;
            self.emit_exc_check()?;
        }
        Ok(self.builder.use_var(holder))
    }

    /// Lower `await f(args...)` as one runtime operation, so the runtime can run
    /// the body of a plain `async def` on the current stack instead of creating
    /// a coroutine object. Returns `None` for every other operand.
    fn lower_awaited_call(&mut self, value: &'a Expr) -> Result<Option<Value>, CodegenError> {
        match &value.kind {
            ExprKind::IndirectCall { callee, args, star } if star.is_none() => {
                self.lower_indirect_call(callee, args, None, true).map(Some)
            }
            ExprKind::Call {
                callee: Callee::Function(id),
                args,
            } => {
                let plain_coroutine =
                    self.program
                        .functions
                        .get(*id as usize)
                        .is_some_and(|function| {
                            function.is_async
                                && !function.is_generator
                                && function.capture_count == 0
                                && !function.has_dynamic_signature()
                        });
                if !plain_coroutine {
                    return Ok(None);
                }
                self.lower_direct_call(*id, args, true).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Lower a call through a function value via `hydro_call(fn, argc, argv)`,
    /// or `hydro_call_star(fn, argc, argv, star)` when the call has a starred
    /// operand.
    ///
    /// Python evaluates the callee first, then the arguments left to right.
    /// Both the callee and every already-evaluated argument are parked in
    /// stack slots immediately so that later evaluation cannot invalidate
    /// them. The starred operand is evaluated last; the runtime flattens it
    /// after the leading positional operands.
    fn lower_indirect_call(
        &mut self,
        callee: &'a Expr,
        args: &'a [Expr],
        star: Option<&'a Expr>,
        awaited: bool,
    ) -> Result<Value, CodegenError> {
        // A dynamic method call (`obj.name(args...)`) arrives as a constant
        // attribute read followed by an indirect call so the attribute lookup
        // happens before the arguments (matching CPython for `__getattr__` and
        // property receivers). A plain native builtin receiver or a plain class
        // instance whose named class entry is a plain generated method has a
        // pure method lookup with no user code, so when the runtime predicate
        // accepts the receiver and name the bound-method allocation can be
        // skipped and the call goes straight to `hydro_method` after the
        // arguments are evaluated. The runtime guard falls back to the full
        // ordered lookup for every other receiver or missing attribute.
        if star.is_none() {
            if let ExprKind::GetAttr { object, name } = &callee.kind {
                return self.lower_plain_method_call(object, name, args, awaited);
            }
        }
        let mark = self.scratch_mark();
        let callee = self.lower_expr(callee)?;
        self.scratch_push(callee)?;
        let arg_base = mark + 1;
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
        }
        // The starred operand is evaluated after the positional arguments.
        let star_value = match star {
            Some(star) => {
                let value = self.lower_expr(star)?;
                self.scratch_push(value)?;
                Some(value)
            }
            None => None,
        };

        let argc = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let argv = self.scratch_array_ptr(arg_base, args.len())?;
        let result = if let Some(star_value) = star_value {
            let id = self.runtime.call_star;
            self.call_rt(id, &[callee, argc, argv, star_value])
        } else {
            let id = if awaited {
                self.runtime.await_call
            } else {
                self.runtime.call
            };
            self.call_rt(id, &[callee, argc, argv])
        };
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower `obj.name(args...)` with the bounded fast path for plain native
    /// builtin receivers and plain class instances whose named class entry is a
    /// plain generated method. The slow branch keeps CPython's attribute-read
    /// before argument evaluation for user objects, classes, modules, extension
    /// values and any other receiver or name the runtime predicate rejects.
    fn lower_plain_method_call(
        &mut self,
        object: &'a Expr,
        name: &str,
        args: &'a [Expr],
        awaited: bool,
    ) -> Result<Value, CodegenError> {
        if !awaited
            && object.ty == Type::Dict
            && name == "get"
            && (args.len() == 1 || args.len() == 2)
        {
            return self.lower_dict_get_static(object, args);
        }
        let mark = self.scratch_mark();
        let receiver = self.lower_expr(object)?;
        // Root the receiver in a temporary slot rather than the scratch stack:
        // it stays live across the predicate call, either branch's calls and
        // the compiled-time scratch state reset between the two branches.
        let receiver_holder = self.temp_var()?;
        self.define_var(receiver_holder, receiver)?;
        let (name_ptr, name_len_value) = self.static_bytes(name.as_bytes())?;

        let cache = self.site_cache()?;
        let id = self.runtime.plain_method_receiver_ic;
        let plain = self.call_rt(id, &[receiver, name_ptr, name_len_value, cache])?;
        let fast_block = self.builder.create_block();
        let slow_block = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        let is_plain = self.builder.ins().icmp_imm(IntCC::NotEqual, plain, 0);
        self.builder
            .ins()
            .brif(is_plain, fast_block, &[], slow_block, &[]);

        // Fast: evaluate the arguments with the receiver rooted, then call the
        // method directly without materialising a bound-method object.
        self.switch_to(fast_block);
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
        }
        let argv = self.scratch_array_ptr(mark, args.len())?;
        let argc = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let id = if awaited {
            self.runtime.await_method_ic
        } else {
            self.runtime.method_ic
        };
        let result: Result<Value, CodegenError> =
            self.call_rt(id, &[receiver, name_ptr, name_len_value, argc, argv, cache]);
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
        self.terminated = true;

        // Slow: read the attribute first (the receiver is still rooted in its
        // temporary slot), then evaluate the arguments and call the bound
        // method.
        self.switch_to(slow_block);
        let getattr_id = self.runtime.getattr;
        let callee = self.call_rt(getattr_id, &[receiver, name_ptr, name_len_value]);
        let callee = callee?;
        self.scratch_push(callee)?;
        self.emit_exc_check()?;
        let arg_base = mark + 1;
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
        }
        let argv = self.scratch_array_ptr(arg_base, args.len())?;
        let argc = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let id = if awaited {
            self.runtime.await_call
        } else {
            self.runtime.call
        };
        let result: Result<Value, CodegenError> = self.call_rt(id, &[callee, argc, argv]);
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
        self.terminated = true;

        self.switch_to(join);
        self.builder
            .block_params(join)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: plain method call join has no parameter")
            })
    }

    /// Lower a call the frontend could not bind statically.
    ///
    /// The callee and every operand are evaluated in source order into stack
    /// slots (so side effects and evaluation order match Python), then
    /// `hydro_deferred_call` raises `RuntimeError`.
    fn lower_deferred_call(
        &mut self,
        callee: Option<&'a Expr>,
        args: &'a [Expr],
    ) -> Result<Value, CodegenError> {
        let count = args.len() + usize::from(callee.is_some());
        let mark = self.scratch_mark();
        let mut values = Vec::with_capacity(count);
        if let Some(callee) = callee {
            let value = self.lower_expr(callee)?;
            self.scratch_push(value)?;
            values.push(value);
        }
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
            values.push(value);
        }
        let argv_slot = self.stack_array_slot(count, "deferred call arguments")?;
        for (position, value) in values.iter().enumerate() {
            self.builder
                .ins()
                .stack_store(*value, argv_slot, (position * 8) as i32);
        }
        let argc = self.builder.ins().iconst(self.ptr_ty, count as i64);
        let argv = self.builder.ins().stack_addr(self.ptr_ty, argv_slot, 0);
        let scope = self.open_scope(argv, count)?;
        let id = self.runtime.deferred_call;
        let result = self.call_rt(id, &[argc, argv])?;
        self.close_scope(scope);
        self.clear_stack_array(argv_slot, count)?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Reinterpret a pointer-width value as the ABI's `i64`.
    fn pointer_to_i64(&mut self, value: Value) -> Value {
        if self.ptr_ty == types::I64 {
            value
        } else {
            self.builder.ins().uextend(types::I64, value)
        }
    }

    fn lower_call(&mut self, callee: &Callee, args: &'a [Expr]) -> Result<Value, CodegenError> {
        match callee {
            Callee::Function(id) => self.lower_direct_call(*id, args, false),
            // F-string fields carry their static spec and conversion flag as
            // trailing constant arguments; they become a direct runtime call
            // instead of a first-class builtin invocation. A source-level
            // `format(value, spec)` has no such constants and takes the
            // ordinary builtin path.
            Callee::Builtin(Builtin::Format) if is_format_field(args) => {
                self.lower_format_call(args)
            }
            Callee::Builtin(Builtin::Getattr) => self.lower_getattr_builtin(args),
            Callee::Builtin(Builtin::Hasattr) => self.lower_hasattr_builtin(args),
            // `next` is on hot iterator/generator paths. Evaluate its
            // operands left to right, keeping scratch roots precise, and let
            // the checked runtime entry report exceptions through the sentinel
            // instead of a second pending-state call.
            Callee::Builtin(Builtin::Next) => self.lower_next_call(args),
            Callee::Builtin(builtin) => {
                let mark = self.scratch_mark();
                let mut values = Vec::with_capacity(args.len());
                for arg in args {
                    let value = self.lower_expr(arg)?;
                    self.scratch_push(value)?;
                    values.push(value);
                }
                let result = self.lower_builtin(*builtin, &values);
                self.scratch_release(mark)?;
                result
            }
            // Keyword arguments are impossible here: the frontend rejects
            // them for extension members.
            Callee::Extension { path, member } => self.lower_extension_call(path, member, args),
        }
    }

    /// Lower a compile-time `next(obj[, default])` call.
    ///
    /// Arguments are evaluated left to right. An operand whose value is
    /// already rooted (a local in its frame slot or an interned/global
    /// constant) skips its scratch slot only when every later operand is also
    /// already rooted, so no intervening evaluation can rebind or collect
    /// away the earlier value. Complex operands keep their precise roots
    /// across the runtime call.
    fn lower_next_call(&mut self, args: &'a [Expr]) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let simple: Vec<bool> = args.iter().map(expr_is_rooted_simple).collect();
        let mut needs_root = vec![false; args.len()];
        let mut later_complex = false;
        for index in (0..args.len()).rev() {
            needs_root[index] = !simple[index] || later_complex;
            later_complex |= !simple[index];
        }
        let mut values = Vec::with_capacity(args.len());
        for (arg, root) in args.iter().zip(needs_root) {
            let value = self.lower_expr(arg)?;
            if root {
                self.scratch_push(value)?;
            }
            values.push(value);
        }
        let result = self.lower_builtin(Builtin::Next, &values);
        self.scratch_release(mark)?;
        result
    }

    /// Lower `Class(args..., name=value, **kwargs)` for a dynamic constructor
    /// signature: allocate the instance, then call the concrete `__init__`
    /// entry with every parameter slot (the frontend already bound them).
    #[allow(clippy::too_many_arguments)]
    fn lower_class_call(
        &mut self,
        class: &'a Expr,
        init: FunctionId,
        args: &'a [Expr],
        dynamic_kwargs: Option<&'a Expr>,
        param_names: &[String],
        kwarg_index: Option<usize>,
        class_name: &str,
    ) -> Result<Value, CodegenError> {
        let function =
            self.program.functions.get(init as usize).ok_or_else(|| {
                CodegenError::new(format!("call to unknown init function {init}"))
            })?;
        if function.capture_count != 0 || function.is_async || function.is_generator {
            return Err(CodegenError::new(format!(
                "class initializer '{}' has an unsupported signature",
                function.name
            )));
        }
        if function.params.len() != args.len() + 1 {
            return Err(CodegenError::new(format!(
                "call to class initializer {} expects {} arguments, got {}",
                function.name,
                function.params.len(),
                args.len() + 1
            )));
        }
        if dynamic_kwargs.is_some() && param_names.len() != args.len() {
            return Err(CodegenError::new(
                "class constructor parameter metadata does not match its arguments",
            ));
        }
        let class_value = self.lower_expr(class)?;
        let class_holder = self.temp_var()?;
        self.define_var(class_holder, class_value)?;

        // `type.__call__` allocates the instance before `__init__` runs, and a
        // native container/scalar base seeds its payload from the constructor
        // operands during that allocation. The bound slots mirror the
        // initializer's parameters after `self`; the fixed positional slots
        // followed by the expanded `*args` tuple are the operands the base's
        // allocator receives (keyword-only and `**kwargs` slots are not
        // positional operands).
        let params = &function.params[1..];
        let fixed_count = params
            .iter()
            .take_while(|param| param.kind.is_positional())
            .count();
        let vararg_index = params
            .iter()
            .position(|param| param.kind == ParamKind::VarArg)
            .map_or(-1, |index| index as i64);

        if let Some(mapping) = dynamic_kwargs {
            // Evaluate the arguments into rooted scratch slots first: the
            // runtime router overwrites named slots in place and may allocate
            // while merging the `**kwargs` dict.
            let mark = self.scratch_mark();
            let mut arg_values = Vec::with_capacity(args.len());
            for arg in args {
                let value = self.lower_expr(arg)?;
                self.scratch_push(value)?;
                arg_values.push(value);
            }
            let slot = self.stack_array_slot(args.len(), "class constructor arguments")?;
            for (index, value) in arg_values.iter().enumerate() {
                self.builder
                    .ins()
                    .stack_store(*value, slot, (index * 8) as i32);
            }
            let mapping = self.lower_expr(mapping)?;
            self.scratch_push(mapping)?;
            let mapping_holder = self.temp_var()?;
            self.define_var(mapping_holder, mapping)?;
            let names = self.stack_array_slot(param_names.len() * 2, "class parameter names")?;
            for (index, name) in param_names.iter().enumerate() {
                let (name_ptr, name_len) = self.static_bytes(name.as_bytes())?;
                let name_ptr = self.pointer_to_i64(name_ptr);
                let name_len = self.pointer_to_i64(name_len);
                self.builder
                    .ins()
                    .stack_store(name_ptr, names, (index * 16) as i32);
                let len = name_len;
                self.builder
                    .ins()
                    .stack_store(len, names, (index * 16 + 8) as i32);
            }
            let (class_ptr, class_len) = self.static_bytes(class_name.as_bytes())?;
            let names_ptr = self.builder.ins().stack_addr(self.ptr_ty, names, 0);
            let names_count = self
                .builder
                .ins()
                .iconst(self.ptr_ty, param_names.len() as i64);
            let slots_ptr = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
            let kwarg_index = self
                .builder
                .ins()
                .iconst(types::I64, kwarg_index.map_or(-1, |index| index as i64));
            let mapping = self.builder.use_var(mapping_holder);
            let id = self.runtime.bind_class_kwargs;
            let slots_scope = self.open_scope(slots_ptr, args.len())?;
            let _ = self.call_rt(
                id,
                &[
                    mapping,
                    names_ptr,
                    names_count,
                    slots_ptr,
                    kwarg_index,
                    class_ptr,
                    class_len,
                ],
            )?;
            self.emit_exc_check()?;

            let argc_value = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
            let fixed_value = self.builder.ins().iconst(self.ptr_ty, fixed_count as i64);
            let vararg_value = self.builder.ins().iconst(types::I64, vararg_index);
            let class_value = self.builder.use_var(class_holder);
            let instance = self.call_rt(
                self.runtime.instance_alloc,
                &[
                    class_value,
                    argc_value,
                    slots_ptr,
                    fixed_value,
                    vararg_value,
                ],
            )?;
            self.emit_exc_check()?;
            let instance_holder = self.temp_var()?;
            self.define_var(instance_holder, instance)?;
            self.close_scope(slots_scope);
            self.scratch_release(mark)?;

            let mut values = Vec::with_capacity(args.len() + 1);
            values.push(self.builder.use_var(instance_holder));
            for index in 0..args.len() {
                let value = self.builder.ins().load(
                    types::I64,
                    MemFlags::new(),
                    slots_ptr,
                    (index * 8) as i32,
                );
                values.push(value);
            }
            let target = *self.symbols.get(&init).ok_or_else(|| {
                CodegenError::new(format!("class initializer {init} was not declared"))
            })?;
            let reference = self.func_ref(target);
            let fast_call = self.fast_call_enter()?;
            // The generated initializer can observe the caller's `f_lineno`
            // while it runs; publish the call statement's line first.
            self.sync_line()?;
            let call = self.builder.ins().call(reference, &values);
            self.fast_call_leave(fast_call)?;
            let _ = self
                .builder
                .inst_results(call)
                .first()
                .copied()
                .ok_or_else(|| {
                    CodegenError::new("internal error: class initializer returned no value")
                })?;
            self.clear_stack_array(slot, args.len())?;
            self.emit_exc_check()?;
            return Ok(self.builder.use_var(instance_holder));
        }

        let mark = self.scratch_mark();
        let mut arg_values = Vec::with_capacity(args.len());
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
            arg_values.push(value);
        }
        let slots_ptr = self.scratch_array_ptr(mark, args.len())?;
        let argc_value = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let fixed_value = self.builder.ins().iconst(self.ptr_ty, fixed_count as i64);
        let vararg_value = self.builder.ins().iconst(types::I64, vararg_index);
        let class_value = self.builder.use_var(class_holder);
        let instance = self.call_rt(
            self.runtime.instance_alloc,
            &[
                class_value,
                argc_value,
                slots_ptr,
                fixed_value,
                vararg_value,
            ],
        )?;
        self.emit_exc_check()?;
        let instance_holder = self.temp_var()?;
        self.define_var(instance_holder, instance)?;
        let mut values = Vec::with_capacity(args.len() + 1);
        values.push(self.builder.use_var(instance_holder));
        values.extend(arg_values.iter().copied());
        let target = *self.symbols.get(&init).ok_or_else(|| {
            CodegenError::new(format!("class initializer {init} was not declared"))
        })?;
        let reference = self.func_ref(target);
        let fast_call = self.fast_call_enter()?;
        // The generated initializer can observe the caller's `f_lineno` while
        // it runs; publish the call statement's line first.
        self.sync_line()?;
        let call = self.builder.ins().call(reference, &values);
        self.fast_call_leave(fast_call)?;
        let _ = self
            .builder
            .inst_results(call)
            .first()
            .copied()
            .ok_or_else(|| {
                CodegenError::new("internal error: class initializer returned no value")
            })?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        Ok(self.builder.use_var(instance_holder))
    }

    /// Lower a call to a program function.
    ///
    /// `async def` and generator functions are not executed inline: the
    /// arguments are evaluated left to right into a stack array and handed to
    /// `hydro_coroutine_new`/`hydro_generator_new`, which create the suspended
    /// object without running the body. Plain functions keep the direct
    /// `__hydro_fn_N` call. Both paths pass a full argument list: omitted
    /// trailing optional parameters carry their defaults.
    fn lower_direct_call(
        &mut self,
        id: FunctionId,
        args: &'a [Expr],
        awaited: bool,
    ) -> Result<Value, CodegenError> {
        // The function table outlives the mutable borrows taken while the
        // arguments are lowered, so copy the `&'a Program` out of `self`
        // first: `function` (and its `default_expr`s) stays usable afterwards.
        let program = self.program;
        let function = program
            .functions
            .get(id as usize)
            .ok_or_else(|| CodegenError::new(format!("call to unknown function id {id}")))?;
        if function.capture_count != 0 {
            return Err(CodegenError::new(format!(
                "internal error: function '{}' has captures and needs an indirect call",
                function.name
            )));
        }
        let deferred = function.is_async || function.is_generator;
        let is_async_generator = function.is_async && function.is_generator;
        let is_async = function.is_async;

        if deferred {
            if function.has_dynamic_signature() {
                // The runtime creates the fiber from the caller's positional
                // arguments; the frontend therefore emits an indirect call for
                // a dynamic coroutine/generator signature instead of binding
                // the argument slots here.
                return Err(CodegenError::new(format!(
                    "internal error: dynamic generator/coroutine '{}' must be called through a function value",
                    function.name
                )));
            }
            // Each argument is evaluated into the scratch region while later
            // arguments run; the argv buffer is scoped for the runtime call.
            let mark = self.scratch_mark();
            let mut values = Vec::with_capacity(function.params.len());
            self.lower_direct_call_arguments(function, args, &mut values)?;
            let argv_slot = self.stack_array_slot(values.len(), "call arguments")?;
            for (index, value) in values.iter().enumerate() {
                self.builder
                    .ins()
                    .stack_store(*value, argv_slot, (index * 8) as i32);
            }
            let wrapper = *self.wrappers.get(&id).ok_or_else(|| {
                CodegenError::new(format!("call to undeclared wrapper for function id {id}"))
            })?;
            let reference = self.func_ref(wrapper);
            let entry = self.builder.ins().func_addr(self.ptr_ty, reference);
            let entry = self.pointer_to_i64(entry);
            let argc = self.builder.ins().iconst(self.ptr_ty, values.len() as i64);
            let argv = self.builder.ins().stack_addr(self.ptr_ty, argv_slot, 0);
            let runtime_id = if awaited {
                self.runtime.await_entry
            } else if is_async_generator {
                self.runtime.async_generator_new
            } else if is_async {
                self.runtime.coroutine_new
            } else {
                self.runtime.generator_new
            };
            // The fiber captures the current source location for its unstarted
            // frame. Publish the caller's call line first, then temporarily
            // switch to the target's definition line so `gi_frame`/`cr_frame`
            // report `co_firstlineno` while suspended at creation. Restore the
            // caller line before the pending-exception check so an error
            // records the call site.
            let call_line = self.current_line;
            let marker_line = marker_definition_line(function);
            let target_definition_line = if marker_line != 0 {
                marker_line
            } else {
                function
                    .body
                    .first()
                    .map(|stmt| stmt.line)
                    .filter(|line| *line != 0)
                    .unwrap_or_else(|| first_body_line(function))
            };
            // An awaited call runs the body at once and keeps the call line.
            let temporary_definition_line = !awaited
                && call_line != 0
                && target_definition_line != 0
                && target_definition_line != call_line;
            if temporary_definition_line {
                self.sync_line()?;
                let value = self
                    .builder
                    .ins()
                    .iconst(types::I32, i64::from(target_definition_line));
                self.call_void(self.runtime.set_line, &[value]);
            }
            let scope = self.open_scope(argv, values.len())?;
            let result = if temporary_definition_line {
                let result = self.call_rt_nosync(runtime_id, &[entry, argc, argv])?;
                self.close_scope(scope);
                let value = self.builder.ins().iconst(types::I32, i64::from(call_line));
                self.call_void(self.runtime.set_line, &[value]);
                result
            } else {
                let result = self.call_rt(runtime_id, &[entry, argc, argv])?;
                self.close_scope(scope);
                result
            };
            self.clear_stack_array(argv_slot, values.len())?;
            self.scratch_release(mark)?;
            self.emit_exc_check()?;
            return Ok(result);
        }

        let mark = self.scratch_mark();
        let mut values = Vec::with_capacity(function.params.len());
        self.lower_direct_call_arguments(function, args, &mut values)?;
        let target = *self
            .symbols
            .get(&id)
            .ok_or_else(|| CodegenError::new(format!("call to undeclared function id {id}")))?;
        let reference = self.func_ref(target);
        let fast_call = self.fast_call_enter()?;
        // The callee can observe or record the caller's `f_lineno` (tracebacks,
        // introspection); publish the call statement's line first. The cache
        // makes same-line loops pay only a compare and branch.
        self.sync_line()?;
        let call = self.builder.ins().call(reference, &values);
        self.fast_call_leave(fast_call)?;
        let result = self
            .builder
            .inst_results(call)
            .first()
            .copied()
            .ok_or_else(|| CodegenError::new("internal error: user call returned no value"))?;
        self.scratch_release(mark)?;
        // The callee returns [`YIELD_ERROR_TAG`] on an exception instead of
        // making the caller poll the pending flag. Check the sentinel inline;
        // only the exceptional branch publishes the call statement's line
        // before `frame_leave` records the caller's traceback entry.
        if !self.terminated {
            let failed = self
                .builder
                .ins()
                .icmp_imm(IntCC::Equal, result, YIELD_ERROR_TAG);
            let exceptional = self.builder.create_block();
            let continuation = self.builder.create_block();
            self.builder
                .ins()
                .brif(failed, exceptional, &[], continuation, &[]);
            self.switch_to(exceptional);
            self.sync_line()?;
            let target = self.exc_target;
            self.emit_jump_exc_target(target)?;
            self.switch_to(continuation);
        }
        Ok(result)
    }

    /// Lowers the operands of a direct call and fills omitted defaults.
    ///
    /// A direct call may omit trailing optional parameters: they are supplied
    /// here, in parameter order, after every provided argument has been
    /// evaluated. A literal default is rebuilt from the IR constant; a
    /// non-literal `default_expr` is lowered in the caller's scope, which is
    /// where the function value's defaults are evaluated too. An omitted
    /// parameter without any default is an internal arity error: the frontend
    /// already rejects such a call.
    ///
    /// Every value is pushed onto the scratch region so it stays rooted while
    /// the remaining operands (and the call itself) are lowered; the caller
    /// releases its scratch mark.
    fn lower_direct_call_arguments(
        &mut self,
        function: &'a Function,
        provided: &'a [Expr],
        values: &mut Vec<Value>,
    ) -> Result<(), CodegenError> {
        let name = &function.name;
        let expected = function.params.len();
        let omitted = function.params.get(provided.len()..).ok_or_else(|| {
            CodegenError::new(format!(
                "call to function {name} expects {expected} arguments, got {}",
                provided.len()
            ))
        })?;
        if let Some(param) = omitted
            .iter()
            .find(|param| param.default.is_none() && param.default_expr.is_none())
        {
            return Err(CodegenError::new(format!(
                "call to function {name} expects {expected} arguments, got {} \
                 (parameter '{}' has no default)",
                provided.len(),
                param.name
            )));
        }
        for arg in provided {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
            values.push(value);
        }
        for param in omitted {
            // A non-literal default is lowered through the regular expression
            // path, which checks the exceptions it can raise itself. Only a
            // literal default needs an explicit check (`Const::Global` loads a
            // module global).
            let (value, check) = match (&param.default_expr, &param.default) {
                (Some(expression), _) => (self.lower_expr(expression)?, false),
                (None, Some(default)) => (
                    wrapper_const(
                        self.module,
                        self.static_data,
                        &mut self.builder,
                        self.ptr_ty,
                        self.runtime,
                        default,
                    )?,
                    true,
                ),
                (None, None) => {
                    return Err(CodegenError::new(format!(
                        "internal error: omitted parameter '{}' of '{}' has no default",
                        param.name, function.name
                    )))
                }
            };
            // Root the default before the exception check: the check calls into
            // the runtime, which may collect an unrooted heap value.
            self.scratch_push(value)?;
            if check {
                self.emit_exc_check()?;
            }
            values.push(value);
        }
        Ok(())
    }

    /// `f(args..., name=value...)` for a function value.
    fn lower_call_kw(
        &mut self,
        callee: &'a Expr,
        args: &'a [Expr],
        keywords: &'a [(String, Expr)],
    ) -> Result<Value, CodegenError> {
        let mark = self.scratch_mark();
        let function = self.lower_expr(callee)?;
        self.scratch_push(function)?;
        let arg_base = mark + 1;
        for arg in args {
            let value = self.lower_expr(arg)?;
            self.scratch_push(value)?;
        }
        let pairs = keywords
            .len()
            .checked_mul(2)
            .ok_or_else(|| CodegenError::new("call: too many keyword arguments"))?;
        let kw_base = arg_base + args.len();
        for (keyword, value) in keywords {
            let keyword = self.str_const(keyword)?;
            self.scratch_push(keyword)?;
            let value = self.lower_expr(value)?;
            self.scratch_push(value)?;
        }
        let argc = self.builder.ins().iconst(self.ptr_ty, args.len() as i64);
        let argv = self.scratch_array_ptr(arg_base, args.len())?;
        let kwargc = self
            .builder
            .ins()
            .iconst(self.ptr_ty, keywords.len() as i64);
        let kw_argv = self.scratch_array_ptr(kw_base, pairs)?;
        let id = self.runtime.call_kw;
        let result = self.call_rt(id, &[function, argc, argv, kwargc, kw_argv]);
        self.scratch_release(mark)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lowers an f-string Add chain (`"..." + format(...) + ...`) into one
    /// native string builder. Returns `None` when the chain has no format
    /// field or any part is outside the supported static `str` shape, so the
    /// caller keeps the ordinary `BinOp::Add` lowering.
    fn lower_fstring_chain(
        &mut self,
        lhs: &'a Expr,
        rhs: &'a Expr,
    ) -> Result<Option<Value>, CodegenError> {
        const PART_ESTIMATE: i64 = 16;
        const CAPACITY_LIMIT: i64 = 4096;

        let mut parts: Vec<&'a Expr> = Vec::new();
        flatten_fstring_add(lhs, &mut parts);
        flatten_fstring_add(rhs, &mut parts);

        let mut capacity: i64 = 0;
        let mut has_format_field = false;
        for &part in &parts {
            match &part.kind {
                ExprKind::Const(Const::Str(text)) => {
                    capacity = capacity.saturating_add(text.len() as i64);
                }
                ExprKind::Call {
                    callee: Callee::Builtin(Builtin::Format),
                    args,
                } if is_format_field(args) => {
                    has_format_field = true;
                    capacity = capacity.saturating_add(PART_ESTIMATE);
                }
                _ if part.ty == Type::Str => {
                    capacity = capacity.saturating_add(PART_ESTIMATE);
                }
                _ => return Ok(None),
            }
        }
        if !has_format_field {
            return Ok(None);
        }
        let capacity = capacity.clamp(0, CAPACITY_LIMIT);

        let mark = self.scratch_mark();
        let capacity = self.builder.ins().iconst(types::I64, capacity);
        let id = self.runtime.str_builder_new_capacity;
        let mut builder = self.call_rt(id, &[capacity])?;
        self.emit_exc_check()?;
        self.scratch_push(builder)?;

        for &part in &parts {
            match &part.kind {
                ExprKind::Const(Const::Str(text)) => {
                    let (text_ptr, text_len) = self.static_bytes(text.as_bytes())?;
                    let id = self.runtime.str_builder_append_text;
                    let next = self.call_rt(id, &[builder, text_ptr, text_len])?;
                    self.scratch_release(mark)?;
                    self.emit_exc_check()?;
                    builder = next;
                    self.scratch_push(builder)?;
                }
                ExprKind::Call {
                    callee: Callee::Builtin(Builtin::Format),
                    args,
                } if is_format_field(args) => {
                    let spec = match &args[1].kind {
                        ExprKind::Const(Const::Str(spec)) => spec.as_str(),
                        _ => {
                            return Err(CodegenError::new(
                                "internal error: f-string format spec is not a constant string",
                            ));
                        }
                    };
                    let conversion = match &args[2].kind {
                        ExprKind::Const(Const::Int(conversion)) if (0..=3).contains(conversion) => {
                            *conversion
                        }
                        _ => {
                            return Err(CodegenError::new(
                                "internal error: f-string conversion flag is not 0..=3",
                            ));
                        }
                    };
                    let value = self.lower_expr(&args[0])?;
                    self.scratch_push(value)?;
                    let (spec_ptr, spec_len) = self.static_bytes(spec.as_bytes())?;
                    let conversion = self.builder.ins().iconst(types::I32, conversion);
                    let id = self.runtime.format_append;
                    let next =
                        self.call_rt(id, &[builder, value, spec_ptr, spec_len, conversion])?;
                    self.scratch_release(mark)?;
                    self.emit_exc_check()?;
                    builder = next;
                    self.scratch_push(builder)?;
                }
                _ => {
                    // A statically `str` part keeps exact `+` semantics (and
                    // errors) through the builder's append path.
                    let value = self.lower_expr(part)?;
                    self.scratch_push(value)?;
                    let id = self.runtime.str_builder_append;
                    let next = self.call_rt(id, &[builder, value])?;
                    self.scratch_release(mark)?;
                    self.emit_exc_check()?;
                    builder = next;
                    self.scratch_push(builder)?;
                }
            }
        }

        let id = self.runtime.str_builder_finish;
        let result = self.call_rt(id, &[builder])?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        Ok(Some(result))
    }

    /// Lowers one f-string interpolation field to `hydro_format_value`.
    fn lower_format_call(&mut self, args: &'a [Expr]) -> Result<Value, CodegenError> {
        if args.len() != 3 {
            return Err(CodegenError::new(format!(
                "internal error: f-string format field expects 3 arguments, got {}",
                args.len()
            )));
        }
        let spec = match &args[1].kind {
            ExprKind::Const(Const::Str(spec)) => spec.as_str(),
            _ => {
                return Err(CodegenError::new(
                    "internal error: f-string format spec is not a constant string",
                ));
            }
        };
        let conversion = match &args[2].kind {
            ExprKind::Const(Const::Int(conversion)) if (0..=3).contains(conversion) => *conversion,
            _ => {
                return Err(CodegenError::new(
                    "internal error: f-string conversion flag is not 0..=3",
                ));
            }
        };
        let mark = self.scratch_mark();
        let value = self.lower_expr(&args[0])?;
        self.scratch_push(value)?;
        let (spec_ptr, spec_len) = self.static_bytes(spec.as_bytes())?;
        let conversion = self.builder.ins().iconst(types::I32, conversion);
        let id = self.runtime.format;
        let result = self.call_rt(id, &[value, spec_ptr, spec_len, conversion])?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Invoke a builtin with an already-evaluated argument list.
    ///
    /// Builtins without a dedicated runtime entry point are called through
    /// their first-class function value: `hydro_builtin_function` materialises
    /// it and `hydro_call` dispatches to the runtime builtin table.
    fn lower_builtin_values(
        &mut self,
        builtin: Builtin,
        values: &[Value],
    ) -> Result<Value, CodegenError> {
        let slot = self.stack_array_slot(values.len(), builtin.name())?;
        for (index, value) in values.iter().enumerate() {
            self.builder
                .ins()
                .stack_store(*value, slot, (index * 8) as i32);
        }
        self.call_builtin_value(builtin, values.len(), slot)
    }

    /// Materialise the builtin function value and call it with `argc`
    /// arguments parked in `argv`.
    fn call_builtin_value(
        &mut self,
        builtin: Builtin,
        argc: usize,
        argv: StackSlot,
    ) -> Result<Value, CodegenError> {
        // The values in `argv` may come from SSA operands that are not owned by
        // a variable, so publish them in the scratch region before
        // `lower_builtin_ref` may allocate. The scope only spans the call.
        let mark = self.scratch_mark();
        for index in 0..argc {
            let value = self
                .builder
                .ins()
                .stack_load(types::I64, argv, (index * 8) as i32);
            self.scratch_push(value)?;
        }
        let function = self.lower_builtin_ref(builtin)?;
        self.scratch_push(function)?;
        let argc_value = self.builder.ins().iconst(self.ptr_ty, argc as i64);
        let argv_ptr = self.builder.ins().stack_addr(self.ptr_ty, argv, 0);
        let scope = self.open_scope(argv_ptr, argc)?;
        let id = self.runtime.call;
        let result = self.call_rt(id, &[function, argc_value, argv_ptr])?;
        self.close_scope(scope);
        self.clear_stack_array(argv, argc)?;
        self.scratch_release(mark)?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// Lower a direct call to `builtins.<name>(values...)` through the module
    /// ABI, without materialising a per-call builtin function value.
    ///
    /// Used when the shared implementation lives in the `builtins` module
    /// dispatch (`id`, `hex`, `bin`, `oct`) rather than in a dedicated runtime
    /// entry point.
    fn lower_builtins_direct(
        &mut self,
        function: &str,
        values: &[Value],
    ) -> Result<Value, CodegenError> {
        let argc = values.len();
        let argv_slot = self.stack_array_slot(argc, function)?;
        for (index, value) in values.iter().enumerate() {
            self.builder
                .ins()
                .stack_store(*value, argv_slot, (index * 8) as i32);
        }
        let (module_ptr, module_len) = self.static_bytes(b"builtins")?;
        let (function_ptr, function_len) = self.static_bytes(function.as_bytes())?;
        let argc_value = self.builder.ins().iconst(self.ptr_ty, argc as i64);
        let argv = self.builder.ins().stack_addr(self.ptr_ty, argv_slot, 0);
        let scope = self.open_scope(argv, argc)?;
        let id = self.runtime.module_call;
        let result = self.call_rt(
            id,
            &[
                module_ptr,
                module_len,
                function_ptr,
                function_len,
                argc_value,
                argv,
            ],
        );
        self.close_scope(scope);
        self.clear_stack_array(argv_slot, argc)?;
        let result = result?;
        self.emit_exc_check()?;
        Ok(result)
    }

    /// `len(value)` with an inline fast path for exact lists and strings;
    /// every other receiver (including subclasses with `__len__`) and lengths
    /// that would not fit a tagged immediate fall back to the runtime.
    fn lower_len_fast(&mut self, value: Value) -> Result<Value, CodegenError> {
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        let slow = self.builder.create_block();
        let dispatch = self.builder.create_block();
        let list_fast = self.builder.create_block();
        let list_ret = self.builder.create_block();
        let str_check = self.builder.create_block();
        let str_fast = self.builder.create_block();
        let str_ret = self.builder.create_block();
        let fast_allowed = self.builder.create_block();

        // A runtime `builtins.len = ...` assignment must win even for the
        // inline list/string path; one load of the exported override flag
        // keeps the common case branch-predicted.
        let overrides = self.data_addr(self.runtime.attribute_overrides);
        let overrides = self.load_word(overrides, 0);
        let overrides = self
            .builder
            .ins()
            .band_imm(overrides, hydro_runtime::abi::OVERRIDE_BUILTINS as i64);
        let no_override = self.builder.ins().icmp_imm(IntCC::Equal, overrides, 0);
        self.builder
            .ins()
            .brif(no_override, fast_allowed, &[], slow, &[]);
        self.switch_to(fast_allowed);

        let heap_ok = self.is_heap_value(value);
        self.builder.ins().brif(heap_ok, dispatch, &[], slow, &[]);

        self.switch_to(dispatch);
        let ptr = self.builder.ins().band_imm(value, !TAG_MASK);
        let kind = self.load_kind(ptr, OBJ_KIND_OFFSET);
        let is_list = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_LIST));
        self.builder
            .ins()
            .brif(is_list, list_fast, &[], str_check, &[]);

        self.switch_to(list_fast);
        let len = self.load_word(ptr, OBJ_FAST_LEN_OFFSET);
        let fits = self
            .builder
            .ins()
            .icmp_imm(IntCC::UnsignedLessThanOrEqual, len, TAGGED_INT_MAX);
        self.builder.ins().brif(fits, list_ret, &[], slow, &[]);
        self.switch_to(list_ret);
        let tagged = self.builder.ins().ishl_imm(len, INT_TAG_SHIFT);
        self.builder.ins().jump(join, &[ir::BlockArg::from(tagged)]);
        self.terminated = true;

        self.switch_to(str_check);
        let is_str = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(KIND_STR));
        self.builder.ins().brif(is_str, str_fast, &[], slow, &[]);
        self.switch_to(str_fast);
        let char_len = self.load_word(ptr, OBJ_FAST_AUX_OFFSET);
        let fits =
            self.builder
                .ins()
                .icmp_imm(IntCC::UnsignedLessThanOrEqual, char_len, TAGGED_INT_MAX);
        self.builder.ins().brif(fits, str_ret, &[], slow, &[]);
        self.switch_to(str_ret);
        let tagged = self.builder.ins().ishl_imm(char_len, INT_TAG_SHIFT);
        self.builder.ins().jump(join, &[ir::BlockArg::from(tagged)]);
        self.terminated = true;

        self.switch_to(slow);
        let result = self.call_rt(self.runtime.len, &[value])?;
        self.emit_exc_check()?;
        if !self.terminated {
            self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
            self.terminated = true;
        }

        self.switch_to(join);
        self.block_param(join)
    }

    /// Lowers `min`/`max` with 2-3 immediate integer candidates and no key
    /// through inline comparisons; any other shape (key callable, non-int,
    /// bool/float/BigInt, iterable form, more candidates) takes the runtime
    /// implementation unchanged.
    fn lower_extremum_fast(
        &mut self,
        builtin: Builtin,
        values: &[Value],
    ) -> Result<Value, CodegenError> {
        let name = builtin.name();
        if values.len() < 2 {
            let actual = values.len();
            return Err(CodegenError::new(format!(
                "builtin {name} expects the candidates and the trailing key slot, got {actual} argument(s)"
            )));
        }
        let candidate_count = values.len() - 1;
        if !(2..=3).contains(&candidate_count) {
            let slot = self.stack_array_slot(values.len(), name)?;
            for (index, value) in values.iter().enumerate() {
                self.builder
                    .ins()
                    .stack_store(*value, slot, (index * 8) as i32);
            }
            let argc_value = self.builder.ins().iconst(self.ptr_ty, values.len() as i64);
            let argv_ptr = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
            let id = match builtin {
                Builtin::Max => self.runtime.max,
                _ => self.runtime.min,
            };
            let result = self.call_rt(id, &[argc_value, argv_ptr]);
            self.clear_stack_array(slot, values.len())?;
            let result = result?;
            self.emit_exc_check()?;
            return Ok(result);
        }

        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        let slow = self.builder.create_block();
        let fast = self.builder.create_block();

        // Guard: trailing key slot is None and every candidate is a tagged
        // int (a OR of all low tag bits is zero exactly for tagged ints).
        let key = values[values.len() - 1];
        let key_none = self.builder.ins().icmp_imm(IntCC::Equal, key, NONE_TAG);
        let mut combined = values[0];
        for candidate in &values[1..candidate_count] {
            combined = self.builder.ins().bor(combined, *candidate);
        }
        let tag = self.builder.ins().band_imm(combined, TAG_MASK);
        let all_ints = self.builder.ins().icmp_imm(IntCC::Equal, tag, TAG_INT);
        let guard = self.builder.ins().band(key_none, all_ints);
        self.builder.ins().brif(guard, fast, &[], slow, &[]);

        self.switch_to(fast);
        let want_max = builtin == Builtin::Max;
        let cmp = if want_max {
            IntCC::SignedGreaterThan
        } else {
            IntCC::SignedLessThan
        };
        let mut best = values[0];
        for candidate in &values[1..candidate_count] {
            let better = self.builder.ins().icmp(cmp, *candidate, best);
            best = self.builder.ins().select(better, *candidate, best);
        }
        self.builder.ins().jump(join, &[ir::BlockArg::from(best)]);
        self.terminated = true;

        self.switch_to(slow);
        let slot = self.stack_array_slot(values.len(), name)?;
        for (index, value) in values.iter().enumerate() {
            self.builder
                .ins()
                .stack_store(*value, slot, (index * 8) as i32);
        }
        let argc_value = self.builder.ins().iconst(self.ptr_ty, values.len() as i64);
        let argv_ptr = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
        let id = match builtin {
            Builtin::Max => self.runtime.max,
            _ => self.runtime.min,
        };
        let result = self.call_rt(id, &[argc_value, argv_ptr])?;
        self.clear_stack_array(slot, values.len())?;
        self.emit_exc_check()?;
        if !self.terminated {
            self.builder.ins().jump(join, &[ir::BlockArg::from(result)]);
            self.terminated = true;
        }

        self.switch_to(join);
        self.block_param(join)
    }

    fn lower_builtin(&mut self, builtin: Builtin, values: &[Value]) -> Result<Value, CodegenError> {
        match builtin {
            Builtin::Bool
            | Builtin::Type
            | Builtin::Super
            | Builtin::Reversed
            | Builtin::Divmod
            | Builtin::Import
            | Builtin::Input
            | Builtin::GetIpython
            | Builtin::ByteArray
            | Builtin::MemoryView
            | Builtin::Object
            | Builtin::Classmethod
            | Builtin::Staticmethod
            | Builtin::Property
            | Builtin::Globals
            | Builtin::Eval
            | Builtin::Exec
            | Builtin::Compile
            | Builtin::ClassFromNamespace
            | Builtin::GlobalSetDynamic
            | Builtin::AnyValue => self.lower_builtin_values(builtin, values),
            Builtin::Locals => {
                // Codegen materialises the frame's locals; the runtime entry
                // point only serves first-class `locals` values, which carry
                // no frame context.
                if !values.is_empty() {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "internal locals() lowering received {actual} argument(s)"
                    )));
                }
                self.lower_locals_dict()
            }
            Builtin::Dir => match values.len() {
                0 => self.lower_local_names_list(),
                1 => self.lower_builtin_values(builtin, values),
                actual => Err(CodegenError::new(format!(
                    "builtin dir expects 0 or 1 argument, got {actual}"
                ))),
            },
            Builtin::Vars => match values.len() {
                // `vars()` without an argument is `locals()`.
                0 => self.lower_locals_dict(),
                1 => self.lower_builtin_values(builtin, values),
                actual => Err(CodegenError::new(format!(
                    "builtin vars expects 0 or 1 argument, got {actual}"
                ))),
            },
            Builtin::Max | Builtin::Min => self.lower_extremum_fast(builtin, values),
            Builtin::Sorted => {
                // Direct lowering always supplies `(iterable, key, reverse)`;
                // first-class calls pass one to three arguments. The generic
                // builtin value call keeps the ABI unchanged.
                if values.is_empty() || values.len() > 3 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin sorted expects 1 to 3 arguments, got {actual}"
                    )));
                }
                self.lower_builtin_values(builtin, values)
            }
            Builtin::All => {
                if values.len() != 1 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin all expects exactly 1 argument, got {actual}"
                    )));
                }
                let id = self.runtime.all;
                let result = self.call_rt(id, values)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Ord | Builtin::Chr => {
                if values.len() != 1 {
                    let name = builtin.name();
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin {name} expects exactly 1 argument, got {actual}"
                    )));
                }
                let id = match builtin {
                    Builtin::Ord => self.runtime.ord,
                    Builtin::Chr => self.runtime.chr,
                    _ => {
                        let name = builtin.name();
                        return Err(CodegenError::new(format!(
                            "internal error: {name} reached scalar builtin lowering"
                        )));
                    }
                };
                let result = self.call_rt(id, &values[..1])?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Hex | Builtin::Bin | Builtin::Oct => {
                if values.len() != 1 {
                    let name = builtin.name();
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin {name} expects exactly 1 argument, got {actual}"
                    )));
                }
                self.lower_builtins_direct(builtin.name(), values)
            }
            Builtin::Ascii => {
                if values.len() != 1 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin ascii expects exactly 1 argument, got {actual}"
                    )));
                }
                // The runtime spelling lives in the `builtins` module dispatch
                // (`builtins::call_builtin`), so the direct call uses the
                // module ABI without materialising a function value.
                self.lower_builtins_direct("ascii", values)
            }
            Builtin::DictMerge => {
                if values.len() != 2 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "internal dict merge expects exactly 2 arguments, got {actual}"
                    )));
                }
                let id = self.runtime.dict_merge;
                let result = self.call_rt(id, values)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Round => {
                if values.is_empty() || values.len() > 2 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin round expects 1 or 2 arguments, got {actual}"
                    )));
                }
                self.lower_builtin_values(builtin, values)
            }
            Builtin::Format => {
                // Three arguments are the internal f-string shape. A static
                // spec (and conversion) is handled by `lower_format_call`
                // before it reaches this point; a dynamic spec arrives here
                // and is evaluated by the runtime `format` builtin. A
                // source-level `format(value)` defaults the spec to `""`.
                if !(1..=3).contains(&values.len()) {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin format expects 1 to 3 arguments, got {actual}"
                    )));
                }
                self.lower_builtin_values(builtin, values)
            }
            Builtin::Hash => {
                if values.len() != 1 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin hash expects exactly 1 argument, got {actual}"
                    )));
                }
                let id = self.runtime.hash;
                let result = self.call_rt(id, &values[..1])?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Id => {
                // The identity implementation is shared with `builtins.id`;
                // dispatching through the module ABI reuses it without a
                // per-call function-value allocation.
                if values.len() != 1 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin id expects exactly 1 argument, got {actual}"
                    )));
                }
                self.lower_builtins_direct("id", values)
            }
            Builtin::Isinstance => {
                if values.len() != 2 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin isinstance expects 2 arguments, got {actual}"
                    )));
                }
                let id = self.runtime.isinstance;
                let result = self.call_rt(id, &values[..2])?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Issubclass => {
                if values.len() != 2 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin issubclass expects 2 arguments, got {actual}"
                    )));
                }
                let id = self.runtime.issubclass;
                let result = self.call_rt(id, &values[..2])?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Callable => {
                if values.len() != 1 {
                    // An invalid arity at module scope keeps the runtime
                    // binder's CPython-identical `TypeError`.
                    return self.lower_builtin_values(builtin, values);
                }
                let id = self.runtime.callable;
                let result = self.call_rt(id, &values[..1])?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Print => {
                let bytes = values
                    .len()
                    .checked_mul(8)
                    .ok_or_else(|| CodegenError::new("print: too many arguments"))?;
                let size: u32 = bytes
                    .max(8)
                    .try_into()
                    .map_err(|_| CodegenError::new("print: argument list too large"))?;
                let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    size,
                    3,
                ));
                for (index, value) in values.iter().enumerate() {
                    self.builder
                        .ins()
                        .stack_store(*value, slot, (index * 8) as i32);
                }
                let argv = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                let argc = self.builder.ins().iconst(types::I64, values.len() as i64);
                let id = self.runtime.print;
                let result = self.call_rt(id, &[argc, argv])?;
                self.clear_stack_array(slot, values.len())?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Bytes => {
                if values.len() > 3 {
                    return Err(CodegenError::new(format!(
                        "builtin bytes expects 0 to 3 arguments, got {}",
                        values.len()
                    )));
                }
                let slot = self.stack_array_slot(values.len(), "bytes()")?;
                for (index, value) in values.iter().enumerate() {
                    self.builder
                        .ins()
                        .stack_store(*value, slot, (index * 8) as i32);
                }
                let argv = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                let argc = self.builder.ins().iconst(self.ptr_ty, values.len() as i64);
                let id = self.runtime.bytes_build;
                let result = self.call_rt(id, &[argc, argv])?;
                self.clear_stack_array(slot, values.len())?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Iter => match values {
                [iterable] => {
                    let id = self.runtime.iter_of;
                    let result = self.call_rt(id, &[*iterable])?;
                    self.emit_exc_check()?;
                    Ok(result)
                }
                // `iter(callable, sentinel)` has no dedicated runtime entry
                // point: dispatch through the first-class builtin, which
                // validates that the first argument is callable.
                [_, _] => self.lower_builtin_values(builtin, values),
                actual => Err(CodegenError::new(format!(
                    "builtin iter expects 1 or 2 arguments, got {}",
                    actual.len()
                ))),
            },
            Builtin::Next => {
                let (obj, default, has_default) = match values {
                    [obj] => (*obj, self.none(), 0i64),
                    [obj, default] => (*obj, *default, 1i64),
                    actual => {
                        let actual = actual.len();
                        return Err(CodegenError::new(format!(
                            "builtin next expects 1 or 2 arguments, got {actual}"
                        )));
                    }
                };
                let has_default = self.builder.ins().iconst(types::I64, has_default);
                let id = self.runtime.next_checked;
                let result = self.call_rt(id, &[obj, default, has_default])?;
                // The checked entry returns `YIELD_ERROR_TAG` with the
                // exception already pending; route that sentinel inline
                // without a second `hydro_exc_pending` call.
                self.emit_error_sentinel_check(result)?;
                Ok(result)
            }
            Builtin::Set => {
                let name = builtin.name();
                match values.len() {
                    0 => {
                        // A valid dummy pointer is required by the ABI.
                        let slot = self.stack_array_slot(0, name)?;
                        let dummy = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                        let argc = self.builder.ins().iconst(self.ptr_ty, 0);
                        let id = self.runtime.set_new;
                        let result = self.call_rt(id, &[argc, dummy])?;
                        self.emit_exc_check()?;
                        Ok(result)
                    }
                    1 => {
                        let id = self.runtime.set_from;
                        let result = self.call_rt(id, &values[..1])?;
                        self.emit_exc_check()?;
                        Ok(result)
                    }
                    actual => Err(CodegenError::new(format!(
                        "builtin {name} expects at most 1 argument, got {actual}"
                    ))),
                }
            }
            Builtin::Frozenset => {
                // `frozenset` is the native immutable class, not the mutable
                // `set` representation.
                let name = builtin.name();
                match values.len() {
                    0 => {
                        // A valid dummy pointer is required by the ABI.
                        let slot = self.stack_array_slot(0, name)?;
                        let dummy = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                        let argc = self.builder.ins().iconst(self.ptr_ty, 0);
                        let id = self.runtime.frozenset_new;
                        let result = self.call_rt(id, &[argc, dummy])?;
                        self.emit_exc_check()?;
                        Ok(result)
                    }
                    1 => {
                        let id = self.runtime.frozenset_from;
                        let result = self.call_rt(id, &values[..1])?;
                        self.emit_exc_check()?;
                        Ok(result)
                    }
                    actual => Err(CodegenError::new(format!(
                        "builtin {name} expects at most 1 argument, got {actual}"
                    ))),
                }
            }
            Builtin::Getattr => Err(CodegenError::new(
                "internal error: getattr reached first-class builtin lowering",
            )),
            Builtin::Hasattr => {
                if values.len() != 2 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin hasattr expects 2 arguments, got {actual}"
                    )));
                }
                let id = self.runtime.builtin_hasattr;
                let result = self.call_rt(id, &values[..2])?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Range => {
                // Tagged integer 1 (`n << 3`), the default step.
                let one = self.tagged_int(1 << 3);
                let args = match values {
                    [stop] => [self.tagged_int(0), *stop, one],
                    [start, stop] => [*start, *stop, one],
                    [start, stop, step] => [*start, *stop, *step],
                    // An out-of-range arity is valid Python: the call raises
                    // `TypeError` at run time. Go through the generic builtin
                    // dispatcher, which reports CPython's
                    // "range expected at least/most ... arguments" message.
                    _ => return self.lower_builtin_values(Builtin::Range, values),
                };
                let id = self.runtime.range_new;
                let result = self.call_rt(id, &args)?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::List => match values.len() {
                0 => {
                    // `list()` — a valid dummy pointer is required by the ABI.
                    let slot = self.stack_array_slot(0, "list()")?;
                    let dummy = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                    let argc = self.builder.ins().iconst(self.ptr_ty, 0);
                    let id = self.runtime.list_new;
                    let result = self.call_rt(id, &[argc, dummy])?;
                    self.emit_exc_check()?;
                    Ok(result)
                }
                1 => {
                    let id = self.runtime.list_from;
                    let result = self.call_rt(id, &values[..1])?;
                    self.emit_exc_check()?;
                    Ok(result)
                }
                actual => Err(CodegenError::new(format!(
                    "builtin list expects at most 1 argument, got {actual}"
                ))),
            },
            Builtin::Tuple => match values.len() {
                0 => {
                    // `tuple()` — a valid dummy pointer is required by the ABI.
                    let slot = self.stack_array_slot(0, "tuple()")?;
                    let dummy = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                    let argc = self.builder.ins().iconst(self.ptr_ty, 0);
                    let id = self.runtime.tuple_new;
                    let result = self.call_rt(id, &[argc, dummy])?;
                    self.emit_exc_check()?;
                    Ok(result)
                }
                1 => {
                    let id = self.runtime.tuple_from;
                    let result = self.call_rt(id, &values[..1])?;
                    self.emit_exc_check()?;
                    Ok(result)
                }
                actual => Err(CodegenError::new(format!(
                    "builtin tuple expects at most 1 argument, got {actual}"
                ))),
            },
            Builtin::Dict => match values.len() {
                0 => {
                    // `dict()` — an empty table, no key/value arrays.
                    let argc = self.builder.ins().iconst(self.ptr_ty, 0);
                    let null = self.builder.ins().iconst(self.ptr_ty, 0);
                    let id = self.runtime.dict_new;
                    let result = self.call_rt(id, &[argc, null, null])?;
                    self.emit_exc_check()?;
                    Ok(result)
                }
                1 => {
                    let id = self.runtime.dict_from;
                    let result = self.call_rt(id, &values[..1])?;
                    self.emit_exc_check()?;
                    Ok(result)
                }
                actual => Err(CodegenError::new(format!(
                    "builtin dict expects at most 1 argument, got {actual}"
                ))),
            },
            Builtin::Sum | Builtin::Enumerate => {
                let (name, id) = match builtin {
                    Builtin::Sum => ("sum", self.runtime.sum),
                    _ => ("enumerate", self.runtime.enumerate),
                };
                let (iterable, start) = match values {
                    [iterable] => (*iterable, self.tagged_int(0)),
                    [iterable, start] => (*iterable, *start),
                    actual => {
                        let actual = actual.len();
                        return Err(CodegenError::new(format!(
                            "builtin {name} expects 1 or 2 arguments, got {actual}"
                        )));
                    }
                };
                let result = self.call_rt(id, &[iterable, start])?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Zip => {
                let slot = self.stack_array_slot(values.len(), "zip()")?;
                for (index, value) in values.iter().enumerate() {
                    self.builder
                        .ins()
                        .stack_store(*value, slot, (index * 8) as i32);
                }
                let argv = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                let argc = self.builder.ins().iconst(self.ptr_ty, values.len() as i64);
                let id = self.runtime.zip;
                let result = self.call_rt(id, &[argc, argv])?;
                self.clear_stack_array(slot, values.len())?;
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Map | Builtin::Filter => {
                let valid = match builtin {
                    Builtin::Map => values.len() >= 2,
                    Builtin::Filter => values.len() == 2,
                    _ => unreachable!("match guarded by the outer arm"),
                };
                if !valid {
                    let name = builtin.name();
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin {name} expects {} arguments, got {actual}",
                        if builtin == Builtin::Map {
                            "at least 2"
                        } else {
                            "2"
                        }
                    )));
                }
                let result = if builtin == Builtin::Map && values.len() > 2 {
                    let slot = self.stack_array_slot(values.len(), "map()")?;
                    for (index, value) in values.iter().enumerate() {
                        self.builder
                            .ins()
                            .stack_store(*value, slot, (index * 8) as i32);
                    }
                    let argv = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                    let argc = self.builder.ins().iconst(self.ptr_ty, values.len() as i64);
                    let many = self.call_rt(self.runtime.map_many, &[argc, argv])?;
                    self.clear_stack_array(slot, values.len())?;
                    many
                } else {
                    let id = match builtin {
                        Builtin::Map => self.runtime.map,
                        Builtin::Filter => self.runtime.filter,
                        _ => unreachable!("match guarded by the outer arm"),
                    };
                    self.call_rt(id, &values[..2])?
                };
                self.emit_exc_check()?;
                Ok(result)
            }
            Builtin::Int | Builtin::Str if values.len() != 1 => {
                self.lower_builtin_values(builtin, values)
            }
            Builtin::Float if values.is_empty() => self.lower_builtin_values(builtin, values),
            Builtin::Len => {
                if values.len() != 1 {
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin len expects 1 argument, got {actual}"
                    )));
                }
                self.lower_len_fast(values[0])
            }
            Builtin::Str | Builtin::Repr | Builtin::Int | Builtin::Float | Builtin::Abs => {
                if values.len() != 1 {
                    let name = builtin.name();
                    let actual = values.len();
                    return Err(CodegenError::new(format!(
                        "builtin {name} expects 1 argument, got {actual}"
                    )));
                }
                let id = match builtin {
                    Builtin::Str => self.runtime.to_str,
                    Builtin::Repr => self.runtime.to_repr,
                    Builtin::Int => self.runtime.to_int,
                    Builtin::Float => self.runtime.to_float,
                    Builtin::Abs => self.runtime.abs,
                    _ => {
                        let name = builtin.name();
                        return Err(CodegenError::new(format!(
                            "internal error: {name} reached scalar builtin lowering"
                        )));
                    }
                };
                let result = self.call_rt(id, &values[..1])?;
                self.emit_exc_check()?;
                Ok(result)
            }
        }
    }
}

/// True when `Builtin::Format` arguments have the internal f-string shape
/// with a static spec and conversion.
///
/// An f-string field always passes three arguments `(value, spec,
/// conversion)`; source-level `format(value, spec)` passes two. A dynamic spec
/// (`f"{x:{width}}"`) also passes three, but its second argument is a runtime
/// expression, so it takes the ordinary builtin path, where the runtime
/// evaluates the spec string.
fn is_format_field(args: &[Expr]) -> bool {
    args.len() == 3
        && matches!(&args[1].kind, ExprKind::Const(Const::Str(_)))
        && matches!(&args[2].kind, ExprKind::Const(Const::Int(flag)) if (0..=3).contains(flag))
}

/// Flattens a left-associative string `+` chain into its parts in source
/// evaluation order. A nested `+` is only flattened when it is itself a
/// static `str` expression; anything else stays a single part for the caller
/// to validate.
fn flatten_fstring_add<'a>(expr: &'a Expr, parts: &mut Vec<&'a Expr>) {
    if expr.ty == Type::Str {
        if let ExprKind::Bin {
            op: BinOp::Add,
            lhs,
            rhs,
        } = &expr.kind
        {
            flatten_fstring_add(lhs, parts);
            flatten_fstring_add(rhs, parts);
            return;
        }
    }
    parts.push(expr);
}

#[allow(clippy::explicit_auto_deref, clippy::needless_borrow)]
fn declare_ref<M: Module>(module: &mut M, builder: &mut FunctionBuilder, id: FuncId) -> FuncRef {
    module.declare_func_in_func(id, &mut *builder.func)
}

fn call_void_extern<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    id: FuncId,
    args: &[Value],
) {
    let reference = declare_ref(module, builder, id);
    builder.ins().call(reference, args);
}

fn call_val_extern<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    id: FuncId,
    args: &[Value],
) -> Value {
    let reference = declare_ref(module, builder, id);
    let inst = builder.ins().call(reference, args);
    builder.inst_results(inst)[0]
}

/// Import name of a module body: the generated `<module>.<module>` name with
/// the `.<module>` suffix removed (`numpy.exceptions`).
///
/// Names that carry no suffix (defensive: codegen only emits prefixed module
/// bodies) are returned unchanged.
fn module_initializer_name(function: &Function) -> &str {
    function
        .name
        .strip_suffix(".<module>")
        .filter(|name| !name.is_empty())
        .unwrap_or(function.name.as_str())
}

/// Startup initializer entries in program order, as `(import name, symbol)`.
///
/// Registration and the startup loop both consume this list, so a module body
/// is registered under exactly the name the C API later asks for.
fn initializer_entries<'a>(
    program: &'a Program,
    symbols: &HashMap<FunctionId, FuncId>,
) -> Result<Vec<(&'a str, FuncId)>, CodegenError> {
    program
        .initializers
        .iter()
        .map(|&initializer| {
            let function = program.functions.get(initializer as usize).ok_or_else(|| {
                CodegenError::new(format!("module initializer {initializer} has no function"))
            })?;
            let symbol = *symbols.get(&initializer).ok_or_else(|| {
                CodegenError::new(format!("module initializer {initializer} was not declared"))
            })?;
            Ok((module_initializer_name(function), symbol))
        })
        .collect()
}

/// Maximum number of startup registrations emitted into one generated
/// function.
///
/// `hydro_main` registers every linked function and module initializer before
/// running the program. Emitting one call per entry makes that single function
/// grow without bound; on a program that links thousands of stdlib functions
/// Cranelift's register allocator then takes pathologically long. Splitting the
/// registration work into bounded helpers keeps every generated function small
/// while preserving the registration order.
const STARTUP_REGISTER_BATCH: usize = 256;

fn define_startup_helper<M, F>(module: &mut M, name: &str, emit: F) -> Result<FuncId, CodegenError>
where
    M: Module,
    F: FnOnce(&mut M, &mut FunctionBuilder) -> Result<(), CodegenError>,
{
    let signature = make_signature(module, &[], None);
    let id = module
        .declare_function(name, Linkage::Local, &signature)
        .map_err(|e| module_error(&format!("cannot declare startup helper {name}"), e))?;
    let mut ctx = module.make_context();
    ctx.func.signature = signature;
    let mut builder_ctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        emit(module, &mut builder)?;
        builder.ins().return_(&[]);
        builder.seal_all_blocks();
        builder.finalize();
    }
    module
        .define_function(id, &mut ctx)
        .map_err(|e| module_error(&format!("cannot define startup helper {name}"), e))?;
    Ok(id)
}

/// Emits `register_function` calls for one bounded batch of entries.
fn emit_function_registration_batch<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    runtime: &Runtime,
    consts: &mut StaticData,
    entries: &[(&str, FuncId, usize)],
) -> Result<(), CodegenError> {
    let ptr_ty = module.target_config().pointer_type();
    for &(name, wrapper, arity) in entries {
        let reference = declare_ref(module, builder, wrapper);
        let wrapper_address = builder.ins().func_addr(ptr_ty, reference);
        let (name, name_len) =
            static_bytes_extern(module, consts, builder, ptr_ty, name.as_bytes())?;
        let arity = builder.ins().iconst(ptr_ty, arity as i64);
        call_void_extern(
            module,
            builder,
            runtime.register_function,
            &[name, name_len, wrapper_address, arity],
        );
    }
    Ok(())
}

/// Emits `register_module_initializer` calls for one bounded batch of entries.
fn emit_initializer_registration_batch<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    runtime: &Runtime,
    consts: &mut StaticData,
    entries: &[(&str, FuncId)],
) -> Result<(), CodegenError> {
    let ptr_ty = module.target_config().pointer_type();
    for &(name, symbol) in entries {
        let reference = declare_ref(module, builder, symbol);
        let entry = builder.ins().func_addr(ptr_ty, reference);
        let (name_ptr, name_len) =
            static_bytes_extern(module, consts, builder, ptr_ty, name.as_bytes())?;
        call_void_extern(
            module,
            builder,
            runtime.register_module_initializer,
            &[name_ptr, name_len, entry],
        );
    }
    Ok(())
}

fn emit_function_registrations<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    runtime: &Runtime,
    consts: &mut StaticData,
    entries: &[(&str, FuncId, usize)],
) -> Result<(), CodegenError> {
    if entries.len() <= STARTUP_REGISTER_BATCH {
        return emit_function_registration_batch(module, builder, runtime, consts, entries);
    }
    for (batch, chunk) in entries.chunks(STARTUP_REGISTER_BATCH).enumerate() {
        let name = format!("__hydro_register_functions_{batch}");
        let helper = define_startup_helper(module, &name, |module, helper_builder| {
            emit_function_registration_batch(module, helper_builder, runtime, consts, chunk)
        })?;
        let reference = declare_ref(module, builder, helper);
        builder.ins().call(reference, &[]);
    }
    Ok(())
}

fn emit_initializer_registrations<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    runtime: &Runtime,
    consts: &mut StaticData,
    entries: &[(&str, FuncId)],
) -> Result<(), CodegenError> {
    if entries.len() <= STARTUP_REGISTER_BATCH {
        return emit_initializer_registration_batch(module, builder, runtime, consts, entries);
    }
    for (batch, chunk) in entries.chunks(STARTUP_REGISTER_BATCH).enumerate() {
        let name = format!("__hydro_register_initializers_{batch}");
        let helper = define_startup_helper(module, &name, |module, helper_builder| {
            emit_initializer_registration_batch(module, helper_builder, runtime, consts, chunk)
        })?;
        let reference = declare_ref(module, builder, helper);
        builder.ins().call(reference, &[]);
    }
    Ok(())
}

fn build_hydro_main<M: Module>(
    module: &mut M,
    program: &Program,
    id: FuncId,
    symbols: &HashMap<FunctionId, FuncId>,
    wrappers: &HashMap<FunctionId, FuncId>,
    runtime: &Runtime,
    consts: &mut StaticData,
) -> Result<(), CodegenError> {
    let initializers = initializer_entries(program, symbols)?;
    let ptr_ty = module.target_config().pointer_type();
    let mut ctx = module.make_context();
    let signature = make_signature(module, &[], Some(types::I32));
    ctx.func.signature = signature;

    let mut builder_ctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);

        call_void_extern(module, &mut builder, runtime.runtime_init, &[]);

        let (ptr, len_value) = static_bytes_extern(
            module,
            consts,
            &mut builder,
            ptr_ty,
            program.source_name.as_bytes(),
        )?;
        call_void_extern(module, &mut builder, runtime.set_file, &[ptr, len_value]);

        // Register every function (except the module body) before the spawn
        // check: a spawned child resolves its target through this registry
        // and never runs the module body.
        let mut function_entries = Vec::with_capacity(program.functions.len());
        for (index, function) in program.functions.iter().enumerate() {
            // Closures have captures and cannot be resolved by name in a new
            // process; their wrapper expects capture parameters the registry
            // cannot supply.
            if index == program.main as usize
                || function.name == "<module>"
                || function.capture_count != 0
            {
                continue;
            }
            let wrapper = *wrappers.get(&(index as FunctionId)).ok_or_else(|| {
                CodegenError::new(format!("internal error: wrapper {index} was not declared"))
            })?;
            function_entries.push((function.name.as_str(), wrapper, function.params.len()));
        }
        emit_function_registrations(module, &mut builder, runtime, consts, &function_entries)?;

        // Publish every compiled module body keyed by its import name before
        // the startup loop (and before the spawn check, so a spawned child can
        // initialize a module a C extension asks for). The registered pointer
        // is the module body itself, not a capture wrapper: an initializer
        // takes no arguments and returns the tagged dummy value.
        emit_initializer_registrations(module, &mut builder, runtime, consts, &initializers)?;

        // `-1` means this is a normal start; anything else is the exit code
        // of a spawned child that already ran its single target function.
        let child = call_val_extern(module, &mut builder, runtime.spawn_child, &[]);
        let not_child = builder.ins().icmp_imm(IntCC::NotEqual, child, -1);
        let spawn_block = builder.create_block();
        let body_block = builder.create_block();
        builder
            .ins()
            .brif(not_child, spawn_block, &[], body_block, &[]);

        builder.switch_to_block(spawn_block);
        builder.ins().return_(&[child]);

        builder.switch_to_block(body_block);
        // Imported module bodies run once, in dependency order, before the
        // entry module. A spawned child skipped this block entirely, so it
        // never re-runs them. Each body goes through the same on-demand
        // registry the C API bridge uses, so a module initialized early by an
        // extension is skipped here and one registered above runs exactly
        // once.
        let init_error = builder.create_block();
        for &(name, _) in &initializers {
            let (name_ptr, name_len) =
                static_bytes_extern(module, consts, &mut builder, ptr_ty, name.as_bytes())?;
            call_void_extern(
                module,
                &mut builder,
                runtime.initialize_module,
                &[name_ptr, name_len],
            );
            // An exception raised while initializing an imported module must
            // stop the program before the next module body runs: a pending
            // exception would make that body skip the rest of its statements
            // and could even be cleared by a later runtime call.
            let init_pending = call_val_extern(module, &mut builder, runtime.exc_pending, &[]);
            let init_ok = builder.create_block();
            let init_has_error = builder.ins().icmp_imm(IntCC::NotEqual, init_pending, 0);
            builder
                .ins()
                .brif(init_has_error, init_error, &[], init_ok, &[]);
            builder.switch_to_block(init_ok);
        }
        let module_main = program.main;
        let body = *symbols.get(&module_main).ok_or_else(|| {
            CodegenError::new(format!(
                "module body function {module_main} was not declared"
            ))
        })?;
        let body_ref = declare_ref(module, &mut builder, body);
        builder.ins().call(body_ref, &[]);

        let pending = call_val_extern(module, &mut builder, runtime.exc_pending, &[]);
        let has_exception = builder.ins().icmp_imm(IntCC::NotEqual, pending, 0);
        let uncaught_block = builder.create_block();
        let ok_block = builder.create_block();
        builder
            .ins()
            .brif(has_exception, uncaught_block, &[], ok_block, &[]);

        builder.switch_to_block(init_error);
        builder.ins().jump(uncaught_block, &[]);

        builder.switch_to_block(uncaught_block);
        let code = call_val_extern(module, &mut builder, runtime.uncaught, &[]);
        let code = builder.ins().ireduce(types::I32, code);
        call_void_extern(module, &mut builder, runtime.runtime_shutdown, &[]);
        builder.ins().return_(&[code]);

        builder.switch_to_block(ok_block);
        call_void_extern(module, &mut builder, runtime.runtime_shutdown, &[]);
        let zero = builder.ins().iconst(types::I32, 0);
        builder.ins().return_(&[zero]);

        builder.seal_all_blocks();
        builder.finalize();
    }

    module
        .define_function(id, &mut ctx)
        .map_err(|e| module_error("cannot define hydro_main", e))?;
    Ok(())
}

fn build_c_main<M: Module>(
    module: &mut M,
    id: FuncId,
    hydro_main: FuncId,
) -> Result<(), CodegenError> {
    let ptr_ty = module.target_config().pointer_type();
    let mut ctx = module.make_context();
    let signature = make_signature(module, &[types::I32, ptr_ty], Some(types::I32));
    ctx.func.signature = signature;

    let mut builder_ctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);

        let result = call_val_extern(module, &mut builder, hydro_main, &[]);
        builder.ins().return_(&[result]);

        builder.seal_all_blocks();
        builder.finalize();
    }

    module
        .define_function(id, &mut ctx)
        .map_err(|e| module_error("cannot define main", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hydro_ir::{ClassAttr, ClassMethod, LocalInfo, MethodKind, Param, StmtKind, Type};

    /// A module body with one `bytes`-typed local `x` assigned `value`.
    fn program_assigning(value: Expr) -> Program {
        Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![LocalInfo {
                    name: "x".to_string(),
                    ty: Type::Bytes,
                }],
                body: vec![Stmt::new(StmtKind::Assign { target: 0, value }, 1)],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        }
    }

    /// A module body with no locals and an empty body.
    fn empty_module_body(name: &str) -> Function {
        Function {
            name: name.to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: Vec::new(),
            body: Vec::new(),
            is_async: false,
            is_generator: false,
        }
    }

    /// Entry module plus two imported module bodies, in dependency order.
    fn program_with_initializers() -> Program {
        Program {
            source_name: "test.py".to_string(),
            functions: vec![
                empty_module_body("<module>"),
                empty_module_body("numpy.exceptions.<module>"),
                empty_module_body("pkg.helper.<module>"),
            ],
            main: 0,
            initializers: vec![1, 2],
        }
    }

    #[test]
    fn module_initializer_names_strip_the_body_suffix() {
        let program = program_with_initializers();
        assert_eq!(
            module_initializer_name(&program.functions[1]),
            "numpy.exceptions"
        );
        // A name without the suffix is left alone (defensive; codegen only
        // emits prefixed bodies).
        let mut unprefixed = program.functions[1].clone();
        unprefixed.name = "plain".to_string();
        assert_eq!(module_initializer_name(&unprefixed), "plain");
        // The bare entry body never strips to an empty import name.
        let mut bare = program.functions[1].clone();
        bare.name = "<module>".to_string();
        assert_eq!(module_initializer_name(&bare), "<module>");
    }

    #[test]
    fn module_initializers_register_by_import_name_in_dependency_order() {
        let program = program_with_initializers();
        let symbols: HashMap<FunctionId, FuncId> =
            [(1, FuncId::from_u32(10)), (2, FuncId::from_u32(11))]
                .into_iter()
                .collect();
        let entries = initializer_entries(&program, &symbols).expect("initializers resolve");
        let names: Vec<&str> = entries.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, vec!["numpy.exceptions", "pkg.helper"]);
        assert_eq!(entries[0].1, FuncId::from_u32(10));
        assert_eq!(entries[1].1, FuncId::from_u32(11));
    }

    #[test]
    fn startup_registers_every_module_body_and_initializes_through_the_registry() {
        let program = program_with_initializers();
        let object =
            crate::compile_object(&program).expect("module initializers must lower to object code");
        assert_eq!(
            runtime_call_sites(&object, "hydro_register_module_initializer"),
            2,
            "each initializer must be registered once"
        );
        assert_eq!(
            runtime_call_sites(&object, "hydro_initialize_module"),
            2,
            "the startup loop must initialize each module through the registry"
        );
    }

    #[test]
    fn complex_literals_materialise_through_the_runtime_constructor() {
        let value = Expr::new(
            ExprKind::Const(Const::Complex {
                real: 1.5,
                imag: -2.0,
            }),
            Type::Complex,
            1,
        );
        let mut program = program_assigning(value);
        program.functions[0].locals[0].ty = Type::Complex;
        let object = crate::compile_object(&program).expect("complex literal must lower");
        assert!(runtime_call_sites(&object, "hydro_complex_new") > 0);
    }

    #[test]
    fn generated_functions_register_precise_roots() {
        let argument = Expr::new(ExprKind::Const(Const::Int(100)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::ModuleCall {
                module: "math".to_string(),
                function: "sqrt".to_string(),
                args: vec![argument],
                keywords: Vec::new(),
            },
            Type::Float,
            1,
        ));
        let object = crate::compile_object(&program).expect("module call must lower");
        // The function links its own activation; only the cold halves call the
        // runtime.
        assert!(runtime_call_sites(&object, "hydro_frame_stack") > 0);
        assert!(runtime_call_sites(&object, "hydro_frame_enter_slow") > 0);
        assert!(runtime_call_sites(&object, "hydro_frame_leave_slow") > 0);
        // The module-call argument buffer must be a registered GC scope.
        assert!(runtime_call_sites(&object, "hydro_gc_scope_push") > 0);
        assert!(runtime_call_sites(&object, "hydro_gc_scope_pop") > 0);
    }

    #[test]
    fn bytes_literal_emits_an_object_file() {
        let program = program_assigning(Expr::new(
            ExprKind::Const(Const::Bytes(vec![b'a', 0, b'\n', b'\\'])),
            Type::Bytes,
            1,
        ));
        let object = crate::compile_object(&program).expect("bytes literal must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn divmod_lowers_through_the_value_path_and_callable_uses_its_direct_entry() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let cases = [
            (Builtin::Divmod, vec![int(7), int(3)], Type::Tuple),
            (Builtin::Callable, vec![int(1)], Type::Bool),
        ];
        for (builtin, args, ret) in cases {
            let mut program = program_assigning(Expr::new(
                ExprKind::Call {
                    callee: Callee::Builtin(builtin),
                    args,
                },
                ret,
                1,
            ));
            program.functions[0].locals[0].ty = ret;
            let object = crate::compile_object(&program)
                .unwrap_or_else(|_| panic!("{}() must lower", builtin.name()));
            assert!(!object.is_empty());
            if builtin == Builtin::Callable {
                assert!(
                    runtime_call_sites(&object, "hydro_callable") > 0,
                    "callable() must use its direct runtime entry"
                );
                assert_eq!(
                    runtime_call_sites(&object, "hydro_builtin_function"),
                    0,
                    "callable() must not materialise a builtin function value"
                );
                assert_eq!(
                    runtime_call_sites(&object, "hydro_call"),
                    0,
                    "callable() must not dispatch through hydro_call"
                );
            }
        }
    }

    #[test]
    fn iter_callable_sentinel_lowers_through_the_value_path() {
        let callable = Expr::new(ExprKind::BuiltinRef(Builtin::Abs), Type::Function, 1);
        let sentinel = Expr::new(ExprKind::Const(Const::Bytes(Vec::new())), Type::Bytes, 1);
        let mut program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Iter),
                args: vec![callable, sentinel],
            },
            Type::Any,
            1,
        ));
        program.functions[0].locals[0].ty = Type::Any;
        let object = crate::compile_object(&program).expect("iter(callable, sentinel) must lower");
        // The two-argument form has no dedicated runtime entry point: the
        // builtin value is materialised and invoked with two operands.
        assert!(runtime_call_sites(&object, "hydro_builtin_function") > 0);
        assert!(runtime_call_sites(&object, "hydro_call") > 0);
    }

    #[test]
    fn bytes_builtin_calls_lower_to_the_runtime_builder() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let programs: [Vec<Expr>; 5] = [
            Vec::new(),
            vec![int(3)],
            vec![Expr::new(
                ExprKind::List(vec![int(65), int(66)]),
                Type::List,
                1,
            )],
            vec![text("x"), text("utf-8")],
            vec![text("x"), text("utf-8"), text("strict")],
        ];
        for args in programs {
            let program = program_assigning(Expr::new(
                ExprKind::Call {
                    callee: Callee::Builtin(Builtin::Bytes),
                    args,
                },
                Type::Bytes,
                1,
            ));
            let object =
                crate::compile_object(&program).expect("bytes() must lower to hydro_bytes_build");
            assert!(!object.is_empty());
        }
    }

    #[test]
    fn fstring_format_field_lowers_to_hydro_format_value() {
        let value = Expr::new(ExprKind::Const(Const::Int(42)), Type::Int, 1);
        let spec = Expr::new(ExprKind::Const(Const::Str("04d".to_string())), Type::Str, 1);
        let conversion = Expr::new(ExprKind::Const(Const::Int(0)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Format),
                args: vec![value, spec, conversion],
            },
            Type::Str,
            1,
        ));
        let object = crate::compile_object(&program).expect("format field must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn fstring_format_field_accepts_a_dynamic_spec() {
        let value = Expr::new(ExprKind::Const(Const::Int(42)), Type::Int, 1);
        // A runtime spec expression takes the ordinary `format` builtin path,
        // where the runtime evaluates the spec string.
        let spec = Expr::new(ExprKind::Const(Const::Str(">4".to_string())), Type::Str, 1);
        let dynamic_spec = Expr::new(
            ExprKind::Bin {
                op: BinOp::Add,
                lhs: Box::new(spec),
                rhs: Box::new(Expr::new(
                    ExprKind::Const(Const::Str("d".to_string())),
                    Type::Str,
                    1,
                )),
            },
            Type::Str,
            1,
        );
        let conversion = Expr::new(ExprKind::Const(Const::Int(0)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Format),
                args: vec![value, dynamic_spec, conversion],
            },
            Type::Str,
            1,
        ));
        let object = crate::compile_object(&program).expect("dynamic spec must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn bytes_builtin_rejects_too_many_arguments() {
        let arg = || Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Bytes),
                args: vec![arg(), arg(), arg(), arg()],
            },
            Type::Bytes,
            1,
        ));
        let error = crate::compile_object(&program).expect_err("four arguments must fail");
        assert!(
            error
                .message
                .contains("builtin bytes expects 0 to 3 arguments"),
            "{error}"
        );
    }

    #[test]
    fn builtin_ref_lowers_to_a_function_value() {
        let program = program_assigning(Expr::new(
            ExprKind::BuiltinRef(Builtin::Int),
            Type::Function,
            1,
        ));
        let object = crate::compile_object(&program)
            .expect("builtin reference must lower to hydro_builtin_function");
        assert!(
            runtime_call_sites(&object, "hydro_builtin_function") > 0,
            "a first-class builtin reference must still materialise its function value"
        );
    }

    #[test]
    fn method_call_with_keywords_lowers_to_hydro_method_kw() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let count = Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::MethodCall {
                object: Box::new(text("a-a")),
                method: "replace".to_string(),
                args: vec![text("a"), text("b")],
                star: None,
                keywords: vec![("count".to_string(), count)],
                double_star: None,
            },
            Type::Str,
            1,
        ));
        let object = crate::compile_object(&program).expect("keyword method call must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn method_call_without_keywords_still_lowers() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let program = program_assigning(Expr::new(
            ExprKind::MethodCall {
                object: Box::new(text("ab")),
                method: "upper".to_string(),
                args: Vec::new(),
                star: None,
                keywords: Vec::new(),
                double_star: None,
            },
            Type::Str,
            1,
        ));
        let object = crate::compile_object(&program).expect("plain method call must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn method_call_without_keywords_skips_getattr() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let program = program_assigning(Expr::new(
            ExprKind::MethodCall {
                object: Box::new(text("ab")),
                method: "upper".to_string(),
                args: Vec::new(),
                star: None,
                keywords: Vec::new(),
                double_star: None,
            },
            Type::Str,
            1,
        ));
        let object = crate::compile_object(&program).expect("plain method call must lower");
        assert_eq!(runtime_call_sites(&object, "hydro_getattr"), 0);
        assert!(runtime_call_sites(&object, "hydro_method") > 0);
    }

    #[test]
    fn getattr_attribute_read_does_not_use_plain_method_fast_path() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let program = program_assigning(Expr::new(
            ExprKind::GetAttr {
                object: Box::new(text("ab")),
                name: "upper".to_string(),
            },
            Type::Any,
            1,
        ));
        let object =
            crate::compile_object(&program).expect("attribute read must lower to hydro_getattr");
        assert!(runtime_call_sites(&object, "hydro_getattr_ic") > 0);
        assert_eq!(
            runtime_call_sites(&object, "hydro_plain_method_receiver_ic"),
            0
        );
    }

    #[test]
    fn indirect_call_of_getattr_uses_plain_method_fast_path() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let program = program_assigning(Expr::new(
            ExprKind::IndirectCall {
                callee: Box::new(Expr::new(
                    ExprKind::GetAttr {
                        object: Box::new(text("ab")),
                        name: "upper".to_string(),
                    },
                    Type::Function,
                    1,
                )),
                args: Vec::new(),
                star: None,
            },
            Type::Str,
            1,
        ));
        let object = crate::compile_object(&program)
            .expect("indirect call of an attribute must lower through the method fast path");
        assert!(runtime_call_sites(&object, "hydro_plain_method_receiver_ic") > 0);
        assert!(runtime_call_sites(&object, "hydro_method_ic") > 0);
    }

    #[test]
    fn awaited_calls_run_without_a_coroutine_object() {
        let awaited = |callee: Expr| {
            program_assigning(Expr::new(
                ExprKind::Await {
                    value: Box::new(Expr::new(
                        ExprKind::IndirectCall {
                            callee: Box::new(callee),
                            args: Vec::new(),
                            star: None,
                        },
                        Type::Any,
                        1,
                    )),
                },
                Type::Any,
                1,
            ))
        };
        let local = || Expr::new(ExprKind::Local(0), Type::Any, 1);
        let object = crate::compile_object(&awaited(local())).expect("awaited call must lower");
        assert!(runtime_call_sites(&object, "hydro_await_call") > 0);
        assert_eq!(runtime_call_sites(&object, "hydro_await"), 0);

        let method = Expr::new(
            ExprKind::GetAttr {
                object: Box::new(local()),
                name: "wait".to_string(),
            },
            Type::Any,
            1,
        );
        let object = crate::compile_object(&awaited(method)).expect("awaited method must lower");
        assert!(runtime_call_sites(&object, "hydro_await_method_ic") > 0);
    }

    #[test]
    fn starred_method_call_lowers_to_hydro_method_star() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let local = || Expr::new(ExprKind::Local(0), Type::Any, 1);
        let program = program_assigning(Expr::new(
            ExprKind::MethodCall {
                object: Box::new(local()),
                method: "add_row".to_string(),
                args: Vec::new(),
                star: Some(Box::new(Expr::new(
                    ExprKind::List(vec![text("a"), text("b")]),
                    Type::List,
                    1,
                ))),
                keywords: vec![("style".to_string(), text("bold"))],
                double_star: None,
            },
            Type::Any,
            1,
        ));
        let object = crate::compile_object(&program).expect("starred method call must lower");
        assert!(
            runtime_call_sites(&object, "hydro_method_star") > 0
                || runtime_call_sites(&object, "hydro_method_star_kw") > 0
        );
    }

    #[test]
    fn starred_indirect_call_lowers_to_hydro_call_star() {
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::IndirectCall {
                callee: Box::new(Expr::new(
                    ExprKind::BuiltinRef(Builtin::Abs),
                    Type::Function,
                    1,
                )),
                args: vec![int(1)],
                star: Some(Box::new(Expr::new(
                    ExprKind::List(vec![int(2), int(3)]),
                    Type::List,
                    1,
                ))),
            },
            Type::Any,
            1,
        ));
        let object = crate::compile_object(&program).expect("starred call must lower");
        assert!(runtime_call_sites(&object, "hydro_call_star") > 0);
    }

    #[test]
    fn repr_lowers_to_hydro_to_repr() {
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Repr),
                args: vec![int(7)],
            },
            Type::Str,
            1,
        ));
        let object = crate::compile_object(&program).expect("repr must lower");
        assert!(runtime_call_sites(&object, "hydro_to_repr") > 0);
    }

    #[test]
    fn dict_merge_and_all_lower_to_the_runtime() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let key = || Expr::new(ExprKind::Const(Const::Str("k".to_string())), Type::Str, 1);
        let empty = || Expr::new(ExprKind::Dict(Vec::new()), Type::Dict, 1);
        let merge = Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::DictMerge),
                args: vec![
                    Expr::new(ExprKind::Dict(vec![(key(), text("v"))]), Type::Dict, 1),
                    empty(),
                ],
            },
            Type::Dict,
            1,
        );
        let object =
            crate::compile_object(&program_assigning(merge)).expect("dict merge must lower");
        assert!(runtime_call_sites(&object, "hydro_dict_merge") > 0);

        let every = Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::All),
                args: vec![Expr::new(ExprKind::List(vec![text("x")]), Type::List, 1)],
            },
            Type::Bool,
            1,
        );
        let object = crate::compile_object(&program_assigning(every)).expect("all() must lower");
        assert!(runtime_call_sites(&object, "hydro_all") > 0);
    }

    #[test]
    fn class_definition_and_setattr_emit_an_object_file() {
        let method = Function {
            name: "C.get".to_string(),
            params: vec![Param {
                local: 0,
                name: "self".to_string(),
                ty: Type::Any,
                default: None,
                default_expr: None,
                declared: true,
                kind: ParamKind::Positional,
            }],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![LocalInfo {
                name: "self".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(0), Type::Any, 1))),
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![
                LocalInfo {
                    name: "C".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "c".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![
                Stmt::new(
                    StmtKind::ClassDef {
                        target: 0,
                        name: "C".to_string(),
                        bases: Vec::new(),
                        metaclass: None,
                        methods: vec![ClassMethod {
                            name: "get".to_string(),
                            function: 1,
                            kind: MethodKind::Normal,
                        }],
                        attributes: Vec::new(),
                    },
                    1,
                ),
                Stmt::new(
                    StmtKind::Assign {
                        target: 1,
                        value: Expr::new(
                            ExprKind::IndirectCall {
                                callee: Box::new(Expr::new(ExprKind::Local(0), Type::Any, 2)),
                                args: Vec::new(),
                                star: None,
                            },
                            Type::Any,
                            2,
                        ),
                    },
                    2,
                ),
                Stmt::new(
                    StmtKind::SetAttr {
                        object: Expr::new(ExprKind::Local(1), Type::Any, 3),
                        name: "x".to_string(),
                        value: Expr::new(ExprKind::Const(Const::Int(7)), Type::Int, 3),
                    },
                    3,
                ),
            ],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, method],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program)
            .expect("class definition and attribute store must lower");
        assert!(!object.is_empty());
    }

    /// The decorated-method shape the frontend emits: `@logged @classmethod
    /// def f(cls)` becomes the class attribute
    /// `logged(classmethod(function))`, evaluated when the class statement
    /// runs.
    #[test]
    fn decorated_classmethod_attribute_lowers_bottom_up() {
        let method = Function {
            name: "C.f".to_string(),
            params: vec![Param {
                local: 0,
                name: "cls".to_string(),
                ty: Type::Any,
                default: None,
                default_expr: None,
                declared: true,
                kind: ParamKind::Positional,
            }],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![LocalInfo {
                name: "cls".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(0), Type::Any, 1))),
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let decorator = Function {
            name: "logged".to_string(),
            params: vec![Param {
                local: 0,
                name: "fn".to_string(),
                ty: Type::Any,
                default: None,
                default_expr: None,
                declared: true,
                kind: ParamKind::Positional,
            }],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![LocalInfo {
                name: "fn".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(0), Type::Any, 1))),
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let bound = Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Classmethod),
                args: vec![Expr::new(ExprKind::FunctionRef(1), Type::Function, 2)],
            },
            Type::Any,
            2,
        );
        let decorated = Expr::new(
            ExprKind::IndirectCall {
                callee: Box::new(Expr::new(ExprKind::Local(0), Type::Any, 3)),
                args: vec![bound],
                star: None,
            },
            Type::Any,
            3,
        );
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![
                LocalInfo {
                    name: "logged".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "C".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![
                Stmt::new(
                    StmtKind::Assign {
                        target: 0,
                        value: Expr::new(ExprKind::FunctionRef(2), Type::Function, 1),
                    },
                    1,
                ),
                Stmt::new(
                    StmtKind::ClassDef {
                        target: 1,
                        name: "C".to_string(),
                        bases: Vec::new(),
                        metaclass: None,
                        methods: Vec::new(),
                        attributes: vec![ClassAttr {
                            name: "f".to_string(),
                            value: decorated,
                        }],
                    },
                    2,
                ),
            ],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, method, decorator],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("a decorated classmethod attribute must lower");
        assert!(runtime_call_sites(&object, "hydro_class_new") > 0);
        assert!(runtime_call_sites(&object, "hydro_call") > 0);
        assert!(runtime_call_sites(&object, "hydro_builtin_function") > 0);
    }

    /// `setattr` uses its direct runtime entry; `delattr` still reaches the
    /// `builtins` module dispatch and imports `hydro_module_call`.
    #[test]
    fn setattr_and_delattr_emit_a_builtins_module_call() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let int = || Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1);
        for function in ["setattr", "delattr"] {
            let args = if function == "setattr" {
                vec![
                    Expr::new(ExprKind::Local(0), Type::Any, 1),
                    text("value"),
                    int(),
                ]
            } else {
                vec![Expr::new(ExprKind::Local(0), Type::Any, 1), text("value")]
            };
            let program = Program {
                source_name: "test.py".to_string(),
                functions: vec![Function {
                    name: "<module>".to_string(),
                    params: Vec::new(),
                    capture_count: 0,
                    ret_ty: Type::None,
                    locals: vec![LocalInfo {
                        name: "obj".to_string(),
                        ty: Type::Any,
                    }],
                    body: vec![Stmt::new(
                        StmtKind::Expr(Expr::new(
                            ExprKind::ModuleCall {
                                module: "builtins".to_string(),
                                function: function.to_string(),
                                args,
                                keywords: Vec::new(),
                            },
                            Type::None,
                            1,
                        )),
                        1,
                    )],
                    is_async: false,
                    is_generator: false,
                }],
                main: 0,
                initializers: Vec::new(),
            };
            let object = crate::compile_object(&program)
                .unwrap_or_else(|_| panic!("{function}() must lower"));
            if function == "setattr" {
                assert!(
                    runtime_call_sites(&object, "hydro_builtin_setattr_bytes") > 0,
                    "setattr must use its direct runtime entry"
                );
                assert_eq!(
                    runtime_call_sites(&object, "hydro_module_call"),
                    0,
                    "setattr must not dispatch through hydro_module_call"
                );
            } else {
                assert!(
                    runtime_call_sites(&object, "hydro_module_call") > 0,
                    "{function} must dispatch through the builtins module"
                );
            }
        }
    }

    /// A class method that closes over an enclosing local is stored as a
    /// closure value in the class namespace (`Closure` + `ClassDef`).
    #[test]
    fn class_attribute_holding_a_closure_lowers() {
        let method = Function {
            name: "Inner.get".to_string(),
            params: vec![
                Param {
                    local: 0,
                    name: "base".to_string(),
                    ty: Type::Any,
                    default: None,
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
                Param {
                    local: 1,
                    name: "self".to_string(),
                    ty: Type::Any,
                    default: None,
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
            ],
            capture_count: 1,
            ret_ty: Type::Any,
            locals: vec![
                LocalInfo {
                    name: "base".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "self".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(0), Type::Any, 1))),
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![
                LocalInfo {
                    name: "base".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "$method".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "Inner".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![
                Stmt::new(
                    StmtKind::Assign {
                        target: 0,
                        value: Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1),
                    },
                    1,
                ),
                Stmt::new(
                    StmtKind::Closure {
                        target: 1,
                        function: 1,
                        captures: vec![0],
                    },
                    2,
                ),
                Stmt::new(
                    StmtKind::ClassDef {
                        target: 2,
                        name: "Inner".to_string(),
                        bases: Vec::new(),
                        metaclass: None,
                        methods: Vec::new(),
                        attributes: vec![ClassAttr {
                            name: "get".to_string(),
                            value: Expr::new(ExprKind::Local(1), Type::Any, 3),
                        }],
                    },
                    3,
                ),
            ],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, method],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("a closure-valued class method must lower");
        assert!(runtime_call_sites(&object, "hydro_closure_new") > 0);
        assert!(runtime_call_sites(&object, "hydro_function_set_module") > 0);
        assert!(runtime_call_sites(&object, "hydro_class_new") > 0);
    }

    #[test]
    fn function_docstrings_attach_through_the_runtime() {
        let documented = Function {
            name: "f".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: Vec::new(),
            body: vec![Stmt::new(
                StmtKind::Expr(Expr::new(
                    ExprKind::Const(Const::Str("source doc".to_string())),
                    Type::Str,
                    1,
                )),
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "f".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(ExprKind::FunctionRef(1), Type::Function, 2),
                },
                2,
            )],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, documented],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("a documented function must lower");
        assert!(runtime_call_sites(&object, "hydro_function_set_doc") > 0);
        // The defining module is stamped on every created value, which is what
        // lets a nested (never module-bound) function answer `__globals__`.
        assert!(runtime_call_sites(&object, "hydro_function_set_module") > 0);
    }

    #[test]
    fn exception_class_base_lowers_through_the_cached_class_abi() {
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![
                LocalInfo {
                    name: "E".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "e".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![
                Stmt::new(
                    StmtKind::ClassDef {
                        target: 0,
                        name: "E".to_string(),
                        bases: vec![Expr::new(
                            ExprKind::ExceptionClass(ExcKind::Exception),
                            Type::Any,
                            1,
                        )],
                        metaclass: None,
                        methods: Vec::new(),
                        attributes: Vec::new(),
                    },
                    1,
                ),
                Stmt::new(
                    StmtKind::Assign {
                        target: 1,
                        value: Expr::new(
                            ExprKind::IndirectCall {
                                callee: Box::new(Expr::new(ExprKind::Local(0), Type::Any, 2)),
                                args: Vec::new(),
                                star: None,
                            },
                            Type::Any,
                            2,
                        ),
                    },
                    2,
                ),
            ],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program)
            .expect("a built-in exception base must lower as a class value");
        assert!(runtime_call_sites(&object, "hydro_exception_class") > 0);
        assert!(runtime_call_sites(&object, "hydro_class_new") > 0);
    }

    #[test]
    fn closure_definition_and_indirect_call_emit_an_object_file() {
        let add = |lhs: u32, rhs: u32| {
            Expr::new(
                ExprKind::Bin {
                    op: BinOp::Add,
                    lhs: Box::new(Expr::new(ExprKind::Local(lhs), Type::Any, 4)),
                    rhs: Box::new(Expr::new(ExprKind::Local(rhs), Type::Any, 4)),
                },
                Type::Any,
                4,
            )
        };
        let inner = Function {
            name: "make.add".to_string(),
            params: vec![
                Param {
                    local: 0,
                    name: "x".to_string(),
                    ty: Type::Any,
                    default: None,
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
                Param {
                    local: 1,
                    name: "y".to_string(),
                    ty: Type::Any,
                    default: None,
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
            ],
            capture_count: 1,
            ret_ty: Type::Any,
            locals: vec![
                LocalInfo {
                    name: "x".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "y".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![Stmt::new(StmtKind::Return(Some(add(0, 1))), 4)],
            is_async: false,
            is_generator: false,
        };
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![
                LocalInfo {
                    name: "x".to_string(),
                    ty: Type::Int,
                },
                LocalInfo {
                    name: "f".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![
                Stmt::new(
                    StmtKind::Assign {
                        target: 0,
                        value: Expr::new(ExprKind::Const(Const::Int(2)), Type::Int, 1),
                    },
                    1,
                ),
                Stmt::new(
                    StmtKind::Closure {
                        target: 1,
                        function: 1,
                        captures: vec![0],
                    },
                    2,
                ),
                Stmt::new(
                    StmtKind::Expr(Expr::new(
                        ExprKind::IndirectCall {
                            callee: Box::new(Expr::new(ExprKind::Local(1), Type::Any, 3)),
                            args: vec![Expr::new(ExprKind::Const(Const::Int(3)), Type::Int, 3)],
                            star: None,
                        },
                        Type::Any,
                        3,
                    )),
                    3,
                ),
            ],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, inner],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("closure definition must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn direct_call_to_async_function_creates_a_coroutine() {
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "c".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(
                        ExprKind::Call {
                            callee: Callee::Function(1),
                            args: vec![Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1)],
                        },
                        Type::Any,
                        1,
                    ),
                },
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        // The body would be a `return` if the call executed it directly; the
        // call must only build the coroutine object.
        let coroutine = Function {
            name: "work".to_string(),
            params: vec![Param {
                local: 0,
                name: "n".to_string(),
                ty: Type::Int,
                default: None,
                default_expr: None,
                declared: true,
                kind: ParamKind::Positional,
            }],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![LocalInfo {
                name: "n".to_string(),
                ty: Type::Int,
            }],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(0), Type::Int, 2))),
                2,
            )],
            is_async: true,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, coroutine],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("direct call to an async function must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn direct_call_fills_omitted_literal_defaults() {
        // `def f(a, b=2, c=3)` called as `f(1)`: both omitted trailing
        // parameters are materialised from their literal defaults, in order,
        // so the callee still receives one value per parameter slot.
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let param = |local: LocalId, name: &str, default: Option<Const>| Param {
            local,
            name: name.to_string(),
            ty: Type::Int,
            default,
            default_expr: None,
            declared: true,
            kind: ParamKind::Positional,
        };
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "r".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(
                        ExprKind::Call {
                            callee: Callee::Function(1),
                            args: vec![int(1)],
                        },
                        Type::Any,
                        1,
                    ),
                },
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let callee = Function {
            name: "f".to_string(),
            params: vec![
                param(0, "a", None),
                param(1, "b", Some(Const::Int(2))),
                param(2, "c", Some(Const::Int(3))),
            ],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![
                LocalInfo {
                    name: "a".to_string(),
                    ty: Type::Int,
                },
                LocalInfo {
                    name: "b".to_string(),
                    ty: Type::Int,
                },
                LocalInfo {
                    name: "c".to_string(),
                    ty: Type::Int,
                },
            ],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(2), Type::Int, 2))),
                2,
            )],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, callee],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program)
            .expect("a direct call must fill omitted literal defaults");
        assert!(!object.is_empty());
    }

    #[test]
    fn direct_call_fills_omitted_expression_default() {
        // `def f(a, b=2 + 3)` called as `f(1)`: a non-literal default is
        // lowered in the caller's scope to produce the missing operand.
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "r".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(
                        ExprKind::Call {
                            callee: Callee::Function(1),
                            args: vec![int(1)],
                        },
                        Type::Any,
                        1,
                    ),
                },
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let callee = Function {
            name: "f".to_string(),
            params: vec![
                Param {
                    local: 0,
                    name: "a".to_string(),
                    ty: Type::Int,
                    default: None,
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
                Param {
                    local: 1,
                    name: "b".to_string(),
                    ty: Type::Int,
                    default: None,
                    default_expr: Some(Box::new(Expr::new(
                        ExprKind::Bin {
                            op: BinOp::Add,
                            lhs: Box::new(int(2)),
                            rhs: Box::new(int(3)),
                        },
                        Type::Int,
                        1,
                    ))),
                    declared: true,
                    kind: ParamKind::Positional,
                },
            ],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![
                LocalInfo {
                    name: "a".to_string(),
                    ty: Type::Int,
                },
                LocalInfo {
                    name: "b".to_string(),
                    ty: Type::Int,
                },
            ],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(1), Type::Int, 2))),
                2,
            )],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, callee],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program)
            .expect("a direct call must lower omitted expression defaults");
        assert!(!object.is_empty());
    }

    #[test]
    fn generator_direct_call_fills_omitted_default() {
        // The deferred path hands the runtime a full argv: `g(1)` for
        // `def g(a, b=5)` must pass the default as well.
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "g".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(
                        ExprKind::Call {
                            callee: Callee::Function(1),
                            args: vec![int(1)],
                        },
                        Type::Any,
                        1,
                    ),
                },
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let generator = Function {
            name: "g".to_string(),
            params: vec![
                Param {
                    local: 0,
                    name: "a".to_string(),
                    ty: Type::Int,
                    default: None,
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
                Param {
                    local: 1,
                    name: "b".to_string(),
                    ty: Type::Int,
                    default: Some(Const::Int(5)),
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
            ],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![
                LocalInfo {
                    name: "a".to_string(),
                    ty: Type::Int,
                },
                LocalInfo {
                    name: "b".to_string(),
                    ty: Type::Int,
                },
            ],
            body: vec![Stmt::new(
                StmtKind::Yield {
                    value: Some(Expr::new(ExprKind::Local(1), Type::Int, 2)),
                },
                2,
            )],
            is_async: false,
            is_generator: true,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, generator],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program)
            .expect("a generator direct call must fill the omitted default");
        assert!(!object.is_empty());
    }

    #[test]
    fn direct_call_rejects_a_missing_required_argument() {
        // `def f(a, b)` called as `f(1)`: an omitted parameter without a
        // default must stay an arity error instead of reaching the callee.
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "r".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(
                        ExprKind::Call {
                            callee: Callee::Function(1),
                            args: vec![int(1)],
                        },
                        Type::Any,
                        1,
                    ),
                },
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let callee = Function {
            name: "f".to_string(),
            params: vec![
                Param {
                    local: 0,
                    name: "a".to_string(),
                    ty: Type::Int,
                    default: None,
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
                Param {
                    local: 1,
                    name: "b".to_string(),
                    ty: Type::Int,
                    default: None,
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
            ],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![
                LocalInfo {
                    name: "a".to_string(),
                    ty: Type::Int,
                },
                LocalInfo {
                    name: "b".to_string(),
                    ty: Type::Int,
                },
            ],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(1), Type::Int, 2))),
                2,
            )],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, callee],
            main: 0,
            initializers: Vec::new(),
        };
        let error = crate::compile_object(&program)
            .expect_err("a missing required argument must be rejected");
        let message = &error.message;
        assert!(
            message.contains("expects 2 arguments, got 1"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains("has no default"),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn await_and_yield_lower_to_the_runtime_abi() {
        let generator = Function {
            name: "count".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::Any,
            locals: Vec::new(),
            body: vec![
                Stmt::new(
                    StmtKind::Yield {
                        value: Some(Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1)),
                    },
                    1,
                ),
                Stmt::new(StmtKind::Yield { value: None }, 2),
            ],
            is_async: false,
            is_generator: true,
        };
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![
                LocalInfo {
                    name: "c".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "g".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![
                Stmt::new(
                    StmtKind::Assign {
                        target: 0,
                        value: Expr::new(
                            ExprKind::Call {
                                callee: Callee::Function(1),
                                args: vec![Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1)],
                            },
                            Type::Any,
                            1,
                        ),
                    },
                    1,
                ),
                Stmt::new(
                    StmtKind::Assign {
                        target: 1,
                        value: Expr::new(
                            ExprKind::Call {
                                callee: Callee::Function(2),
                                args: Vec::new(),
                            },
                            Type::Any,
                            2,
                        ),
                    },
                    2,
                ),
            ],
            is_async: false,
            is_generator: false,
        };
        let async_body = Function {
            name: "run".to_string(),
            params: vec![Param {
                local: 0,
                name: "c".to_string(),
                ty: Type::Any,
                default: None,
                default_expr: None,
                declared: true,
                kind: ParamKind::Positional,
            }],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![LocalInfo {
                name: "c".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(
                    ExprKind::Await {
                        value: Box::new(Expr::new(ExprKind::Local(0), Type::Any, 3)),
                    },
                    Type::Any,
                    3,
                ))),
                3,
            )],
            is_async: true,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, async_body, generator],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("await/yield must lower");
        assert!(!object.is_empty());
    }

    /// A module body containing `body` and no locals.
    fn program_with_body(body: Vec<Stmt>) -> Program {
        Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: Vec::new(),
                body,
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        }
    }

    #[test]
    fn dynamic_function_signatures_emit_wrapper_binding() {
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![
                LocalInfo {
                    name: "f".to_string(),
                    ty: Type::Function,
                },
                LocalInfo {
                    name: "x".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![
                Stmt::new(
                    StmtKind::Assign {
                        target: 0,
                        value: Expr::new(ExprKind::FunctionRef(1), Type::Function, 1),
                    },
                    1,
                ),
                Stmt::new(
                    StmtKind::Assign {
                        target: 1,
                        value: Expr::new(
                            ExprKind::IndirectCall {
                                callee: Box::new(Expr::new(ExprKind::Local(0), Type::Function, 1)),
                                args: vec![int(1), int(2)],
                                star: None,
                            },
                            Type::Any,
                            1,
                        ),
                    },
                    1,
                ),
            ],
            is_async: false,
            is_generator: false,
        };
        let varargs = Function {
            name: "f".to_string(),
            params: vec![Param {
                local: 0,
                name: "args".to_string(),
                ty: Type::List,
                default: None,
                default_expr: None,
                declared: true,
                kind: ParamKind::VarArg,
            }],
            capture_count: 0,
            ret_ty: Type::List,
            locals: vec![LocalInfo {
                name: "args".to_string(),
                ty: Type::List,
            }],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(0), Type::List, 1))),
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, varargs],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("dynamic signature must lower");
        assert!(!object.is_empty());
        assert!(program.functions[1].has_dynamic_signature());
        assert_eq!(program.functions[1].call_arity(), 0);
    }

    #[test]
    fn dynamic_wrapper_materializes_literal_defaults() {
        // `def f(a=1.5, *, key="k")`: the wrapper binds both defaults when the
        // function value is called without arguments.
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "f".to_string(),
                ty: Type::Function,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(ExprKind::FunctionRef(1), Type::Function, 1),
                },
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let defaults = Function {
            name: "f".to_string(),
            params: vec![
                Param {
                    local: 0,
                    name: "a".to_string(),
                    ty: Type::Any,
                    default: Some(Const::Float(1.5)),
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::Positional,
                },
                Param {
                    local: 1,
                    name: "key".to_string(),
                    ty: Type::Any,
                    default: Some(Const::Str("k".to_string())),
                    default_expr: None,
                    declared: true,
                    kind: ParamKind::KwOnly,
                },
            ],
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![
                LocalInfo {
                    name: "a".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "key".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![Stmt::new(StmtKind::Return(None), 1)],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, defaults],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("literal defaults must lower in the wrapper");
        assert!(!object.is_empty());
        assert_eq!(program.functions[1].call_arity(), 0);
    }

    #[test]
    fn deferred_calls_lower_to_the_runtime_helper() {
        let body = vec![Stmt::new(
            StmtKind::Expr(Expr::new(
                ExprKind::DeferredCall {
                    callee: None,
                    args: vec![Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1)],
                },
                Type::Any,
                1,
            )),
            1,
        )];
        let program = program_with_body(body);
        let object = crate::compile_object(&program).expect("deferred calls must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn deferred_call_without_operands_lowers() {
        let body = vec![Stmt::new(
            StmtKind::Expr(Expr::new(
                ExprKind::DeferredCall {
                    callee: None,
                    args: Vec::new(),
                },
                Type::Any,
                1,
            )),
            1,
        )];
        let program = program_with_body(body);
        let object = crate::compile_object(&program).expect("deferred calls must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn int_binop_fast_paths_emit_an_object_file() {
        let int = || Expr::new(ExprKind::Const(Const::Int(2)), Type::Int, 1);
        let binary = |op: BinOp, ty: Type| {
            Expr::new(
                ExprKind::Bin {
                    op,
                    lhs: Box::new(int()),
                    rhs: Box::new(int()),
                },
                ty,
                1,
            )
        };
        // Every specialised shape must lower: the three checked-arithmetic
        // paths (with their overflow slow block) and the six comparisons.
        let operations = [
            binary(BinOp::Add, Type::Int),
            binary(BinOp::Sub, Type::Int),
            binary(BinOp::Mul, Type::Int),
            binary(BinOp::Eq, Type::Bool),
            binary(BinOp::Ne, Type::Bool),
            binary(BinOp::Lt, Type::Bool),
            binary(BinOp::Le, Type::Bool),
            binary(BinOp::Gt, Type::Bool),
            binary(BinOp::Ge, Type::Bool),
        ];
        let body = operations
            .into_iter()
            .map(|expr| Stmt::new(StmtKind::Expr(expr), 1))
            .collect();
        let program = program_with_body(body);
        let object = crate::compile_object(&program).expect("int binops must lower");
        assert!(!object.is_empty());
    }

    /// Build a module body with a single statically-`int` local `x` and the
    /// given statements.
    fn program_with_int_local(body: Vec<Stmt>) -> Program {
        Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![LocalInfo {
                    name: "x".to_string(),
                    ty: Type::Int,
                }],
                body,
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        }
    }

    #[test]
    fn bigint_constant_lowers_through_hydro_bigint_from_str() {
        // A literal beyond the tagged-immediate range still lowers through a
        // runtime parse, which decides between a tagged int and a heap
        // `BigInt`.
        let literal = Expr::new(
            ExprKind::Const(Const::BigInt("-123456789012345678901234567890".to_string())),
            Type::BigInt,
            1,
        );
        let program = program_with_int_local(vec![Stmt::new(
            StmtKind::Assign {
                target: 0,
                value: literal,
            },
            1,
        )]);
        let object = crate::compile_object(&program).expect("a BigInt literal must lower");
        assert!(!object.is_empty());
        assert!(
            runtime_call_sites(&object, "hydro_bigint_from_str") > 0,
            "a BigInt literal must call hydro_bigint_from_str"
        );
    }

    #[test]
    fn int_arith_guards_heap_bigint_operands() {
        // `x = <big literal>; y = x + x` with `x` statically `int`: at runtime
        // `x` holds a heap `BigInt`, so the checked fast path must branch to
        // `hydro_binop` before untagging. The heap guard and the overflow check
        // share one slow block, hence exactly one call site.
        let literal = Expr::new(
            ExprKind::Const(Const::BigInt("123456789012345678901234567890".to_string())),
            Type::BigInt,
            1,
        );
        let sum = Expr::new(
            ExprKind::Bin {
                op: BinOp::Add,
                lhs: Box::new(Expr::new(ExprKind::Local(0), Type::Int, 2)),
                rhs: Box::new(Expr::new(ExprKind::Local(0), Type::Int, 2)),
            },
            Type::Int,
            2,
        );
        let program = program_with_int_local(vec![
            Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: literal,
                },
                1,
            ),
            Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: sum,
                },
                2,
            ),
        ]);
        let object = crate::compile_object(&program)
            .expect("int arithmetic over a possibly-heap operand must lower");
        assert_eq!(
            runtime_binop_call_sites(&object),
            1,
            "the heap guard and the overflow check must share one hydro_binop slow block"
        );
    }

    #[test]
    fn int_comparison_guards_heap_bigint_operands() {
        // A specialised comparison otherwise never calls `hydro_binop`; the
        // heap guard is the only source of that call site here.
        let comparison = Expr::new(
            ExprKind::Bin {
                op: BinOp::Eq,
                lhs: Box::new(Expr::new(ExprKind::Local(0), Type::Int, 2)),
                rhs: Box::new(Expr::new(ExprKind::Local(0), Type::Int, 2)),
            },
            Type::Bool,
            2,
        );
        let program = program_with_int_local(vec![Stmt::new(StmtKind::Expr(comparison), 2)]);
        let object = crate::compile_object(&program)
            .expect("an int comparison over possibly-heap operands must lower");
        assert!(
            runtime_binop_call_sites(&object) > 0,
            "the heap guard must route a promoted BigInt through hydro_binop"
        );
    }

    #[test]
    fn any_operand_add_still_lowers_through_the_runtime_binop() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![LocalInfo {
                    name: "x".to_string(),
                    ty: Type::Any,
                }],
                body: vec![
                    Stmt::new(
                        StmtKind::Assign {
                            target: 0,
                            value: int(1),
                        },
                        1,
                    ),
                    Stmt::new(
                        StmtKind::Expr(Expr::new(
                            ExprKind::Bin {
                                op: BinOp::Add,
                                lhs: Box::new(Expr::new(ExprKind::Local(0), Type::Any, 2)),
                                rhs: Box::new(int(2)),
                            },
                            Type::Any,
                            2,
                        )),
                        2,
                    ),
                ],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("Any operand must lower");
        assert!(!object.is_empty());
        // The dynamic operator stays in the object's symbol/relocation table.
        assert!(
            object
                .windows(b"hydro_binop".len())
                .any(|window| window == &b"hydro_binop"[..]),
            "the Any operand must call hydro_binop"
        );
    }

    #[test]
    fn int_aug_assign_and_range_loop_emit_an_object_file() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let local = |id| Expr::new(ExprKind::Local(id), Type::Int, 1);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![
                    LocalInfo {
                        name: "i".to_string(),
                        ty: Type::Int,
                    },
                    LocalInfo {
                        name: "total".to_string(),
                        ty: Type::Int,
                    },
                ],
                body: vec![
                    Stmt::new(
                        StmtKind::Assign {
                            target: 0,
                            value: int(0),
                        },
                        1,
                    ),
                    // `while i < 3: i += 1` exercises the int aug-assign path.
                    Stmt::new(
                        StmtKind::While {
                            cond: Expr::new(
                                ExprKind::Bin {
                                    op: BinOp::Lt,
                                    lhs: Box::new(local(0)),
                                    rhs: Box::new(int(3)),
                                },
                                Type::Bool,
                                2,
                            ),
                            body: vec![Stmt::new(
                                StmtKind::AugAssign {
                                    target: 0,
                                    op: BinOp::Add,
                                    value: int(1),
                                },
                                3,
                            )],
                            else_body: Vec::new(),
                        },
                        2,
                    ),
                    Stmt::new(
                        StmtKind::Assign {
                            target: 1,
                            value: int(0),
                        },
                        4,
                    ),
                    // `for i in range(0, 3, 1): total += i` exercises the
                    // typed range counter and the aug-assign path together.
                    Stmt::new(
                        StmtKind::ForRange {
                            var: 0,
                            start: int(0),
                            stop: int(3),
                            step: Some(int(1)),
                            body: vec![Stmt::new(
                                StmtKind::AugAssign {
                                    target: 1,
                                    op: BinOp::Add,
                                    value: local(0),
                                },
                                5,
                            )],
                            else_body: Vec::new(),
                        },
                        4,
                    ),
                ],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("int aug-assign and range loop must lower");
        assert!(!object.is_empty());
    }

    /// Number of relocation entries in an object file that target the import
    /// named `symbol`, i.e. the number of emitted calls to it.
    fn runtime_call_sites(object: &[u8], symbol: &str) -> usize {
        use cranelift_object::object::read::{Object, ObjectSection, ObjectSymbol};
        use cranelift_object::object::RelocationTarget;

        let file = cranelift_object::object::read::File::parse(object)
            .expect("the AOT backend must emit a readable object file");
        let Some(target) = file
            .symbols()
            .find(|candidate| candidate.name().ok() == Some(symbol))
            .map(|candidate| candidate.index())
        else {
            return 0;
        };
        let mut sites = 0;
        for section in file.sections() {
            for (_, relocation) in section.relocations() {
                if relocation.target() == RelocationTarget::Symbol(target) {
                    sites += 1;
                }
            }
        }
        sites
    }

    /// Number of relocation entries in an object file that target the
    /// `hydro_binop` import, i.e. the number of emitted calls to the dynamic
    /// operator.
    fn runtime_binop_call_sites(object: &[u8]) -> usize {
        runtime_call_sites(object, "hydro_binop")
    }

    #[test]
    fn extension_call_and_attr_lower_to_the_runtime_imports() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let path = "hydro_capi_probe.abi3.so".to_string();
        let call = Expr::new(
            ExprKind::Call {
                callee: Callee::Extension {
                    path: path.clone(),
                    member: "add".to_string(),
                },
                args: vec![int(2), int(3)],
            },
            Type::Int,
            1,
        );
        let attr = Expr::new(
            ExprKind::ExtensionAttr {
                path: path.clone(),
                member: "tag".to_string(),
            },
            Type::Any,
            2,
        );
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![
                    LocalInfo {
                        name: "x".to_string(),
                        ty: Type::Int,
                    },
                    LocalInfo {
                        name: "tag".to_string(),
                        ty: Type::Any,
                    },
                ],
                body: vec![
                    Stmt::new(
                        StmtKind::Assign {
                            target: 0,
                            value: call,
                        },
                        1,
                    ),
                    Stmt::new(
                        StmtKind::Assign {
                            target: 1,
                            value: attr,
                        },
                        2,
                    ),
                ],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program)
            .expect("extension call and attribute must lower to object code");
        assert!(!object.is_empty());
        assert!(
            runtime_call_sites(&object, "hydro_extension_call") > 0,
            "the extension call must reference hydro_extension_call"
        );
        assert!(
            runtime_call_sites(&object, "hydro_extension_get") > 0,
            "the extension attribute must reference hydro_extension_get"
        );
    }

    #[test]
    fn module_ref_lowers_to_hydro_module_value() {
        let program = program_assigning(Expr::new(
            ExprKind::ModuleRef {
                module: "errno".to_string(),
            },
            Type::Any,
            1,
        ));
        let object =
            crate::compile_object(&program).expect("a module value must lower to object code");
        assert!(
            runtime_call_sites(&object, "hydro_module_value") > 0,
            "the module value must reference hydro_module_value"
        );
    }

    #[test]
    fn extension_module_ref_lowers_to_hydro_extension_module_value() {
        let program = program_assigning(Expr::new(
            ExprKind::ExtensionModuleRef {
                module: "mod_ext".to_string(),
                path: "/tmp/mod_ext.abi3.so".to_string(),
            },
            Type::Any,
            1,
        ));
        let object = crate::compile_object(&program)
            .expect("an extension module value must lower to object code");
        assert!(
            runtime_call_sites(&object, "hydro_extension_module_value") > 0,
            "the extension module value must reference hydro_extension_module_value"
        );
    }

    #[test]
    fn getattr_builtin_lowers_to_its_direct_entry() {
        let module = Expr::new(
            ExprKind::ModuleRef {
                module: "errno".to_string(),
            },
            Type::Any,
            1,
        );
        let name = Expr::new(
            ExprKind::Const(Const::Str("EDOM".to_string())),
            Type::Str,
            1,
        );
        let program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Getattr),
                args: vec![module, name],
            },
            Type::Any,
            1,
        ));
        let object =
            crate::compile_object(&program).expect("getattr must lower to its direct entry");
        assert!(
            runtime_call_sites(&object, "hydro_builtin_getattr_bytes") > 0,
            "getattr() must reference the direct runtime entry"
        );
        assert_eq!(
            runtime_call_sites(&object, "hydro_builtin_function"),
            0,
            "getattr() must not materialise a builtin function value"
        );
    }

    #[test]
    fn dynamic_getattr_name_calls_the_direct_entry() {
        let module = Expr::new(
            ExprKind::ModuleRef {
                module: "errno".to_string(),
            },
            Type::Any,
            1,
        );
        let name = Expr::new(ExprKind::Local(0), Type::Str, 1);
        let program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Getattr),
                args: vec![module, name],
            },
            Type::Any,
            1,
        ));
        let object = crate::compile_object(&program)
            .expect("getattr with a dynamic name must lower through the direct entry");
        assert!(
            runtime_call_sites(&object, "hydro_builtin_getattr") > 0,
            "a dynamic getattr must call its direct runtime entry"
        );
        assert_eq!(
            runtime_call_sites(&object, "hydro_call"),
            0,
            "a dynamic getattr must not dispatch through hydro_call"
        );
    }

    #[test]
    fn global_get_and_set_lower_to_the_runtime_imports() {
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![LocalInfo {
                    name: "x".to_string(),
                    ty: Type::Any,
                }],
                body: vec![
                    Stmt::new(
                        StmtKind::GlobalSet {
                            module: "__main__".to_string(),
                            name: "x".to_string(),
                            value: Expr::new(ExprKind::Const(Const::Int(1)), Type::Int, 1),
                        },
                        1,
                    ),
                    Stmt::new(
                        StmtKind::Assign {
                            target: 0,
                            value: Expr::new(
                                ExprKind::GlobalGet {
                                    module: "__main__".to_string(),
                                    name: "x".to_string(),
                                },
                                Type::Any,
                                2,
                            ),
                        },
                        2,
                    ),
                ],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program)
            .expect("module-global access must lower to object code");
        assert!(
            runtime_call_sites(&object, "hydro_global_set") > 0,
            "GlobalSet must reference hydro_global_set"
        );
        assert!(
            runtime_call_sites(&object, "hydro_global_get_cell") > 0,
            "GlobalGet must reference hydro_global_get_cell"
        );
    }

    #[test]
    fn int_range_loop_condition_avoids_the_runtime_binop() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        // `for i in range(0, 3, 1): pass` with the loop variable typed either
        // `int` (specialised condition and increment) or `Any` (fully dynamic).
        let range_program = |var_ty: Type| Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![LocalInfo {
                    name: "i".to_string(),
                    ty: var_ty,
                }],
                body: vec![Stmt::new(
                    StmtKind::ForRange {
                        var: 0,
                        start: int(0),
                        stop: int(3),
                        step: Some(int(1)),
                        body: Vec::new(),
                        else_body: Vec::new(),
                    },
                    1,
                )],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };

        let int_object =
            crate::compile_object(&range_program(Type::Int)).expect("int range loop must lower");
        let any_object =
            crate::compile_object(&range_program(Type::Any)).expect("Any range loop must lower");

        // The typed loop keeps `hydro_binop` only in cold slow blocks: the heap
        // guard on each specialised comparison/increment plus the counter
        // overflow promotion. The dynamic loop calls it on every condition and
        // increment, so it cannot emit fewer static call sites than the typed
        // loop, whose hot path still avoids all of them.
        let int_sites = runtime_binop_call_sites(&int_object);
        let any_sites = runtime_binop_call_sites(&any_object);
        assert!(any_sites > 0, "the Any range loop must call hydro_binop");
        assert!(
            int_sites <= any_sites,
            "the int loop fast path must not add runtime operator calls: \
             int={int_sites}, any={any_sites}"
        );
    }

    #[test]
    fn exception_hierarchy_and_chaining_lower_to_the_runtime_imports() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let pass = || Stmt::new(StmtKind::Pass, 2);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![LocalInfo {
                    name: "exc".to_string(),
                    ty: Type::Any,
                }],
                body: vec![
                    Stmt::new(
                        StmtKind::Assign {
                            target: 0,
                            value: Expr::new(ExprKind::Const(Const::None), Type::None, 1),
                        },
                        1,
                    ),
                    Stmt::new(
                        StmtKind::Try {
                            body: vec![Stmt::new(
                                StmtKind::Raise {
                                    exc: Some(ExcKind::ValueError),
                                    msg: Some(text("boom")),
                                    cause: Some(text("origin")),
                                },
                                2,
                            )],
                            handlers: vec![
                                Handler {
                                    exc: Some(ExcKind::Exception),
                                    exc_expr: None,
                                    binding: None,
                                    binding_cell: false,
                                    body: vec![pass()],
                                },
                                Handler {
                                    exc: Some(ExcKind::BaseException),
                                    exc_expr: None,
                                    binding: None,
                                    binding_cell: false,
                                    body: vec![pass()],
                                },
                            ],
                            else_body: Vec::new(),
                            finally_body: Vec::new(),
                        },
                        1,
                    ),
                    // `raise <value> from <cause>` exercises the value-based
                    // chaining ABI.
                    Stmt::new(
                        StmtKind::Raise {
                            exc: None,
                            msg: Some(Expr::new(ExprKind::Local(0), Type::Any, 3)),
                            cause: Some(text("chained")),
                        },
                        3,
                    ),
                ],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program)
            .expect("exception hierarchy handlers and chaining must lower");
        for symbol in [
            "hydro_exc_matches",
            "hydro_raise_from",
            "hydro_raise_value_from",
        ] {
            assert!(
                runtime_call_sites(&object, symbol) > 0,
                "the generated code must reference {symbol}"
            );
        }
    }

    #[test]
    fn dynamic_except_matchers_use_the_value_matcher() {
        // `except (ValueError, TypeError):` as an expression and
        // `except <runtime value>:`: the matcher is evaluated when the arm is
        // reached and matched with the runtime value matcher, so the generated
        // code calls `hydro_exc_matches_value` instead of the tag matcher.
        let matcher = Expr::new(ExprKind::ExceptionClass(ExcKind::ValueError), Type::Any, 2);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: Vec::new(),
                body: vec![Stmt::new(
                    StmtKind::Try {
                        body: vec![Stmt::new(
                            StmtKind::Raise {
                                exc: Some(ExcKind::ValueError),
                                msg: None,
                                cause: None,
                            },
                            1,
                        )],
                        handlers: vec![Handler {
                            exc: None,
                            exc_expr: Some(matcher),
                            binding: None,
                            binding_cell: false,
                            body: vec![Stmt::new(StmtKind::Pass, 2)],
                        }],
                        else_body: Vec::new(),
                        finally_body: Vec::new(),
                    },
                    1,
                )],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("a dynamic handler must lower");
        assert_eq!(
            runtime_call_sites(&object, "hydro_exc_matches"),
            0,
            "a dynamic matcher must not fall back to the static tag table"
        );
        assert!(
            runtime_call_sites(&object, "hydro_exc_matches_value") > 0,
            "the matcher must dispatch the runtime value matcher"
        );
        for symbol in ["hydro_exc_value", "hydro_exc_clear", "hydro_raise_value"] {
            assert!(
                runtime_call_sites(&object, symbol) > 0,
                "the matcher must park and restore the pending exception ({symbol})"
            );
        }

        // The pandas shape: static arms followed by a call matcher
        // (`except tuple(types):`) whose arm body contains a nested `try`.
        let call_matcher = Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Tuple),
                args: Vec::new(),
            },
            Type::Any,
            3,
        );
        let nested = Stmt::new(
            StmtKind::Try {
                body: vec![Stmt::new(StmtKind::Pass, 4)],
                handlers: vec![Handler {
                    exc: Some(ExcKind::TypeError),
                    exc_expr: None,
                    binding: None,
                    binding_cell: false,
                    body: vec![Stmt::new(StmtKind::Pass, 5)],
                }],
                else_body: Vec::new(),
                finally_body: Vec::new(),
            },
            4,
        );
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: Vec::new(),
                body: vec![Stmt::new(
                    StmtKind::Try {
                        body: vec![Stmt::new(
                            StmtKind::Raise {
                                exc: Some(ExcKind::ValueError),
                                msg: None,
                                cause: None,
                            },
                            1,
                        )],
                        handlers: vec![
                            Handler {
                                exc: Some(ExcKind::ValueError),
                                exc_expr: None,
                                binding: None,
                                binding_cell: false,
                                body: vec![Stmt::new(StmtKind::Pass, 2)],
                            },
                            Handler {
                                exc: Some(ExcKind::TypeError),
                                exc_expr: None,
                                binding: None,
                                binding_cell: false,
                                body: vec![Stmt::new(StmtKind::Pass, 2)],
                            },
                            Handler {
                                exc: None,
                                exc_expr: Some(call_matcher),
                                binding: None,
                                binding_cell: false,
                                body: vec![nested],
                            },
                        ],
                        else_body: Vec::new(),
                        finally_body: Vec::new(),
                    },
                    1,
                )],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("static and dynamic arms must lower together");
        assert!(
            runtime_call_sites(&object, "hydro_exc_matches") > 0,
            "the static arms keep the tag matcher"
        );
        assert!(
            runtime_call_sites(&object, "hydro_exc_matches_value") > 0,
            "the call matcher dispatches the value matcher"
        );
    }

    #[test]
    fn assert_lowers_to_a_conditional_assertion_error_raise() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: Vec::new(),
                body: vec![
                    // `assert False, "boom"`: the message belongs to the
                    // failure branch only.
                    Stmt::new(
                        StmtKind::Assert {
                            test: Expr::new(ExprKind::Const(Const::Bool(false)), Type::Bool, 1),
                            msg: Some(text("boom")),
                        },
                        1,
                    ),
                    // `assert True`: a message-less assert still lowers.
                    Stmt::new(
                        StmtKind::Assert {
                            test: Expr::new(ExprKind::Const(Const::Bool(true)), Type::Bool, 2),
                            msg: None,
                        },
                        2,
                    ),
                ],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("assert statements must lower");
        assert!(
            runtime_call_sites(&object, "hydro_raise") > 0,
            "assert must raise through the runtime"
        );
        assert!(
            runtime_call_sites(&object, "hydro_truthy") > 0,
            "assert must test the condition dynamically"
        );
        assert!(
            runtime_call_sites(&object, "hydro_const_str") > 0,
            "the message must be materialised"
        );
    }

    #[test]
    fn nested_boolean_chains_test_each_operand_once() {
        // A nested `BoolOp` hands its short-circuit exits to the parent chain
        // instead of producing a value the parent tests again, so every
        // evaluated operand is tested at most once and the chain yields that
        // operand object. The expected counters are the ones CPython 3.14's
        // `Lib/test/test_compile.py` `TestBooleanExpression` asserts.
        let program = hydro_frontend::check_source(
            "\
class Flag:
    def __init__(self, value):
        self.value = value
        self.tests = 0

    def __bool__(self):
        self.tests += 1
        return self.value

# `(a or b) and (c or d)` returns the deciding operand.
a = Flag(True)
b = Flag(True)
c = Flag(True)
d = Flag(True)
r = (a or b) and (c or d)
assert r is c
assert a.tests == 1 and b.tests == 0 and c.tests == 1 and d.tests == 0

# `a and b or c or d`: a truthy `a` evaluates and tests `b`, which decides.
a = Flag(True)
b = Flag(True)
c = Flag(True)
d = Flag(True)
r = a and b or c or d
assert r is b
assert a.tests == 1 and b.tests == 1 and c.tests == 0 and d.tests == 0

# A falsy `a` short-circuits the inner `and` and evaluates `c` once.
a = Flag(False)
b = Flag(True)
c = Flag(True)
d = Flag(True)
r = a and b or c or d
assert r is c
assert a.tests == 1 and b.tests == 0 and c.tests == 1 and d.tests == 0

# `a or b and c or d or e`: `a` and `b` are tested, the falsy `b` decides
# the `and` without evaluating `c`, and `d` decides the chain.
a = Flag(False)
b = Flag(False)
c = Flag(True)
d = Flag(True)
e = Flag(False)
r = a or b and c or d or e
assert r is d
assert a.tests == 1 and b.tests == 1 and c.tests == 0 and d.tests == 1 and e.tests == 0

# Same-operator chains still test each operand at most once.
a = Flag(True)
b = Flag(False)
c = Flag(True)
r = a and b and c
assert r is b
assert a.tests == 1 and b.tests == 1 and c.tests == 0

a = Flag(False)
b = Flag(True)
c = Flag(False)
r = a or b or c
assert r is b
assert a.tests == 1 and b.tests == 1 and c.tests == 0

# Plain constants keep evaluating to the operand, not a bool.
assert (0 and 1) == 0
assert (0 or 1) == 1
assert (1 and 2) == 2
",
            "boolop_test.py",
        )
        .expect("frontend");
        assert_eq!(
            crate::run_jit(&program).expect("jit"),
            0,
            "a nested boolean chain re-tested an operand or returned a bool"
        );
    }

    #[test]
    fn module_level_builtin_shadowing_falls_back_to_builtins() {
        // `ConnectionError = ConnectionError` re-exports the builtin: the
        // module namespace has no entry yet, so CPython's `LOAD_NAME` falls
        // through to the builtins namespace. Once bound, a module function
        // reads the module value (`len = 5` shadows the builtin for it).
        let program = hydro_frontend::check_source(
            "\
ConnectionError = ConnectionError
BrokenPipeError = BrokenPipeError
len = 5

def read_len():
    return len

assert issubclass(ConnectionError, OSError)
assert issubclass(BrokenPipeError, OSError)
assert len == 5
assert read_len() == 5
",
            "shadowing_test.py",
        )
        .expect("frontend");
        assert_eq!(
            crate::run_jit(&program).expect("jit"),
            0,
            "a module binding did not shadow-and-fall-back like LOAD_NAME"
        );
    }

    #[test]
    fn conditional_expression_with_identity_test_lowers_to_an_object_file() {
        let none = || Expr::new(ExprKind::Const(Const::None), Type::None, 1);
        let test = Expr::new(
            ExprKind::Bin {
                op: BinOp::Is,
                lhs: Box::new(Expr::new(ExprKind::Local(0), Type::Any, 1)),
                rhs: Box::new(none()),
            },
            Type::Bool,
            1,
        );
        let value = Expr::new(
            ExprKind::IfExp {
                test: Box::new(test),
                then: Box::new(Expr::new(ExprKind::Const(Const::Int(7)), Type::Int, 1)),
                orelse: Box::new(none()),
            },
            Type::Any,
            1,
        );
        let object = crate::compile_object(&program_assigning(value))
            .expect("ternary and identity must lower");
        assert!(!object.is_empty());
        assert!(
            runtime_call_sites(&object, "hydro_binop") > 0,
            "identity must go through the runtime operator"
        );
    }

    #[test]
    fn direct_new_builtin_calls_lower_to_an_object_file() {
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let int_type = || Expr::new(ExprKind::BuiltinRef(Builtin::Int), Type::Function, 1);
        let none = || Expr::new(ExprKind::Const(Const::None), Type::None, 1);
        let cases: Vec<(Builtin, Vec<Expr>)> = vec![
            // The frontend appends the trailing key slot.
            (Builtin::Max, vec![int(1), none()]),
            (Builtin::Min, vec![int(1), none()]),
            // The frontend appends the key and reverse slots.
            (Builtin::Sorted, vec![int(1), none(), none()]),
            (Builtin::All, vec![int(1)]),
            (Builtin::Ascii, vec![text("x")]),
            (Builtin::Round, vec![int(1)]),
            (Builtin::Format, vec![int(1), text("d")]),
            (Builtin::Isinstance, vec![int(1), int_type()]),
        ];
        for (builtin, args) in cases {
            let program = program_assigning(Expr::new(
                ExprKind::Call {
                    callee: Callee::Builtin(builtin),
                    args,
                },
                Type::Any,
                1,
            ));
            let object = crate::compile_object(&program)
                .unwrap_or_else(|error| panic!("{builtin:?} must lower: {error}"));
            assert!(!object.is_empty(), "{builtin:?}");
        }
    }

    #[test]
    fn dataclass_style_init_lowers_to_an_object_file() {
        // `class Bench:` with a synthesized `__init__(self, key)`.
        let self_local = || Expr::new(ExprKind::Local(0), Type::Any, 1);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![
                Function {
                    name: "<module>".to_string(),
                    params: Vec::new(),
                    capture_count: 0,
                    ret_ty: Type::None,
                    locals: vec![LocalInfo {
                        name: "Bench".to_string(),
                        ty: Type::Any,
                    }],
                    body: vec![Stmt::new(
                        StmtKind::ClassDef {
                            target: 0,
                            name: "Bench".to_string(),
                            bases: Vec::new(),
                            metaclass: None,
                            methods: vec![ClassMethod {
                                name: "__init__".to_string(),
                                function: 1,
                                kind: MethodKind::Normal,
                            }],
                            attributes: Vec::new(),
                        },
                        1,
                    )],
                    is_async: false,
                    is_generator: false,
                },
                Function {
                    name: "Bench.__init__".to_string(),
                    params: vec![
                        Param {
                            local: 0,
                            name: "self".to_string(),
                            ty: Type::Any,
                            default: None,
                            default_expr: None,
                            declared: true,
                            kind: ParamKind::Positional,
                        },
                        Param {
                            local: 1,
                            name: "key".to_string(),
                            ty: Type::Str,
                            default: None,
                            default_expr: None,
                            declared: true,
                            kind: ParamKind::Positional,
                        },
                    ],
                    capture_count: 0,
                    ret_ty: Type::None,
                    locals: vec![
                        LocalInfo {
                            name: "self".to_string(),
                            ty: Type::Any,
                        },
                        LocalInfo {
                            name: "key".to_string(),
                            ty: Type::Str,
                        },
                    ],
                    body: vec![
                        Stmt::new(
                            StmtKind::SetAttr {
                                object: self_local(),
                                name: "key".to_string(),
                                value: Expr::new(ExprKind::Local(1), Type::Str, 1),
                            },
                            1,
                        ),
                        Stmt::new(StmtKind::Return(None), 1),
                    ],
                    is_async: false,
                    is_generator: false,
                },
            ],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("dataclass __init__ must lower");
        assert!(!object.is_empty());
        assert!(
            runtime_call_sites(&object, "hydro_setattr_ic") > 0,
            "the synthesized __init__ must store its fields"
        );
    }

    #[test]
    fn nested_and_attribute_unpack_targets_lower() {
        fn local(id: u32) -> Expr {
            Expr::new(ExprKind::Local(id), Type::Any, 1)
        }
        let names = ["obj", "items", "a", "b", "t"];
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: names
                    .iter()
                    .map(|name| LocalInfo {
                        name: (*name).to_string(),
                        ty: Type::Any,
                    })
                    .collect(),
                body: vec![Stmt::new(
                    StmtKind::Unpack {
                        targets: vec![
                            UnpackTarget::Attr {
                                object: local(0),
                                name: "x".to_string(),
                            },
                            UnpackTarget::Subscript {
                                object: local(1),
                                index: Expr::new(ExprKind::Const(Const::Int(0)), Type::Int, 1),
                            },
                            UnpackTarget::Nested(vec![
                                UnpackTarget::Name(2),
                                UnpackTarget::Name(3),
                            ]),
                        ],
                        value: local(4),
                    },
                    1,
                )],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("unpack targets must lower to object code");
        assert!(!object.is_empty());
        assert!(runtime_call_sites(&object, "hydro_unpack_seq") > 0);
        assert!(runtime_call_sites(&object, "hydro_setattr_ic") > 0);
        assert!(runtime_call_sites(&object, "hydro_subscript_set") > 0);
    }

    #[test]
    fn slice_assignment_lowers_to_the_slice_set_runtime_helper() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let none = || Expr::new(ExprKind::Const(Const::None), Type::None, 1);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![LocalInfo {
                    name: "xs".to_string(),
                    ty: Type::List,
                }],
                body: vec![Stmt::new(
                    StmtKind::SetSlice {
                        target: Expr::new(ExprKind::Local(0), Type::List, 1),
                        start: int(1),
                        stop: none(),
                        step: none(),
                        value: Expr::new(ExprKind::List(vec![int(9)]), Type::List, 1),
                    },
                    1,
                )],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("slice assignment must lower to object code");
        assert!(!object.is_empty());
        assert!(
            runtime_call_sites(&object, "hydro_slice_set") > 0,
            "slice assignment must call hydro_slice_set"
        );
        assert!(
            runtime_call_sites(&object, "hydro_list_new") > 0,
            "the right-hand side list must be materialised"
        );
    }

    #[test]
    fn delete_lowers_each_target_to_its_runtime_helper() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let none = || Expr::new(ExprKind::Const(Const::None), Type::None, 1);
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let local = |id: LocalId, ty: Type| Expr::new(ExprKind::Local(id), ty, 1);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![
                    LocalInfo {
                        name: "xs".to_string(),
                        ty: Type::List,
                    },
                    LocalInfo {
                        name: "table".to_string(),
                        ty: Type::Dict,
                    },
                    LocalInfo {
                        name: "obj".to_string(),
                        ty: Type::Any,
                    },
                ],
                body: vec![Stmt::new(
                    StmtKind::Delete {
                        targets: vec![
                            DeleteTarget::Subscript {
                                object: local(0, Type::List),
                                index: int(0),
                            },
                            DeleteTarget::Subscript {
                                object: local(1, Type::Dict),
                                index: text("k"),
                            },
                            DeleteTarget::Slice {
                                object: Box::new(local(0, Type::List)),
                                start: Box::new(none()),
                                stop: Box::new(none()),
                                step: Box::new(none()),
                            },
                            DeleteTarget::Attr {
                                object: local(2, Type::Any),
                                name: "value".to_string(),
                            },
                            DeleteTarget::Global {
                                module: "__main__".to_string(),
                                name: "x".to_string(),
                            },
                            DeleteTarget::Name(0),
                        ],
                    },
                    1,
                )],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("delete must lower to object code");
        assert!(!object.is_empty());
        assert_eq!(
            runtime_call_sites(&object, "hydro_delete_subscript"),
            2,
            "each item deletion is one runtime call"
        );
        assert!(runtime_call_sites(&object, "hydro_delete_slice") > 0);
        assert!(runtime_call_sites(&object, "hydro_delete_attr") > 0);
        assert!(runtime_call_sites(&object, "hydro_global_delete") > 0);
    }

    #[test]
    fn starred_unpack_lowers_to_the_star_runtime_helper() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![Function {
                name: "<module>".to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![
                    LocalInfo {
                        name: "key".to_string(),
                        ty: Type::Any,
                    },
                    LocalInfo {
                        name: "value".to_string(),
                        ty: Type::Any,
                    },
                    LocalInfo {
                        name: "default".to_string(),
                        ty: Type::Any,
                    },
                ],
                body: vec![Stmt::new(
                    StmtKind::Unpack {
                        targets: vec![
                            UnpackTarget::Name(0),
                            UnpackTarget::Name(1),
                            UnpackTarget::Star(Box::new(UnpackTarget::Name(2))),
                        ],
                        value: Expr::new(
                            ExprKind::List(vec![int(1), int(2), int(3)]),
                            Type::List,
                            1,
                        ),
                    },
                    1,
                )],
                is_async: false,
                is_generator: false,
            }],
            main: 0,
            initializers: Vec::new(),
        };
        let object =
            crate::compile_object(&program).expect("starred unpack must lower to object code");
        assert!(runtime_call_sites(&object, "hydro_unpack_star") > 0);
    }

    #[test]
    fn tuple_and_hasattr_builtins_lower_to_their_runtime_helpers() {
        let text =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let tuple = Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Tuple),
                args: vec![text("ab")],
            },
            Type::Tuple,
            1,
        );
        let hasattr = Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Hasattr),
                args: vec![tuple, text("count")],
            },
            Type::Bool,
            1,
        );
        let object =
            crate::compile_object(&program_assigning(hasattr)).expect("hasattr must lower");
        assert!(runtime_call_sites(&object, "hydro_tuple_from") > 0);
        assert!(runtime_call_sites(&object, "hydro_hasattr") > 0);
    }

    #[test]
    fn keyword_module_calls_lower_to_the_kw_module_abi() {
        let int = |value| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let call = Expr::new(
            ExprKind::ModuleCall {
                module: "functools".to_string(),
                function: "partial".to_string(),
                args: vec![Expr::new(ExprKind::Local(0), Type::Any, 1)],
                keywords: vec![("angular".to_string(), int(1))],
            },
            Type::Any,
            1,
        );
        let object =
            crate::compile_object(&program_assigning(call)).expect("keyword module call lowers");
        assert!(runtime_call_sites(&object, "hydro_module_call_kw") > 0);
    }

    /// Module body assigning `x = math.floor(math.sqrt(x))` where the argument
    /// local has `argument_ty`.
    fn math_floor_sqrt_program(argument_ty: Type) -> Program {
        let argument = Expr::new(ExprKind::Local(0), argument_ty, 1);
        let sqrt = Expr::new(
            ExprKind::ModuleCall {
                module: "math".to_string(),
                function: "sqrt".to_string(),
                args: vec![argument],
                keywords: Vec::new(),
            },
            Type::Float,
            1,
        );
        let floor = Expr::new(
            ExprKind::ModuleCall {
                module: "math".to_string(),
                function: "floor".to_string(),
                args: vec![sqrt],
                keywords: Vec::new(),
            },
            Type::Int,
            1,
        );
        let mut program = program_assigning(floor);
        program.functions[0].locals[0].ty = argument_ty;
        program
    }

    #[test]
    fn math_floor_sqrt_of_int_skips_the_module_bridge() {
        let object = crate::compile_object(&math_floor_sqrt_program(Type::Int))
            .expect("math fast path must lower");
        // No module dispatch and no boxed intermediate float: the unboxed
        // f64 branch handles tagged non-negative ints, the helper the rest.
        assert_eq!(runtime_call_sites(&object, "hydro_module_call"), 0);
        assert_eq!(runtime_call_sites(&object, "hydro_module_call_kw"), 0);
        assert_eq!(runtime_call_sites(&object, "hydro_float_new"), 0);
        assert!(runtime_call_sites(&object, "hydro_math_floor_sqrt_int") > 0);
    }

    #[test]
    fn math_floor_sqrt_of_non_int_keeps_the_module_bridge() {
        let object = crate::compile_object(&math_floor_sqrt_program(Type::Any))
            .expect("generic module call must lower");
        // Both calls stay on `hydro_module_call`.
        assert_eq!(runtime_call_sites(&object, "hydro_module_call"), 2);
        assert_eq!(runtime_call_sites(&object, "hydro_math_floor_sqrt_int"), 0);
    }

    #[test]
    fn math_sqrt_of_int_boxes_only_the_final_float() {
        let argument = Expr::new(ExprKind::Local(0), Type::Int, 1);
        let call = Expr::new(
            ExprKind::ModuleCall {
                module: "math".to_string(),
                function: "sqrt".to_string(),
                args: vec![argument],
                keywords: Vec::new(),
            },
            Type::Float,
            1,
        );
        let mut program = program_assigning(call);
        program.functions[0].locals[0].ty = Type::Int;
        let object = crate::compile_object(&program).expect("sqrt fast path must lower");
        // One inline `hydro_float_new` for the result and one generic fallback
        // dispatch for negatives and promoted `BigInt`s.
        assert_eq!(runtime_call_sites(&object, "hydro_float_new"), 1);
        assert_eq!(runtime_call_sites(&object, "hydro_module_call"), 1);
        assert_eq!(runtime_call_sites(&object, "hydro_math_floor_sqrt_int"), 0);
    }

    #[test]
    fn function_values_carry_their_parameter_names() {
        let parameter = |local: LocalId, name: &str| Param {
            local,
            name: name.to_string(),
            ty: Type::Any,
            default: None,
            default_expr: None,
            declared: true,
            kind: ParamKind::Positional,
        };
        let target = Function {
            name: "pair".to_string(),
            params: vec![parameter(0, "left"), parameter(1, "right")],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![
                LocalInfo {
                    name: "left".to_string(),
                    ty: Type::Any,
                },
                LocalInfo {
                    name: "right".to_string(),
                    ty: Type::Any,
                },
            ],
            body: vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(ExprKind::Local(0), Type::Any, 1))),
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "f".to_string(),
                ty: Type::Function,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(ExprKind::FunctionRef(1), Type::Function, 1),
                },
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, target],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("function reference must lower");
        assert!(runtime_call_sites(&object, "hydro_function_meta") > 0);
    }

    #[test]
    fn not_implemented_constant_lowers_to_the_reserved_tag() {
        let program = program_assigning(Expr::new(
            ExprKind::Const(Const::NotImplemented),
            Type::Any,
            1,
        ));
        let object = crate::compile_object(&program).expect("NotImplemented must lower");
        assert!(!object.is_empty());
    }

    #[test]
    fn invert_lowers_to_hydro_unop() {
        let operand = || Expr::new(ExprKind::Const(Const::Int(5)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::Un {
                op: hydro_ir::UnOp::Invert,
                operand: Box::new(operand()),
            },
            Type::Int,
            1,
        ));
        let object = crate::compile_object(&program).expect("invert must lower");
        assert!(runtime_call_sites(&object, "hydro_unop") > 0);
    }

    #[test]
    fn hash_builtin_lowers_to_hydro_hash() {
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Hash),
                args: vec![int(7)],
            },
            Type::Int,
            1,
        ));
        let object = crate::compile_object(&program).expect("hash must lower");
        assert!(runtime_call_sites(&object, "hydro_hash") > 0);
    }

    #[test]
    fn id_builtin_calls_the_builtins_module_entry() {
        // `id` reuses the identity implementation of `builtins.id`, so the
        // direct call goes through the module-call ABI (no per-call function
        // value is materialised) and type-checks in source order.
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        let program = program_assigning(Expr::new(
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Id),
                args: vec![int(7)],
            },
            Type::Int,
            1,
        ));
        let object = crate::compile_object(&program).expect("id must lower");
        assert!(runtime_call_sites(&object, "hydro_module_call") > 0);
        assert_eq!(
            runtime_call_sites(&object, "hydro_builtin_function"),
            0,
            "the direct path must not materialise a builtin function value"
        );
    }

    #[test]
    fn hex_bin_oct_builtins_call_their_builtins_module_entries() {
        // The three base conversions share the `builtins` module dispatch, so
        // the direct path calls `hydro_module_call` and never materialises a
        // per-call builtin function value.
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        for builtin in [Builtin::Hex, Builtin::Bin, Builtin::Oct] {
            let program = program_assigning(Expr::new(
                ExprKind::Call {
                    callee: Callee::Builtin(builtin),
                    args: vec![int(10)],
                },
                Type::Str,
                1,
            ));
            let object = crate::compile_object(&program).expect("builtin must lower");
            assert!(
                runtime_call_sites(&object, "hydro_module_call") > 0,
                "{} did not lower through the module ABI",
                builtin.name()
            );
            assert_eq!(
                runtime_call_sites(&object, "hydro_builtin_function"),
                0,
                "{} materialised a builtin function value on the direct path",
                builtin.name()
            );
        }
    }

    #[test]
    fn wrappers_release_the_fiber_creation_buffer_after_binding() {
        let parameter = |local: LocalId, name: &str| Param {
            local,
            name: name.to_string(),
            ty: Type::Any,
            default: None,
            default_expr: None,
            declared: true,
            kind: ParamKind::Positional,
        };
        let target = Function {
            name: "yielder".to_string(),
            params: vec![parameter(0, "value")],
            capture_count: 0,
            ret_ty: Type::Any,
            locals: vec![LocalInfo {
                name: "value".to_string(),
                ty: Type::Any,
            }],
            body: vec![Stmt::new(
                StmtKind::Yield {
                    value: Some(Expr::new(ExprKind::Local(0), Type::Any, 1)),
                },
                1,
            )],
            is_async: false,
            // A generator function's wrapper is its fiber entry point, so it
            // emits the creation-buffer release.
            is_generator: true,
        };
        let module_body = Function {
            name: "<module>".to_string(),
            params: Vec::new(),
            capture_count: 0,
            ret_ty: Type::None,
            locals: vec![LocalInfo {
                name: "f".to_string(),
                ty: Type::Function,
            }],
            body: vec![Stmt::new(
                StmtKind::Assign {
                    target: 0,
                    value: Expr::new(ExprKind::FunctionRef(1), Type::Function, 1),
                },
                1,
            )],
            is_async: false,
            is_generator: false,
        };
        let program = Program {
            source_name: "test.py".to_string(),
            functions: vec![module_body, target],
            main: 0,
            initializers: Vec::new(),
        };
        let object = crate::compile_object(&program).expect("wrapper must lower");
        assert!(
            runtime_call_sites(&object, "hydro_fiber_release_args") > 0,
            "the entry wrapper must announce the fiber's creation buffer"
        );
        assert!(
            runtime_call_sites(&object, "hydro_fiber_finish_args_release") > 0,
            "the target prologue must release the fiber's creation buffer"
        );
    }

    #[test]
    fn ord_and_chr_builtins_lower_to_their_abi_entries() {
        let string =
            |value: &str| Expr::new(ExprKind::Const(Const::Str(value.to_string())), Type::Str, 1);
        let int = |value: i64| Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1);
        for (builtin, arg, symbol) in [
            (Builtin::Ord, string("A"), "hydro_ord"),
            (Builtin::Chr, int(65), "hydro_chr"),
        ] {
            let program = program_assigning(Expr::new(
                ExprKind::Call {
                    callee: Callee::Builtin(builtin),
                    args: vec![arg],
                },
                Type::Any,
                1,
            ));
            let object = crate::compile_object(&program).expect("builtin must lower");
            assert!(
                runtime_call_sites(&object, symbol) > 0,
                "{symbol} was not called"
            );
        }
    }

    /// Compiles and runs source through the frontend and the JIT. An `assert`
    /// in the program must hold; a failing one raises and returns exit code 1.
    fn run_source(source: &str) {
        let program = hydro_frontend::check_source(source, "comprehension_gc.py")
            .expect("frontend must accept the program");
        let code = crate::run_jit(&program).expect("jit");
        assert_eq!(code, 0, "the program raised: {source}");
    }

    #[test]
    fn dynamic_getattr_reads_attribute_before_arguments() {
        // CPython evaluates `obj.missing(arg())` as
        // `getattr(obj, "missing")(arg())`: the attribute lookup (including a
        // class `__getattr__` fallback) runs before the argument expression.
        run_source(
            "\
events = []

class Receiver:
    def __getattr__(self, name):
        events.append('attr:' + name)
        def method(value):
            events.append('call:' + str(value))
            return value
        return method

def argument():
    events.append('arg')
    return 7

obj = Receiver()
seen = obj.missing(argument())
assert seen == 7, seen
assert events == ['attr:missing', 'arg', 'call:7'], events
",
        );
    }

    #[test]
    fn comprehension_target_is_cleared_before_collection() {
        // CPython evaluates an eager comprehension in its own frame, so the
        // target binding disappears when the comprehension ends. The last
        // iterated object must therefore be collectable by a `gc.collect()`
        // in the *enclosing* function; if the synthetic `$compN` local kept
        // it, its `__del__` would never run here.
        run_source(
            "\
import gc
finalized = []

class Marker:
    def __del__(self):
        finalized.append(1)

def probe():
    markers = [Marker()]
    empty = [x for x in markers if False]
    markers = None
    gc.collect()
    return len(finalized)

assert probe() >= 1, 'the comprehension target kept the last element alive'
",
        );
    }
}
