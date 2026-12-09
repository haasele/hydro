//! `importlib.machinery` stdlib module spec.

use super::super::prelude::*;

/// `importlib.machinery`: loaders and `ModuleSpec`.
///
/// The classes are real native classes so `isinstance` and method binding
/// work; the underscore entries implement their methods (the receiver is the
/// first argument).
pub(crate) static IMPORTLIB_MACHINERY_FUNCTIONS: [FunctionSpec; 81] = [
        kw(
            "_spec_init",
            3,
            6,
            Type::None,
            &[
                "self",
                "name",
                "loader",
                "origin",
                "loader_state",
                "is_package",
            ],
        ),
        // `_module_spec(name, origin, is_package)`: the `ModuleSpec` binding
        // every compiled unit publishes as `__spec__`.
        f("_module_spec", 3, 3, Type::Any),
        f("_source_init", 3, 3, Type::None),
        f("_source_get_filename", 2, 2, Type::Str),
        f("_source_create_module", 2, 2, Type::Any),
        f("_source_exec_module", 2, 2, Type::None),
        f("_extension_init", 3, 3, Type::None),
        f("_extension_get_filename", 2, 2, Type::Str),
        f("_extension_create_module", 2, 2, Type::Any),
        f("_extension_exec_module", 2, 2, Type::None),
        f("_builtin_find_spec", 2, 4, Type::Any),
        f("_builtin_create_module", 2, 2, Type::Any),
        f("_builtin_exec_module", 2, 2, Type::None),
        f("_builtin_invalidate_caches", 1, 1, Type::None),
        f("_frozen_find_spec", 2, 4, Type::Any),
        f("_frozen_create_module", 2, 2, Type::Any),
        f("_frozen_exec_module", 2, 2, Type::None),
        f("_frozen_invalidate_caches", 1, 1, Type::None),
        // The `importlib.abc` protocol method bodies. The receiver is the
        // first argument, exactly as for every native method.
        f("_loader_create_module", 2, 2, Type::Any),
        f("_loader_load_module", 2, 2, Type::Any),
        f("_loader_basics_is_package", 2, 2, Type::Bool),
        f("_meta_path_finder_invalidate_caches", 1, 1, Type::None),
        f("_path_entry_finder_invalidate_caches", 1, 1, Type::None),
        f("_finder_find_module", 2, 3, Type::Any),
        f("_resource_loader_get_data", 2, 2, Type::Bytes),
        f("_inspect_loader_is_package", 2, 2, Type::Bool),
        f("_inspect_loader_get_source", 2, 2, Type::Any),
        f("_inspect_loader_get_code", 2, 2, Type::Any),
        f("_inspect_loader_source_to_code", 1, 2, Type::Any),
        f("_execution_loader_get_filename", 2, 2, Type::Str),
        f("_execution_loader_get_code", 2, 2, Type::Any),
        f("_resource_reader_open_resource", 2, 2, Type::Any),
        f("_resource_reader_resource_path", 2, 2, Type::Any),
        f("_resource_reader_is_resource", 2, 2, Type::Bool),
        f("_resource_reader_contents", 1, 1, Type::List),
        f("_traversable_resources_files", 1, 1, Type::Any),
        // `SourceLoader`/`FileLoader` native bodies.
        f("_source_get_source", 2, 2, Type::Any),
        f("_source_get_code", 2, 2, Type::Any),
        f("_source_source_to_code", 2, 4, Type::Any),
        f("_source_path_stats", 2, 2, Type::Tuple),
        f("_source_path_mtime", 2, 2, Type::Int),
        f("_source_set_data", 3, 4, Type::None),
        f("_file_loader_get_data", 2, 2, Type::Bytes),
        f("_extension_is_package", 2, 2, Type::Bool),
        // `NamespaceLoader` method bodies.
        f("_namespace_loader_init", 2, 2, Type::None),
        f("_namespace_loader_create_module", 2, 2, Type::Any),
        f("_namespace_loader_exec_module", 2, 2, Type::None),
        f("_namespace_loader_is_package", 2, 2, Type::Bool),
        f("_namespace_loader_repr", 1, 1, Type::Str),
        // `WindowsRegistryFinder.find_spec(fullname, path=None, target=None)`.
        f("_windows_registry_finder_find_spec", 2, 4, Type::Any),
        // `zipimporter` method bodies.
        f("_zipimporter_init", 2, 2, Type::None),
        f("_zipimporter_find_spec", 2, 4, Type::Any),
        f("_zipimporter_find_module", 2, 3, Type::Any),
        f("_zipimporter_get_data", 2, 2, Type::Bytes),
        f("_zipimporter_get_filename", 2, 2, Type::Str),
        f("_zipimporter_get_code", 2, 2, Type::Any),
        f("_zipimporter_get_source", 2, 2, Type::Any),
        f("_zipimporter_get_resource_reader", 2, 2, Type::Any),
        f("_zipimporter_is_package", 2, 2, Type::Bool),
        f("_zipimporter_load_module", 2, 2, Type::Any),
        f("_zipimporter_create_module", 2, 2, Type::Any),
        f("_zipimporter_exec_module", 2, 2, Type::None),
        f("_zipimporter_invalidate_caches", 1, 1, Type::None),
        f("_zipimporter_repr", 1, 1, Type::Str),
        // `all_suffixes()`: the concatenation of the three suffix lists.
        f("all_suffixes", 0, 0, Type::List),
        // `_install(bootstrap_module)`: registers the path finder with
        // `sys.meta_path` and publishes the bootstrap module.
        f("_install", 1, 1, Type::None),
        // `_bootstrap_external._classify_pyc(data, name, exc_details)`: the
        // pyc header validator `modulefinder` calls.
        f("_classify_pyc", 3, 3, Type::Any),
        f("_set_bootstrap_module", 1, 1, Type::None),
        // `_bootstrap_external`'s pyc helpers (`py_compile`/`compileall`):
        // header packing and the atomic bytecode writer.
        f("_pack_uint32", 1, 1, Type::Bytes),
        f("_unpack_uint32", 1, 1, Type::Int),
        f("_calc_mode", 1, 1, Type::Int),
        f("_write_atomic", 2, 3, Type::None),
        f("_code_to_timestamp_pyc", 1, 3, Type::Any),
        f("_code_to_hash_pyc", 2, 3, Type::Any),
        // `PathFinder.find_spec(fullname, path=None, target=None)` and its
        // cache hook.
        f("_path_finder_find_spec", 2, 4, Type::Any),
        f("_path_finder_invalidate_caches", 1, 1, Type::None),
        // `FileFinder(path, *loader_details)` and its instance methods. The
        // receiver is the first argument, as for every native method.
        f("_file_finder_init", 2, usize::MAX, Type::None),
        f("_file_finder_path_hook", 1, usize::MAX, Type::Any),
        f("_file_finder_hook", 1, 1, Type::Any),
        f("_file_finder_find_spec", 2, 3, Type::Any),
        f("_file_finder_invalidate_caches", 1, 1, Type::None),
];

pub(crate) static IMPORTLIB_MACHINERY_CONSTANTS: [ConstantSpec; 23] = [
        c("ModuleSpec", Type::Any),
        c("Loader", Type::Any),
        c("FileLoader", Type::Any),
        c("SourceLoader", Type::Any),
        c("_LoaderBasics", Type::Any),
        c("NamespaceLoader", Type::Any),
        c("WindowsRegistryFinder", Type::Any),
        c("zipimporter", Type::Any),
        c("ZipImportError", Type::Any),
        c("ResourceReader", Type::Any),
        c("TraversableResources", Type::Any),
        c("SourceFileLoader", Type::Any),
        c("ExtensionFileLoader", Type::Any),
        c("BuiltinImporter", Type::Any),
        c("FrozenImporter", Type::Any),
        // The path-based finder and the loaders `pkgutil`/`importlib` expose
        // from this module.
        c("PathFinder", Type::Any),
        c("FileFinder", Type::Any),
        c("SourcelessFileLoader", Type::Any),
        c("AppleFrameworkLoader", Type::Any),
        // `zipimport._zip_directory_cache`: the shared zip directory cache
        // (empty, because Hydro imports no zip archives).
        c("_zip_directory_cache", Type::Dict),
        // Module-name suffix lists, cached lists at runtime so mutation
        // (`SOURCE_SUFFIXES.append(...)`) and identity behave like CPython.
        c("SOURCE_SUFFIXES", Type::List),
        c("BYTECODE_SUFFIXES", Type::List),
        c("EXTENSION_SUFFIXES", Type::List),
];

pub static IMPORTLIB_MACHINERY: ModuleSpec = ModuleSpec {
    name: "importlib.machinery",
    functions: &IMPORTLIB_MACHINERY_FUNCTIONS,
    constants: &IMPORTLIB_MACHINERY_CONSTANTS,
};
