"""Differential coverage for call frames, tracebacks, recursion limits and
exception unwinding across nested calls."""

import sys

# When run directly from tests/modules, sibling module tests (traceback.py,
# inspect.py, ...) would shadow the stdlib modules. Drop that directory from
# sys.path so the real stdlib is imported below.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import asyncio
import gc
import inspect
import traceback


# --------------------------------------------------------------------- helpers
def basename(path):
    return path.replace("\\", "/").split("/")[-1]


def normalize_traceback(text):
    out = []
    for line in text.splitlines(True):
        if line.startswith('  File "'):
            end = line.find('", line ', 8)
            if end != -1:
                path = line[8:end]
                base = basename(path)
                line = '  File "' + base + line[end:]
        # CPython 3.14 adds caret-anchor underlines; frame/line/name text stays
        # exact.
        stripped = line.strip()
        if stripped and all(ch in "~^" for ch in stripped):
            continue
        out.append(line)
    return "".join(out)


def print_tb(label):
    print(label)
    print(normalize_traceback(traceback.format_exc()), end="")


def tb_rows(tb, include_locals=False):
    rows = []
    while tb is not None:
        frame = tb.tb_frame
        code = frame.f_code
        row = (
            basename(code.co_filename),
            tb.tb_lineno,
            code.co_name,
            code.co_firstlineno,
        )
        if include_locals and code.co_name != "<module>":
            entries = []
            loc = frame.f_locals
            for name in sorted(loc.keys()):
                if name == "self":
                    entries.append((name, type(loc[name]).__name__))
                else:
                    entries.append((name, loc[name]))
            row = row + (entries,)
        rows.append(row)
        tb = tb.tb_next
    return rows


FRAME_GLOBAL = "frame-global-value"


# ---------------------------------------------------------------- tracebacks
print("== tracebacks ==")


def trace_plain_inner(depth):
    message = "plain-" + str(depth)
    raise ValueError(message)


def trace_plain_middle(depth):
    inner_value = depth + 1
    return trace_plain_inner(inner_value)


def trace_plain_outer(depth):
    outer_value = depth * 2
    return trace_plain_middle(outer_value)


try:
    trace_plain_outer(3)
except ValueError as exc:
    print("plain-error", type(exc).__name__, "|", str(exc))
    print_tb("PLAIN_TB")
    print("plain-rows", tb_rows(exc.__traceback__, include_locals=True))


class TraceMethodBox:
    def __init__(self, base):
        self.base = base

    def middle(self, value):
        step = value + self.base
        return self.inner(step)

    def inner(self, value):
        product = value * 2
        raise ValueError("method failure")


try:
    TraceMethodBox(3).middle(4)
except ValueError as exc:
    print("method-error", type(exc).__name__, "|", str(exc))
    print_tb("METHOD_TB")
    print("method-rows", tb_rows(exc.__traceback__, include_locals=True))


def make_trace_closure(offset):
    def closure_inner(value):
        raised = value + offset
        raise ValueError("closure failure")

    return closure_inner


trace_closure = make_trace_closure(10)
try:
    trace_closure(5)
except ValueError as exc:
    print("closure-error", type(exc).__name__, "|", str(exc))
    print_tb("CLOSURE_TB")
    print("closure-rows", tb_rows(exc.__traceback__))


def trace_lambda_inner(value):
    computed = value + 1
    raise ValueError("lambda failure")


trace_lambda = lambda value: trace_lambda_inner(value + 1)
try:
    trace_lambda(5)
except ValueError as exc:
    print("lambda-error", type(exc).__name__, "|", str(exc))
    print_tb("LAMBDA_TB")
    print("lambda-rows", tb_rows(exc.__traceback__))


def trace_recursive(depth):
    if depth <= 0:
        raise ValueError("recursive failure")
    return trace_recursive(depth - 1)


try:
    trace_recursive(3)
except ValueError as exc:
    print("recursive-error", type(exc).__name__, "|", str(exc))
    print_tb("RECURSIVE_TB")
    print("recursive-rows", tb_rows(exc.__traceback__))


def reraise_leaf():
    raise KeyError("reraise-bare")


def reraise_middle():
    try:
        reraise_leaf()
    except KeyError:
        raise


def reraise_outer():
    return reraise_middle()


try:
    reraise_outer()
except KeyError as exc:
    print("reraise-error", type(exc).__name__, "|", str(exc))
    print_tb("RERAISE_TB")
    print("reraise-rows", tb_rows(exc.__traceback__))


def explicit_leaf():
    raise ValueError("explicit-origin")


def explicit_middle():
    try:
        explicit_leaf()
    except ValueError as exc:
        raise ValueError("explicit-wrapper") from exc


try:
    explicit_middle()
except ValueError as exc:
    print(
        "explicit-reraise",
        type(exc).__name__,
        "|",
        str(exc),
        type(exc.__cause__).__name__,
        "|",
        str(exc.__cause__),
        exc.__context__ is exc.__cause__,
    )
    print_tb("EXPLICIT_RERAISE_TB")
    print("explicit-reraise-rows", tb_rows(exc.__traceback__))


def cause_leaf():
    raise ValueError("root-cause")


def cause_wrapper():
    try:
        cause_leaf()
    except ValueError as exc:
        raise RuntimeError("wrapper-failure") from exc


try:
    cause_wrapper()
except RuntimeError as exc:
    print(
        "cause-meta",
        type(exc.__cause__).__name__,
        "|",
        str(exc.__cause__),
        type(exc.__context__).__name__,
        "|",
        str(exc.__context__),
        exc.__cause__ is exc.__context__,
        exc.__suppress_context__,
    )
    print_tb("CAUSE_TB")


def context_wrapper():
    try:
        raise KeyError("context-first")
    except KeyError:
        raise ValueError("context-second")


try:
    context_wrapper()
except ValueError as exc:
    print(
        "context-meta",
        exc.__cause__ is None,
        exc.__suppress_context__,
        type(exc.__context__).__name__,
        "|",
        str(exc.__context__),
    )
    print_tb("CONTEXT_TB")


def suppress_wrapper():
    try:
        raise KeyError("hidden-context")
    except KeyError:
        raise ValueError("visible-only") from None


try:
    suppress_wrapper()
except ValueError as exc:
    print(
        "suppress-meta",
        exc.__cause__ is None,
        exc.__suppress_context__,
        type(exc.__context__).__name__,
        "|",
        str(exc.__context__),
    )
    print_tb("SUPPRESS_TB")


# ------------------------------------------------------------- unwinding
print("== unwinding ==")

unwind_log = []


def unwind_leaf():
    try:
        unwind_log.append("leaf-try")
        raise ValueError("leaf-boom")
    finally:
        unwind_log.append("leaf-finally")


def unwind_middle():
    try:
        unwind_log.append("middle-try")
        unwind_leaf()
    except ValueError as exc:
        unwind_log.append("middle-catch:" + str(exc))
        raise
    finally:
        unwind_log.append("middle-finally")


def unwind_outer():
    try:
        unwind_log.append("outer-try")
        unwind_middle()
    except ValueError as exc:
        unwind_log.append("outer-catch:" + str(exc))
        return exc
    finally:
        unwind_log.append("outer-finally")


unwind_exc = unwind_outer()
print("unwind-log", unwind_log)
print("unwind-error", type(unwind_exc).__name__, "|", str(unwind_exc))
print("unwind-rows", tb_rows(unwind_exc.__traceback__))


method_unwind_log = []


class UnwindObject:
    def inner(self):
        try:
            method_unwind_log.append("inner-try")
            raise ValueError("method-unwind")
        finally:
            method_unwind_log.append("inner-finally")

    def outer(self):
        try:
            method_unwind_log.append("outer-try")
            self.inner()
        except ValueError as exc:
            method_unwind_log.append("outer-catch:" + str(exc))
            return exc
        finally:
            method_unwind_log.append("outer-finally")


method_unwind_exc = UnwindObject().outer()
print("method-unwind-log", method_unwind_log)
print(
    "method-unwind-error",
    type(method_unwind_exc).__name__,
    "|",
    str(method_unwind_exc),
)
print("method-unwind-rows", tb_rows(method_unwind_exc.__traceback__))


intermediate_log = []


def intermediate_leaf():
    inner_value = 41
    raise ValueError("intermediate-failure")


def intermediate_catcher():
    try:
        intermediate_log.append("try")
        intermediate_leaf()
    except ValueError as exc:
        intermediate_log.append("except")
        caught = exc
        return caught
    finally:
        intermediate_log.append("finally")


intermediate_exc = intermediate_catcher()
gc.collect()
print("intermediate-log", intermediate_log)
print(
    "intermediate-error",
    type(intermediate_exc).__name__,
    "|",
    str(intermediate_exc),
)
print("intermediate-rows", tb_rows(intermediate_exc.__traceback__))


interrupt_log = []


def interrupt_leaf():
    try:
        interrupt_log.append("leaf-try")
        raise KeyboardInterrupt("interrupt-now")
    finally:
        interrupt_log.append("leaf-finally")


def interrupt_middle():
    try:
        interrupt_log.append("middle-try")
        interrupt_leaf()
    finally:
        interrupt_log.append("middle-finally")


try:
    interrupt_middle()
except BaseException as exc:
    print(
        "interrupt",
        type(exc).__name__,
        "|",
        str(exc),
        isinstance(exc, Exception),
    )
    print("interrupt-log", interrupt_log)
    print_tb("INTERRUPT_TB")
    print("interrupt-rows", tb_rows(exc.__traceback__))


# ------------------------------------------------------------------ frames
print("== frames ==")


def frame_summary(frame):
    rows = []
    while frame is not None:
        code = frame.f_code
        rows.append((
            code.co_name,
            basename(code.co_filename),
            code.co_firstlineno,
            frame.f_lineno,
        ))
        if code.co_name == "<module>":
            return rows, frame.f_back is None
        frame = frame.f_back
    return rows, True


def frame_leaf():
    current = sys._getframe()
    return frame_summary(current)


def frame_middle():
    return frame_leaf()


def frame_top():
    return frame_middle()


print("frame-walk", frame_top())
print("frame-type", type(sys._getframe()).__name__)


def frame_locals_probe(a, b):
    total = a + b
    return (
        sorted(sys._getframe().f_locals.keys()),
        sys._getframe().f_locals["a"],
        sys._getframe().f_locals["b"],
        sys._getframe().f_locals["total"],
        "missing" in sys._getframe().f_locals,
    )


print("frame-locals", frame_locals_probe(3, 4))


class LocalsHolder:
    def __init__(self, base):
        self.base = base

    def probe(self, x):
        total = self.base + x
        return (
            sorted(sys._getframe().f_locals.keys()),
            sys._getframe().f_locals["x"],
            sys._getframe().f_locals["total"],
            type(sys._getframe().f_locals["self"]).__name__,
            sys._getframe().f_locals["self"].base,
        )


holder = LocalsHolder(7)
print("frame-method-locals", holder.probe(5), holder.base)


def frame_globals_probe():
    frame = sys._getframe()
    g = frame.f_globals
    return (
        g is globals(),
        FRAME_GLOBAL,
        g["FRAME_GLOBAL"],
        g.get("NO_SUCH_FRAME_GLOBAL") is None,
        type(g).__name__,
    )


print("frame-globals", frame_globals_probe())


def inspect_probe():
    current = inspect.currentframe()
    current_info = (
        type(current).__name__,
        current.f_code.co_name,
        basename(current.f_code.co_filename),
        current.f_back.f_code.co_name,
    )
    stack_rows = []
    for entry in inspect.stack(context=0):
        frame_name = (
            type(entry.frame).__name__ if entry.frame is not None else None
        )
        stack_rows.append((
            entry.function,
            basename(entry.filename),
            entry.lineno,
            frame_name,
            entry.code_context is None,
            entry.index is None,
        ))
        if entry.function == "<module>":
            break
    return current_info, stack_rows


inspect_current, inspect_stack = inspect_probe()
print("inspect-current", inspect_current)
print("inspect-stack", inspect_stack)


def frame_snapshot_probe(x):
    local_value = x + 1
    return sys._getframe(), local_value


captured_frame, returned_value = frame_snapshot_probe(10)
gc.collect()
captured_locals = captured_frame.f_locals
print(
    "returned-frame",
    captured_frame.f_code.co_name,
    basename(captured_frame.f_code.co_filename),
    captured_frame.f_code.co_firstlineno,
    sorted(captured_locals.keys()),
    captured_locals["x"],
    captured_locals["local_value"],
    returned_value,
)


def saved_tb_leaf(x):
    doubled = x * 2
    raise ValueError("saved-tb-" + str(x))


def saved_tb_middle(value):
    stepped = value + 1
    return saved_tb_leaf(stepped)


def saved_tb_outer(value):
    started = value * 10
    return saved_tb_middle(started)


SAVED_TB_EXC = None
try:
    saved_tb_outer(2)
except ValueError as exc:
    SAVED_TB_EXC = exc
gc.collect()
print("saved-tb-error", type(SAVED_TB_EXC).__name__, "|", str(SAVED_TB_EXC))
print(
    "saved-tb-rows",
    tb_rows(SAVED_TB_EXC.__traceback__, include_locals=True),
)


# ---------------------------------------------- generators and coroutines
print("== async frames ==")


def generator_probe(start):
    first = start + 1
    second = first * 2
    yield first
    yield second
    return second + start


gen = generator_probe(10)
print(
    "gen-created",
    gen.gi_frame is not None,
    gen.gi_frame.f_code.co_name,
    basename(gen.gi_frame.f_code.co_filename),
    gen.gi_frame.f_code.co_firstlineno,
)
print("gen-first", next(gen))
gen_frame = gen.gi_frame
gen_locals = gen_frame.f_locals
print(
    "gen-frame",
    gen_frame is not None,
    gen_frame.f_code.co_name,
    gen_frame.f_lineno,
    sorted(gen_locals.keys()),
    gen_locals["start"],
    gen_locals["first"],
    gen_locals["second"],
)
print("gen-second", next(gen))
print(
    "gen-frame-2",
    gen.gi_frame is not None,
    gen.gi_frame.f_lineno,
    sorted(gen.gi_frame.f_locals.keys()),
)
try:
    next(gen)
except StopIteration as stop:
    print(
        "gen-stop",
        type(stop).__name__,
        stop.value,
        gen.gi_frame is None,
    )


async def coroutine_probe(value):
    frame = inspect.currentframe()
    snapshot = frame.f_locals
    await asyncio.sleep(0)
    resumed = sys._getframe()
    return (
        frame.f_code.co_name,
        basename(frame.f_code.co_filename),
        frame.f_code.co_firstlineno,
        snapshot["value"],
        "value" in snapshot,
        resumed.f_code.co_name,
    )


coro = coroutine_probe(20)
print(
    "coro-created",
    coro.cr_frame is not None,
    coro.cr_frame.f_code.co_name,
    basename(coro.cr_frame.f_code.co_filename),
    coro.cr_frame.f_code.co_firstlineno,
)
print("coro-result", asyncio.run(coro))
print("coro-closed", coro.cr_frame is None)


# ---------------------------------------------------------------- recursion
print("== recursion ==")


def recursion_direct(depth):
    return recursion_direct(depth + 1)


def start_recursion_direct():
    return recursion_direct(0)


class RecursionMethod:
    def descend(self, depth):
        return self.descend(depth + 1)


def start_recursion_method():
    return RecursionMethod().descend(0)


def make_nested_recursion():
    def descend(depth):
        return descend(depth + 1)

    return descend


nested_recursion = make_nested_recursion()


def start_recursion_nested():
    return nested_recursion(0)


def run_limit_case(label, action):
    before = sys.getrecursionlimit()
    sys.setrecursionlimit(60)
    try:
        try:
            action()
        except RecursionError as exc:
            print(
                label,
                type(exc).__name__,
                "|",
                str(exc),
                isinstance(exc, RuntimeError),
            )
            print(label + "_tb")
            print(normalize_traceback(traceback.format_exc()), end="")
    finally:
        sys.setrecursionlimit(before)
    return sys.getrecursionlimit() == before


print("rec-direct-restored", run_limit_case("rec-direct", start_recursion_direct))
print(
    "rec-method-restored",
    run_limit_case("rec-method", start_recursion_method),
)
print(
    "rec-nested-restored",
    run_limit_case("rec-nested", start_recursion_nested),
)


def recursion_sum(n):
    if n <= 0:
        return 0
    return n + recursion_sum(n - 1)


def recursion_recover():
    before = sys.getrecursionlimit()
    sys.setrecursionlimit(60)
    try:
        try:
            recursion_direct(0)
        except RecursionError as exc:
            return (
                type(exc).__name__,
                str(exc),
                recursion_sum(6),
            )
    finally:
        sys.setrecursionlimit(before)


saved_recursion_limit = sys.getrecursionlimit()
print("rec-recover", recursion_recover())
print(
    "rec-restored",
    sys.getrecursionlimit() == saved_recursion_limit,
    recursion_sum(6),
)
