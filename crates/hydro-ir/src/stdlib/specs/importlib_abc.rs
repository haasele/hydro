//! `importlib.abc` stdlib module spec.

use super::super::prelude::*;

/// `importlib.abc`: the abstract loader and finder classes.
pub static IMPORTLIB_ABC: ModuleSpec = ModuleSpec {
    name: "importlib.abc",
    functions: &[],
    constants: &[
        c("Loader", Type::Any),
        c("MetaPathFinder", Type::Any),
        c("PathEntryFinder", Type::Any),
        c("Finder", Type::Any),
        c("ResourceLoader", Type::Any),
        c("InspectLoader", Type::Any),
        c("ExecutionLoader", Type::Any),
        c("FileLoader", Type::Any),
        c("SourceLoader", Type::Any),
        c("ResourceReader", Type::Any),
        c("TraversableResources", Type::Any),
        c("__all__", Type::List),
    ],
};
