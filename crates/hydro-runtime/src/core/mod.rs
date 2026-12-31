//! Tagged value model, operators, containers, iteration, builtins, methods
//! and exceptions.
//!
//! Every module here keeps its historical crate-root path (`crate::value`,
//! `crate::ops`, ...) through re-exports in `lib.rs`.

pub(crate) mod builtins;
pub(crate) mod compile_runtime;
pub(crate) mod container;
pub(crate) mod exc;
pub(crate) mod fiber;
pub(crate) mod format;
pub(crate) mod globals;
pub(crate) mod inline_cache;
pub(crate) mod iter;
pub(crate) mod methods;
pub(crate) mod native_fast;
pub(crate) mod ops;
pub(crate) mod sort;
pub(crate) mod template;
pub(crate) mod trace;
pub(crate) mod value;
pub(crate) mod wait_signal;
