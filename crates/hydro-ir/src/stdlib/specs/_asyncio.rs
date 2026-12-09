//! `_asyncio` stdlib module spec.

use super::super::prelude::*;
use super::asyncio::ASYNCIO;

/// `_asyncio`: the C accelerator behind `asyncio`.
pub static _ASYNCIO: ModuleSpec = ModuleSpec {
    name: "_asyncio",
    functions: ASYNCIO.functions,
    constants: ASYNCIO.constants,
};
