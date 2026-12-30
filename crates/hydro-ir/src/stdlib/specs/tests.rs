//! Cross-module stdlib spec tests. Single-module tests live next to the
//! module spec they exercise.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::stdlib::{constant, function, module};
use crate::Type;

#[test]
    fn csv_dialect_registry_surface_is_declared() {
        // The dialect registry entry points are real module functions.
        for name in [
            "register_dialect",
            "unregister_dialect",
            "get_dialect",
            "list_dialects",
            "field_size_limit",
        ] {
            assert!(function("csv", name).is_some(), "csv.{name}");
        }
        let register = function("csv", "register_dialect").expect("csv.register_dialect");
        assert_eq!((register.min_args, register.max_args), (1, 2));
        assert_eq!(register.params, &["name", "dialect"][..]);
        assert!(
            register.dynamic_keywords,
            "register_dialect(name, dialect='excel', **fmtparams)"
        );
        let limit = function("csv", "field_size_limit").expect("csv.field_size_limit");
        assert_eq!((limit.min_args, limit.max_args), (0, 1));
        assert_eq!(limit.ret, Type::Int);
        assert_eq!(function("csv", "list_dialects").unwrap().ret, Type::List);
        assert_eq!(function("csv", "get_dialect").unwrap().ret, Type::Any);

        // `reader` accepts dialect and format parameters; `DictReader` the
        // same keyword surface.
        let reader = function("csv", "reader").expect("csv.reader");
        assert_eq!((reader.min_args, reader.max_args), (1, 2));
        assert_eq!(reader.params, &["file", "dialect"][..]);
        assert!(reader.dynamic_keywords);
        assert!(function("csv", "DictReader").unwrap().dynamic_keywords);

        // `writer(csvfile, dialect='excel', **fmtparams)` takes the dialect and
        // every format parameter (`lineterminator` included), and
        // `DictWriter(f, fieldnames, restval, extrasaction, dialect, **kwds)`
        // forwards the same names to the writer it wraps.
        let writer = function("csv", "writer").expect("csv.writer");
        assert_eq!((writer.min_args, writer.max_args), (1, 2));
        assert_eq!(writer.params, &["file", "dialect"][..]);
        assert!(writer.dynamic_keywords);
        let dict_writer = function("csv", "DictWriter").expect("csv.DictWriter");
        assert_eq!((dict_writer.min_args, dict_writer.max_args), (2, 5));
        assert_eq!(
            dict_writer.params,
            &["file", "fieldnames", "restval", "extrasaction", "dialect"][..]
        );
        assert!(dict_writer.dynamic_keywords);

        // The classes are module constants resolved by the runtime.
        for name in ["Dialect", "Sniffer", "Error"] {
            assert_eq!(
                constant("csv", name)
                    .unwrap_or_else(|| panic!("csv.{name}"))
                    .ty,
                Type::Any
            );
        }
        // `_csv` shares the csv surface.
        for name in ["register_dialect", "Dialect", "Sniffer", "Error"] {
            assert!(
                function("_csv", name).is_some() || constant("_csv", name).is_some(),
                "_csv.{name}"
            );
        }
    }

#[test]
    fn datetime_and_dataclasses_constants_are_registered() {
        assert_eq!(constant("datetime", "MINYEAR").unwrap().ty, Type::Int);
        assert_eq!(constant("datetime", "MAXYEAR").unwrap().ty, Type::Int);
        assert_eq!(constant("datetime", "datetime").unwrap().ty, Type::Any);
        assert_eq!(function("datetime", "_datetime_now").unwrap().max_args, 1);
        assert_eq!(
            function("datetime", "_datetime_strftime").unwrap().min_args,
            2
        );
        assert_eq!(constant("dataclasses", "dataclass").unwrap().ty, Type::Any);
        let field = function("dataclasses", "field").expect("dataclasses.field");
        assert_eq!((field.min_args, field.max_args), (0, 0));
        assert!(
            field.params.is_empty(),
            "field() is keyword-only: no positional slots"
        );
        assert!(
            field.dynamic_keywords,
            "field() accepts its CPython keyword names dynamically"
        );
        let replace = function("dataclasses", "replace").expect("dataclasses.replace");
        assert_eq!((replace.min_args, replace.max_args), (1, 1));
        assert_eq!(replace.params, &["obj"][..]);
        assert!(
            replace.dynamic_keywords,
            "replace() forwards arbitrary keyword names to the runtime"
        );
        let asdict = function("dataclasses", "asdict").expect("dataclasses.asdict");
        assert_eq!((asdict.min_args, asdict.max_args), (1, 1));
        assert_eq!(asdict.ret, Type::Dict);
        assert_eq!(asdict.params, &["obj"][..]);
        assert!(
            asdict.dynamic_keywords,
            "asdict() accepts the keyword-only dict_factory"
        );
        assert_eq!(constant("dataclasses", "MISSING").unwrap().ty, Type::Any);
        let fields = function("dataclasses", "fields").expect("dataclasses.fields");
        assert_eq!((fields.min_args, fields.max_args), (1, 1));
        assert_eq!(fields.ret, Type::Tuple);
        assert!(
            !fields.dynamic_keywords,
            "fields() takes one positional argument and no keywords"
        );
    }

#[test]
    fn os_and_platform_new_entries() {
        assert_eq!(function("os", "sysconf").unwrap().ret, Type::Int);
        assert_eq!(function("os", "getloadavg").unwrap().ret, Type::Tuple);
        // `os.kill(pid, sig)`.
        let kill = function("os", "kill").expect("os.kill");
        assert_eq!((kill.min_args, kill.max_args, kill.ret), (2, 2, Type::None));
        let uname = function("os", "uname").expect("os.uname");
        assert_eq!(
            (uname.min_args, uname.max_args, uname.ret),
            (0, 0, Type::Any)
        );
        // `os.stat(path, *, dir_fd=None, follow_symlinks=True)`.
        let stat = function("os", "stat").expect("os.stat");
        assert_eq!((stat.min_args, stat.max_args, stat.ret), (1, 3, Type::Any));
        assert_eq!(stat.params, &["path", "dir_fd", "follow_symlinks"][..]);
        // `os.lstat(path, *, dir_fd=None)`.
        let lstat = function("os", "lstat").expect("os.lstat");
        assert_eq!(
            (lstat.min_args, lstat.max_args, lstat.ret),
            (1, 2, Type::Any)
        );
        assert_eq!(lstat.params, &["path", "dir_fd"][..]);
        let isabs = function("os.path", "isabs").expect("os.path.isabs");
        assert_eq!(
            (isabs.min_args, isabs.max_args, isabs.ret),
            (1, 1, Type::Bool)
        );
        let normcase = function("os.path", "normcase").expect("os.path.normcase");
        assert_eq!(
            (normcase.min_args, normcase.max_args, normcase.ret),
            (1, 1, Type::Str)
        );
        let realpath = function("os.path", "realpath").expect("os.path.realpath");
        assert_eq!((realpath.min_args, realpath.max_args), (1, 2));
        assert!(realpath.dynamic_keywords);
        assert_eq!(function("platform", "processor").unwrap().ret, Type::Str);
        let uname = function("platform", "uname").expect("platform.uname");
        assert_eq!(
            (uname.min_args, uname.max_args, uname.ret),
            (0, 0, Type::Any)
        );
    }

#[test]
    fn os_console_surface_is_registered() {
        let open = function("os", "open").expect("os.open");
        assert_eq!((open.min_args, open.max_args, open.ret), (2, 3, Type::Int));
        let dup2 = function("os", "dup2").expect("os.dup2");
        assert_eq!((dup2.min_args, dup2.max_args, dup2.ret), (2, 3, Type::Int));
        assert_eq!(dup2.params, &["fd", "fd2", "inheritable"][..]);
        let size = function("os", "get_terminal_size").expect("os.get_terminal_size");
        assert_eq!((size.min_args, size.max_args), (0, 1));
        assert_eq!(size.params, &["fd"][..]);
        assert_eq!(size.ret, Type::Any);

        assert_eq!(constant("os", "PathLike").unwrap().ty, Type::Any);
        assert_eq!(constant("os", "devnull").unwrap().ty, Type::Str);
        assert_eq!(constant("os", "pathsep").unwrap().ty, Type::Str);
        assert_eq!(constant("os", "curdir").unwrap().ty, Type::Str);
        for name in [
            "O_RDONLY",
            "O_WRONLY",
            "O_RDWR",
            "O_CREAT",
            "O_TRUNC",
            "O_APPEND",
            "O_CLOEXEC",
            "O_NOCTTY",
        ] {
            assert_eq!(constant("os", name).unwrap().ty, Type::Int, "{name}");
        }

        assert_eq!(constant("threading", "local").unwrap().ty, Type::Any);
        for name in [
            "stdin",
            "stdout",
            "stderr",
            "__stdin__",
            "__stdout__",
            "__stderr__",
        ] {
            assert_eq!(constant("sys", name).unwrap().ty, Type::Any, "{name}");
        }
    }

#[test]
    fn os_path_normpath_splitdrive_makedirs_and_copyfileobj_specs() {
        let normpath = function("os.path", "normpath").expect("os.path.normpath");
        assert_eq!(
            (normpath.min_args, normpath.max_args, normpath.ret),
            (1, 1, Type::Any)
        );
        let splitdrive = function("os.path", "splitdrive").expect("os.path.splitdrive");
        assert_eq!(
            (splitdrive.min_args, splitdrive.max_args, splitdrive.ret),
            (1, 1, Type::Tuple)
        );

        let makedirs = function("os", "makedirs").expect("os.makedirs");
        assert_eq!(
            (makedirs.min_args, makedirs.max_args, makedirs.ret),
            (1, 3, Type::None)
        );
        assert_eq!(makedirs.params, &["name", "mode", "exist_ok"][..]);
        assert_eq!(constant("os", "pardir").unwrap().ty, Type::Str);

        let copyfileobj = function("shutil", "copyfileobj").expect("shutil.copyfileobj");
        assert_eq!(
            (copyfileobj.min_args, copyfileobj.max_args, copyfileobj.ret),
            (2, 3, Type::None)
        );
        assert_eq!(copyfileobj.params, &["fsrc", "fdst", "length"][..]);
    }

#[test]
    fn pydantic_stdlib_surface_is_registered() {
        for name in ["Reader", "Writer"] {
            assert_eq!(constant("io", name).unwrap().ty, Type::Any, "{name}");
        }
        for name in ["SEEK_SET", "SEEK_CUR", "SEEK_END"] {
            assert_eq!(constant("io", name).unwrap().ty, Type::Int, "{name}");
        }
        let original_bases = function("types", "get_original_bases").expect("get_original_bases");
        assert_eq!((original_bases.min_args, original_bases.max_args), (1, 1));
        assert_eq!(original_bases.ret, Type::Tuple);
        assert_eq!(constant("warnings", "deprecated").unwrap().ty, Type::Any);
    }

#[test]
    fn abc_surface_is_registered_and_enum_is_not_native() {
        assert_eq!(constant("abc", "ABC").unwrap().ty, Type::Any);
        assert_eq!(constant("abc", "ABCMeta").unwrap().ty, Type::Any);
        assert_eq!(function("abc", "abstractmethod").unwrap().max_args, 1);
        assert_eq!(function("abc", "get_cache_token").unwrap().ret, Type::Int);
        for name in [
            "abstractclassmethod",
            "abstractstaticmethod",
            "abstractproperty",
        ] {
            assert_eq!(function("abc", name).unwrap().max_args, 1, "{name}");
        }
        // `enum` is the vendored CPython `enum.py`, not a native module: the
        // central table must not claim it, so the loader resolves `stdlib/enum.py`.
        assert!(module("enum").is_none(), "enum must not be a native module");
    }

#[test]
    fn zlib_and_mmap_surfaces_are_registered() {
        // Public zlib functions plus the internal `Compress`/`Decompress`
        // method bodies that the runtime validates against this table.
        for name in [
            "compress",
            "decompress",
            "crc32",
            "adler32",
            "compressobj",
            "decompressobj",
            "_zlib_compress",
            "_zlib_flush",
            "_zlib_copy",
            "_zlib_decompress",
            "_zlib_decompress_flush",
            "_zlib_decompress_copy",
        ] {
            assert!(function("zlib", name).is_some(), "zlib.{name}");
        }
        assert_eq!(function("zlib", "compress").unwrap().ret, Type::Bytes);
        assert_eq!(function("zlib", "crc32").unwrap().ret, Type::Int);
        assert_eq!(function("zlib", "compressobj").unwrap().min_args, 0);
        for name in [
            "error",
            "Z_BEST_COMPRESSION",
            "DEFLATED",
            "Z_FINISH",
            "Z_STREAM_ERROR",
            "ZLIB_VERSION",
        ] {
            assert!(constant("zlib", name).is_some(), "zlib.{name}");
        }

        // `mmap.mmap` is both the constructor spec and the class hook; every
        // `_mmap_*` body is an internal method entry. `trackfd` (3.13+) and
        // the Windows `tagname` are the trailing keywords.
        assert_eq!(function("mmap", "mmap").unwrap().max_args, 8);
        assert_eq!(function("mmap", "_mmap_init").unwrap().min_args, 3);
        for name in [
            "_mmap_close",
            "_mmap_read",
            "_mmap_write",
            "_mmap_seek",
            "_mmap_size",
            "_mmap_getitem",
            "_mmap_setitem",
            "_mmap_repr",
        ] {
            assert!(function("mmap", name).is_some(), "mmap.{name}");
        }
        for name in [
            "ACCESS_DEFAULT",
            "ACCESS_READ",
            "ACCESS_WRITE",
            "ACCESS_COPY",
            "PAGESIZE",
            "MAP_SHARED",
            "PROT_READ",
        ] {
            assert_eq!(constant("mmap", name).unwrap().ty, Type::Int, "{name}");
        }
    }

#[test]
    fn future_and_types_surfaces_are_registered() {
        assert_eq!(
            constant("__future__", "all_feature_names")
                .expect("all_feature_names")
                .ty,
            Type::List
        );
        for name in [
            "annotations",
            "generator_stop",
            "barry_as_FLUFL",
            "division",
            "absolute_import",
            "print_function",
            "unicode_literals",
        ] {
            assert_eq!(
                constant("__future__", name).unwrap().ty,
                Type::Any,
                "{name}"
            );
        }
        for name in [
            "FrameType",
            "ModuleType",
            "TracebackType",
            "CodeType",
            "GenericAlias",
            "MappingProxyType",
            "NoneType",
            "UnionType",
        ] {
            assert_eq!(constant("types", name).unwrap().ty, Type::Any, "{name}");
        }
        let function_type = function("types", "FunctionType").unwrap();
        assert_eq!((function_type.min_args, function_type.max_args), (1, 6));
        assert_eq!(
            function_type.params,
            &[
                "code",
                "globals",
                "name",
                "argdefs",
                "closure",
                "kwdefaults"
            ][..]
        );
        let namespace = function("types", "SimpleNamespace").unwrap();
        assert_eq!((namespace.min_args, namespace.max_args), (0, usize::MAX));
        assert!(namespace.dynamic_keywords);
        let dynamic = function("types", "DynamicClassAttribute").unwrap();
        assert_eq!((dynamic.min_args, dynamic.max_args), (0, 4));
        assert_eq!(dynamic.params, &["fget", "fset", "fdel", "doc"][..]);
        assert!(dynamic.dynamic_keywords);
    }

#[test]
    fn ast_fractions_and_importlib_are_registered() {
        assert_eq!(function("ast", "literal_eval").unwrap().max_args, 1);
        assert!(function("ast", "arg").is_some(), "ast.arg constructor");
        assert_eq!(constant("ast", "arguments").unwrap().ty, Type::Any);
        // Statement/helper node constructors are keyword-dynamic and shared
        // with `_ast`.
        for name in [
            "Return",
            "If",
            "Else",
            "For",
            "While",
            "Try",
            "ExceptHandler",
            "Raise",
            "Assert",
            "Import",
            "ImportFrom",
            "FunctionDef",
            "AsyncFunctionDef",
            "ClassDef",
            "With",
            "AsyncWith",
            "Match",
            "match_case",
            "MatchCase",
            "AugAssign",
            "Delete",
            "Global",
            "Nonlocal",
            "Pass",
            "Break",
            "Continue",
            "Yield",
            "YieldFrom",
            "Await",
            "Lambda",
            "JoinedStr",
            "FormattedValue",
            "comprehension",
            "Comprehension",
            "arguments",
            "alias",
            "withitem",
            "TypeAlias",
            "TypeVar",
            "ParamSpec",
            "TypeVarTuple",
            "Assign",
            "NamedExpr",
            "TypeIgnore",
            "TryStar",
            "AsyncFor",
            "MatchValue",
            "MatchSingleton",
            "MatchSequence",
            "MatchMapping",
            "MatchClass",
            "MatchStar",
            "MatchAs",
            "MatchOr",
            "ListComp",
            "SetComp",
            "DictComp",
            "GeneratorExp",
        ] {
            for module in ["ast", "_ast"] {
                let spec = function(module, name).unwrap_or_else(|| panic!("{module}.{name}"));
                assert_eq!(
                    (spec.min_args, spec.max_args, spec.ret),
                    (0, usize::MAX, Type::Any),
                    "{module}.{name}"
                );
                assert!(spec.dynamic_keywords, "{module}.{name} accepts keywords");
            }
        }
        assert_eq!(
            constant("ast", "type_param").expect("type_param").ty,
            Type::Any
        );
        for name in ["pattern", "type_ignore"] {
            assert_eq!(
                constant("ast", name).expect(name).ty,
                Type::Any,
                "ast.{name}"
            );
        }
        let fraction = function("fractions", "Fraction").unwrap();
        assert_eq!((fraction.min_args, fraction.max_args), (1, 2));
        assert_eq!(fraction.ret, Type::Any);
        let import_module = function("importlib", "import_module").unwrap();
        assert_eq!(import_module.params, &["name", "package"][..]);
    }

#[test]
    fn functools_and_operator_helpers_are_registered() {
        assert_eq!(function("functools", "cache").unwrap().min_args, 1);
        let lru_cache = function("functools", "lru_cache").unwrap();
        assert_eq!(lru_cache.params, &["maxsize", "typed"][..]);
        let wraps = function("functools", "wraps").expect("wraps");
        assert_eq!((wraps.min_args, wraps.max_args), (1, 3));
        assert_eq!(wraps.params, &["wrapped", "assigned", "updated"][..]);
        let update_wrapper = function("functools", "update_wrapper").expect("update_wrapper");
        assert_eq!((update_wrapper.min_args, update_wrapper.max_args), (2, 4));
        assert_eq!(
            update_wrapper.params,
            &["wrapper", "wrapped", "assigned", "updated"][..]
        );
        let wraps_apply = function("functools", "_wraps_apply").expect("_wraps_apply");
        assert_eq!((wraps_apply.min_args, wraps_apply.max_args), (4, 4));
        let partial = function("functools", "partial").unwrap();
        assert_eq!(partial.max_args, usize::MAX);
        assert_eq!(partial.params, &["func"][..]);
        assert!(partial.dynamic_keywords);
        assert!(!lru_cache.dynamic_keywords);
        assert_eq!(
            function("operator", "attrgetter").unwrap().max_args,
            usize::MAX
        );
        assert_eq!(
            function("operator", "itemgetter").unwrap().max_args,
            usize::MAX
        );
        assert_eq!(
            function("operator", "attrgetter").unwrap().ret,
            Type::Function
        );
        let bit_or = function("operator", "or_").expect("operator.or_");
        assert_eq!((bit_or.min_args, bit_or.max_args), (2, 2));
        assert_eq!(bit_or.ret, Type::Any);
        let index = function("operator", "index").expect("operator.index");
        assert_eq!((index.min_args, index.max_args), (1, 1));
        assert_eq!(index.ret, Type::Int);
        let getitem = function("operator", "getitem").expect("operator.getitem");
        assert_eq!((getitem.min_args, getitem.max_args), (2, 2));
        assert_eq!(getitem.ret, Type::Any);
        let setitem = function("operator", "setitem").expect("operator.setitem");
        assert_eq!((setitem.min_args, setitem.max_args), (3, 3));
        assert_eq!(setitem.ret, Type::None);
        let delitem = function("operator", "delitem").expect("operator.delitem");
        assert_eq!((delitem.min_args, delitem.max_args), (2, 2));
        assert_eq!(delitem.ret, Type::None);
        assert_eq!(
            function("_operator", "getitem").map(|spec| spec.min_args),
            Some(2)
        );
        assert_eq!(
            function("_operator", "index").map(|spec| spec.min_args),
            Some(1)
        );
        assert_eq!(
            function("_operator", "or_").map(|spec| spec.min_args),
            Some(2)
        );
        for name in [
            "_unwrap_partial",
            "_unwrap_partialmethod",
            "_singledispatchmethod_get",
        ] {
            assert!(function("functools", name).is_some(), "{name}");
        }
        let get = function("functools", "_singledispatchmethod_get").unwrap();
        assert_eq!((get.min_args, get.max_args), (1, 3));
        // `partialmethod` is both a real descriptor class at runtime and a
        // module-call constructor; `Placeholder` is the singleton constant.
        let partialmethod = function("functools", "partialmethod").expect("partialmethod");
        assert_eq!(partialmethod.min_args, 1);
        assert_eq!(partialmethod.max_args, usize::MAX);
        assert!(partialmethod.dynamic_keywords);
        assert_eq!(constant("functools", "Placeholder").unwrap().ty, Type::Any);
        assert_eq!(
            constant("functools", "_PlaceholderType").unwrap().ty,
            Type::Any
        );
        assert_eq!(constant("_functools", "Placeholder").unwrap().ty, Type::Any);
        for name in ["WRAPPER_ASSIGNMENTS", "WRAPPER_UPDATES"] {
            assert_eq!(constant("functools", name).unwrap().ty, Type::Any);
        }
        // `cached_property(func)` is a descriptor class and a module-call
        // constructor; the getter may also be passed by keyword.
        let cached_property = function("functools", "cached_property").expect("cached_property");
        assert_eq!((cached_property.min_args, cached_property.max_args), (1, 1));
        assert_eq!(cached_property.params, &["func"][..]);
        assert_eq!(cached_property.ret, Type::Any);
        // Keyword-dynamic so `cached_property(func=...)` reaches the module
        // dispatcher, which rejects any other name with `__init__`'s error.
        assert!(cached_property.dynamic_keywords);
        assert_eq!(
            function("_functools", "cached_property").map(|spec| spec.min_args),
            Some(1)
        );
        // Single-dispatch decorators and `total_ordering` take exactly one
        // positional-or-keyword argument; the decorator helper the register
        // path uses takes `(dispatcher, cls, function)`.
        for (name, parameter) in [
            ("singledispatch", "func"),
            ("singledispatchmethod", "func"),
            ("total_ordering", "cls"),
        ] {
            let spec = function("functools", name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!((spec.min_args, spec.max_args), (1, 1), "{name}");
            assert_eq!(spec.params.len(), 1, "{name}");
            assert_eq!(spec.params[0], parameter, "{name}");
            assert!(spec.dynamic_keywords, "{name}");
            assert_eq!(spec.ret, Type::Any, "{name}");
        }
        let apply =
            function("functools", "_singledispatch_register_apply").expect("register helper");
        assert_eq!((apply.min_args, apply.max_args), (3, 3));
        assert!(!apply.dynamic_keywords);
        let compare = function("functools", "_total_ordering_compare").expect("ordering helper");
        assert_eq!((compare.min_args, compare.max_args), (4, 4));
        assert!(!compare.dynamic_keywords);
    }

#[test]
    fn inspect_coroutine_markers_and_nested_asyncio_specs_are_declared() {
        let marker = function("inspect", "markcoroutinefunction").expect("markcoroutinefunction");
        assert_eq!((marker.min_args, marker.max_args), (1, 1));
        assert_eq!(marker.params, &["func"][..]);
        assert_eq!(marker.ret, Type::Any);
        let predicate = function("inspect", "iscoroutinefunction").expect("iscoroutinefunction");
        assert_eq!(predicate.ret, Type::Bool);

        assert_eq!(
            crate::stdlib::module("asyncio.coroutines")
                .expect("asyncio.coroutines spec")
                .name,
            "asyncio.coroutines"
        );
        assert_eq!(
            constant("asyncio.coroutines", "_is_coroutine")
                .expect("_is_coroutine")
                .ty,
            Type::Any
        );
        // `from asyncio import coroutines` sees the nested module as a
        // dynamically typed constant.
        assert_eq!(
            constant("asyncio", "coroutines")
                .expect("asyncio.coroutines")
                .ty,
            Type::Any
        );
        // The nested module is a package submodule of `asyncio`.
        assert_eq!(
            crate::stdlib::module("asyncio").expect("asyncio spec").name,
            "asyncio"
        );
    }

#[test]
    fn sys_registry_and_builtins_specs_are_declared() {
        for (name, ty) in [
            ("path", Type::List),
            ("path_importer_cache", Type::Dict),
            ("modules", Type::Dict),
            ("builtin_module_names", Type::Tuple),
            ("prefix", Type::Str),
            ("base_prefix", Type::Str),
            ("exec_prefix", Type::Str),
            // The saved original display hook read by `doctest`/`code`.
            ("__displayhook__", Type::Any),
            ("last_exc", Type::Any),
            ("last_type", Type::Any),
            ("last_value", Type::Any),
            ("last_traceback", Type::Any),
        ] {
            assert_eq!(constant("sys", name).expect(name).ty, ty, "{name}");
        }
        let exc_info = function("sys", "exc_info").expect("sys.exc_info");
        assert_eq!((exc_info.min_args, exc_info.max_args), (0, 0));
        assert_eq!(exc_info.ret, Type::Tuple);
        let excepthook = function("sys", "excepthook").expect("sys.excepthook");
        assert_eq!((excepthook.min_args, excepthook.max_args), (3, 3));
        assert_eq!(excepthook.ret, Type::None);
        let get_limit = function("sys", "getrecursionlimit").expect("getrecursionlimit");
        assert_eq!(
            (get_limit.min_args, get_limit.max_args, get_limit.ret),
            (0, 0, Type::Int)
        );
        let set_limit = function("sys", "setrecursionlimit").expect("setrecursionlimit");
        assert_eq!((set_limit.min_args, set_limit.max_args), (1, 1));
        assert_eq!(set_limit.ret, Type::None);
        // `sys.getrefcount(obj)`: Hydro reports the single-stored-reference
        // count, but the arity/return contract matches CPython's query.
        let getref = function("sys", "getrefcount").expect("sys.getrefcount");
        assert_eq!(
            (getref.min_args, getref.max_args, getref.ret),
            (1, 1, Type::Int)
        );
        let frame_module = function("sys", "_getframemodulename").expect("_getframemodulename");
        assert_eq!(
            (
                frame_module.min_args,
                frame_module.max_args,
                frame_module.ret
            ),
            (0, 1, Type::Any)
        );
        let frame = function("sys", "_getframe").expect("_getframe");
        assert_eq!(
            (frame.min_args, frame.max_args, frame.ret),
            (0, 1, Type::Any)
        );
        for (name, min, max, ret) in [
            // `sys.displayhook(value)`.
            ("displayhook", 1, 1, Type::None),
            // `sys.call_tracing(func, args)`.
            ("call_tracing", 2, 2, Type::Any),
            // `sys.remote_exec(pid, script)`.
            ("remote_exec", 2, 2, Type::None),
            // `sys.gettrace()` / `sys.getprofile()`: no callback can be
            // installed, so the getters return `None` (`Type::Any` covers the
            // callable CPython would report).
            ("gettrace", 0, 0, Type::Any),
            ("getprofile", 0, 0, Type::Any),
        ] {
            let spec = function("sys", name).unwrap_or_else(|| panic!("sys.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
        }
        let thread = function("threading", "Thread").expect("threading.Thread");
        assert_eq!((thread.min_args, thread.max_args), (0, 6));
        assert_eq!(
            thread.params,
            &["target", "args", "name", "daemon", "kwargs", "context"][..]
        );
        assert_eq!(
            crate::stdlib::module("builtins")
                .expect("builtins spec")
                .name,
            "builtins"
        );
        for name in [
            "len",
            "print",
            "setattr",
            "compile",
            "__import__",
            "classmethod",
            "staticmethod",
            "property",
            "super",
            "hex",
            "bin",
            "oct",
        ] {
            assert!(function("builtins", name).is_some(), "{name}");
        }
        for name in ["hex", "bin", "oct"] {
            let conversion = function("builtins", name).expect(name);
            assert_eq!((conversion.min_args, conversion.max_args), (1, 1));
            assert_eq!(conversion.ret, Type::Str);
        }
        let classmethod = function("builtins", "classmethod").unwrap();
        assert_eq!((classmethod.min_args, classmethod.max_args), (1, 1));
        let staticmethod = function("builtins", "staticmethod").unwrap();
        assert_eq!((staticmethod.min_args, staticmethod.max_args), (1, 1));
        let property = function("builtins", "property").unwrap();
        assert_eq!((property.min_args, property.max_args), (0, 4));
        assert_eq!(property.params, &["fget", "fset", "fdel", "doc"][..]);
        // `type(name, bases, ns, **kwds)` forwards the class-header keywords
        // to the metaclass, so they are not declared parameters.
        let type_spec = function("builtins", "type").unwrap();
        assert_eq!((type_spec.min_args, type_spec.max_args), (1, 3));
        assert!(type_spec.dynamic_keywords);
        for name in [
            "ValueError",
            "ImportError",
            "ModuleNotFoundError",
            "None",
            "True",
            "False",
            "Ellipsis",
            "NotImplemented",
            "__debug__",
            "object",
        ] {
            assert!(constant("builtins", name).is_some(), "{name}");
        }
    }

#[test]
    fn unittest_classes_are_declared_as_constants() {
        // `TestCase` and `TestSuite` are classes, not module functions: reads
        // resolve them directly and the runtime hands back native class
        // values (methods are dispatched under qualified names).
        for name in [
            "TestCase",
            "TestSuite",
            "BaseTestSuite",
            "TestResult",
            "TextTestResult",
            "TextTestRunner",
            "TestLoader",
            "TestProgram",
            "defaultTestLoader",
            "SkipTest",
            "util",
        ] {
            assert_eq!(
                constant("unittest", name)
                    .unwrap_or_else(|| panic!("unittest.{name}"))
                    .ty,
                Type::Any,
                "{name}"
            );
            assert!(function("unittest", name).is_none(), "{name}");
        }
        // Suite methods are runtime-only qualified names, so the module spec
        // must not advertise them as module functions.
        assert!(function("unittest", "TestSuite.addTest").is_none());
        assert!(function("unittest", "TestSuite.run").is_none());
        // The decorators and the runner entry point are real module functions.
        for name in ["main", "expectedFailure", "skip", "skipIf", "skipUnless"] {
            assert!(function("unittest", name).is_some(), "{name}");
        }
        // `unittest.util` is a nested native module with the CPython helpers.
        assert_eq!(
            module("unittest.util").expect("unittest.util").name,
            "unittest.util"
        );
        for name in [
            "strclass",
            "safe_repr",
            "sorted_list_difference",
            "unorderable_list_difference",
            "three_way_cmp",
        ] {
            assert!(function("unittest.util", name).is_some(), "{name}");
        }
        for name in ["_ErrorHolder", "TestList"] {
            assert_eq!(
                constant("unittest.util", name)
                    .unwrap_or_else(|| panic!("unittest.util.{name}"))
                    .ty,
                Type::Any,
                "{name}"
            );
        }
    }

#[test]
    fn warnings_marshal_and_tokenize_specs_are_registered() {
        for module in ["warnings", "_warnings"] {
            for name in [
                "warn",
                "warn_explicit",
                "filterwarnings",
                "simplefilter",
                "resetwarnings",
                "showwarning",
                "formatwarning",
            ] {
                assert!(function(module, name).is_some(), "{module}.{name}");
            }
            assert_eq!(constant(module, "filters").unwrap().ty, Type::List);
        }
        let warn = function("warnings", "warn").unwrap();
        assert_eq!((warn.min_args, warn.max_args), (1, 4));
        assert_eq!(
            warn.params,
            &["message", "category", "stacklevel", "source"][..]
        );
        // `skip_file_prefixes` is keyword-only: it is not a positional slot but
        // the runtime keyword binder accepts it (and rejects unknown names).
        assert!(warn.dynamic_keywords, "skip_file_prefixes is a keyword");
        assert!(!warn.params.contains(&"skip_file_prefixes"));
        let explicit = function("warnings", "warn_explicit").unwrap();
        assert_eq!((explicit.min_args, explicit.max_args), (4, 7));

        let dumps = function("marshal", "dumps").unwrap();
        assert_eq!((dumps.min_args, dumps.max_args), (1, 3));
        assert_eq!(dumps.ret, Type::Bytes);
        assert_eq!(function("marshal", "load").unwrap().min_args, 1);
        assert_eq!(constant("marshal", "version").unwrap().ty, Type::Int);

        let tokenizer = function("_tokenize", "TokenizerIter").unwrap();
        assert_eq!(tokenizer.min_args, 1);
        assert_eq!(
            tokenizer.params,
            &["source", "encoding", "extra_tokens"][..]
        );
    }

#[test]
    fn token_codecs_and_text_io_wrapper_specs_are_registered() {
        for name in ["ISTERMINAL", "ISNONTERMINAL", "ISEOF"] {
            assert_eq!(function("token", name).unwrap().ret, Type::Bool);
        }
        for name in ["OP", "ENCODING", "ENDMARKER", "N_TOKENS", "NT_OFFSET"] {
            assert_eq!(constant("token", name).unwrap().ty, Type::Int, "{name}");
        }
        for name in ["tok_name", "EXACT_TOKEN_TYPES"] {
            assert_eq!(constant("token", name).unwrap().ty, Type::Dict, "{name}");
        }
        assert_eq!(constant("token", "__all__").unwrap().ty, Type::List);

        // `codecs` is a distinct module from `_codecs`; both reach lookup.
        assert_eq!(function("codecs", "lookup").unwrap().max_args, 1);
        assert_eq!(function("_codecs", "lookup").unwrap().max_args, 1);
        for name in [
            "BOM_UTF8",
            "BOM_UTF16_LE",
            "BOM_UTF16_BE",
            "BOM_UTF32_LE",
            "BOM_UTF32_BE",
            "BOM_LE",
            "BOM_BE",
            "BOM",
        ] {
            assert_eq!(constant("codecs", name).unwrap().ty, Type::Bytes, "{name}");
        }

        let wrapper = function("io", "TextIOWrapper").unwrap();
        assert_eq!((wrapper.min_args, wrapper.max_args), (1, 6));
        assert_eq!(
            wrapper.params,
            &[
                "buffer",
                "encoding",
                "errors",
                "newline",
                "line_buffering",
                "write_through"
            ][..]
        );
        assert!(function("_io", "TextIOWrapper").is_some());
    }

#[test]
    fn collections_abc_gc_atexit_and_site_specs_are_registered() {
        let required = [
            "Buffer",
            "Iterable",
            "Iterator",
            "Sized",
            "Container",
            "Collection",
            "Sequence",
            "MutableSequence",
            "Mapping",
            "MutableMapping",
            "Set",
            "MutableSet",
            "Hashable",
            "Callable",
            "Generator",
            "Coroutine",
            "Awaitable",
            "AsyncIterable",
            "AsyncIterator",
        ];
        for module in ["collections.abc", "_collections_abc"] {
            let spec = crate::stdlib::module(module).unwrap();
            if module == "_collections_abc" {
                // Native method bodies: the generic `register`, Buffer's
                // `__buffer__`/`__subclasshook__` and the shared structural
                // `__subclasshook__` every collections ABC installs.
                assert_eq!(spec.functions.len(), 4);
                for name in [
                    "_abc_register",
                    "_abc_buffer",
                    "_abc_buffer_subclasshook",
                    "_abc_collections_subclasshook",
                ] {
                    assert!(function(module, name).is_some(), "{name}");
                }
            } else {
                assert!(spec.functions.is_empty());
            }
            for &name in &required {
                assert_eq!(constant(module, name).unwrap().ty, Type::Any, "{name}");
            }
        }
        assert_eq!(constant("collections", "abc").unwrap().ty, Type::Any);
        let ordered = function("collections", "OrderedDict").unwrap();
        assert_eq!((ordered.min_args, ordered.max_args), (0, 1));
        assert!(ordered.dynamic_keywords);
        assert!(function("_collections", "OrderedDict").is_some());
        let counter = function("collections", "Counter").unwrap();
        assert_eq!((counter.min_args, counter.max_args), (0, 1));
        assert!(counter.dynamic_keywords);
        assert!(function("_collections", "Counter").is_some());

        for name in [
            "collect",
            "isenabled",
            "enable",
            "disable",
            "get_count",
            "get_stats",
            "get_threshold",
            "set_threshold",
            "freeze",
            "unfreeze",
            "get_objects",
        ] {
            assert!(function("gc", name).is_some(), "gc.{name}");
        }
        assert_eq!(function("gc", "collect").unwrap().max_args, 1);
        assert_eq!(function("gc", "get_stats").unwrap().ret, Type::List);
        assert_eq!(function("gc", "get_count").unwrap().ret, Type::Tuple);

        assert_eq!(function("atexit", "register").unwrap().min_args, 1);
        assert_eq!(function("atexit", "register").unwrap().max_args, usize::MAX);
        assert!(function("atexit", "_run_exitfuncs").is_some());
        assert!(function("atexit", "unregister").is_some());
        assert!(function("atexit", "_clear").is_some());

        assert_eq!(constant("site", "ENABLE_USER_SITE").unwrap().ty, Type::Bool);
        assert_eq!(constant("site", "USER_SITE").unwrap().ty, Type::Any);
        assert_eq!(constant("site", "PREFIXES").unwrap().ty, Type::List);
        assert_eq!(function("site", "main").unwrap().min_args, 0);
        assert_eq!(function("site", "addsitedir").unwrap().min_args, 1);
    }

#[test]
    fn module_table_lists_the_new_shims_once() {
        for name in [
            "warnings",
            "_warnings",
            "marshal",
            "_tokenize",
            "_collections_abc",
            "collections.abc",
            "gc",
            "atexit",
            "site",
        ] {
            assert!(crate::stdlib::module(name).is_some(), "{name} missing");
            assert_eq!(
                crate::stdlib::MODULES
                    .iter()
                    .filter(|module| module.name == name)
                    .count(),
                1,
                "{name} registered more than once"
            );
        }
    }

#[test]
    fn importlib_submodules_are_registered_with_their_surface() {
        for name in [
            "importlib",
            "importlib.util",
            "importlib.machinery",
            "importlib.metadata",
            "importlib.resources",
        ] {
            assert!(crate::stdlib::module(name).is_some(), "{name} missing");
            assert_eq!(
                crate::stdlib::MODULES
                    .iter()
                    .filter(|module| module.name == name)
                    .count(),
                1,
                "{name} registered more than once"
            );
        }

        // Top-level names packages use, plus the submodule attributes that
        // make `importlib.util` and friends reachable without a leaf import.
        assert_eq!(function("importlib", "reload").unwrap().max_args, 1);
        assert_eq!(
            function("importlib", "invalidate_caches").unwrap().min_args,
            0
        );
        assert_eq!(
            function("importlib", "import_module").unwrap().params,
            &["name", "package"][..]
        );
        for name in ["util", "machinery", "metadata", "resources"] {
            assert_eq!(constant("importlib", name).unwrap().ty, Type::Any, "{name}");
        }

        // `importlib.util`
        let find_spec = function("importlib.util", "find_spec").expect("find_spec");
        assert_eq!((find_spec.min_args, find_spec.max_args), (1, 2));
        assert_eq!(find_spec.params, &["name", "package"][..]);
        let from_file =
            function("importlib.util", "spec_from_file_location").expect("spec_from_file_location");
        assert_eq!((from_file.min_args, from_file.max_args), (1, 4));
        assert_eq!(
            from_file.params,
            &["name", "location", "loader", "submodule_search_locations"][..]
        );
        assert_eq!(
            function("importlib.util", "module_from_spec")
                .unwrap()
                .max_args,
            1
        );
        assert_eq!(
            function("importlib.util", "resolve_name").unwrap().ret,
            Type::Str
        );
        let decode = function("importlib.util", "decode_source").expect("decode_source");
        assert_eq!(
            (decode.min_args, decode.max_args, decode.ret),
            (1, 1, Type::Str)
        );
        assert!(decode.params.is_empty());
        assert_eq!(
            constant("importlib.util", "LazyLoader").unwrap().ty,
            Type::Any
        );

        // `importlib.machinery`
        for name in [
            "ModuleSpec",
            "Loader",
            "SourceFileLoader",
            "ExtensionFileLoader",
            "BuiltinImporter",
            "FrozenImporter",
        ] {
            assert_eq!(
                constant("importlib.machinery", name).unwrap().ty,
                Type::Any,
                "importlib.machinery.{name}"
            );
        }
        assert_eq!(
            function("importlib.machinery", "_source_init")
                .unwrap()
                .max_args,
            3
        );
        assert_eq!(
            function("importlib.machinery", "_builtin_find_spec")
                .unwrap()
                .max_args,
            4
        );
        let module_spec = function("importlib.machinery", "_module_spec").expect("_module_spec");
        assert_eq!((module_spec.min_args, module_spec.max_args), (3, 3));
        assert_eq!(module_spec.ret, Type::Any);
        for name in ["SOURCE_SUFFIXES", "BYTECODE_SUFFIXES", "EXTENSION_SUFFIXES"] {
            assert_eq!(
                constant("importlib.machinery", name).unwrap().ty,
                Type::List,
                "importlib.machinery.{name}"
            );
        }
        assert_eq!(
            function("importlib.machinery", "all_suffixes").unwrap().ret,
            Type::List
        );

        // `importlib.metadata`
        assert_eq!(
            function("importlib.metadata", "version").unwrap().ret,
            Type::Str
        );
        assert_eq!(
            constant("importlib.metadata", "PackageNotFoundError")
                .unwrap()
                .ty,
            Type::Any
        );
        for name in ["distributions", "entry_points"] {
            let spec = function("importlib.metadata", name).expect(name);
            assert!(spec.dynamic_keywords, "{name} keeps its keyword filters");
            assert_eq!((spec.min_args, spec.max_args), (0, 0), "{name}");
        }
        for name in ["distribution", "metadata", "requires"] {
            assert_eq!(
                function("importlib.metadata", name).unwrap().max_args,
                1,
                "{name}"
            );
        }

        // `importlib.resources`
        assert_eq!(
            function("importlib.resources", "files").unwrap().max_args,
            1
        );
        for method in [
            "_traversable_joinpath",
            "_traversable_read_text",
            "_traversable_read_bytes",
            "_traversable_iterdir",
            "_traversable_is_file",
            "_traversable_is_dir",
            "_traversable_name",
            "_traversable_fspath",
        ] {
            let spec = function("importlib.resources", method).expect(method);
            assert!(spec.min_args >= 1, "{method} binds its receiver");
        }
        assert_eq!(
            function("importlib.resources", "_traversable_read_text")
                .unwrap()
                .ret,
            Type::Str
        );
        assert_eq!(
            function("importlib.resources", "_traversable_read_bytes")
                .unwrap()
                .ret,
            Type::Bytes
        );
    }

#[test]
    fn socket_accelerator_alias_mirrors_the_socket_spec() {
        let socket = crate::stdlib::module("socket").expect("socket spec");
        let accelerator = crate::stdlib::module("_socket").expect("_socket spec");
        assert_eq!(accelerator.name, "_socket");

        // Same functions, same arities and return types.
        assert_eq!(accelerator.functions.len(), socket.functions.len());
        for spec in socket.functions {
            let mirrored = function("_socket", spec.name).expect(spec.name);
            assert_eq!(
                (mirrored.min_args, mirrored.max_args, mirrored.ret),
                (spec.min_args, spec.max_args, spec.ret),
                "{}",
                spec.name
            );
            assert_eq!(mirrored.params, spec.params, "{}", spec.name);
            assert_eq!(
                mirrored.dynamic_keywords, spec.dynamic_keywords,
                "{}",
                spec.name
            );
        }

        // Same constants, including the class spellings pydantic probes.
        assert_eq!(accelerator.constants.len(), socket.constants.len());
        for name in [
            "AF_INET",
            "SOCK_STREAM",
            "SOCK_DGRAM",
            "IPPROTO_TCP",
            "SocketType",
            "error",
            "gaierror",
            "timeout",
        ] {
            assert!(
                constant("_socket", name).is_some(),
                "_socket.{name} is declared"
            );
        }
        for spec in socket.constants {
            assert_eq!(
                constant("_socket", spec.name).expect(spec.name).ty,
                spec.ty,
                "{}",
                spec.name
            );
        }
    }

#[test]
    fn frozendict_and_pathlib_class_constants_are_registered() {
        // Pydantic 2.14 imports `frozendict` from `builtins` and looks up the
        // whole pure-path family on `pathlib`; both are class values.
        assert_eq!(
            constant("builtins", "frozendict").expect("frozendict").ty,
            Type::Any
        );
        for name in [
            "PurePath",
            "PosixPath",
            "WindowsPath",
            "PurePosixPath",
            "PureWindowsPath",
        ] {
            assert_eq!(
                constant("pathlib", name).expect(name).ty,
                Type::Any,
                "pathlib.{name} is a class constant"
            );
        }

        // `Path` remains a variadic constructor function (`Path(*segments)`);
        // the class constants do not shadow it.
        let path = function("pathlib", "Path").expect("pathlib.Path");
        assert_eq!((path.min_args, path.max_args), (0, usize::MAX));
        assert_eq!(path.params, &["path"][..]);
        assert!(function("pathlib", "PurePath").is_none());
    }

#[test]
    fn import_matrix_tier_one_declarations_are_registered() {
        // os: descriptor helpers and the bytes spelling of getcwd.
        for (name, min, max, ret) in [
            ("isatty", 1, 1, Type::Bool),
            ("getcwdb", 0, 0, Type::Bytes),
            ("read", 2, 2, Type::Bytes),
            ("write", 2, 2, Type::Int),
        ] {
            let spec = function("os", name).unwrap_or_else(|| panic!("os.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
            assert!(spec.params.is_empty(), "os.{name} is positional-only");
        }
        let fdopen = function("os", "fdopen").expect("os.fdopen");
        assert_eq!((fdopen.min_args, fdopen.max_args), (1, 8));
        assert_eq!(
            fdopen.params,
            &[
                "fd",
                "mode",
                "buffering",
                "encoding",
                "errors",
                "newline",
                "closefd",
                "opener",
            ][..]
        );
        assert_eq!(fdopen.ret, Type::Any);
        let mkdir = function("os", "mkdir").expect("os.mkdir");
        assert_eq!(
            (mkdir.min_args, mkdir.max_args, mkdir.ret),
            (1, 3, Type::None)
        );
        assert_eq!(mkdir.params, &["path", "mode", "dir_fd"][..]);
        let chmod = function("os", "chmod").expect("os.chmod");
        assert_eq!(
            (chmod.min_args, chmod.max_args, chmod.ret),
            (1, 4, Type::None)
        );
        assert_eq!(
            chmod.params,
            &["path", "mode", "dir_fd", "follow_symlinks"][..]
        );
        let mknod = function("os", "mknod").expect("os.mknod");
        assert_eq!(
            (mknod.min_args, mknod.max_args, mknod.ret),
            (1, 4, Type::None)
        );
        assert_eq!(mknod.params, &["path", "mode", "device", "dir_fd"][..]);
        let splitroot = function("os.path", "splitroot").expect("os.path.splitroot");
        assert_eq!(
            (splitroot.min_args, splitroot.max_args, splitroot.ret),
            (1, 1, Type::Any)
        );
        let gcd_import = function("importlib", "_gcd_import").expect("importlib._gcd_import");
        assert_eq!(
            (gcd_import.min_args, gcd_import.max_args, gcd_import.ret),
            (1, 3, Type::Any)
        );
        assert!(
            function("_frozen_importlib", "_gcd_import").is_some(),
            "_frozen_importlib shares the importlib table"
        );
        for (name, max) in [
            ("_create_stdlib_context", 9),
            ("_create_unverified_context", 9),
            ("_create_default_https_context", 4),
        ] {
            let spec = function("ssl", name).unwrap_or_else(|| panic!("ssl.{name}"));
            assert_eq!(
                (spec.min_args, spec.max_args, spec.ret),
                (0, max, Type::Any)
            );
            assert!(spec.dynamic_keywords, "ssl.{name} accepts keywords");
        }
        let a2b_uu = function("binascii", "a2b_uu").expect("binascii.a2b_uu");
        assert_eq!(
            (a2b_uu.min_args, a2b_uu.max_args, a2b_uu.ret),
            (1, 1, Type::Bytes)
        );
        let b2a_uu = function("binascii", "b2a_uu").expect("binascii.b2a_uu");
        assert_eq!(
            (b2a_uu.min_args, b2a_uu.max_args, b2a_uu.ret),
            (1, 2, Type::Bytes)
        );
        assert_eq!(b2a_uu.params, &["data", "backtick"][..]);
        let readlink = function("os", "readlink").expect("os.readlink");
        assert_eq!(
            (readlink.min_args, readlink.max_args, readlink.ret),
            (1, 2, Type::Any)
        );
        assert_eq!(readlink.params, &["path", "dir_fd"][..]);
        let strerror = function("os", "strerror").expect("os.strerror");
        assert_eq!(
            (strerror.min_args, strerror.max_args, strerror.ret),
            (1, 1, Type::Str)
        );
        let scandir = function("os", "scandir").expect("os.scandir");
        assert_eq!(
            (scandir.min_args, scandir.max_args, scandir.ret),
            (0, 1, Type::Any)
        );
        assert_eq!(scandir.params, &["path"][..]);
        for (name, min, max, ret) in [
            ("set_inheritable", 2, 2, Type::None),
            ("get_inheritable", 1, 1, Type::Bool),
        ] {
            let spec = function("os", name).unwrap_or_else(|| panic!("os.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
            assert!(spec.params.is_empty(), "os.{name} is positional-only");
        }
        let lexists = function("os.path", "lexists").expect("os.path.lexists");
        assert_eq!(
            (lexists.min_args, lexists.max_args, lexists.ret),
            (1, 1, Type::Bool)
        );
        for name in ["commonpath", "commonprefix"] {
            let spec = function("os.path", name).unwrap_or_else(|| panic!("os.path.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (1, 1, Type::Any));
        }
        let relpath = function("os.path", "relpath").expect("os.path.relpath");
        assert_eq!(
            (relpath.min_args, relpath.max_args, relpath.ret),
            (1, 2, Type::Any)
        );
        assert_eq!(relpath.params, &["path", "start"][..]);
        // The file-removal spelling and the remaining `os.open` flags.
        let unlink = function("os", "unlink").expect("os.unlink");
        assert_eq!(
            (unlink.min_args, unlink.max_args, unlink.ret),
            (1, 1, Type::None)
        );
        for name in [
            "O_EXCL",
            "O_NOFOLLOW",
            "O_DIRECTORY",
            "O_SYNC",
            "O_DSYNC",
            "O_ASYNC",
            "O_NONBLOCK",
            "O_NDELAY",
            "O_ACCMODE",
        ] {
            assert_eq!(constant("os", name).expect(name).ty, Type::Int, "os.{name}");
        }
        // Path-flavour constants resolve through both `os` and `os.path`.
        for name in ["sep", "pathsep", "extsep", "curdir", "pardir"] {
            assert_eq!(constant("os", name).expect(name).ty, Type::Str, "os.{name}");
            assert_eq!(
                constant("os.path", name).expect(name).ty,
                Type::Str,
                "os.path.{name}"
            );
        }
        for module in ["os", "os.path"] {
            assert_eq!(
                constant(module, "altsep").expect("altsep").ty,
                Type::Any,
                "{module}.altsep is None on POSIX"
            );
        }
        assert_eq!(
            constant("os.path", "ALLOW_MISSING")
                .expect("ALLOW_MISSING")
                .ty,
            Type::Any
        );

        // io/builtins open uses CPython's full parameter list.
        let cpython_open = [
            "file",
            "mode",
            "buffering",
            "encoding",
            "errors",
            "newline",
            "closefd",
            "opener",
        ];
        for module in ["io", "_io", "builtins"] {
            let spec = function(module, "open").unwrap_or_else(|| panic!("{module}.open"));
            assert_eq!((spec.min_args, spec.max_args), (1, 8), "{module}");
            assert_eq!(spec.params, &cpython_open[..], "{module}");
        }

        // builtins keyword spellings.
        let int = function("builtins", "int").expect("builtins.int");
        assert_eq!((int.min_args, int.max_args, int.ret), (0, 2, Type::Int));
        assert_eq!(int.params, &["x", "base"][..]);
        let enumerate = function("builtins", "enumerate").expect("builtins.enumerate");
        assert_eq!((enumerate.min_args, enumerate.max_args), (1, 2));
        assert_eq!(enumerate.params, &["iterable", "start"][..]);
        let format = function("builtins", "format").expect("builtins.format");
        assert_eq!((format.min_args, format.max_args), (1, 2));
        assert_eq!(format.params, &["value", "format_spec"][..]);
        let compile = function("builtins", "compile").expect("builtins.compile");
        assert_eq!(
            compile.params,
            &[
                "source",
                "filename",
                "mode",
                "flags",
                "dont_inherit",
                "optimize"
            ][..]
        );
        assert_eq!(
            constant("builtins", "EncodingWarning")
                .expect("EncodingWarning")
                .ty,
            Type::Any
        );

        // socket/time/math.
        let create_server = function("socket", "create_server").expect("socket.create_server");
        assert_eq!((create_server.min_args, create_server.max_args), (1, 1));
        assert!(create_server.dynamic_keywords);
        for (name, min, max, ret) in [("ctime", 0, 1, Type::Str), ("mktime", 1, 1, Type::Float)] {
            let spec = function("time", name).unwrap_or_else(|| panic!("time.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
        }
        let modf = function("math", "modf").expect("math.modf");
        assert_eq!(
            (modf.min_args, modf.max_args, modf.ret),
            (1, 1, Type::Tuple)
        );

        // Object models and serialisation.
        let getmodulename = function("inspect", "getmodulename").expect("inspect.getmodulename");
        assert_eq!((getmodulename.min_args, getmodulename.max_args), (1, 1));
        assert_eq!(getmodulename.params, &["path"][..]);
        let pickler = function("pickle", "Pickler").expect("pickle.Pickler");
        assert_eq!((pickler.min_args, pickler.max_args), (1, 2));
        assert_eq!(pickler.params, &["file", "protocol"][..]);
        // `pickle._Pickler` is the subclassable base class spelling; it keeps
        // the same constructor signature as `Pickler`.
        let private_pickler = function("pickle", "_Pickler").expect("pickle._Pickler");
        assert_eq!((private_pickler.min_args, private_pickler.max_args), (1, 2));
        assert_eq!(private_pickler.params, &["file", "protocol"][..]);
        // `zlib._ZlibDecompressor` is the class value `gzip` instantiates.
        assert_eq!(
            constant("zlib", "_ZlibDecompressor")
                .expect("zlib._ZlibDecompressor")
                .ty,
            Type::Any
        );
        // `code_page_encode` is Windows-only in CPython and is deliberately
        // absent here.
        let escape_decode = function("codecs", "escape_decode").expect("codecs.escape_decode");
        assert_eq!(
            (
                escape_decode.min_args,
                escape_decode.max_args,
                escape_decode.ret
            ),
            (1, 2, Type::Tuple)
        );
        assert!(function("codecs", "code_page_encode").is_none());

        // Constants and tracing hooks.
        for (module, name, ty) in [
            ("importlib.metadata", "MetadataPathFinder", Type::Any),
            ("warnings", "_DEPRECATED_MSG", Type::Str),
            ("warnings", "EncodingWarning", Type::Any),
            ("errno", "ENOTCONN", Type::Int),
            ("pickle", "HIGHEST_PROTOCOL", Type::Int),
            ("pickle", "PickleError", Type::Any),
            ("pickle", "PicklingError", Type::Any),
            ("pickle", "UnpicklingError", Type::Any),
            // CPython 3.14 opcode constants used to build dispatch tables
            // (`pickle.REDUCE[0]`, `pickle.NEWOBJ[0]`).
            ("pickle", "REDUCE", Type::Any),
            ("pickle", "NEWOBJ", Type::Any),
            ("pickle", "BUILD", Type::Any),
            ("pickle", "APPEND", Type::Any),
            ("pickle", "SETITEMS", Type::Any),
            ("importlib", "_bootstrap_external", Type::Any),
            ("sys", "stdlib_module_names", Type::Set),
            ("pickle", "bytes_types", Type::Any),
            ("ssl", "Purpose", Type::Any),
            ("ssl", "SSLSocket", Type::Any),
            ("collections", "UserDict", Type::Any),
            ("collections", "UserList", Type::Any),
            ("collections", "UserString", Type::Any),
            ("zlib", "_ZlibCompressor", Type::Any),
        ] {
            assert_eq!(
                constant(module, name)
                    .unwrap_or_else(|| panic!("{module}.{name}"))
                    .ty,
                ty,
                "{module}.{name}"
            );
        }
        for (module, name) in [
            ("sys", "settrace"),
            ("sys", "setprofile"),
            ("threading", "settrace"),
        ] {
            let spec = function(module, name).unwrap_or_else(|| panic!("{module}.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (1, 1, Type::None));
        }
        let sys_exception = function("sys", "exception").expect("sys.exception");
        assert_eq!(
            (
                sys_exception.min_args,
                sys_exception.max_args,
                sys_exception.ret
            ),
            (0, 0, Type::Any),
            "sys.exception() returns the handled instance or None"
        );
        let unpickler = function("pickle", "Unpickler").expect("pickle.Unpickler");
        assert_eq!((unpickler.min_args, unpickler.max_args), (1, 5));
        assert_eq!(
            unpickler.params,
            &["file", "fix_imports", "encoding", "errors", "buffers"][..]
        );
        // `pickle._Unpickler` is the pure-Python spelling pandas subclasses;
        // it shares `Unpickler`'s constructor signature.
        let private_unpickler = function("pickle", "_Unpickler").expect("pickle._Unpickler");
        assert_eq!(
            (private_unpickler.min_args, private_unpickler.max_args),
            (1, 5)
        );
        assert_eq!(
            private_unpickler.params,
            &["file", "fix_imports", "encoding", "errors", "buffers"][..]
        );
        assert!(function("pickle", "Pickler").is_some());
        let referrers = function("gc", "get_referrers").expect("gc.get_referrers");
        assert_eq!(
            (referrers.min_args, referrers.max_args, referrers.ret),
            (0, usize::MAX, Type::List)
        );

        // The Unix password/group database queries return `struct_*`
        // namespaces (`getpwall`/`getgrall` return lists of them).
        for (module, name, min, max, ret) in [
            ("pwd", "struct_passwd", 1, 1, Type::Any),
            ("pwd", "getpwnam", 1, 1, Type::Any),
            ("pwd", "getpwuid", 1, 1, Type::Any),
            ("pwd", "getpwall", 0, 0, Type::List),
            ("grp", "struct_group", 1, 1, Type::Any),
            ("grp", "getgrnam", 1, 1, Type::Any),
            ("grp", "getgrgid", 1, 1, Type::Any),
            ("grp", "getgrall", 0, 0, Type::List),
            ("resource", "getrlimit", 1, 1, Type::Tuple),
            ("resource", "setrlimit", 2, 2, Type::None),
            ("resource", "getrusage", 1, 1, Type::Any),
            ("resource", "getpagesize", 0, 0, Type::Int),
            ("fcntl", "fcntl", 2, 3, Type::Any),
            ("fcntl", "ioctl", 2, 4, Type::Any),
            ("fcntl", "flock", 2, 2, Type::None),
            ("fcntl", "lockf", 2, 5, Type::None),
            ("syslog", "openlog", 0, 3, Type::None),
            ("syslog", "syslog", 1, 2, Type::None),
            ("syslog", "closelog", 0, 0, Type::None),
            ("syslog", "setlogmask", 1, 1, Type::Int),
        ] {
            let spec = function(module, name).unwrap_or_else(|| panic!("{module}.{name}"));
            assert_eq!(
                (spec.min_args, spec.max_args, spec.ret),
                (min, max, ret),
                "{module}.{name}"
            );
            assert!(spec.params.is_empty(), "{module}.{name} is positional-only");
        }

        // Every `resource`, `fcntl` and `syslog` constant is an integer
        // selector/flag.
        for (module, names) in [
            (
                "resource",
                &[
                    "RLIM_INFINITY",
                    "RLIMIT_CPU",
                    "RLIMIT_FSIZE",
                    "RLIMIT_DATA",
                    "RLIMIT_STACK",
                    "RLIMIT_CORE",
                    "RLIMIT_RSS",
                    "RLIMIT_NPROC",
                    "RLIMIT_NOFILE",
                    "RLIMIT_MEMLOCK",
                    "RLIMIT_AS",
                    "RLIMIT_LOCKS",
                    "RLIMIT_SIGPENDING",
                    "RLIMIT_MSGQUEUE",
                    "RLIMIT_NICE",
                    "RLIMIT_RTPRIO",
                    "RLIMIT_RTTIME",
                    "RUSAGE_SELF",
                    "RUSAGE_CHILDREN",
                    "RUSAGE_THREAD",
                ][..],
            ),
            (
                "fcntl",
                &[
                    "F_DUPFD",
                    "F_GETFD",
                    "F_SETFD",
                    "F_GETFL",
                    "F_SETFL",
                    "F_GETLK",
                    "F_SETLK",
                    "F_SETLKW",
                    "F_GETOWN",
                    "F_SETOWN",
                    "F_GETSIG",
                    "F_SETSIG",
                    "F_SETLEASE",
                    "F_GETLEASE",
                    "F_NOTIFY",
                    "F_DUPFD_CLOEXEC",
                    "F_SETPIPE_SZ",
                    "F_GETPIPE_SZ",
                    "F_ADD_SEALS",
                    "F_GET_SEALS",
                    "FD_CLOEXEC",
                    "LOCK_SH",
                    "LOCK_EX",
                    "LOCK_NB",
                    "LOCK_UN",
                ][..],
            ),
            (
                "syslog",
                &[
                    "LOG_EMERG",
                    "LOG_ALERT",
                    "LOG_CRIT",
                    "LOG_ERR",
                    "LOG_WARNING",
                    "LOG_NOTICE",
                    "LOG_INFO",
                    "LOG_DEBUG",
                    "LOG_KERN",
                    "LOG_USER",
                    "LOG_MAIL",
                    "LOG_DAEMON",
                    "LOG_AUTH",
                    "LOG_SYSLOG",
                    "LOG_LPR",
                    "LOG_NEWS",
                    "LOG_UUCP",
                    "LOG_CRON",
                    "LOG_AUTHPRIV",
                    "LOG_FTP",
                    "LOG_LOCAL0",
                    "LOG_LOCAL1",
                    "LOG_LOCAL2",
                    "LOG_LOCAL3",
                    "LOG_LOCAL4",
                    "LOG_LOCAL5",
                    "LOG_LOCAL6",
                    "LOG_LOCAL7",
                    "LOG_PID",
                    "LOG_CONS",
                    "LOG_ODELAY",
                    "LOG_NDELAY",
                    "LOG_NOWAIT",
                    "LOG_PERROR",
                ][..],
            ),
        ] {
            for &name in names {
                assert_eq!(
                    constant(module, name)
                        .unwrap_or_else(|| panic!("{module}.{name}"))
                        .ty,
                    Type::Int,
                    "{module}.{name}"
                );
            }
        }

        assert_eq!(
            constant("argparse", "REMAINDER")
                .expect("argparse.REMAINDER")
                .ty,
            Type::Str
        );
        assert_eq!(
            constant("pickle", "__all__").expect("pickle.__all__").ty,
            Type::List
        );

        // `socket.getfqdn` and the protocol/TCP-level option constants
        // (shared with `_socket`).
        let getfqdn = function("socket", "getfqdn").expect("socket.getfqdn");
        assert_eq!(
            (getfqdn.min_args, getfqdn.max_args, getfqdn.ret),
            (0, 1, Type::Str)
        );
        assert_eq!(getfqdn.params, &["name"][..]);
        for name in [
            "IPPROTO_IPV6",
            "IPV6_V6ONLY",
            "TCP_NODELAY",
            "TCP_MAXSEG",
            "TCP_CORK",
            "TCP_KEEPIDLE",
            "TCP_KEEPINTVL",
            "TCP_KEEPCNT",
            "TCP_SYNCNT",
            "TCP_LINGER2",
            "TCP_DEFER_ACCEPT",
            "TCP_WINDOW_CLAMP",
            "TCP_INFO",
            "TCP_QUICKACK",
            "TCP_CONGESTION",
            "TCP_USER_TIMEOUT",
            "TCP_FASTOPEN",
            "TCP_FASTOPEN_CONNECT",
            "TCP_ULP",
            "TCP_NOTSENT_LOWAT",
            "TCP_INQ",
        ] {
            for module in ["socket", "_socket"] {
                assert_eq!(
                    constant(module, name).expect(name).ty,
                    Type::Int,
                    "{module}.{name}"
                );
            }
        }
        // Ancillary-data message types the stdlib's `multiprocessing`
        // reduction layer references (and probes with `hasattr`).
        for name in ["SCM_RIGHTS", "SCM_CREDENTIALS"] {
            for module in ["socket", "_socket"] {
                assert_eq!(
                    constant(module, name).expect(name).ty,
                    Type::Int,
                    "{module}.{name}"
                );
            }
        }
    }

#[test]
    fn alias_modules_share_their_target_tables() {
        for (alias, target) in [
            ("_abc", "abc"),
            ("_datetime", "datetime"),
            ("_locale", "locale"),
            ("_types", "types"),
            ("_typing", "typing"),
            ("_sre", "re"),
            ("_ssl", "ssl"),
            ("posix", "os"),
            ("posixpath", "os.path"),
            ("ntpath", "os.path"),
            ("_frozen_importlib", "importlib"),
            ("_frozen_importlib_external", "importlib.machinery"),
            ("importlib._bootstrap_external", "importlib.machinery"),
            ("_sysconfig", "sysconfig"),
            ("_json", "json"),
            ("_csv", "csv"),
            ("_pickle", "pickle"),
            ("_random", "random"),
            ("_statistics", "statistics"),
            ("_queue", "queue"),
            ("_asyncio", "asyncio"),
            ("_multiprocessing", "multiprocessing"),
            ("_zoneinfo", "zoneinfo"),
            ("_ast", "ast"),
        ] {
            let alias_spec = module(alias).unwrap_or_else(|| panic!("{alias}"));
            let target_spec = module(target).unwrap_or_else(|| panic!("{target}"));
            assert_eq!(alias_spec.name, alias);
            assert!(
                std::ptr::eq(alias_spec.functions, target_spec.functions),
                "{alias}.functions must be the {target} table"
            );
            // `_multiprocessing` extends the shared constant table with the
            // native `SemLock` type the accelerator alone exports, and
            // `_asyncio` with the `Future`/`Task` classes and loop helpers the
            // C accelerator provides; every other alias reuses the target
            // table verbatim.
            if alias != "_multiprocessing" && alias != "_asyncio" {
                assert!(
                    std::ptr::eq(alias_spec.constants, target_spec.constants),
                    "{alias}.constants must be the {target} table"
                );
            }
        }
        // The accelerator adds `SemLock` without exposing it on the package.
        assert!(constant("_multiprocessing", "SemLock").is_some());
        assert!(constant("_multiprocessing", "ProcessError").is_some());
        assert!(constant("multiprocessing", "SemLock").is_none());
        // `_ssl` imports and member access resolve the `ssl` surface the
        // standard library uses (`http.client`, `urllib.request`, `smtplib`).
        let context = function("_ssl", "SSLContext").expect("_ssl.SSLContext");
        assert_eq!((context.min_args, context.max_args), (0, 1));
        assert!(function("_ssl", "_ssl_context_wrap_socket").is_some());
        assert!(constant("_ssl", "SSLSocket").is_some());
        assert!(constant("_ssl", "CERT_REQUIRED").is_some());
        let name = "faulthandler";
        let spec = module(name).unwrap_or_else(|| panic!("{name}"));
        assert!(function(name, "enable").is_some(), "{name}.enable");
        assert!(function(name, "disable").is_some(), "{name}.disable");
        assert!(function(name, "is_enabled").is_some(), "{name}.is_enabled");
        assert!(spec.constants.is_empty(), "{name}");
        // `_suggestions` now declares its real helper.
        let suggestions =
            function("_suggestions", "_generate_suggestions").expect("_suggestions helper");
        assert_eq!(
            (suggestions.min_args, suggestions.max_args, suggestions.ret),
            (2, 2, Type::Any)
        );
        // `runpy` is no longer empty: it declares its real entry points.
        let run_module = function("runpy", "run_module").expect("runpy.run_module");
        assert_eq!((run_module.min_args, run_module.max_args), (1, 4));
        assert_eq!(
            run_module.params,
            &["mod_name", "init_globals", "run_name", "alter_sys"][..]
        );
        let details = function("runpy", "_get_module_details").expect("runpy._get_module_details");
        assert_eq!(
            (details.min_args, details.max_args, details.ret),
            (1, 1, Type::Any)
        );
        // `_get_main_module_details(error=ImportError)` is the 3.14 helper
        // `pdb` calls, with its keyword-only-looking `error` parameter.
        let main_details =
            function("runpy", "_get_main_module_details").expect("runpy._get_main_module_details");
        assert_eq!(
            (
                main_details.min_args,
                main_details.max_args,
                main_details.ret
            ),
            (0, 1, Type::Tuple)
        );
        assert_eq!(main_details.params, &["error"][..]);
        // Every alias is registered exactly once.
        for name in [
            "_abc",
            "_datetime",
            "_locale",
            "_types",
            "_typing",
            "_sre",
            "_ssl",
            "posix",
            "posixpath",
            "ntpath",
            "_frozen_importlib",
            "_frozen_importlib_external",
            "importlib._bootstrap_external",
            "zipimport",
            "_sysconfig",
            "faulthandler",
            "_suggestions",
            "runpy",
            "_json",
            "_csv",
            "_pickle",
            "_random",
            "_statistics",
            "_queue",
            "_asyncio",
            "_multiprocessing",
            "_zoneinfo",
            "_ast",
            // Pre-existing accelerators, kept here to prove they are not
            // registered a second time.
            "_bisect",
            "_heapq",
            "_struct",
            "_sha3",
        ] {
            let count = crate::stdlib::MODULES
                .iter()
                .filter(|spec| spec.name == name)
                .count();
            assert_eq!(count, 1, "{name} must be registered exactly once");
        }
    }

#[test]
    fn module_and_member_names_are_unique() {
        let mut modules: Vec<&str> = crate::stdlib::MODULES
            .iter()
            .map(|spec| spec.name)
            .collect();
        modules.sort_unstable();
        let total = modules.len();
        modules.dedup();
        assert_eq!(modules.len(), total, "duplicate module name in MODULES");
        for spec in crate::stdlib::MODULES {
            let mut functions: Vec<&str> = spec.functions.iter().map(|f| f.name).collect();
            functions.sort_unstable();
            let total = functions.len();
            functions.dedup();
            assert_eq!(
                functions.len(),
                total,
                "duplicate function in {}",
                spec.name
            );
            let mut constants: Vec<&str> = spec.constants.iter().map(|c| c.name).collect();
            constants.sort_unstable();
            let total = constants.len();
            constants.dedup();
            assert_eq!(
                constants.len(),
                total,
                "duplicate constant in {}",
                spec.name
            );
        }
    }

#[test]
    fn unix_signal_termios_and_operator_specs_are_registered() {
        for (name, min, max, ret) in [
            ("signal", 2, 2, Type::Any),
            ("getsignal", 1, 1, Type::Any),
            ("raise_signal", 1, 1, Type::None),
            ("strsignal", 1, 1, Type::Any),
            ("valid_signals", 0, 0, Type::Set),
            ("pthread_sigmask", 2, 2, Type::Set),
            ("alarm", 1, 1, Type::Int),
            ("pause", 0, 0, Type::None),
            ("setitimer", 2, 3, Type::Tuple),
            ("getitimer", 1, 1, Type::Tuple),
            ("siginterrupt", 2, 2, Type::None),
            ("sigpending", 0, 0, Type::Set),
            ("default_int_handler", 2, 2, Type::Never),
        ] {
            let spec = function("_signal", name).unwrap_or_else(|| panic!("_signal.{name}"));
            assert_eq!(
                (spec.min_args, spec.max_args, spec.ret),
                (min, max, ret),
                "_signal.{name}"
            );
            assert!(spec.params.is_empty(), "_signal.{name} is positional-only");
        }
        for name in [
            "SIGHUP",
            "SIGINT",
            "SIGKILL",
            "SIGTERM",
            "SIG_DFL",
            "SIG_IGN",
            "SIG_BLOCK",
            "SIG_SETMASK",
            "ITIMER_REAL",
            "ITIMER_PROF",
            "SIGRTMIN",
            "SIGRTMAX",
            "NSIG",
        ] {
            assert_eq!(
                constant("_signal", name).expect(name).ty,
                Type::Int,
                "{name}"
            );
        }
        assert_eq!(
            constant("_signal", "ItimerError").expect("ItimerError").ty,
            Type::Any
        );

        for (name, arity, ret) in [
            ("tcgetattr", 1, Type::List),
            ("tcsetattr", 3, Type::None),
            ("tcsendbreak", 2, Type::None),
            ("tcdrain", 1, Type::None),
            ("tcflush", 2, Type::None),
            ("tcflow", 2, Type::None),
            ("tcgetwinsize", 1, Type::Tuple),
            ("tcsetwinsize", 2, Type::None),
        ] {
            let spec = function("termios", name).unwrap_or_else(|| panic!("termios.{name}"));
            assert_eq!(
                (spec.min_args, spec.max_args, spec.ret),
                (arity, arity, ret)
            );
        }
        // Every constant the runtime exposes (194 integers) plus `error`.
        let termios = module("termios").expect("termios");
        assert_eq!(termios.constants.len(), 195);
        for &name in &["IGNBRK", "ICANON", "VINTR", "B9600", "TCSANOW", "FIOASYNC"] {
            assert_eq!(
                constant("termios", name).expect(name).ty,
                Type::Int,
                "{name}"
            );
        }
        assert_eq!(constant("termios", "error").expect("error").ty, Type::Any);

        for name in ["and_", "xor"] {
            let spec = function("operator", name).unwrap_or_else(|| panic!("operator.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (2, 2, Type::Any));
        }
        let groupby = function("itertools", "groupby").expect("itertools.groupby");
        assert_eq!((groupby.min_args, groupby.max_args), (1, 2));
        assert_eq!(groupby.params, &["iterable", "key"][..]);
    }

#[test]
    fn array_and_cmath_specs_are_registered() {
        let constructor = function("array", "array").expect("array.array");
        assert_eq!(
            (constructor.min_args, constructor.max_args, constructor.ret),
            (1, 2, Type::Any)
        );
        assert!(
            constructor.dynamic_keywords,
            "array(typecode[, initializer]) forwards keyword names"
        );
        assert_eq!(
            constant("array", "typecodes").expect("typecodes").ty,
            Type::Str
        );

        for name in [
            "acos", "acosh", "asin", "asinh", "atan", "atanh", "cos", "cosh", "exp", "sin", "sinh",
            "sqrt", "tan", "tanh", "log10", "rect",
        ] {
            let spec = function("cmath", name).unwrap_or_else(|| panic!("cmath.{name}"));
            assert_eq!(spec.ret, Type::Complex, "cmath.{name}");
        }
        let log = function("cmath", "log").expect("cmath.log");
        assert_eq!((log.min_args, log.max_args, log.ret), (1, 2, Type::Complex));
        let phase = function("cmath", "phase").expect("cmath.phase");
        assert_eq!(
            (phase.min_args, phase.max_args, phase.ret),
            (1, 1, Type::Float)
        );
        let polar = function("cmath", "polar").expect("cmath.polar");
        assert_eq!(
            (polar.min_args, polar.max_args, polar.ret),
            (1, 1, Type::Tuple)
        );
        let rect = function("cmath", "rect").expect("cmath.rect");
        assert_eq!(
            (rect.min_args, rect.max_args, rect.ret),
            (2, 2, Type::Complex)
        );
        for name in ["isfinite", "isinf", "isnan"] {
            let spec = function("cmath", name).unwrap_or_else(|| panic!("cmath.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (1, 1, Type::Bool));
        }
        let isclose = function("cmath", "isclose").expect("cmath.isclose");
        assert_eq!(
            (isclose.min_args, isclose.max_args, isclose.ret),
            (2, 4, Type::Bool)
        );
        assert!(isclose.dynamic_keywords);
        for (name, ty) in [
            ("pi", Type::Float),
            ("e", Type::Float),
            ("tau", Type::Float),
            ("inf", Type::Float),
            ("nan", Type::Float),
            ("infj", Type::Complex),
            ("nanj", Type::Complex),
        ] {
            assert_eq!(
                constant("cmath", name)
                    .unwrap_or_else(|| panic!("cmath.{name}"))
                    .ty,
                ty,
                "cmath.{name}"
            );
        }
    }

#[test]
    fn compression_xml_and_sqlite_specs_are_registered() {
        for (name, min, max, ret) in [
            ("BZ2Compressor", 0, 1, Type::Any),
            ("BZ2Decompressor", 0, 0, Type::Any),
            ("_bz2_compress", 2, 2, Type::Bytes),
            ("_bz2_flush", 1, 1, Type::Bytes),
            ("_bz2_decompress", 2, 3, Type::Bytes),
            ("_bz2_compressor_init", 1, 2, Type::None),
            ("_bz2_decompressor_init", 1, 1, Type::None),
        ] {
            let spec = function("_bz2", name).unwrap_or_else(|| panic!("_bz2.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
        }
        assert!(module("_bz2").expect("_bz2").constants.is_empty());

        for (name, min, max, ret) in [
            ("LZMACompressor", 0, 4, Type::Any),
            ("LZMADecompressor", 0, 3, Type::Any),
            ("_lzma_compress", 2, 2, Type::Bytes),
            ("_lzma_flush", 1, 1, Type::Bytes),
            ("_lzma_decompress", 2, 3, Type::Bytes),
            ("_lzma_compressor_init", 1, 5, Type::None),
            ("_lzma_decompressor_init", 1, 4, Type::None),
            ("is_check_supported", 1, 1, Type::Bool),
            ("_encode_filter_properties", 1, 1, Type::Bytes),
            ("_decode_filter_properties", 2, 2, Type::Any),
        ] {
            let spec = function("_lzma", name).unwrap_or_else(|| panic!("_lzma.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
        }
        assert_eq!(
            constant("_lzma", "LZMAError").expect("LZMAError").ty,
            Type::Any
        );
        for name in [
            "FORMAT_AUTO",
            "FORMAT_XZ",
            "FORMAT_ALONE",
            "FORMAT_RAW",
            "CHECK_NONE",
            "CHECK_CRC32",
            "CHECK_CRC64",
            "CHECK_SHA256",
            "CHECK_ID_MAX",
            "CHECK_UNKNOWN",
            "FILTER_LZMA1",
            "FILTER_LZMA2",
            "FILTER_DELTA",
            "FILTER_X86",
            "FILTER_POWERPC",
            "FILTER_IA64",
            "FILTER_ARM",
            "FILTER_ARMTHUMB",
            "FILTER_SPARC",
            "MF_HC3",
            "MF_HC4",
            "MF_BT2",
            "MF_BT3",
            "MF_BT4",
            "MODE_FAST",
            "MODE_NORMAL",
            "PRESET_DEFAULT",
            "PRESET_EXTREME",
        ] {
            assert_eq!(constant("_lzma", name).expect(name).ty, Type::Int, "{name}");
        }

        // pyexpat.
        let create = function("pyexpat", "ParserCreate").expect("ParserCreate");
        assert_eq!(
            (create.min_args, create.max_args, create.ret),
            (0, 3, Type::Any)
        );
        assert_eq!(
            create.params,
            &["encoding", "namespace_separator", "intern"][..]
        );
        let error_string = function("pyexpat", "ErrorString").expect("ErrorString");
        assert_eq!(
            (
                error_string.min_args,
                error_string.max_args,
                error_string.ret
            ),
            (1, 1, Type::Str)
        );
        for (name, min, max) in [
            ("_pyexpat_init", 1, 4),
            ("_pyexpat_parse", 2, 3),
            ("_pyexpat_parse_file", 2, 2),
            ("_pyexpat_set_base", 2, 2),
            ("_pyexpat_get_base", 1, 1),
            ("_pyexpat_external_entity_parser_create", 2, 3),
            ("_pyexpat_set_param_entity_parsing", 2, 2),
            ("_pyexpat_use_foreign_dtd", 1, 2),
            ("_pyexpat_get_buffer_text", 1, 1),
            ("_pyexpat_set_buffer_text", 2, 2),
            ("_pyexpat_get_buffer_size", 1, 1),
            ("_pyexpat_set_buffer_size", 2, 2),
            ("_pyexpat_get_buffer_used", 1, 1),
            ("_pyexpat_get_namespace_prefixes", 1, 1),
            ("_pyexpat_set_namespace_prefixes", 2, 2),
            ("_pyexpat_get_ordered_attributes", 1, 1),
            ("_pyexpat_set_ordered_attributes", 2, 2),
            ("_pyexpat_get_specified_attributes", 1, 1),
            ("_pyexpat_set_specified_attributes", 2, 2),
            ("_pyexpat_get_error_code", 1, 1),
            ("_pyexpat_get_current_line", 1, 1),
            ("_pyexpat_get_current_column", 1, 1),
            ("_pyexpat_get_current_byte", 1, 1),
        ] {
            let spec = function("pyexpat", name).unwrap_or_else(|| panic!("pyexpat.{name}"));
            assert_eq!((spec.min_args, spec.max_args), (min, max), "{name}");
        }
        for (name, ty) in [
            ("ExpatError", Type::Any),
            ("error", Type::Any),
            ("XMLParserType", Type::Any),
            ("errors", Type::Any),
            ("model", Type::Any),
            ("EXPAT_VERSION", Type::Str),
            ("version_info", Type::Tuple),
            ("native_encoding", Type::Str),
            ("features", Type::List),
            ("XML_PARAM_ENTITY_PARSING_NEVER", Type::Int),
            ("XML_PARAM_ENTITY_PARSING_UNLESS_STANDALONE", Type::Int),
            ("XML_PARAM_ENTITY_PARSING_ALWAYS", Type::Int),
        ] {
            assert_eq!(
                constant("pyexpat", name).expect(name).ty,
                ty,
                "pyexpat.{name}"
            );
        }

        // sqlite3 / _sqlite3.
        for module_name in ["sqlite3", "_sqlite3"] {
            let connect = function(module_name, "connect").expect("connect");
            assert_eq!(
                (connect.min_args, connect.max_args, connect.ret),
                (0, 8, Type::Any)
            );
            assert!(connect.dynamic_keywords);
            let complete = function(module_name, "complete_statement").expect("complete_statement");
            assert_eq!(
                (complete.min_args, complete.max_args, complete.ret),
                (1, 1, Type::Bool)
            );
            for name in ["Connection", "Cursor"] {
                assert!(
                    function(module_name, name).is_some(),
                    "{module_name}.{name}"
                );
                assert_eq!(
                    constant(module_name, name).expect(name).ty,
                    Type::Any,
                    "{module_name}.{name}"
                );
            }
            for name in [
                "Error",
                "Warning",
                "InterfaceError",
                "DatabaseError",
                "DataError",
                "OperationalError",
                "IntegrityError",
                "InternalError",
                "ProgrammingError",
                "NotSupportedError",
            ] {
                assert_eq!(
                    constant(module_name, name).expect(name).ty,
                    Type::Any,
                    "{module_name}.{name}"
                );
            }
            for name in ["apilevel", "paramstyle", "sqlite_version"] {
                assert_eq!(
                    constant(module_name, name).expect(name).ty,
                    Type::Str,
                    "{module_name}.{name}"
                );
            }
            for name in ["threadsafety", "PARSE_DECLTYPES", "PARSE_COLNAMES"] {
                assert_eq!(
                    constant(module_name, name).expect(name).ty,
                    Type::Int,
                    "{module_name}.{name}"
                );
            }
            assert_eq!(
                constant(module_name, "sqlite_version_info")
                    .expect("sqlite_version_info")
                    .ty,
                Type::Tuple,
                "{module_name}.sqlite_version_info"
            );
        }
        let sqlite = module("sqlite3").expect("sqlite3");
        let accelerator = module("_sqlite3").expect("_sqlite3");
        assert!(std::ptr::eq(sqlite.functions, accelerator.functions));
        assert!(std::ptr::eq(sqlite.constants, accelerator.constants));
    }

#[test]
    fn readline_curses_and_codec_specs_are_registered() {
        for (name, min, max, ret) in [
            ("parse_and_bind", 1, 1, Type::None),
            ("get_line_buffer", 0, 0, Type::Str),
            ("read_history_file", 0, 1, Type::None),
            ("set_completer", 0, 1, Type::None),
            ("get_completer", 0, 0, Type::Any),
            ("get_begidx", 0, 0, Type::Int),
            ("get_completer_delims", 0, 0, Type::Str),
            ("get_current_history_length", 0, 0, Type::Int),
            ("get_history_item", 1, 1, Type::Any),
            ("set_startup_hook", 0, 1, Type::None),
            ("redisplay", 0, 1, Type::None),
        ] {
            let spec = function("readline", name).unwrap_or_else(|| panic!("readline.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
        }
        let backend = constant("readline", "backend").expect("readline.backend");
        assert_eq!(backend.ty, Type::Str);

        let initscr = function("_curses", "initscr").expect("_curses.initscr");
        assert_eq!(
            (initscr.min_args, initscr.max_args, initscr.ret),
            (0, 0, Type::Any)
        );
        let newwin = function("_curses", "newwin").expect("_curses.newwin");
        assert_eq!(
            (newwin.min_args, newwin.max_args, newwin.ret),
            (2, 4, Type::Any)
        );
        let setupterm = function("_curses", "setupterm").expect("_curses.setupterm");
        assert_eq!((setupterm.min_args, setupterm.max_args), (0, 2));
        assert_eq!(setupterm.params, &["term", "fd"][..]);
        for (name, min, max) in [
            ("addstr", 1, 4),
            ("addnstr", 2, 5),
            ("addch", 1, 3),
            ("getstr", 0, 3),
            ("getch", 0, 0),
            ("move", 2, 2),
            ("cbreak", 0, 1),
            ("has_key", 1, 1),
        ] {
            let spec = function("_curses", name).unwrap_or_else(|| panic!("_curses.{name}"));
            assert_eq!((spec.min_args, spec.max_args), (min, max), "{name}");
        }
        for name in [
            "KEY_UP",
            "KEY_RESIZE",
            "KEY_MAX",
            "KEY_F1",
            "KEY_F63",
            "A_BOLD",
            "A_ITALIC",
            "ACS_HLINE",
            "LINES",
            "COLS",
            "COLORS",
            "COLOR_PAIRS",
        ] {
            assert_eq!(
                constant("_curses", name).expect(name).ty,
                Type::Int,
                "_curses.{name}"
            );
        }
        for name in ["error", "window"] {
            assert_eq!(
                constant("_curses", name).expect(name).ty,
                Type::Any,
                "_curses.{name}"
            );
        }

        for module_name in [
            "_codecs_cn",
            "_codecs_jp",
            "_codecs_kr",
            "_codecs_tw",
            "_codecs_hk",
            "_codecs_iso2022",
        ] {
            let getcodec = function(module_name, "getcodec").expect("getcodec");
            assert_eq!(
                (getcodec.min_args, getcodec.max_args, getcodec.ret),
                (1, 1, Type::Any),
                "{module_name}.getcodec"
            );
            assert!(module(module_name).expect(module_name).constants.is_empty());
        }
        let create = function("_multibytecodec", "__create_codec").expect("__create_codec");
        assert_eq!(
            (create.min_args, create.max_args, create.ret),
            (1, 1, Type::Any)
        );
        for name in [
            "MultibyteCodec",
            "MultibyteIncrementalEncoder",
            "MultibyteIncrementalDecoder",
            "MultibyteStreamReader",
            "MultibyteStreamWriter",
        ] {
            assert_eq!(
                constant("_multibytecodec", name).expect(name).ty,
                Type::Any,
                "_multibytecodec.{name}"
            );
        }
    }

#[test]
    fn dbm_backend_specs_are_registered() {
        let gdbm = function("_gdbm", "open").expect("_gdbm.open");
        assert_eq!((gdbm.min_args, gdbm.max_args, gdbm.ret), (1, 3, Type::Any));
        for (name, min, max, ret) in [
            ("_gdbm_close", 1, 1, Type::None),
            ("_gdbm_keys", 1, 1, Type::List),
            ("_gdbm_get", 1, 3, Type::Any),
            ("_gdbm_setdefault", 1, 3, Type::Any),
            ("_gdbm_firstkey", 1, 1, Type::Any),
            ("_gdbm_nextkey", 2, 2, Type::Any),
            ("_gdbm_reorganize", 1, 1, Type::None),
            ("_gdbm_sync", 1, 1, Type::None),
            ("_gdbm_clear", 1, 1, Type::None),
            ("_gdbm_contains", 2, 2, Type::Bool),
            ("_gdbm_len", 1, 1, Type::Int),
            ("_gdbm_bool", 1, 1, Type::Bool),
            ("_gdbm_getitem", 2, 2, Type::Any),
            ("_gdbm_setitem", 3, 3, Type::None),
            ("_gdbm_delitem", 2, 2, Type::None),
            ("_gdbm_enter", 1, 1, Type::Any),
            ("_gdbm_exit", 1, 4, Type::None),
        ] {
            let spec = function("_gdbm", name).unwrap_or_else(|| panic!("_gdbm.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
        }
        assert_eq!(constant("_gdbm", "error").expect("error").ty, Type::Any);
        assert_eq!(
            constant("_gdbm", "open_flags").expect("open_flags").ty,
            Type::Str
        );
        assert_eq!(
            constant("_gdbm", "_GDBM_VERSION")
                .expect("_GDBM_VERSION")
                .ty,
            Type::Tuple
        );

        let dbm = function("_dbm", "open").expect("_dbm.open");
        assert_eq!((dbm.min_args, dbm.max_args, dbm.ret), (1, 3, Type::Any));
        for (name, min, max, ret) in [
            ("_dbm_close", 1, 1, Type::None),
            ("_dbm_keys", 1, 1, Type::List),
            ("_dbm_get", 1, 3, Type::Any),
            ("_dbm_setdefault", 1, 3, Type::Any),
            ("_dbm_clear", 1, 1, Type::None),
            ("_dbm_contains", 2, 2, Type::Bool),
            ("_dbm_len", 1, 1, Type::Int),
            ("_dbm_bool", 1, 1, Type::Bool),
            ("_dbm_getitem", 2, 2, Type::Any),
            ("_dbm_setitem", 3, 3, Type::None),
            ("_dbm_delitem", 2, 2, Type::None),
            ("_dbm_enter", 1, 1, Type::Any),
            ("_dbm_exit", 1, 4, Type::None),
        ] {
            let spec = function("_dbm", name).unwrap_or_else(|| panic!("_dbm.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (min, max, ret));
        }
        assert_eq!(constant("_dbm", "error").expect("error").ty, Type::Any);
        assert_eq!(constant("_dbm", "library").expect("library").ty, Type::Str);
    }

#[test]
    fn hashlib_accelerator_specs_are_registered() {
        for (name, min, max, ret, params) in [
            ("new", 1, 2, Type::Any, &["name", "data"][..]),
            ("md5", 0, 1, Type::Any, &["data"][..]),
            ("sha1", 0, 1, Type::Any, &["data"][..]),
            ("sha224", 0, 1, Type::Any, &["data"][..]),
            ("sha256", 0, 1, Type::Any, &["data"][..]),
            ("sha384", 0, 1, Type::Any, &["data"][..]),
            ("sha512", 0, 1, Type::Any, &["data"][..]),
            ("blake2b", 0, 1, Type::Any, &["data"][..]),
            ("blake2s", 0, 1, Type::Any, &["data"][..]),
            ("sha3_224", 0, 1, Type::Any, &["data"][..]),
            ("sha3_256", 0, 1, Type::Any, &["data"][..]),
            ("sha3_384", 0, 1, Type::Any, &["data"][..]),
            ("sha3_512", 0, 1, Type::Any, &["data"][..]),
            ("shake_128", 0, 1, Type::Any, &["data"][..]),
            ("shake_256", 0, 1, Type::Any, &["data"][..]),
            (
                "pbkdf2_hmac",
                4,
                5,
                Type::Bytes,
                &["hash_name", "password", "salt", "iterations", "dklen"][..],
            ),
            ("compare_digest", 2, 2, Type::Bool, &["a", "b"][..]),
            (
                "hmac_new",
                1,
                3,
                Type::Any,
                &["key", "msg", "digestmod"][..],
            ),
            (
                "hmac_digest",
                3,
                3,
                Type::Bytes,
                &["key", "msg", "digest"][..],
            ),
            ("file_digest", 2, 2, Type::Any, &["fileobj", "digest"][..]),
            ("get_fips_mode", 0, 0, Type::Int, &[][..]),
            ("_is_fips_mode", 0, 0, Type::Bool, &[][..]),
            ("uuid1", 0, 2, Type::Bytes, &["node", "clock_seq"][..]),
            ("uuid4", 0, 0, Type::Bytes, &[][..]),
            ("uuid5", 2, 2, Type::Bytes, &["namespace", "name"][..]),
            ("generate_time_safe", 0, 0, Type::Tuple, &[][..]),
        ] {
            let spec = function("hashlib", name).unwrap_or_else(|| panic!("hashlib.{name}"));
            assert_eq!(
                (spec.min_args, spec.max_args, spec.ret),
                (min, max, ret),
                "hashlib.{name}"
            );
            assert_eq!(spec.params, params, "hashlib.{name}");
        }
        // `usedforsecurity` (and BLAKE2's extra parameters) are accepted as
        // dynamic keywords by the runtime binder.
        for name in [
            "new",
            "md5",
            "sha1",
            "sha224",
            "sha256",
            "sha384",
            "sha512",
            "blake2b",
            "blake2s",
            "sha3_224",
            "sha3_256",
            "sha3_384",
            "sha3_512",
            "shake_128",
            "shake_256",
        ] {
            assert!(
                function("hashlib", name).expect(name).dynamic_keywords,
                "hashlib.{name} accepts usedforsecurity"
            );
        }
        for (name, ty) in [
            ("algorithms_guaranteed", Type::Set),
            ("algorithms_available", Type::Set),
            ("HASH", Type::Any),
            ("HMAC", Type::Any),
            ("openssl_md_meth_names", Type::Set),
            ("UnsupportedDigestmodError", Type::Any),
        ] {
            assert_eq!(
                constant("hashlib", name).expect(name).ty,
                ty,
                "hashlib.{name}"
            );
        }

        // `_hashlib`: named/openssl constructors, HMAC helpers and FIPS.
        for name in [
            "new",
            "hmac_new",
            "hmac_digest",
            "compare_digest",
            "get_fips_mode",
            "_is_fips_mode",
            "pbkdf2_hmac",
            "openssl_md5",
            "openssl_sha1",
            "openssl_sha224",
            "openssl_sha256",
            "openssl_sha384",
            "openssl_sha512",
            "openssl_blake2b512",
            "openssl_blake2s256",
            "openssl_sha3_224",
            "openssl_sha3_256",
            "openssl_sha3_384",
            "openssl_sha3_512",
            "openssl_shake_128",
            "openssl_shake_256",
        ] {
            assert!(
                function("_hashlib", name).is_some(),
                "_hashlib.{name} is declared"
            );
        }
        for name in ["HASH", "HMAC", "UnsupportedDigestmodError"] {
            assert_eq!(
                constant("_hashlib", name).expect(name).ty,
                Type::Any,
                "_hashlib.{name}"
            );
        }
        assert_eq!(
            constant("_hashlib", "openssl_md_meth_names")
                .expect("openssl_md_meth_names")
                .ty,
            Type::Set
        );

        // Per-algorithm accelerators.
        for (module, names) in [
            ("_sha1", &["sha1"][..]),
            ("_sha2", &["sha224", "sha256", "sha384", "sha512"][..]),
            (
                "_sha3",
                &[
                    "sha3_224",
                    "sha3_256",
                    "sha3_384",
                    "sha3_512",
                    "shake_128",
                    "shake_256",
                ][..],
            ),
            ("_md5", &["md5"][..]),
            ("_blake2", &["blake2b", "blake2s"][..]),
        ] {
            for name in names {
                let spec = function(module, name).unwrap_or_else(|| panic!("{module}.{name}"));
                assert_eq!((spec.min_args, spec.max_args, spec.ret), (0, 1, Type::Any));
                assert_eq!(spec.params, &["data"][..]);
            }
        }
        let hmac_new = function("_hmac", "new").expect("_hmac.new");
        assert_eq!(
            (hmac_new.min_args, hmac_new.max_args, hmac_new.ret),
            (1, 3, Type::Any)
        );
        assert_eq!(hmac_new.params, &["key", "msg", "digestmod"][..]);
        let compute_digest = function("_hmac", "compute_digest").expect("_hmac.compute_digest");
        assert_eq!(
            (
                compute_digest.min_args,
                compute_digest.max_args,
                compute_digest.ret
            ),
            (3, 3, Type::Bytes)
        );
        assert_eq!(
            constant("_hmac", "UnknownHashError")
                .expect("UnknownHashError")
                .ty,
            Type::Any
        );
        assert_eq!(constant("_hmac", "HMAC").expect("_hmac.HMAC").ty, Type::Any);
        let time_safe = function("_uuid", "generate_time_safe").expect("_uuid.generate_time_safe");
        assert_eq!(
            (time_safe.min_args, time_safe.max_args, time_safe.ret),
            (0, 0, Type::Tuple)
        );
        for name in ["has_uuid_generate_time_safe", "has_stable_extractable_node"] {
            assert_eq!(
                constant("_uuid", name).expect(name).ty,
                Type::Bool,
                "_uuid.{name}"
            );
        }
        for name in [
            "NAMESPACE_DNS",
            "NAMESPACE_URL",
            "NAMESPACE_OID",
            "NAMESPACE_X500",
        ] {
            assert_eq!(
                constant("_uuid", name).expect(name).ty,
                Type::Str,
                "_uuid.{name}"
            );
        }

        for name in [
            "hashlib", "_hashlib", "_sha1", "_sha2", "_md5", "_blake2", "_hmac", "_uuid",
        ] {
            assert!(module(name).is_some(), "{name} is registered");
        }
    }

#[test]
    fn re_private_submodule_specs_are_registered() {
        // `re._constants` / `re._compiler` / `re._parser` share one constant
        // table (`from ._constants import *` in CPython).
        let constants = module("re._constants").expect("re._constants");
        let compiler = module("re._compiler").expect("re._compiler");
        let parser = module("re._parser").expect("re._parser");
        assert!(constants.functions.is_empty());
        assert!(parser.functions.is_empty());
        assert!(std::ptr::eq(constants.constants, compiler.constants));
        assert!(std::ptr::eq(constants.constants, parser.constants));

        for (name, ty) in [
            ("MAGIC", Type::Int),
            ("MAXREPEAT", Type::Int),
            ("MAXGROUPS", Type::Int),
            ("SRE_FLAG_IGNORECASE", Type::Int),
            ("SRE_FLAG_ASCII", Type::Int),
            ("SRE_INFO_PREFIX", Type::Int),
            ("SRE_INFO_CHARSET", Type::Int),
            ("PatternError", Type::Any),
            ("error", Type::Any),
        ] {
            for module_name in ["re._constants", "re._compiler", "re._parser"] {
                assert_eq!(
                    constant(module_name, name)
                        .unwrap_or_else(|| panic!("{module_name}.{name}"))
                        .ty,
                    ty,
                    "{module_name}.{name}"
                );
            }
        }

        let compile = function("re._compiler", "compile").expect("re._compiler.compile");
        assert_eq!(
            (compile.min_args, compile.max_args, compile.ret),
            (1, 2, Type::Any)
        );
        let isstring = function("re._compiler", "isstring").expect("re._compiler.isstring");
        assert_eq!(
            (isstring.min_args, isstring.max_args, isstring.ret),
            (1, 1, Type::Bool)
        );

        // `re` re-exports the three private namespaces as module values.
        for name in ["_compiler", "_constants", "_parser"] {
            assert_eq!(constant("re", name).expect(name).ty, Type::Any, "re.{name}");
        }
    }

#[test]
    fn importlib_machinery_and_util_specs_cover_pkgutil() {
        for (name, min, max, ret) in [
            ("_install", 1, 1, Type::None),
            ("_path_finder_find_spec", 2, 4, Type::Any),
            ("_path_finder_invalidate_caches", 1, 1, Type::None),
            ("_file_finder_init", 2, usize::MAX, Type::None),
            ("_file_finder_path_hook", 1, usize::MAX, Type::Any),
            ("_file_finder_hook", 1, 1, Type::Any),
            ("_file_finder_find_spec", 2, 3, Type::Any),
            ("_file_finder_invalidate_caches", 1, 1, Type::None),
        ] {
            let spec = function("importlib.machinery", name)
                .unwrap_or_else(|| panic!("importlib.machinery.{name}"));
            assert_eq!(
                (spec.min_args, spec.max_args, spec.ret),
                (min, max, ret),
                "importlib.machinery.{name}"
            );
        }
        for name in [
            "PathFinder",
            "FileFinder",
            "SourcelessFileLoader",
            "AppleFrameworkLoader",
        ] {
            assert_eq!(
                constant("importlib.machinery", name).expect(name).ty,
                Type::Any,
                "{name}"
            );
        }
        assert_eq!(
            constant("importlib.machinery", "_zip_directory_cache")
                .expect("_zip_directory_cache")
                .ty,
            Type::Dict
        );

        let cache_from_source =
            function("importlib.util", "cache_from_source").expect("cache_from_source");
        assert_eq!(
            (
                cache_from_source.min_args,
                cache_from_source.max_args,
                cache_from_source.ret
            ),
            (1, 3, Type::Str)
        );
        assert_eq!(
            cache_from_source.params,
            &["path", "debug_override", "optimization"][..]
        );
        let source_hash = function("importlib.util", "source_hash").expect("source_hash");
        assert_eq!(
            (source_hash.min_args, source_hash.max_args, source_hash.ret),
            (1, 1, Type::Bytes)
        );

        assert_eq!(
            constant("sys", "path_hooks").expect("path_hooks").ty,
            Type::List
        );
        assert_eq!(
            constant("importlib", "_bootstrap").expect("_bootstrap").ty,
            Type::Any
        );
    }

#[test]
    fn queue_exposes_simple_queue_alongside_queue() {
        let queue = function("queue", "Queue").expect("queue.Queue");
        assert_eq!(
            (queue.min_args, queue.max_args, queue.ret),
            (0, 1, Type::Any)
        );
        assert_eq!(queue.params, &["maxsize"][..]);

        // `SimpleQueue()` is unbounded, so it declares no arguments at all.
        let simple = function("queue", "SimpleQueue").expect("queue.SimpleQueue");
        assert_eq!(
            (simple.min_args, simple.max_args, simple.ret),
            (0, 0, Type::Any)
        );
        assert!(simple.params.is_empty());
        assert!(!simple.dynamic_keywords);

        // The `_queue` accelerator shares the module table, so both members
        // resolve there through the same spec entries.
        for name in ["Queue", "SimpleQueue"] {
            assert!(
                std::ptr::eq(
                    function("_queue", name).expect(name),
                    function("queue", name).expect(name),
                ),
                "_queue.{name} must reuse the queue table entry"
            );
        }
    }

#[test]
    fn test_support_compat_members_are_declared() {
        // The `test.support` imports and attributes the runtime serves must
        // resolve through the central table, otherwise the frontend reports
        // `module '<x>' has no attribute '<y>'` while compiling the module.
        for (module_name, member) in [
            ("inspect", "_sentinel"),
            ("inspect", "_static_getmro"),
            ("inspect", "_get_dunder_dict_of_class"),
            ("sys", "_jit"),
            ("sys", "unraisablehook"),
            ("sys", "is_remote_debug_enabled"),
            ("sys", "set_int_max_str_digits"),
            ("threading", "stack_size"),
            ("time", "get_clock_info"),
            ("types", "coroutine"),
            ("warnings", "_filters_mutated"),
            ("warnings", "_get_filters"),
            ("asyncio", "events"),
        ] {
            assert!(
                function(module_name, member).is_some() || constant(module_name, member).is_some(),
                "{module_name}.{member} must be declared"
            );
        }
        // `faulthandler`'s enable/disable/is_enabled state machine.
        for member in ["enable", "disable", "is_enabled"] {
            assert!(
                function("faulthandler", member).is_some(),
                "faulthandler.{member} must be declared"
            );
        }
        // `os.waitstatus_to_exitcode(status)` and the nested policy module.
        assert!(function("os", "waitstatus_to_exitcode").is_some());
        assert!(module("asyncio.events").is_some());
        assert!(constant("asyncio.events", "_event_loop_policy").is_some());
    }

#[test]
    fn misc_central_gap_specs_are_declared() {
        // Distribution draws and the float scaling helper.
        for name in ["gauss", "normalvariate"] {
            let spec = function("random", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (0, 2), "random.{name}");
            assert_eq!(spec.params, &["mu", "sigma"][..]);
            assert_eq!(spec.ret, Type::Float);
        }
        let ldexp = function("math", "ldexp").expect("math.ldexp");
        assert_eq!((ldexp.min_args, ldexp.max_args), (2, 2));
        assert_eq!(ldexp.ret, Type::Float);

        // Sequence helpers.
        for name in ["contains", "countOf"] {
            let spec = function("operator", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (2, 2), "operator.{name}");
        }
        assert_eq!(function("operator", "contains").unwrap().ret, Type::Bool);
        assert_eq!(function("operator", "countOf").unwrap().ret, Type::Int);
        assert!(function("_operator", "contains").is_some());
        assert!(function("_operator", "countOf").is_some());

        // Constants.
        assert_eq!(
            constant("os.path", "supports_unicode_filenames")
                .expect("supports_unicode_filenames")
                .ty,
            Type::Bool
        );
        assert_eq!(
            constant("sys", "maxunicode").expect("maxunicode").ty,
            Type::Int
        );
        assert_eq!(
            constant("locale", "ALT_DIGITS").expect("ALT_DIGITS").ty,
            Type::Int
        );

        // The semaphore classes and their native method bodies.
        for name in ["Semaphore", "BoundedSemaphore"] {
            let spec = function("threading", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (0, 1), "threading.{name}");
            assert_eq!(spec.params, &["value"][..]);
        }
        for (name, max_args) in [
            ("_semaphore_init", 2),
            ("_semaphore_bounded_init", 2),
            ("_semaphore_acquire", 3),
            ("_semaphore_release", 2),
            ("_semaphore_enter", 1),
            ("_semaphore_exit", 4),
            ("_semaphore_value", 1),
            ("_semaphore_initial", 1),
            ("_semaphore_repr", 1),
        ] {
            let spec = function("threading", name).expect(name);
            assert_eq!(spec.max_args, max_args, "threading.{name}");
            assert_eq!(spec.min_args, 1, "threading.{name} keeps self required");
        }
        assert!(function("threading", "excepthook").is_some());
        assert!(function("threading", "__excepthook__").is_some());
        assert_eq!(constant("threading", "_dangling").unwrap().ty, Type::List);
        // `Thread` binds the full reduced slot layout, including the
        // CPython-compatible `context` keyword.
        let thread = function("threading", "Thread").expect("threading.Thread");
        assert_eq!((thread.min_args, thread.max_args), (0, 6));
        assert_eq!(
            thread.params,
            &["target", "args", "name", "daemon", "kwargs", "context"][..]
        );

        // The error-handler registry removal hook.
        let unregister = function("_codecs", "_unregister_error").expect("_unregister_error");
        assert_eq!((unregister.min_args, unregister.max_args), (1, 1));
        assert_eq!(unregister.ret, Type::Bool);
    }
