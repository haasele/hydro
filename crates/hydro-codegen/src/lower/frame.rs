//! Entry and exit of a generated function's activation.
//!
//! The function keeps its activation record in its own native stack frame and
//! links it into the running context's list with plain stores. The offsets
//! mirror `Activation` and `FrameStack` in `hydro-runtime/src/core/exc.rs`,
//! which asserts them at compile time.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, InstBuilder, MemFlags};
use cranelift_module::Module;

use super::{CodegenError, Lower};

/// Size of the activation record.
pub(super) const RECORD_SIZE: u32 = 64;

const PREV: i32 = 0;
const META: i32 = 8;
const BASE: i32 = 16;
const CAPACITY: i32 = 24;
const SP: i32 = 32;
const STACK_HIGH: i32 = 40;
const OBSERVED: i32 = 48;
const LINE: i32 = 56;

/// Offsets of the activation list.
const TOP: i32 = 0;
const DEPTH: i32 = 8;
const STACK_LIMIT: i32 = 24;

impl<M: Module> Lower<'_, '_, M> {
    /// Links the activation. Slots and parameters are already stored, so a
    /// collection may scan them from here on. At the recursion limit, near
    /// the end of the native stack or with a trace hook installed, the runtime takes over; when it refuses, the
    /// function returns the error sentinel at once.
    pub(super) fn emit_frame_enter(&mut self) -> Result<(), CodegenError> {
        let base = self
            .root_base
            .ok_or_else(|| CodegenError::new("internal error: root slot base not initialised"))?;
        let stack = self.call_rt_nosync(self.runtime.frame_stack, &[])?;
        self.builder.def_var(self.frame_stack, stack);
        let (sp, stack_high) = self.native_frame_extent();
        let meta = self.data_addr(self.frame_meta);
        let capacity = self
            .builder
            .ins()
            .iconst(types::I64, self.root_capacity as i64);
        let zero = self.builder.ins().iconst(types::I64, 0);
        // The line and the clear flag word next to it.
        let line = self
            .builder
            .ins()
            .iconst(types::I64, i64::from(self.first_line));
        for (value, offset) in [
            (meta, META),
            (base, BASE),
            (capacity, CAPACITY),
            (sp, SP),
            (stack_high, STACK_HIGH),
            (zero, OBSERVED),
            (line, LINE),
        ] {
            self.store_frame(value, offset);
        }

        let depth = self.load_word(stack, DEPTH);
        let limit_address = self.data_addr(self.runtime.frame_limit);
        let limit = self.load_word(limit_address, 0);
        let deep = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, depth, limit);
        let stack_limit = self.load_word(stack, STACK_LIMIT);
        let full = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, sp, stack_limit);
        let special = self.builder.ins().bor(deep, full);
        let slow = self.builder.create_block();
        let link = self.builder.create_block();
        let refused = self.builder.create_block();
        let ready = self.builder.create_block();
        self.builder.set_cold_block(slow);
        self.builder.set_cold_block(refused);
        self.builder.ins().brif(special, slow, &[], link, &[]);

        self.switch_to(slow);
        let record = self.frame_address();
        let failed = self.call_rt_nosync(self.runtime.frame_enter_slow, &[stack, record])?;
        self.builder.ins().brif(failed, refused, &[], ready, &[]);

        self.switch_to(refused);
        let error = self
            .builder
            .ins()
            .iconst(types::I64, super::YIELD_ERROR_TAG);
        self.builder.ins().return_(&[error]);

        self.switch_to(link);
        let caller = self.load_word(stack, TOP);
        self.store_frame(caller, PREV);
        let depth = self.builder.ins().iadd_imm(depth, 1);
        self.builder
            .ins()
            .store(MemFlags::trusted(), depth, stack, DEPTH);
        let record = self.frame_address();
        self.builder
            .ins()
            .store(MemFlags::trusted(), record, stack, TOP);
        self.jump(ready);
        self.switch_to(ready);
        Ok(())
    }

    /// Unlinks the activation on a normal return.
    pub(super) fn emit_frame_leave(&mut self) {
        let stack = self.builder.use_var(self.frame_stack);
        let observed = self.load_frame(OBSERVED);
        let depth = self.load_word(stack, DEPTH);
        let limit_address = self.data_addr(self.runtime.frame_limit);
        let limit = self.load_word(limit_address, 0);
        let traced = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, depth, limit);
        let traced = self.builder.ins().uextend(types::I64, traced);
        let special = self.builder.ins().bor(observed, traced);
        let slow = self.builder.create_block();
        let unlink = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow);
        self.builder.ins().brif(special, slow, &[], unlink, &[]);

        self.switch_to(slow);
        self.emit_frame_unwind();
        self.jump(done);

        self.switch_to(unlink);
        let caller = self.load_frame(PREV);
        self.builder
            .ins()
            .store(MemFlags::trusted(), caller, stack, TOP);
        let depth = self.builder.ins().iadd_imm(depth, -1);
        self.builder
            .ins()
            .store(MemFlags::trusted(), depth, stack, DEPTH);
        self.jump(done);
        self.switch_to(done);
    }

    /// Unlinks the activation through the runtime, which records the traceback
    /// entry of the exception that leaves the function.
    pub(super) fn emit_frame_unwind(&mut self) {
        let stack = self.builder.use_var(self.frame_stack);
        self.call_void(self.runtime.frame_leave_slow, &[stack]);
    }

    /// Stores the line of the statement being executed.
    pub(super) fn emit_store_line(&mut self, line: u32) {
        let line = self.builder.ins().iconst(types::I32, i64::from(line));
        self.store_frame(line, LINE);
    }

    fn frame_address(&mut self) -> cranelift_codegen::ir::Value {
        self.builder
            .ins()
            .stack_addr(self.ptr_ty, self.frame_slot, 0)
    }

    fn store_frame(&mut self, value: cranelift_codegen::ir::Value, offset: i32) {
        self.builder
            .ins()
            .stack_store(value, self.frame_slot, offset);
    }

    fn load_frame(&mut self, offset: i32) -> cranelift_codegen::ir::Value {
        self.builder
            .ins()
            .stack_load(types::I64, self.frame_slot, offset)
    }
}
