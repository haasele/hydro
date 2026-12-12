import io
import traceback

print(traceback.format_exception_only(ValueError, ValueError("boom")))
print(traceback.format_exception_only(TypeError("bad type")))
print(traceback.format_exception_only(KeyError("k")))
print(traceback.format_exception_only(IndexError(3)))
print(traceback.format_tb(None))
print(traceback.format_exception(ValueError, ValueError("boom"), None))
print(traceback.format_exc(limit=1) if False else "skip format_exc")

te = traceback.TracebackException.from_exception(ValueError("boom"))
print(list(te.format_exception_only()))
print(te.exc_type.__name__, te.__class__.__name__)
print(te.format() if False else "skip format")

buf = io.StringIO()
traceback.print_exception(ValueError, ValueError("printed"), None, file=buf)
print(repr(buf.getvalue()))

buf2 = io.StringIO()
traceback.print_exception(ValueError("only"), file=buf2)
print(repr(buf2.getvalue()))

print(traceback.format_list([]))
print(traceback.extract_tb(None))
print(traceback.extract_stack() if False else "skip extract_stack")


def raise_nested():
    try:
        raise KeyError("inner")
    except KeyError as exc:
        raise ValueError("outer") from exc


try:
    raise_nested()
except ValueError as exc:
    lines = traceback.format_exception_only(type(exc), exc)
    print(lines)
    print(exc.__cause__.__class__.__name__)
    print("cause" in "".join(lines))

print(traceback.format_exception_only(ValueError, ValueError("a\nb")))
print(traceback.format_exception_only(ExceptionGroup, ExceptionGroup("g", [ValueError("v")])) if False else "skip group")
print(traceback.StackSummary.from_list([]))
print(traceback.FrameSummary("f.py", 1, "name").name)
print(traceback.FrameSummary("f.py", 1, "name").lineno)
print(traceback.FrameSummary("f.py", 1, "name").filename)
print(traceback.format_exception_only(SyntaxError, SyntaxError("bad syntax")) if False else "skip syntax")
