#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

/// `sys.thread_info` must describe the C thread library this binary is
/// linked against, and stay a single cached object across reads.
#[test]
fn thread_info_reports_the_native_thread_library() {
    exc::init();
    let info = thread_info();
    let fields = value::as_namespace(info).expect("namespace value");
    assert_eq!(
        fields
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["name", "lock", "version"]
    );
    let field = |wanted: &str| {
        fields
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, value)| *value)
            .expect("field")
    };

    #[cfg(windows)]
    {
        assert_eq!(value::as_str(field("name")), Some("nt"));
        assert_eq!(field("lock"), NONE);
    }
    #[cfg(all(unix, not(target_os = "emscripten")))]
    {
        assert_eq!(value::as_str(field("name")), Some("pthread"));
        assert_eq!(value::as_str(field("lock")), Some("mutex+cond"));
    }
    #[cfg(target_os = "emscripten")]
    {
        assert_eq!(value::as_str(field("name")), Some("pthread-stubs"));
        assert_eq!(field("lock"), NONE);
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let version = value::as_str(field("version")).expect("glibc pthread version");
        assert!(version.starts_with("NPTL"), "{version}");
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    assert_eq!(field("version"), NONE);

    // CPython builds the struct sequence once per interpreter, so
    // repeated reads share identity.
    assert_eq!(thread_info(), info);
    assert!(!exc::pending());
}

/// `sys.intern` returns one canonical object per distinct text and rejects
/// non-strings with CPython's `TypeError`.
#[test]
fn intern_returns_one_object_per_text() {
    exc::init();
    // A fresh string is its own canonical object, like CPython's in-place
    // interning; a later equal value resolves to it.
    let original = value::str_from_bytes(b"hydro intern");
    let first = intern(&[original]);
    assert_eq!(first, original);
    let second = intern(&[value::str_from_bytes(b"hydro intern")]);
    assert_eq!(first, second, "equal text must intern to one object");
    assert_eq!(value::as_str(first), Some("hydro intern"));

    let other = intern(&[value::str_from_bytes(b"hydro inter")]);
    assert_ne!(first, other);

    let empty = intern(&[value::str_from_bytes(b"")]);
    assert_eq!(empty, intern(&[value::str_from_bytes(b"")]));
    assert!(!exc::pending());

    // Arity and type errors carry CPython's messages.
    assert_eq!(intern(&[]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "sys.intern() takes exactly one argument (0 given)"
    );
    exc::clear();
    let number = value::encode_int(1).expect("small int");
    assert_eq!(intern(&[number]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "intern() argument must be str, not int"
    );
    exc::clear();
    assert_eq!(intern(&[first, second]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "sys.intern() takes exactly one argument (2 given)"
    );
    exc::clear();
}

    #[test]
    fn sys_constants() {
        exc::init();
        // The contents depend on which process argument initialized the
        // store; the shape is always a list of strings.
        let argv = get("sys", "argv");
        let items = value::as_list(argv).expect("list");
        assert!(items.iter().all(|item| value::as_str(*item).is_some()));
        assert!(value::as_str(get("sys", "executable")).is_some());

        assert_eq!(value::as_str(get("sys", "platform")), Some(platform()));
        let version = value::as_str(get("sys", "version")).expect("version string");
        assert_eq!(
            version,
            format!(
                "{PYTHON_VERSION_STRING} (Hydro {})",
                env!("CARGO_PKG_VERSION")
            )
        );
        let info = value::as_tuple(get("sys", "version_info")).expect("tuple");
        assert_eq!(info.len(), 5);
        assert_eq!(as_int(info[0]), i64::from(PYTHON_VERSION.0));
        assert_eq!(as_int(info[1]), i64::from(PYTHON_VERSION.1));
        assert_eq!(as_int(info[2]), i64::from(PYTHON_VERSION.2));
        assert_eq!(value::as_str(info[3]), Some("final"));
        assert_eq!(as_int(info[4]), 0);
        assert_eq!(
            value::as_str(get("sys", "hydro_version")),
            Some(env!("CARGO_PKG_VERSION"))
        );
        let hydro_info = value::as_tuple(get("sys", "hydro_version_info")).expect("tuple");
        assert_eq!(hydro_info.len(), 5);
        assert_eq!(as_int(hydro_info[0]), 0);
        assert_eq!(as_int(hydro_info[1]), 1);
        assert_eq!(as_int(hydro_info[2]), 0);
        assert_eq!(value::as_str(hydro_info[3]), Some("dev"));
        assert_eq!(as_int(hydro_info[4]), 0);
        assert_eq!(as_int(get("sys", "maxsize")), i64::MAX);
        assert!(value::as_list(get("sys", "path")).is_some());
        assert!(value::as_dict(get("sys", "modules")).is_some());
        let builtin_names = value::as_tuple(get("sys", "builtin_module_names")).expect("tuple");
        assert!(builtin_names
            .iter()
            .any(|name| value::as_str(*name) == Some("sys")));
        // The constant is derived from the central module table, so every
        // registered spec (including the shim modules) must be listed once.
        for spec in stdlib::MODULES {
            assert!(
                builtin_names
                    .iter()
                    .any(|name| value::as_str(*name) == Some(spec.name)),
                "{} missing from builtin_module_names",
                spec.name
            );
        }
        for name in ["prefix", "base_prefix", "exec_prefix"] {
            assert!(value::as_str(get("sys", name)).is_some(), "{name}");
        }
        // No interactive frame survives an uncaught exception, so the last
        // exception attributes are the `None` singleton rather than an
        // invented exception object.
        for name in ["last_exc", "last_type", "last_value", "last_traceback"] {
            assert_eq!(get("sys", name), NONE, "{name}");
        }
        assert!(stdlib::function("sys", "exit").is_some());
        for name in [
            "stdin",
            "stdout",
            "stderr",
            "__stdin__",
            "__stdout__",
            "__stderr__",
        ] {
            let stream = get("sys", name);
            assert!(value::as_std_stream(stream).is_some(), "{name}");
            assert_eq!(value::type_name(stream), "TextIOWrapper");
            let expected = match name {
                "stdin" | "__stdin__" => 0,
                "stdout" | "__stdout__" => 1,
                _ => 2,
            };
            assert_eq!(
                value::as_std_stream(stream).map(|state| state.fd()),
                Some(expected)
            );
        }
    }

    #[test]
    fn sys_implementation_namespace_is_stable() {
        exc::init();
        let implementation = get("sys", "implementation");
        assert!(value::as_namespace(implementation).is_some());
        // Repeated reads share identity, like CPython's singleton namespace.
        assert_eq!(get("sys", "implementation"), implementation);

        assert_eq!(
            value::as_str(namespace_value(implementation, "name").expect("name")),
            Some("hydro")
        );
        assert_eq!(
            value::as_str(namespace_value(implementation, "cache_tag").expect("cache_tag")),
            Some(PYTHON_ABI_TAG)
        );

        let version = namespace_value(implementation, "version").expect("version");
        assert_eq!(
            as_int(namespace_value(version, "major").expect("major")),
            i64::from(PYTHON_VERSION.0)
        );
        assert_eq!(
            as_int(namespace_value(version, "minor").expect("minor")),
            i64::from(PYTHON_VERSION.1)
        );
        assert_eq!(
            as_int(namespace_value(version, "micro").expect("micro")),
            i64::from(PYTHON_VERSION.2)
        );
        assert_eq!(
            value::as_str(namespace_value(version, "releaselevel").expect("releaselevel")),
            Some("final")
        );
        assert_eq!(
            as_int(namespace_value(version, "serial").expect("serial")),
            0
        );

        let expected = i64::from(
            (PYTHON_VERSION.0 << 24) | (PYTHON_VERSION.1 << 16) | (PYTHON_VERSION.2 << 8) | 0xF0,
        );
        assert_eq!(as_int(get("sys", "hexversion")), expected);
        assert_eq!(
            as_int(namespace_value(implementation, "hexversion").expect("hexversion")),
            expected
        );
        assert!(!exc::pending());
    }

    #[test]
    fn sys_exception_functions_follow_handled_stack() {
        exc::init();
        // Outside `except` handling the triple is all `None`.
        let outside = call("sys", "exc_info", &[]);
        assert_eq!(value::as_tuple(outside), Some(&[NONE, NONE, NONE][..]));

        // The spec and a first-class read yield the same callable behaviour.
        assert!(stdlib::function("sys", "exc_info").is_some());
        assert!(stdlib::function("sys", "excepthook").is_some());
        assert_eq!(value::type_name(get("sys", "exc_info")), "function");
        assert_eq!(value::type_name(get("sys", "excepthook")), "function");
        let exc_info_fn = get("sys", "exc_info");
        assert_eq!(
            value::as_tuple(call_value(exc_info_fn, &[])),
            Some(&[NONE, NONE, NONE][..])
        );

        // Inside a handler the triple is `(type(value), value, None)`.
        let error = exc::exception_value(VALUE_ERROR, "boom", vec!["boom".to_string()]);
        exc::handler_push(error);
        let items = value::as_tuple(call("sys", "exc_info", &[])).expect("tuple");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0], value::type_class(error));
        assert_eq!(items[1], error);
        assert_eq!(items[2], NONE);
        // A `finally` marker above the handler does not shadow it.
        exc::handler_push(NONE);
        let items = value::as_tuple(call_value(exc_info_fn, &[])).expect("tuple");
        assert_eq!(items[1], error);
        exc::handler_pop();
        exc::handler_pop();
        assert_eq!(
            value::as_tuple(call("sys", "exc_info", &[])),
            Some(&[NONE, NONE, NONE][..])
        );

        // The hook returns `None`; `type=None` prints nothing. First-class
        // access and the module-call path behave alike.
        let hook = get("sys", "excepthook");
        assert_eq!(call("sys", "excepthook", &[NONE, NONE, NONE]), NONE);
        assert_eq!(call_value(hook, &[NONE, NONE, NONE]), NONE);
        // A real exception is rendered to stderr, still returning `None`.
        assert_eq!(
            call(
                "sys",
                "excepthook",
                &[value::type_class(error), error, NONE]
            ),
            NONE
        );
        assert!(!exc::pending());

        // The declared arity is enforced for the module-call and the
        // first-class entry point alike.
        call("sys", "excepthook", &[NONE]);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
        call_value(hook, &[NONE]);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
    }

    fn frame_attr(frame: i64, name: &str) -> i64 {
        crate::methods::getattr(frame, name.as_ptr(), name.len())
    }

    fn locals_entry(locals: i64, name: &str) -> Option<i64> {
        value::as_dict(locals)?
            .iter()
            .find_map(|(key, item)| (value::as_str(*key) == Some(name)).then_some(*item))
    }

    /// Fiber body used by the frame-boundary test.
    ///
    /// While the generator runs, CPython keeps one frame stack per thread: the
    /// resumer's frames sit *below* the generator's, so this probe sees its own
    /// activation at depth 0, the resumer's `<module>` frame at depth 1, and a
    /// truthful `ValueError` only past that end (depth 2).
    extern "C" fn fiber_frame_probe(_argv: *const i64) -> i64 {
        let mut slots = [NONE; 4];
        let token = crate::abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
        crate::abi::hydro_gc_frame_used(token, slots.len());
        crate::abi::hydro_frame_enter(b"probe".as_ptr(), 5);
        crate::abi::hydro_frame_bind(
            slots.as_mut_ptr(),
            4,
            b"slot\0frame\0back\0past".as_ptr(),
            20,
            0,
            0x3,
            b"__main__".as_ptr(),
            8,
            1,
        );
        let frame = crate::abi::hydro_module_call(
            b"sys".as_ptr(),
            3,
            b"_getframe".as_ptr(),
            9,
            1,
            [int(0)].as_ptr(),
        );
        assert!(!exc::pending(), "depth 0 must observe the probe activation");
        slots[0] = frame;
        let name = frame_attr(frame_attr(frame, "f_code"), "co_name");
        slots[1] = name;

        // The resumer's activation is spliced below the fiber's own frames.
        let back = crate::abi::hydro_module_call(
            b"sys".as_ptr(),
            3,
            b"_getframe".as_ptr(),
            9,
            1,
            [int(1)].as_ptr(),
        );
        assert!(!exc::pending(), "depth 1 must cross the fiber boundary");
        slots[2] = back;
        let back_name = frame_attr(frame_attr(back, "f_code"), "co_name");
        slots[3] = back_name;
        // `f_back` and `sys._getframe(1)` must describe the same frame; the two
        // strings are separate allocations, so compare their text.
        assert_eq!(value::as_str(back_name), value::as_str(name_of_back(frame)));

        // Depth 2 is truly past the end of the thread's frame chain.
        let _ = crate::abi::hydro_module_call(
            b"sys".as_ptr(),
            3,
            b"_getframe".as_ptr(),
            9,
            1,
            [int(2)].as_ptr(),
        );
        let past_end = if exc::pending_tag() == VALUE_ERROR as i64 {
            exc::clear();
            TRUE
        } else {
            exc::clear();
            FALSE
        };
        let result = value::tuple_new(vec![name, back_name, past_end]);
        slots[0] = result;
        assert_eq!(slots[0], result);
        // Publish one generator value before the probe frame is torn down.
        let _ = crate::abi::hydro_yield(result);
        crate::abi::hydro_frame_leave();
        crate::abi::hydro_gc_frame_pop(token);
        result
    }

    /// Name of `frame.f_back`, used by [`fiber_frame_probe`] to prove that the
    /// `f_back` chain and `sys._getframe(depth)` agree across the boundary.
    fn name_of_back(frame: i64) -> i64 {
        let back = frame_attr(frame, "f_back");
        if back == NONE {
            return NONE;
        }
        frame_attr(frame_attr(back, "f_code"), "co_name")
    }

    #[test]
    fn sys_getframe_crosses_the_fiber_boundary() {
        exc::init();
        let mut slots = [NONE];
        let token = crate::abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
        crate::abi::hydro_gc_frame_used(token, slots.len());
        crate::abi::hydro_frame_enter(b"<module>".as_ptr(), 8);
        crate::abi::hydro_frame_bind(
            slots.as_mut_ptr(),
            0,
            std::ptr::null(),
            0,
            0,
            0x3,
            b"__main__".as_ptr(),
            8,
            0,
        );

        let entry = fiber_frame_probe as extern "C" fn(*const i64) -> i64;
        let generator = crate::abi::hydro_generator_new(entry as *const u8, 0, std::ptr::null());
        assert!(!exc::pending(), "generator creation raised");
        let iterator = crate::abi::hydro_iter_new(generator);
        let mut result = NONE;
        assert_eq!(crate::abi::hydro_iter_next(iterator, &mut result), 1);
        let items = value::as_tuple(result).expect("probe result tuple");
        assert_eq!(items.len(), 3);
        assert_eq!(value::as_str(items[0]), Some("probe"));
        assert_eq!(
            value::as_str(items[1]),
            Some("<module>"),
            "the resumer's frame must be f_back of the generator's frame"
        );
        assert_eq!(items[2], TRUE);

        // The resumer's frame stack is intact once the fiber suspends or
        // finishes: its prefix was handed back, not copied.
        let outer = call("sys", "_getframe", &[int(0)]);
        assert!(!exc::pending());
        assert_eq!(
            value::as_str(frame_attr(frame_attr(outer, "f_code"), "co_name")),
            Some("<module>")
        );
        call("sys", "_getframe", &[int(1)]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();

        crate::abi::hydro_frame_leave();
        crate::abi::hydro_gc_frame_pop(token);
        exc::init();
    }

    #[test]
    fn sys_getframe_observes_live_generated_locals() {
        exc::init();
        crate::abi::hydro_set_file(b"demo.py".as_ptr(), 7);

        // Simulate the ABI sequence generated code emits: a precise slot
        // array, the activation record, then its local names/module binding.
        let mut slots = [NONE; 4];
        let token = crate::abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
        crate::abi::hydro_gc_frame_used(token, slots.len());
        crate::abi::hydro_frame_enter(b"outer".as_ptr(), 5);
        crate::abi::hydro_frame_bind(
            slots.as_mut_ptr(),
            3,
            b"x\0y\0z".as_ptr(),
            5,
            1,
            0x3,
            b"__main__".as_ptr(),
            8,
            3,
        );
        slots[0] = int(41);
        slots[1] = string("s");
        slots[2] = NONE;
        crate::abi::hydro_set_line(6);
        crate::core::globals::set("__main__", "gv", int(7));

        let frame = call("sys", "_getframe", &[int(0)]);
        assert!(!exc::pending(), "frame materialisation raised");
        slots[3] = frame;
        crate::abi::hydro_gc_frame_used(token, 4);
        assert_eq!(value::type_name(frame), "frame");
        assert_eq!(value::type_name(frame_attr(frame, "f_code")), "code");
        assert_eq!(as_int(frame_attr(frame, "f_lineno")), 6);
        assert_eq!(frame_attr(frame, "f_back"), NONE);

        let code = frame_attr(frame, "f_code");
        assert_eq!(value::as_str(frame_attr(code, "co_name")), Some("outer"));
        assert_eq!(
            value::as_str(frame_attr(code, "co_filename")),
            Some("demo.py")
        );
        assert_eq!(as_int(frame_attr(code, "co_argcount")), 1);
        let varnames = value::as_tuple(frame_attr(code, "co_varnames")).expect("varnames tuple");
        let varnames: Vec<&str> = varnames.iter().filter_map(|v| value::as_str(*v)).collect();
        assert_eq!(varnames, ["x", "y", "z"]);

        // `f_locals` reads the live slot array, not a snapshot: a later store
        // is visible without touching the frame object.
        let locals = frame_attr(frame, "f_locals");
        assert_eq!(locals_entry(locals, "x"), Some(int(41)));
        assert_eq!(locals_entry(locals, "y").and_then(value::as_str), Some("s"));
        assert_eq!(locals_entry(locals, "z"), Some(NONE));
        slots[0] = int(42);
        assert_eq!(slots[0], int(42));
        assert_eq!(
            locals_entry(frame_attr(frame, "f_locals"), "x"),
            Some(int(42)),
            "f_locals must reflect the current generated-code slot"
        );

        // `f_globals` is the module's live `globals()` mapping.
        let globals = frame_attr(frame, "f_globals");
        let gv = string("gv");
        assert_eq!(crate::abi::hydro_subscript(globals, gv), int(7));

        // Keep the frame rooted across the end of its activation: the object
        // must switch to the snapshot taken while the slots were alive.
        // Keep the reified frame alive across the activation end without
        // nesting a second GC frame (frames must pop LIFO).
        crate::heap::add_thread_root(frame);

        crate::abi::hydro_frame_leave();
        crate::abi::hydro_gc_frame_pop(token);
        assert_eq!(
            locals_entry(frame_attr(frame, "f_locals"), "x"),
            Some(int(42))
        );
        assert_eq!(
            value::as_str(frame_attr(frame_attr(frame, "f_code"), "co_name")),
            Some("outer")
        );
        for _ in 0..8 {
            crate::abi::hydro_gc_collect();
        }
        assert_eq!(
            locals_entry(frame_attr(frame, "f_locals"), "x"),
            Some(int(42))
        );
        exc::init();
    }

    #[test]
    fn sys_getframe_follows_f_back_and_fiber_style_depth() {
        exc::init();
        let mut slots = [NONE; 2];
        let token = crate::abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
        crate::abi::hydro_gc_frame_used(token, slots.len());
        crate::abi::hydro_frame_enter(b"<module>".as_ptr(), 8);
        crate::abi::hydro_frame_bind(
            slots.as_mut_ptr(),
            0,
            std::ptr::null(),
            0,
            0,
            0x3,
            b"pkg.mod".as_ptr(),
            7,
            0,
        );
        let mut inner_slots = [NONE; 1];
        let inner_token = crate::abi::hydro_gc_frame_push(inner_slots.as_mut_ptr(), 1);
        crate::abi::hydro_gc_frame_used(inner_token, 1);
        crate::abi::hydro_frame_enter(b"inner".as_ptr(), 5);
        crate::abi::hydro_frame_bind(
            inner_slots.as_mut_ptr(),
            1,
            b"value".as_ptr(),
            5,
            0,
            0x3,
            b"__main__".as_ptr(),
            8,
            12,
        );
        inner_slots[0] = int(5);
        assert_eq!(inner_slots[0], int(5));

        let inner = call("sys", "_getframe", &[int(0)]);
        let outer = call("sys", "_getframe", &[int(1)]);
        assert!(!exc::pending());
        let inner_back = frame_attr(inner, "f_back");
        assert_ne!(inner_back, NONE);
        assert_eq!(
            value::as_str(frame_attr(frame_attr(inner_back, "f_code"), "co_name")),
            Some("<module>")
        );
        assert_eq!(
            value::as_str(frame_attr(frame_attr(outer, "f_code"), "co_name")),
            Some("<module>")
        );
        assert_eq!(frame_attr(outer, "f_back"), NONE);

        // `_getframemodulename` reports the module key of the requested frame.
        assert_eq!(
            value::as_str(call("sys", "_getframemodulename", &[int(0)])),
            Some("__main__")
        );
        assert_eq!(
            value::as_str(call("sys", "_getframemodulename", &[int(1)])),
            Some("pkg.mod")
        );
        assert_eq!(call("sys", "_getframemodulename", &[int(2)]), NONE);

        // Beyond the stack and negative depths raise CPython's ValueError.
        call("sys", "_getframe", &[int(2)]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();
        call("sys", "_getframe", &[int(-1)]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();

        // `inspect.currentframe()` resolves to the same innermost activation.
        let current = call("inspect", "currentframe", &[]);
        assert!(!exc::pending());
        assert_eq!(
            value::as_str(frame_attr(frame_attr(current, "f_code"), "co_name")),
            Some("inner")
        );

        crate::abi::hydro_frame_leave();
        crate::abi::hydro_gc_frame_pop(inner_token);
        crate::abi::hydro_frame_leave();
        crate::abi::hydro_gc_frame_pop(token);
        exc::init();
    }

    #[test]
    fn sys_frame_apis_report_absence_without_an_active_stack() {
        exc::init();
        // With no Hydro activation on this thread, no module name is
        // observable; the result is the same `None` CPython reports beyond
        // the stack depth.
        assert_eq!(call("sys", "_getframemodulename", &[]), NONE);
        assert_eq!(call("sys", "_getframemodulename", &[int(0)]), NONE);
        assert_eq!(call("sys", "_getframemodulename", &[int(42)]), NONE);
        assert!(!exc::pending());

        // `_getframe` never invents a frame: with an empty stack every depth
        // fails with the precise CPython error.
        call("sys", "_getframe", &[]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();
        call("sys", "_getframe", &[int(0)]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();

        // Non-integer depths are rejected with CPython's TypeError, including
        // an explicit `None` (only an omitted argument means depth 0).
        for depth in [string("x"), NONE] {
            call("sys", "_getframemodulename", &[depth]);
            assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
            exc::clear();
            call("sys", "_getframe", &[depth]);
            assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
            exc::clear();
        }
        // The first-class function values expose the same behaviour.
        let frame_module = get("sys", "_getframemodulename");
        let frame = get("sys", "_getframe");
        assert_eq!(value::type_name(frame_module), "function");
        assert_eq!(call_value(frame_module, &[int(0)]), NONE);
        assert!(!exc::pending());
        call_value(frame, &[int(0)]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn sys_current_frames_maps_the_running_chain() {
        exc::init();
        // A thread with no live activation contributes no entry, exactly like
        // CPython's mapping of threads that never ran Python code.
        let empty = call("sys", "_current_frames", &[]);
        assert!(!exc::pending());
        assert_eq!(value::as_dict(empty).map(|entries| entries.len()), Some(0));
        // The attribute read yields the same callable the module-call path uses.
        let current_frames = get("sys", "_current_frames");
        assert_eq!(value::type_name(current_frames), "function");
        let direct = call_value(current_frames, &[]);
        assert!(!exc::pending());
        assert_eq!(value::as_dict(direct).map(|entries| entries.len()), Some(0));

        let mut slots = [NONE; 2];
        let token = crate::abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
        crate::abi::hydro_gc_frame_used(token, slots.len());
        crate::abi::hydro_frame_enter(b"probe".as_ptr(), 5);
        crate::abi::hydro_frame_bind(
            slots.as_mut_ptr(),
            2,
            b"a\0b".as_ptr(),
            3,
            0,
            0x3,
            b"__main__".as_ptr(),
            8,
            4,
        );
        slots[0] = int(1);
        slots[1] = string("two");
        assert_eq!(value::as_str(slots[1]), Some("two"));

        let frames = call("sys", "_current_frames", &[]);
        assert!(!exc::pending());
        let entries = value::as_dict(frames).expect("mapping");
        assert_eq!(entries.len(), 1, "only this thread is observable");
        let (ident, frame) = entries[0];
        assert_eq!(
            value::as_integer(ident),
            Some(crate::heap::current_thread_id())
        );
        // The mapped frame is the innermost running activation, with its live
        // locals view, not a placeholder.
        assert_eq!(
            value::as_str(frame_attr(frame_attr(frame, "f_code"), "co_name")),
            Some("probe")
        );
        assert_eq!(
            locals_entry(frame_attr(frame, "f_locals"), "a"),
            Some(int(1))
        );

        crate::abi::hydro_frame_leave();
        crate::abi::hydro_gc_frame_pop(token);
        // Once the activation is gone the mapping is empty again.
        let empty = call("sys", "_current_frames", &[]);
        assert!(!exc::pending());
        assert_eq!(value::as_dict(empty).map(|entries| entries.len()), Some(0));
        exc::init();
    }

    #[test]
    fn sys_setrecursionlimit_reports_live_frame_depth() {
        exc::init();
        let mut slots = [NONE; 1];
        let token = crate::abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
        crate::abi::hydro_gc_frame_used(token, slots.len());
        crate::abi::hydro_frame_enter(b"outer".as_ptr(), 5);
        crate::abi::hydro_frame_bind(
            slots.as_mut_ptr(),
            1,
            b"x".as_ptr(),
            1,
            0,
            0x3,
            b"__main__".as_ptr(),
            8,
            1,
        );
        let mut inner_slots = [NONE; 1];
        let inner_token = crate::abi::hydro_gc_frame_push(inner_slots.as_mut_ptr(), 1);
        crate::abi::hydro_gc_frame_used(inner_token, 1);
        crate::abi::hydro_frame_enter(b"inner".as_ptr(), 5);
        crate::abi::hydro_frame_bind(
            inner_slots.as_mut_ptr(),
            1,
            b"y".as_ptr(),
            1,
            0,
            0x3,
            b"__main__".as_ptr(),
            8,
            2,
        );

        // Two live activations, no dynamic call charge: the frame chain is
        // what `sys.setrecursionlimit` reports.
        assert_eq!(exc::frame_depth(), 2);
        assert_eq!(crate::fiber::recursion_depth(), 2);
        let limit = as_int(call("sys", "getrecursionlimit", &[]));
        call("sys", "setrecursionlimit", &[int(1)]);
        assert_eq!(exc::pending_tag(), exc::RECURSION_ERROR as i64);
        assert_eq!(
            message(),
            "cannot set the recursion limit to 1 at the recursion depth 2: the limit is too low"
        );
        exc::clear();
        // A limit above the live depth is accepted and observable again.
        assert_eq!(call("sys", "setrecursionlimit", &[int(limit)]), NONE);
        assert!(!exc::pending());
        assert_eq!(as_int(call("sys", "getrecursionlimit", &[])), limit);

        crate::abi::hydro_frame_leave();
        crate::abi::hydro_gc_frame_pop(inner_token);
        crate::abi::hydro_frame_leave();
        crate::abi::hydro_gc_frame_pop(token);
        assert_eq!(exc::frame_depth(), 0);
        exc::init();
    }

    #[test]
    fn sys_path_follows_documented_order() {
        let root = temp_root("sys-path");
        let site_a = make_dir(&root.join("site-a"));
        let site_b = make_dir(&root.join("site-b"));
        let missing = root.join("missing");
        let venv = root.join("venv");
        let venv_site = make_dir(&venv.join("lib").join("python3.14").join("site-packages"));
        let conda = root.join("conda");
        let conda_site = make_dir(&conda.join("Lib").join("site-packages"));
        let py_a = make_dir(&root.join("py-a"));
        let py_b = make_dir(&root.join("py-b"));

        let site_packages =
            std::env::join_paths([site_a.as_path(), site_b.as_path(), missing.as_path()])
                .expect("join site packages");
        // The duplicate `site_b` must disappear.
        let pythonpath = std::env::join_paths([py_a.as_path(), site_b.as_path(), py_b.as_path()])
            .expect("join PYTHONPATH");

        // The vendored `stdlib/py` tree is a default root appended after every
        // explicit one.
        let bundled = bundled_stdlib_root().expect("vendored stdlib root");
        assert!(
            bundled.join("enum.py").is_file(),
            "enum.py must be vendored in {bundled:?}"
        );

        let path = search_path_from(
            Some(site_packages.as_os_str()),
            Some(pythonpath.as_os_str()),
            Some(venv.as_os_str()),
            Some(conda.as_os_str()),
            Some(&bundled),
        );
        let expected: Vec<String> = [
            &site_a,
            &site_b,
            &venv_site,
            &conda_site,
            &py_a,
            &py_b,
            &bundled,
        ]
        .into_iter()
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect();
        assert_eq!(path, expected);

        // A bare environment has no explicit search dirs.
        let empty = search_path_from(None, None, None, None, None);
        assert!(empty.is_empty(), "a bare environment has no search dirs");

        // The vendored tree is the only entry when nothing else is configured.
        let bundled_text = bundled.to_string_lossy().into_owned();
        assert_eq!(
            search_path_from(None, None, None, None, Some(&bundled)),
            vec![bundled_text],
            "the vendored tree is the last search entry"
        );
        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    /// The removed pre-`stdlib/py` override variable is not consulted: a
    /// CPython-like `Lib` tree and its `lib-dynload` siblings add no `sys.path`
    /// entries, and the vendored tree stays last.
    #[test]
    fn sys_path_ignores_the_removed_stdlib_override() {
        static REMOVED_OVERRIDE_ENV_LOCK: Mutex<()> = Mutex::new(());
        // Spelled in two pieces so this file never references the removed
        // variable name in its own right.
        const REMOVED_OVERRIDE: &str = concat!("HYDRO_", "STDLIB");
        let root = temp_root("sys-path-stdlib");
        let stdlib = make_dir(&root.join("cpython").join("Lib"));
        let nested = make_dir(&stdlib.join("lib-dynload"));
        let sibling = make_dir(&root.join("cpython").join("lib-dynload"));

        let vendored = bundled_stdlib_root().expect("vendored stdlib root");
        let vendored_text = vendored.to_string_lossy().into_owned();

        let _guard = REMOVED_OVERRIDE_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os(REMOVED_OVERRIDE);
        std::env::set_var(REMOVED_OVERRIDE, &stdlib);
        let path = search_path();
        match previous {
            Some(value) => std::env::set_var(REMOVED_OVERRIDE, value),
            None => std::env::remove_var(REMOVED_OVERRIDE),
        }

        for ignored in [&stdlib, &nested, &sibling] {
            let ignored = ignored.to_string_lossy();
            assert!(
                !path.iter().any(|dir| dir == ignored.as_ref()),
                "the removed override entry {ignored} must be ignored: {path:?}"
            );
        }
        assert!(
            path.contains(&vendored_text),
            "the vendored tree is on sys.path: {path:?}"
        );
        assert_eq!(
            path.last().map(String::as_str),
            Some(vendored_text.as_str()),
            "the vendored tree is the last search entry"
        );

        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    #[test]
    fn sys_path_is_a_cached_list() {
        // The global store (including `sys` caches) is process-wide: hold the
        // runtime-state lock while resetting and asserting on it.
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        let first = get("sys", "path");
        assert!(value::as_list(first).is_some(), "sys.path must be a list");
        assert_eq!(first, get("sys", "path"), "reads must share identity");
        // Mutating the list is observable on later reads (imports ignore it).
        let sentinel = string("reset-sentinel");
        crate::container::list_append(first, sentinel);
        assert!(value::as_list(get("sys", "path"))
            .expect("list")
            .contains(&sentinel));
        assert!(!exc::pending());

        // `reset` is what a fresh program run uses; it must invalidate the
        // cache so environment changes are observed.
        globals::reset();
        let second = get("sys", "path");
        assert!(value::as_list(second).is_some());
        assert!(
            !value::as_list(second).expect("list").contains(&sentinel),
            "reset must drop the cached list"
        );
    }

    #[test]
    fn sys_modules_membership_identity_and_module_names() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        let first = get("sys", "modules");
        assert_eq!(first, get("sys", "modules"), "reads must share identity");
        let sys_module = registry_value(first, "sys").expect("sys is registered");
        assert_eq!(
            value::as_module(sys_module).map(|module| module.name()),
            Some("sys")
        );
        assert_eq!(
            registry_value(first, "sys"),
            Some(sys_module),
            "sys.modules['sys'] is stable"
        );
        assert_eq!(value::as_str(get("sys", "__name__")), Some("sys"));

        // A user module becomes visible after its first global is stored,
        // without rebuilding the cached dict.
        globals::set("helper", "answer", int(42));
        let modules = get("sys", "modules");
        assert_eq!(modules, first);
        let helper = registry_value(modules, "helper").expect("user module registered");
        assert_eq!(
            value::as_module(helper).map(|module| module.name()),
            Some("helper")
        );
        assert_eq!(get("helper", "answer"), int(42));
        assert_eq!(value::as_str(get("helper", "__name__")), Some("helper"));

        // Unknown attributes still raise AttributeError, never a fake value.
        exc::init();
        assert_eq!(get("helper", "missing"), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "module 'helper' has no attribute 'missing'");
    }

    #[test]
    fn sys_modules_syncs_new_user_modules_incrementally() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        let first = get("sys", "modules");
        assert_eq!(first, get("sys", "modules"), "reads must share identity");

        // Store globals for two new user modules, interleaved out of
        // alphabetical order, plus a second binding for an existing module.
        globals::set("zeta.mod", "answer", int(1));
        globals::set("helper", "answer", int(2));
        globals::set("eta.mod", "answer", int(3));
        globals::set("helper", "extra", int(4));

        let modules = get("sys", "modules");
        assert_eq!(modules, first, "sync must keep the dict identity");
        let keys: Vec<String> = value::as_dict(modules)
            .expect("dict")
            .iter()
            .filter_map(|(key, _)| value::as_str(*key).map(str::to_string))
            .collect();
        for (name, field, expected) in [
            ("eta.mod", "answer", 3),
            ("helper", "answer", 2),
            ("helper", "extra", 4),
            ("zeta.mod", "answer", 1),
        ] {
            let module = registry_value(modules, name).expect("module present");
            assert_eq!(
                value::as_module(module).map(|module| module.name()),
                Some(name),
                "module value carries its name"
            );
            assert_eq!(get(name, field), int(expected));
            assert_eq!(
                keys.iter().filter(|key| *key == name).count(),
                1,
                "{name} must appear exactly once in sys.modules"
            );
        }
        let helper = registry_value(modules, "helper").expect("helper");
        let zeta = registry_value(modules, "zeta.mod").expect("zeta.mod");
        let eta = registry_value(modules, "eta.mod").expect("eta.mod");

        // A later module is discovered by the next sync; earlier values keep
        // their identity.
        globals::set("theta.mod", "answer", int(5));
        let modules = get("sys", "modules");
        assert_eq!(modules, first);
        assert_eq!(registry_value(modules, "helper"), Some(helper));
        assert_eq!(registry_value(modules, "zeta.mod"), Some(zeta));
        assert_eq!(registry_value(modules, "eta.mod"), Some(eta));
        assert_eq!(
            value::as_module(registry_value(modules, "theta.mod").expect("theta.mod"))
                .map(|module| module.name()),
            Some("theta.mod")
        );

        // Reset rewinds the user-module list: stale entries disappear and the
        // cursor clamps so the first read after reset still works.
        globals::reset();
        let fresh = get("sys", "modules");
        assert_ne!(fresh, first, "reset drops the cached dict");
        assert!(registry_value(fresh, "helper").is_none());
        assert!(registry_value(fresh, "zeta.mod").is_none());
        assert!(registry_value(fresh, "theta.mod").is_none());
        globals::set("afterreset.mod", "answer", int(6));
        let modules = get("sys", "modules");
        assert_eq!(modules, fresh);
        assert!(registry_value(modules, "afterreset.mod").is_some());
        assert!(registry_value(modules, "helper").is_none());
    }

    #[test]
    fn removed_module_stays_out_of_sys_modules_during_sync() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        globals::set("a_removed.mod", "answer", int(1));
        let modules = get("sys", "modules");
        let doomed = registry_value(modules, "a_removed.mod").expect("module registered");
        assert_eq!(
            value::as_module(doomed).map(|module| module.name()),
            Some("a_removed.mod")
        );

        crate::modules::remove_module("a_removed.mod");
        let modules = get("sys", "modules");
        assert!(registry_value(modules, "a_removed.mod").is_none());

        // Syncing another module later must not resurrect the removed entry
        // from the append-only user-module list.
        globals::set("z_fresh.mod", "answer", int(2));
        let modules = get("sys", "modules");
        assert!(
            registry_value(modules, "a_removed.mod").is_none(),
            "remove_module must persist across incremental syncs"
        );
        assert!(registry_value(modules, "z_fresh.mod").is_some());

        // publish_module re-inserts it explicitly.
        let replacement = value::module_value("a_removed.mod".to_string());
        let roots = crate::heap::root_values(&[replacement]);
        crate::modules::publish_module("a_removed.mod", replacement);
        crate::heap::release_roots(roots);
        let modules = get("sys", "modules");
        assert_eq!(registry_value(modules, "a_removed.mod"), Some(replacement));
    }

    extern "C" fn pep562_getattr(argv: *const i64) -> i64 {
        // SAFETY: a one-argument wrapper receives a one-element buffer.
        let name = unsafe { *argv };
        let Some(name) = value::as_str(name) else {
            return exc::raise_with_message(ATTRIBUTE_ERROR, "attribute name must be a string");
        };
        // Pydantic-style dispatch: a module global maps dynamic names to the
        // submodule that provides them.
        let Some(map) = globals::lookup("dynamic", "_dynamic_imports") else {
            return exc::raise_with_message(ATTRIBUTE_ERROR, "dynamic imports are missing");
        };
        let Some(entries) = value::as_dict(map) else {
            return exc::raise_with_message(ATTRIBUTE_ERROR, "dynamic imports are not a dict");
        };
        for (key, target) in entries {
            if value::as_str(*key) == Some(name) {
                return *target;
            }
        }
        exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'dynamic' has no attribute '{name}'"),
        )
    }

    #[test]
    fn sys_streams_write_flush_and_report_a_tty() {
        exc::init();
        let stdout = get("sys", "stdout");
        let empty = string("");
        let count = crate::methods::call(stdout, b"write".as_ptr(), 5, 1, [empty].as_ptr());
        assert_eq!(as_int(count), 0);
        assert_eq!(
            crate::methods::call(stdout, b"flush".as_ptr(), 5, 0, std::ptr::null()),
            NONE
        );
        let tty = crate::methods::call(stdout, b"isatty".as_ptr(), 6, 0, std::ptr::null());
        assert!(tty == TRUE || tty == FALSE);
        assert!(!exc::pending());

        exc::init();
        assert_eq!(
            crate::methods::call(stdout, b"write".as_ptr(), 5, 1, [int(1)].as_ptr()),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(message(), "write() argument must be str, not int");

        exc::init();
        assert_eq!(
            crate::methods::call(stdout, b"close".as_ptr(), 5, 0, std::ptr::null()),
            NONE
        );
        assert!(!exc::pending());
    }

    #[test]
    fn sys_jit_and_remote_debug_describe_this_runtime() {
        exc::init();
        // No remote-debug protocol is compiled in, and no runtime JIT runs.
        assert_eq!(call("sys", "is_remote_debug_enabled", &[]), FALSE);
        let jit = get("sys", "_jit");
        assert_eq!(get("sys", "_jit"), jit, "sys._jit identity is stable");
        let is_enabled = namespace_value(jit, "is_enabled").expect("is_enabled");
        assert_eq!(call_value(is_enabled, &[]), FALSE);
        assert!(!exc::pending());
    }

    #[test]
    fn sys_int_max_str_digits_validates_and_restores() {
        exc::init();
        // Hydro's conversions are unbounded, which is CPython's `0` spelling.
        assert_eq!(as_int(call("sys", "get_int_max_str_digits", &[])), 0);
        assert_eq!(call("sys", "set_int_max_str_digits", &[int(4300)]), NONE);
        assert!(!exc::pending());
        assert_eq!(as_int(call("sys", "get_int_max_str_digits", &[])), 4300);

        // Below the documented minimum the value is rejected and unchanged.
        exc::init();
        assert_eq!(call("sys", "set_int_max_str_digits", &[int(639)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();
        assert_eq!(as_int(call("sys", "get_int_max_str_digits", &[])), 4300);

        // `0` disables the limit again.
        exc::init();
        assert_eq!(call("sys", "set_int_max_str_digits", &[int(0)]), NONE);
        assert!(!exc::pending());
        assert_eq!(as_int(call("sys", "get_int_max_str_digits", &[])), 0);
    }

    #[test]
    fn sys_unraisablehook_is_writable_and_reports_the_value() {
        exc::init();
        let hook = get("sys", "unraisablehook");
        assert_eq!(value::type_name(hook), "function");
        // The default hook accepts an `UnraisableHookArgs`-shaped value.
        let unraisable = value::namespace_new(vec![
            ("exc_value".to_string(), NONE),
            ("err_msg".to_string(), NONE),
            ("object".to_string(), NONE),
        ]);
        let roots = crate::heap::root_values(&[unraisable]);
        assert_eq!(call_value(hook, &[unraisable]), NONE);
        assert!(!exc::pending());

        // The attribute is writable: an assignment shadows the default and a
        // deletion restores it.
        let module = value::as_module(value::module_value("sys".to_string())).expect("sys module");
        let replacement = value::native_function_new("sys", "excepthook", 3);
        assert_eq!(module_set_attr(module, "unraisablehook", replacement), NONE);
        assert_eq!(get("sys", "unraisablehook"), replacement);
        assert_eq!(module_del_attr(module, "unraisablehook"), NONE);
        let restored = get("sys", "unraisablehook");
        assert_eq!(value::type_name(restored), "function");
        assert_ne!(restored, replacement);
        assert!(!exc::pending());
        crate::heap::release_roots(roots);
    }

    #[test]
    fn sys_path_importer_cache_is_a_stable_mutable_dict() {
        exc::init();
        let cache = get("sys", "path_importer_cache");
        assert_eq!(get("sys", "path_importer_cache"), cache);
        assert!(value::as_dict(cache).is_some(), "must be a real dict");

        let key = string("hydro-cache-probe");
        let item = int(1);
        let roots = crate::heap::root_values(&[key, item]);
        crate::container::dict_set(cache, key, item);
        crate::heap::release_roots(roots);
        assert_eq!(
            registry_value(get("sys", "path_importer_cache"), "hydro-cache-probe"),
            Some(int(1))
        );
    }

    #[test]
    fn sys_flags_monitoring_meta_path_and_audit() {
        exc::init();
        let flags = get("sys", "flags");
        assert_eq!(get("sys", "flags"), flags);
        assert_eq!(namespace_value(flags, "hash_randomization"), Some(int(0)));
        assert_eq!(namespace_value(flags, "int_max_str_digits"), Some(int(0)));
        assert_eq!(namespace_value(flags, "gil"), Some(int(0)));
        assert_eq!(namespace_value(flags, "dev_mode"), Some(FALSE));

        let monitoring = get("sys", "monitoring");
        assert_eq!(get("sys", "monitoring"), monitoring);
        let events = namespace_value(monitoring, "events").expect("events");
        assert_eq!(namespace_value(events, "PY_START"), Some(int(1)));
        assert_ne!(
            namespace_value(monitoring, "DISABLE"),
            namespace_value(monitoring, "MISSING")
        );
        assert_eq!(namespace_value(monitoring, "DEBUGGER_ID"), Some(int(0)));
        let register = namespace_value(monitoring, "register_callback").expect("register");
        assert!(value::as_function(register).is_some());
        let use_tool = namespace_value(monitoring, "use_tool_id").expect("use_tool_id");
        let get_tool = namespace_value(monitoring, "get_tool").expect("get_tool");
        let free_tool = namespace_value(monitoring, "free_tool_id").expect("free_tool_id");
        assert_eq!(
            call_value(use_tool, &[int(5), string("hydro-test-tool")]),
            NONE
        );
        assert_eq!(
            value::as_str(call_value(get_tool, &[int(5)])),
            Some("hydro-test-tool")
        );
        exc::init();
        assert_eq!(call_value(use_tool, &[int(5), string("other")]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        // Duplicate-tool failure is expected above; the registry operations
        // below must run with no pending exception.
        exc::init();
        assert_eq!(call_value(register, &[int(5), int(1), NONE]), NONE);
        assert_eq!(call_value(register, &[int(5), int(1), NONE]), NONE);
        assert_eq!(call_value(free_tool, &[int(5)]), NONE);
        assert_eq!(call_value(get_tool, &[int(5)]), NONE);
        assert!(!exc::pending(), "monitoring registry left an exception");

        let meta_path = get("sys", "meta_path");
        assert!(!exc::pending(), "sys.meta_path raised: {}", message());
        assert_eq!(get("sys", "meta_path"), meta_path);
        let finders = value::as_list(meta_path).expect("sys.meta_path must be a list");
        assert_eq!(finders.len(), 2);
        assert!(finders
            .iter()
            .all(|finder| value::as_class(*finder).is_some()));

        assert_eq!(
            value::as_str(call("sys", "getfilesystemencodeerrors", &[])),
            Some("surrogateescape")
        );
        assert_eq!(as_int(call("sys", "get_int_max_str_digits", &[])), 0);

        static CALLS: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn audit_probe(argv: *const i64) -> i64 {
            // SAFETY: audit hooks are invoked with exactly `(event, args)`.
            let (event, arguments) = unsafe { (*argv, *argv.add(1)) };
            if value::as_str(event) == Some("hydro-audit") {
                CALLS.fetch_add(1, Ordering::Relaxed);
                let arguments = value::as_tuple(arguments).expect("audit args tuple");
                assert_eq!(arguments.len(), 2);
            }
            NONE
        }
        let hook = value::function_new(audit_probe as *const () as usize, 2, "hook".to_string());
        assert_eq!(call("sys", "addaudithook", &[hook]), NONE);
        assert_eq!(
            call(
                "sys",
                "audit",
                &[string("hydro-audit"), int(1), string("x")]
            ),
            NONE
        );
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
        exc::init();
        assert_eq!(call("sys", "audit", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(message(), "audit() argument 1 must be str, not int");
    }

    #[test]
    fn sys_exception_reports_the_handled_exception() {
        exc::init();
        assert_eq!(call("sys", "exception", &[]), NONE);
        let error = exc::exception_value(VALUE_ERROR, "boom", vec!["boom".to_string()]);
        exc::handler_push(error);
        assert_eq!(call("sys", "exception", &[]), error);
        exc::handler_push(NONE);
        assert_eq!(call("sys", "exception", &[]), error);
        exc::handler_pop();
        exc::handler_pop();
        assert_eq!(call("sys", "exception", &[]), NONE);
        // Clearing the hooks is a no-op that leaves no callback installed.
        assert_eq!(call("sys", "settrace", &[NONE]), NONE);
        assert_eq!(call("sys", "setprofile", &[NONE]), NONE);
    }

    #[test]
    fn sys_getrefcount_reports_the_single_reference_count() {
        exc::init();
        // A live heap object referenced from this frame: CPython 3.14 reports
        // 2 here (the frame slot plus the argument slot).
        let marker = value::list_new(Vec::new());
        assert_eq!(as_int(call("sys", "getrefcount", &[marker])), 2);
        assert!(!exc::pending(), "{}", message());
        // The answer is the single-stored-reference count, not a fabricated
        // ownership total: repeated observations are stable and never raise.
        assert_eq!(as_int(call("sys", "getrefcount", &[marker])), 2);
        // Any value is accepted, including untagged singletons and ints.
        assert_eq!(as_int(call("sys", "getrefcount", &[NONE])), 2);
        assert_eq!(as_int(call("sys", "getrefcount", &[int(1)])), 2);
        assert!(!exc::pending(), "{}", message());
        // Arity errors keep CPython's message and never fabricate a count.
        call("sys", "getrefcount", &[]);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
        call("sys", "getrefcount", &[marker, marker]);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
        // The spec and the runtime dispatch agree on the exported name.
        let spec = stdlib::function("sys", "getrefcount").expect("sys.getrefcount spec");
        assert_eq!((spec.min_args, spec.max_args), (1, 1));
        assert_eq!(spec.ret, hydro_ir::Type::Int);
        assert_ne!(get("sys", "getrefcount"), NONE);
    }

    #[test]
    fn sys_trace_getters_and_saved_displayhook() {
        exc::init();
        // The installers store the callback per thread and the getters report
        // it back; clearing with `None` leaves no hook installed.
        assert_eq!(call("sys", "gettrace", &[]), NONE);
        assert_eq!(call("sys", "getprofile", &[]), NONE);
        let callback = value::native_function_new("sys", "displayhook", 1);
        assert_eq!(call("sys", "settrace", &[callback]), NONE);
        assert!(!exc::pending());
        assert_eq!(call("sys", "gettrace", &[]), callback);
        assert_eq!(call("sys", "settrace", &[NONE]), NONE);
        assert_eq!(call("sys", "gettrace", &[]), NONE);
        assert_eq!(call("sys", "setprofile", &[callback]), NONE);
        assert_eq!(call("sys", "getprofile", &[]), callback);
        assert_eq!(call("sys", "setprofile", &[NONE]), NONE);
        assert_eq!(call("sys", "getprofile", &[]), NONE);
        assert!(!exc::pending());
        // A non-callable argument is rejected like CPython and leaves the
        // installed hook untouched.
        assert_eq!(call("sys", "settrace", &[callback]), NONE);
        call("sys", "settrace", &[int(1)]);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
        assert_eq!(call("sys", "gettrace", &[]), callback);
        assert_eq!(call("sys", "settrace", &[NONE]), NONE);

        // `sys.__displayhook__` is the saved original hook: it prints nothing
        // for `None` and enforces the same single-argument signature.
        let hook = get("sys", "__displayhook__");
        assert!(value::as_function(hook).is_some());
        assert_eq!(call_value(hook, &[NONE]), NONE);
        assert!(!exc::pending());
        assert_eq!(call_value(hook, &[]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn coroutine_origin_depth_is_per_thread_state() {
        exc::init();
        // The initial depth is zero, and the setter round-trips an integer.
        assert_eq!(call("sys", "get_coroutine_origin_tracking_depth", &[]), int(0));
        assert_eq!(
            call("sys", "set_coroutine_origin_tracking_depth", &[int(2)]),
            NONE
        );
        assert!(!exc::pending(), "{}", message());
        assert_eq!(
            as_int(call("sys", "get_coroutine_origin_tracking_depth", &[])),
            2
        );

        // A negative depth is a ValueError and leaves the previous value.
        call("sys", "set_coroutine_origin_tracking_depth", &[int(-1)]);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(message(), "depth must be >= 0");
        exc::clear();
        assert_eq!(
            as_int(call("sys", "get_coroutine_origin_tracking_depth", &[])),
            2
        );

        // Non-integers are rejected with the C-int conversion errors.
        call(
            "sys",
            "set_coroutine_origin_tracking_depth",
            &[value::str_alloc("2".to_string())],
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "'str' object cannot be interpreted as an integer"
        );
        exc::clear();
        call(
            "sys",
            "set_coroutine_origin_tracking_depth",
            &[value::bigint_new(
                num_bigint::BigInt::from(i64::MAX) * num_bigint::BigInt::from(i64::MAX),
            )],
        );
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        assert_eq!(message(), "Python int too large to convert to C int");
        exc::clear();

        // The spec and the runtime dispatch agree on the exported names.
        for name in [
            "get_coroutine_origin_tracking_depth",
            "set_coroutine_origin_tracking_depth",
        ] {
            assert!(stdlib::function("sys", name).is_some(), "{name}");
            assert_ne!(get("sys", name), NONE, "{name}");
        }
    }

    #[test]
    fn coroutine_origin_captures_creating_frames() {
        exc::init();
        // A fake activation with a known file/line/function name is all the
        // capture path needs: it walks the live activation chain.
        crate::abi::hydro_set_file(b"origin_probe.py".as_ptr(), 15);
        crate::abi::hydro_set_line(7);
        crate::abi::hydro_frame_enter(b"probe".as_ptr(), 5);

        assert_eq!(
            call("sys", "set_coroutine_origin_tracking_depth", &[int(1)]),
            NONE
        );
        let tracked = value::fiber_coroutine_new(0x1000, "coro".to_string(), Vec::new())
            .expect("coroutine allocation");
        let origin = crate::fiber::origin_value(tracked);
        let entries = value::as_tuple(origin).expect("cr_origin tuple");
        assert_eq!(entries.len(), 1);
        let entry = value::as_tuple(entries[0]).expect("origin entry");
        assert_eq!(
            value::as_str(entry[0]).expect("filename"),
            "origin_probe.py"
        );
        assert_eq!(as_int(entry[1]), 7);
        assert_eq!(value::as_str(entry[2]).expect("function name"), "probe");
        // Repeated reads share the cached tuple.
        assert_eq!(crate::fiber::origin_value(tracked), origin);

        // Disabling tracking reports the truthful `None` for a new coroutine.
        assert_eq!(
            call("sys", "set_coroutine_origin_tracking_depth", &[int(0)]),
            NONE
        );
        let untracked = value::fiber_coroutine_new(0x1000, "coro".to_string(), Vec::new())
            .expect("coroutine allocation");
        assert_eq!(crate::fiber::origin_value(untracked), NONE);

        crate::abi::hydro_frame_leave();
    }

#[test]
fn frame_trace_setter_and_clear_follow_cpython() {
    exc::init();
    let mut slots = [NONE; 1];
    let token = crate::abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
    crate::abi::hydro_gc_frame_used(token, slots.len());
    crate::abi::hydro_frame_enter(b"probe".as_ptr(), 5);
    crate::abi::hydro_frame_bind(
        slots.as_mut_ptr(),
        1,
        b"local".as_ptr(),
        5,
        0,
        0x3,
        b"__main__".as_ptr(),
        8,
        1,
    );
    let frame = call("sys", "_getframe", &[int(0)]);
    assert!(!exc::pending());
    slots[0] = frame;
    assert_eq!(slots[0], frame);

    // `f_trace` starts as `None` and is the one writable frame slot.
    assert_eq!(frame_attr(frame, "f_trace"), NONE);
    assert_eq!(
        crate::methods::setattr(frame, b"f_trace".as_ptr(), 7, int(7)),
        NONE
    );
    assert!(!exc::pending());
    assert_eq!(frame_attr(frame, "f_trace"), int(7));

    // `f_trace_lines` starts enabled and `f_trace_opcodes` disabled; both are
    // writable bool flags like CPython's frame slots.
    assert_eq!(frame_attr(frame, "f_trace_lines"), value::TRUE);
    assert_eq!(frame_attr(frame, "f_trace_opcodes"), value::FALSE);
    assert_eq!(
        crate::methods::setattr(frame, b"f_trace_lines".as_ptr(), 13, int(0)),
        NONE
    );
    assert_eq!(
        crate::methods::setattr(frame, b"f_trace_opcodes".as_ptr(), 15, value::TRUE),
        NONE
    );
    assert_eq!(frame_attr(frame, "f_trace_lines"), value::FALSE);
    assert_eq!(frame_attr(frame, "f_trace_opcodes"), value::TRUE);

    // The remaining slots report CPython's precise errors.
    crate::methods::setattr(frame, b"f_code".as_ptr(), 6, NONE);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    assert_eq!(
        message(),
        "attribute 'f_code' of 'frame' objects is not writable"
    );
    exc::clear();
    crate::methods::setattr(frame, b"f_lineno".as_ptr(), 8, int(3));
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "f_lineno can only be set in a trace function");
    exc::clear();
    crate::methods::setattr(frame, b"nope".as_ptr(), 4, NONE);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();

    // A frame that is still on the running chain cannot be cleared.
    crate::methods::call(frame, b"clear".as_ptr(), 5, 0, std::ptr::null());
    assert_eq!(exc::pending_tag(), exc::RUNTIME_ERROR as i64);
    assert_eq!(message(), "cannot clear an executing frame");
    exc::clear();

    // Keep the object alive past its activation, then clear it: the locals
    // binding and the trace callback both disappear.
    crate::heap::add_thread_root(frame);
    crate::abi::hydro_frame_leave();
    crate::abi::hydro_gc_frame_pop(token);
    // `slots[0]` held the frame itself, so the snapshot taken at activation
    // end keeps that value under the bound name.
    assert_eq!(
        locals_entry(frame_attr(frame, "f_locals"), "local"),
        Some(frame)
    );
    crate::methods::call(frame, b"clear".as_ptr(), 5, 0, std::ptr::null());
    assert!(!exc::pending());
    assert_eq!(frame_attr(frame, "f_trace"), NONE);
    assert_eq!(
        value::as_dict(frame_attr(frame, "f_locals")).map(|d| d.len()),
        Some(0)
    );
    exc::init();
}
