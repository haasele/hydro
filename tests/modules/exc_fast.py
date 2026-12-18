"""Differential semantics for the fast exception raise/catch paths.

The output is deterministic: type names, arguments, messages, normalized
tracebacks and identity booleans. No addresses, ids, timings, unordered
iteration or interpreter-specific diagnostics are printed. Under CPython
3.14.9 this is the expected baseline; Hydro JIT and AOT must match its stdout
byte-for-byte, including under GC stress.
"""

import sys

# When run directly from tests/modules, sibling module tests (traceback.py,
# warnings.py, pickle.py, ...) would shadow the stdlib modules. Drop that
# directory from sys.path so the real stdlib is imported below.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import gc
import pickle
import traceback
import warnings


# --------------------------------------------------------------------- helpers
def basename(path):
    return path.replace("\\", "/").split("/")[-1]


def normalize_traceback(text):
    """Replace the temporary workdir's program.py path with a constant."""
    lines = []
    for line in text.splitlines():
        start = line.find('File "')
        if start >= 0:
            marker = 'program.py"'
            end = line.find(marker, start)
            if end >= 0:
                line = (
                    line[:start]
                    + 'File "program.py"'
                    + line[end + len(marker):]
                )
        lines.append(line)
    result = "\n".join(lines)
    if text.endswith("\n"):
        result += "\n"
    return result


def tb_summary(tb):
    entries = []
    while tb is not None:
        code = tb.tb_frame.f_code
        entries.append((basename(code.co_filename), tb.tb_lineno, code.co_name))
        tb = tb.tb_next
    return entries


def tb_filename_bits(tb):
    filename = tb.tb_frame.f_code.co_filename
    base = basename(filename)
    return (base, base == "program.py", filename.endswith("program.py"))


# --------------------------------------------------------- basic raise/catch
print("== basic ==")

try:
    raise ValueError("x")
except ValueError as exc:
    print("basic", type(exc).__name__, str(exc), exc.args, repr(exc))

try:
    raise ValueError
except ValueError as exc:
    print(
        "raise-class",
        type(exc).__name__,
        exc.args,
        repr(str(exc)),
        repr(exc),
    )

saved_reraise = None
try:
    try:
        raise LookupError("again")
    except LookupError as exc:
        saved_reraise = exc
        raise exc
except LookupError as outer:
    print(
        "raise-e",
        outer is saved_reraise,
        type(outer).__name__,
        outer.args,
        str(outer),
    )

saved_bare = None
try:
    try:
        raise KeyError("bare")
    except KeyError as exc:
        saved_bare = exc
        raise
except KeyError as outer:
    print(
        "bare-raise",
        outer is saved_bare,
        type(outer).__name__,
        outer.args,
        str(outer),
    )


# -------------------------------------------------------- nested try/finally
def finally_normal():
    events = []
    try:
        try:
            try:
                raise ValueError("inner")
            finally:
                events.append("inner-finally")
        finally:
            events.append("outer-finally")
    except ValueError as exc:
        events.append("caught:" + str(exc))
    return events


def finally_value():
    try:
        return "try-value"
    finally:
        return "finally-value"


def finally_suppresses():
    try:
        raise ValueError("suppressed")
    finally:
        return "finally-suppressed"


def finally_replaces():
    try:
        try:
            raise ValueError("original")
        finally:
            raise TypeError("replacement")
    except TypeError as exc:
        return (
            type(exc).__name__,
            str(exc),
            type(exc.__context__).__name__,
            str(exc.__context__),
        )


print("finally-normal", finally_normal())
print("finally-value", finally_value())
print("finally-suppress", finally_suppresses())
print("finally-replace", finally_replaces())


# ------------------------------------------------ matching and caught forms
def tuple_and_hierarchy():
    results = []
    try:
        raise KeyError("k")
    except (TypeError, LookupError) as exc:
        results.append(("tuple-base", type(exc).__name__, str(exc)))
    try:
        raise ValueError("v")
    except (LookupError, ValueError) as exc:
        results.append(("tuple-direct", type(exc).__name__, str(exc)))
    return results


print("except-tuple", tuple_and_hierarchy())

try:
    raise RuntimeError("unused")
except Exception as exc_unused:
    print("except-unused", "caught")

try:
    raise ValueError("used", 42)
except Exception as exc_used:
    print(
        "except-used",
        type(exc_used).__name__,
        exc_used.args,
        str(exc_used),
        repr(exc_used),
    )


def no_exception():
    try:
        return "try-value"
    except ValueError:
        return "caught"


print("no-exception", no_exception())


# ------------------------------------------------------- helper depth paths
def helper_one():
    raise ValueError("one-deep")


def depth_three():
    raise ValueError("three-deep")


def depth_two():
    depth_three()


def depth_one():
    depth_two()


try:
    helper_one()
except ValueError as exc:
    print(
        "helper-one",
        type(exc).__name__,
        str(exc),
        len(tb_summary(exc.__traceback__)),
    )

try:
    depth_one()
except ValueError as exc:
    print(
        "helper-three",
        type(exc).__name__,
        str(exc),
        len(tb_summary(exc.__traceback__)),
    )


# ------------------------------------------------------------- tracebacks
print("== traceback ==")

try:
    depth_one()
except ValueError as exc:
    tb = exc.__traceback__
    print("tb-identical", exc.__traceback__ is exc.__traceback__)
    print("tb-chain", tb_summary(tb))
    print("tb-file", tb_filename_bits(tb))
    print("tb-lineno", tb.tb_lineno, tb.tb_lineno > 0)
    print(
        "tb-code-names",
        [
            entry[2]
            for entry in tb_summary(tb)
        ],
    )

    print("format_exc begin")
    print(normalize_traceback(traceback.format_exc()), end="")
    print("format_exc end")

    format_parts = traceback.format_exception(
        type(exc), exc, exc.__traceback__
    )
    print("format_exception-kind", type(format_parts).__name__, len(format_parts))
    print("format_exception begin")
    print(normalize_traceback("".join(format_parts)), end="")
    print("format_exception end")

    tb_parts = traceback.format_tb(exc.__traceback__)
    print("format_tb-kind", type(tb_parts).__name__, len(tb_parts))
    print("format_tb begin")
    print(normalize_traceback("".join(tb_parts)), end="")
    print("format_tb end")

    extracted = traceback.extract_tb(exc.__traceback__)
    print("extract_tb-kind", type(extracted).__name__, len(extracted))
    print(
        "extract_tb",
        [
            (basename(frame.filename), frame.lineno, frame.name, frame.line)
            for frame in extracted
        ],
    )


# ------------------------------------------------------ sys.exc_info/exception
print("== exc_info ==")


def helper_exc_info():
    info = sys.exc_info()
    current = sys.exception()
    return (
        info[0].__name__,
        isinstance(info[1], BaseException),
        str(info[1]),
        info[2] is current.__traceback__,
        current is info[1],
    )


try:
    raise ValueError("info")
except ValueError as caught:
    print(
        "exc-info-inside",
        helper_exc_info(),
        sys.exc_info()[0] is ValueError,
        sys.exc_info()[1] is caught,
        sys.exc_info()[2] is caught.__traceback__,
        sys.exception() is caught,
    )

outside_info = sys.exc_info()
print(
    "exc-info-outside",
    outside_info[0] is None,
    outside_info[1] is None,
    outside_info[2] is None,
    sys.exception() is None,
)


# ---------------------------------------------------- cause/context chaining
print("== chaining ==")


def raise_implicit_context():
    try:
        raise ValueError("base")
    except ValueError:
        raise TypeError("next")


try:
    raise_implicit_context()
except TypeError as chained:
    print(
        "implicit",
        chained.__cause__ is None,
        type(chained.__context__).__name__,
        str(chained.__context__),
        chained.__suppress_context__,
    )
    print("implicit-trace begin")
    print(normalize_traceback(traceback.format_exc()), end="")
    print("implicit-trace end")


def raise_explicit_cause():
    try:
        raise KeyError("cause")
    except KeyError as cause:
        raise RuntimeError("effect") from cause


try:
    raise_explicit_cause()
except RuntimeError as chained:
    print(
        "explicit",
        type(chained.__cause__).__name__,
        str(chained.__cause__),
        chained.__context__ is chained.__cause__,
        chained.__suppress_context__,
    )
    print("explicit-trace begin")
    print(normalize_traceback(traceback.format_exc()), end="")
    print("explicit-trace end")


def raise_from_none():
    try:
        raise LookupError("hidden")
    except LookupError:
        raise RuntimeError("visible") from None


try:
    raise_from_none()
except RuntimeError as chained:
    print(
        "from-none",
        chained.__cause__ is None,
        type(chained.__context__).__name__,
        str(chained.__context__),
        chained.__suppress_context__,
    )
    print("from-none-trace begin")
    print(normalize_traceback(traceback.format_exc()), end="")
    print("from-none-trace end")


# -------------------------------------------------------- exception groups
print("== groups ==")

group = ExceptionGroup(
    "grp", [ValueError("v1"), TypeError("t"), ValueError("v2")]
)
print(
    "eg-basic",
    type(group).__name__,
    group.message,
    isinstance(group.exceptions, tuple),
    [type(item).__name__ + ":" + str(item) for item in group.exceptions],
    str(group),
    repr(group),
)

base_group = BaseExceptionGroup(
    "base", [KeyboardInterrupt("kb"), ValueError("bv")]
)
print(
    "eg-base",
    type(base_group).__name__,
    base_group.message,
    [type(item).__name__ for item in base_group.exceptions],
    str(base_group),
    repr(base_group),
)

wrapped_base = BaseExceptionGroup(
    "auto", [ValueError("wv"), TypeError("wt")]
)
print(
    "eg-base-wraps",
    type(wrapped_base).__name__,
    isinstance(wrapped_base, ExceptionGroup),
    isinstance(wrapped_base, BaseExceptionGroup),
    issubclass(ExceptionGroup, BaseExceptionGroup),
    issubclass(ExceptionGroup, Exception),
    issubclass(BaseExceptionGroup, BaseException),
    issubclass(BaseExceptionGroup, Exception),
)

base_derived = base_group.derive([ValueError("bd")])
print(
    "eg-base-derive",
    type(base_derived).__name__,
    base_derived.message,
    [type(item).__name__ for item in base_derived.exceptions],
)

base_matched, base_rest = base_group.split(KeyboardInterrupt)
print(
    "eg-base-split",
    type(base_matched).__name__,
    base_matched.message,
    [type(item).__name__ for item in base_matched.exceptions],
    type(base_rest).__name__,
    base_rest.message,
    [type(item).__name__ for item in base_rest.exceptions],
)

base_subgroup = base_group.subgroup(KeyboardInterrupt)
print(
    "eg-base-subgroup",
    type(base_subgroup).__name__,
    base_subgroup.message,
    [type(item).__name__ for item in base_subgroup.exceptions],
)

derived = group.derive([KeyError("derived-key")])
print(
    "eg-derive",
    type(derived).__name__,
    derived.message,
    [type(item).__name__ + ":" + str(item) for item in derived.exceptions],
)

matched, rest = group.split(ValueError)
print(
    "eg-split",
    type(matched).__name__,
    matched.message,
    [type(item).__name__ + ":" + str(item) for item in matched.exceptions],
    type(rest).__name__,
    rest.message,
    [type(item).__name__ + ":" + str(item) for item in rest.exceptions],
)

subgroup = group.subgroup(TypeError)
print(
    "eg-subgroup",
    type(subgroup).__name__,
    subgroup.message,
    [type(item).__name__ + ":" + str(item) for item in subgroup.exceptions],
    group.subgroup(KeyError) is None,
)


def star_flow():
    events = []
    try:
        try:
            raise ExceptionGroup(
                "star",
                [
                    ValueError("v1"),
                    TypeError("t"),
                    ValueError("v2"),
                    KeyError("remaining-key"),
                ],
            )
        except* ValueError as part:
            events.append(
                (
                    "value",
                    part.message,
                    len(part.exceptions),
                    [
                        type(item).__name__ + ":" + str(item)
                        for item in part.exceptions
                    ],
                )
            )
        except* (TypeError, RuntimeError) as part:
            events.append(
                (
                    "other",
                    part.message,
                    len(part.exceptions),
                    [
                        type(item).__name__ + ":" + str(item)
                        for item in part.exceptions
                    ],
                )
            )
    except ExceptionGroup as remainder:
        events.append(
            (
                "rest",
                remainder.message,
                len(remainder.exceptions),
                [
                    type(item).__name__ + ":" + str(item)
                    for item in remainder.exceptions
                ],
            )
        )
    return events


print("star-flow", star_flow())


def split_tracebacks():
    original = ExceptionGroup(
        "split-tb", [ValueError("v"), TypeError("t")]
    )
    try:
        raise original
    except ExceptionGroup as caught:
        match, remain = caught.split(ValueError)
        return (
            caught is original,
            caught.__traceback__ is not None,
            match.__traceback__ is caught.__traceback__,
            remain.__traceback__ is caught.__traceback__,
        )


print("split-tracebacks", split_tracebacks())


def star_tracebacks():
    original = ExceptionGroup(
        "star-tb", [ValueError("v"), TypeError("t")]
    )
    events = []
    try:
        try:
            raise original
        except* ValueError as part:
            events.append(
                (
                    "value",
                    part.__traceback__ is original.__traceback__,
                    part.__traceback__ is not None,
                )
            )
        except* TypeError as part:
            events.append(
                (
                    "type",
                    part.__traceback__ is original.__traceback__,
                    part.__traceback__ is not None,
                )
            )
    except Exception:
        events.append(("unexpected",))
    return events


print("star-tracebacks", star_tracebacks())


# ----------------------------------------------------------------- with
print("== with ==")


class Guard:
    def __init__(self, suppress=False, replacement=None):
        self.suppress = suppress
        self.replacement = replacement
        self.seen = None

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.seen = (
            None if exc_type is None else exc_type.__name__,
            None if exc is None else str(exc),
            tb is not None,
        )
        if self.replacement is not None:
            raise self.replacement
        return self.suppress


normal_guard = Guard()
with normal_guard:
    print("with-normal-body")
print("with-normal", normal_guard.seen)

suppressing_guard = Guard(suppress=True)
with suppressing_guard:
    raise ValueError("with-hidden")
print("with-suppress", suppressing_guard.seen)

passing_guard = Guard()
try:
    with passing_guard:
        raise ValueError("with-visible")
except ValueError as exc:
    print(
        "with-propagate",
        type(exc).__name__,
        str(exc),
        passing_guard.seen,
    )

replacing_guard = Guard(replacement=TypeError("with-replacement"))
try:
    with replacing_guard:
        raise ValueError("with-original")
except TypeError as exc:
    print(
        "with-replace",
        type(exc).__name__,
        str(exc),
        type(exc.__context__).__name__,
        str(exc.__context__),
        replacing_guard.seen,
    )


# ------------------------------------------------------------ generators
print("== generators ==")


def catching_generator():
    try:
        yield "ready"
    except ValueError as exc:
        print("generator-caught", type(exc).__name__, str(exc))
        yield "recovered"


gen = catching_generator()
print("generator-first", next(gen))
print("generator-throw-result", gen.throw(ValueError("inside")))
print("generator-close", gen.close() is None)


def propagating_generator():
    yield "start"
    yield "never"


prop_gen = propagating_generator()
print("generator-prop-first", next(prop_gen))
try:
    prop_gen.throw(ValueError("escape"))
except ValueError as exc:
    print("generator-propagated", type(exc).__name__, str(exc))


# --------------------------------------------------------------- warnings
print("== warnings ==")

with warnings.catch_warnings(record=True) as caught_warnings:
    warnings.simplefilter("always")
    warn_result = warnings.warn("warn-msg")
    warnings.warn("dep-msg", DeprecationWarning)
    print(
        "warnings-record",
        warn_result is None,
        len(caught_warnings),
        [
            (item.category.__name__, str(item.message))
            for item in caught_warnings
        ],
    )

with warnings.catch_warnings(record=True):
    warnings.simplefilter("error")
    try:
        warnings.warn("warn-error", RuntimeWarning)
    except Warning as exc:
        print(
            "warnings-error",
            type(exc).__name__,
            str(exc),
            isinstance(exc, RuntimeWarning),
            isinstance(exc, Warning),
        )


# ----------------------------------------------------------- pickling
print("== pickle ==")


class PickledError(Exception):
    pass


pickled_original = PickledError("pickle-msg")
pickled_original.detail = "kept-state"
pickled_loaded = pickle.loads(pickle.dumps(pickled_original))
print(
    "pickle-custom",
    type(pickled_loaded).__name__,
    pickled_loaded.args,
    str(pickled_loaded),
    getattr(pickled_loaded, "detail", None),
)

builtin_original = ValueError("builtin-msg")
builtin_loaded = pickle.loads(pickle.dumps(builtin_original))
print(
    "pickle-builtin",
    type(builtin_loaded).__name__,
    builtin_loaded.args,
    str(builtin_loaded),
    repr(builtin_loaded),
)

try:
    raise ValueError("pickled-raised")
except ValueError as raised_exc:
    resurrected = pickle.loads(pickle.dumps(raised_exc))
    print(
        "pickle-raised",
        type(resurrected).__name__,
        resurrected.args,
        str(resurrected),
        resurrected.__traceback__ is None,
        resurrected.__cause__ is None,
        resurrected.__context__ is None,
    )


# --------------------------------------------------------------- add_note
print("== add_note ==")

noted = ValueError("noted-msg")
print("notes-before", hasattr(noted, "__notes__"))
first_note_result = noted.add_note("first-note")
noted.add_note("second-line-1\nsecond-line-2")
print(
    "notes-after",
    first_note_result is None,
    isinstance(noted.__notes__, list),
    noted.__notes__,
    str(noted),
    repr(noted),
)

noted_parts = traceback.format_exception_only(noted)
print("notes-format-kind", type(noted_parts).__name__, len(noted_parts))
print("notes-format begin")
print(normalize_traceback("".join(noted_parts)), end="")
print("notes-format end")


# ------------------------------------------ StopIteration and KeyError
print("== iteration/mapping errors ==")

try:
    next(iter([]))
except StopIteration as stop_exc:
    print(
        "stop-iteration",
        stop_exc.args,
        repr(stop_exc),
        str(stop_exc),
        isinstance(stop_exc, StopIteration),
    )

mapping = {"present": 1}
try:
    mapping["missing"]
except KeyError as key_exc:
    print(
        "key-error",
        key_exc.args,
        repr(key_exc),
        str(key_exc),
    )

try:
    {}[7]
except KeyError as key_exc:
    print(
        "key-error-int",
        key_exc.args,
        repr(key_exc),
        str(key_exc),
    )


# -------------------------------------------------------------- __del__
print("== finalizer ==")


class DelRaiser:
    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        raise ValueError("del-boom")


unraisable_seen = []


def capture_unraisable(info):
    unraisable_seen.append(
        (
            info.exc_type.__name__,
            str(info.exc_value),
            getattr(info.object, "tag", None),
            info.exc_traceback is not None,
        )
    )


def drop_finalizer():
    victim = DelRaiser("del-tag")
    del victim


old_unraisable_hook = sys.unraisablehook
sys.unraisablehook = capture_unraisable
try:
    drop_finalizer()
    gc.collect()
finally:
    sys.unraisablehook = old_unraisable_hook

print("del-unraisable", unraisable_seen)
