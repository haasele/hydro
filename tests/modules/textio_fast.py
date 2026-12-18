"""Differential semantics for the fast native text-file I/O path.

Covers text ``open``/``io.open`` write/read/append/mixed modes, seek/tell,
universal-newline handling (including a CRLF split at the 131072-byte
read-ahead boundary), encodings/error handlers, buffering/line-buffering,
text/binary mix-ups, descriptor-backed streams, subclasses, files larger than
the internal buffer, and GC/drop behavior.
"""

import sys

# Hydro runs this script with the script directory on sys.path, whose sibling
# io.py, os.py, tempfile.py, gc.py and other test scripts would shadow the
# stdlib modules; drop it and import through importlib.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import importlib

io = importlib.import_module("io")
os = importlib.import_module("os")
tempfile = importlib.import_module("tempfile")
gc = importlib.import_module("gc")


def raw_bytes(path):
    with io.open(path, "rb") as handle:
        return handle.read()


def exc_type(label, action):
    try:
        action()
    except Exception as error:
        print(label, type(error).__name__)
    else:
        print(label, "no-error")


def exc_type_msg(label, action):
    try:
        action()
    except Exception as error:
        print(label, type(error).__name__, str(error))
    else:
        print(label, "no-error")


def strict_read(path, encoding):
    handle = io.open(path, "r", encoding=encoding)
    try:
        return handle.read()
    finally:
        handle.close()


with tempfile.TemporaryDirectory() as directory:
    def path(name):
        return os.path.join(directory, name)

    # --- 1. Basic modes and attributes --------------------------------------
    print("=== 1 basic modes and attributes")
    basic = path("basic.txt")
    handle = io.open(basic, "w", encoding="utf-8")
    print(
        "basic write counts",
        handle.write("one\n"),
        handle.write("two\n"),
        handle.write("three\n"),
    )
    print("basic tell after writes", handle.tell())
    print(
        "basic attrs",
        handle.mode,
        handle.name == basic,
        handle.closed,
        handle.encoding,
        repr(handle.newlines),
    )
    print(
        "basic isinstance",
        isinstance(handle, io.TextIOBase),
        isinstance(handle, io.TextIOWrapper),
        isinstance(handle, io.BufferedIOBase),
        isinstance(handle, io.IOBase),
    )
    print("basic fileno int", isinstance(handle.fileno(), int))
    fd = handle.fileno()
    handle.flush()
    print("basic fstat flushed", os.fstat(fd).st_size)
    handle.write("é")
    print("basic fstat pending", os.fstat(fd).st_size)
    handle.flush()
    print("basic fstat after flush", os.fstat(fd).st_size)
    handle.close()
    print("basic closed", handle.closed, "raw", raw_bytes(basic))
    exc_type("basic closed read", lambda: handle.read())
    exc_type("basic closed readline", lambda: handle.readline())
    exc_type("basic closed readlines", lambda: handle.readlines())
    exc_type("basic closed write", lambda: handle.write("x"))
    exc_type("basic closed flush", lambda: handle.flush())
    exc_type("basic closed tell", lambda: handle.tell())
    exc_type("basic closed seek", lambda: handle.seek(0))
    exc_type("basic closed fileno", lambda: handle.fileno())

    # Re-open after close, append, then seek/tell offsets and whence values.
    handle = io.open(basic, "r", encoding="utf-8")
    print("basic reopen read", repr(handle.read()), handle.closed)
    handle.close()
    handle = io.open(basic, "a", encoding="utf-8")
    print("basic append count", handle.write("four\n"))
    handle.close()
    print("basic append raw", raw_bytes(basic))
    handle = io.open(basic, "r", encoding="utf-8")
    print("basic seek start", handle.seek(0), handle.tell())
    print("basic seek offset", handle.seek(4), handle.tell(), repr(handle.read(3)))
    handle.seek(0, os.SEEK_END)
    print("basic seek end-zero eof", repr(handle.read()))
    handle.seek(0, os.SEEK_CUR)
    print("basic seek cur-zero eof", repr(handle.read()))
    print("basic seek reset", handle.seek(0), handle.tell())
    print("basic read all", repr(handle.read()), handle.closed)
    handle.close()

    # with-block closes.
    ctxpath = path("ctx.txt")
    with io.open(ctxpath, "w", encoding="utf-8") as handle:
        print("basic with entered", handle.closed)
        handle.write("ctx\n")
    print("basic with closed", handle.closed, "raw", raw_bytes(ctxpath))

    # mode/name/closed/encoding/newlines attributes for every text open mode.
    modepath = path("modes.txt")
    for mode in ("r", "w", "a", "r+", "w+", "a+"):
        with io.open(modepath, "wb") as seed:
            seed.write(b"seed\n")
        handle = io.open(modepath, mode, encoding="utf-8")
        print(
            "basic mode attr",
            mode,
            handle.mode,
            handle.name == modepath,
            handle.closed,
            handle.encoding,
            repr(handle.newlines),
            isinstance(handle, io.TextIOWrapper),
            isinstance(handle, io.TextIOBase),
        )
        handle.close()
        print("basic mode closed", mode, handle.closed)

    # Exclusive creation.
    exclusive = path("exclusive.txt")
    handle = io.open(exclusive, "x", encoding="utf-8")
    print(
        "basic exclusive",
        handle.mode,
        handle.name == exclusive,
        handle.closed,
        handle.write("x-only\n"),
        handle.tell(),
    )
    handle.close()
    print("basic exclusive raw", raw_bytes(exclusive))
    exc_type("basic exclusive existing", lambda: io.open(exclusive, "x", encoding="utf-8"))
    print("basic exclusive unchanged", raw_bytes(exclusive))

    # --- 2. Reading styles --------------------------------------------------
    print("=== 2 reading styles")
    readpath = path("read.txt")
    with io.open(readpath, "w", encoding="utf-8") as handle:
        handle.write("abc\ndef\n\nlast")
    for limit in (None, -1, -5, 100):
        handle = io.open(readpath, "r", encoding="utf-8")
        text = handle.read(limit)
        print("read all", repr(limit), repr(text), handle.tell())
        handle.close()
    for limit in (0, 1, 2, 3, 4, 5):
        handle = io.open(readpath, "r", encoding="utf-8")
        text = handle.read(limit)
        print("read limit", limit, repr(text), handle.tell())
        handle.close()

    linepath = path("lines.txt")
    with io.open(linepath, "w", encoding="utf-8") as handle:
        handle.write("abc\ndef")
    for limit in (0, 1, 2, 4, 100):
        handle = io.open(linepath, "r", encoding="utf-8")
        line = handle.readline(limit)
        print("readline limit", limit, repr(line), handle.tell())
        handle.close()
    handle = io.open(linepath, "r", encoding="utf-8")
    exc_type("readline None", lambda: handle.readline(None))
    handle.close()
    handle = io.open(linepath, "r", encoding="utf-8")
    print("readline first", repr(handle.readline()), handle.tell())
    print("readline rest", repr(handle.readline()), handle.tell())
    print("readline eof", repr(handle.readline()), handle.tell())
    print("readline eof again", repr(handle.readline()), handle.tell())
    handle.close()

    handle = io.open(readpath, "r", encoding="utf-8")
    print("readlines all", handle.readlines(), handle.tell())
    handle.close()
    emptypath = path("empty.txt")
    with io.open(emptypath, "w", encoding="utf-8"):
        pass
    handle = io.open(emptypath, "r", encoding="utf-8")
    print("readlines empty", handle.readlines(), handle.tell())
    handle.close()
    handle = io.open(emptypath, "r", encoding="utf-8")
    print("read empty", repr(handle.read()), handle.tell())
    print("read zero empty", repr(handle.read(0)), handle.tell())
    print("readline empty", repr(handle.readline()), handle.tell())
    handle.close()

    iterpath = path("iter.txt")
    with io.open(iterpath, "w", encoding="utf-8") as handle:
        handle.write("a\nb\n")
    handle = io.open(iterpath, "r", encoding="utf-8")
    print("iter trailing", [line for line in handle], handle.tell())
    handle.close()
    blankpath = path("iter_blanks.txt")
    with io.open(blankpath, "w", encoding="utf-8") as handle:
        handle.write("\n\nx\n")
    handle = io.open(blankpath, "r", encoding="utf-8")
    print("iter blanks", [line for line in handle], handle.tell())
    handle.close()
    noeolpath = path("iter_noeol.txt")
    with io.open(noeolpath, "w", encoding="utf-8") as handle:
        handle.write("a\nb")
    handle = io.open(noeolpath, "r", encoding="utf-8")
    print("iter no-final-newline", [line for line in handle], handle.tell())
    handle.close()
    handle = io.open(iterpath, "r", encoding="utf-8")
    iterator = iter(handle)
    print("iter next1", repr(next(iterator)))
    print("iter next2", repr(next(iterator)))
    exc_type("iter stop", lambda: next(iterator))
    print("iter exhausted tell", handle.tell())
    handle.close()

    mixedread = path("mixed_read.txt")
    with io.open(mixedread, "w", encoding="utf-8") as handle:
        handle.write("one\ntwo\nthree\nfour")
    handle = io.open(mixedread, "r", encoding="utf-8")
    print("mixed readline1", repr(handle.readline()), handle.tell())
    print("mixed read3", repr(handle.read(3)), handle.tell())
    print("mixed readline2", repr(handle.readline()), handle.tell())
    print("mixed seek1", handle.seek(1), handle.tell())
    print("mixed readline3", repr(handle.readline()), handle.tell())
    print("mixed seek0", handle.seek(0), handle.tell())
    print("mixed readall", repr(handle.read()), handle.tell())
    print("mixed readline eof", repr(handle.readline()), handle.tell())
    handle.close()

    # --- 3. newline translation and reporting --------------------------------
    print("=== 3 newline handling")
    newline_values = [
        ("none", None),
        ("empty", ""),
        ("lf", "\n"),
        ("cr", "\r"),
        ("crlf", "\r\n"),
    ]
    for label, newline in newline_values:
        writepath = path("nl_write_" + label + ".txt")
        handle = io.open(writepath, "w", encoding="utf-8", newline=newline)
        written = handle.write("a\nb\r\nc\rd")
        handle.close()
        print("newline write", label, written, raw_bytes(writepath))

    mixednl = path("nl_mixed.txt")
    with io.open(mixednl, "wb") as handle:
        handle.write(b"a\r\nb\rc\nd\r\n")
    for label, newline in newline_values:
        handle = io.open(mixednl, "r", encoding="utf-8", newline=newline)
        print("newline pre-read", label, repr(handle.newlines))
        whole = handle.read()
        print("newline read", label, repr(whole), repr(handle.newlines))
        handle.close()
        handle = io.open(mixednl, "r", encoding="utf-8", newline=newline)
        iterated = list(handle)
        print("newline iter", label, iterated, repr(handle.newlines))
        handle.close()
        handle = io.open(mixednl, "r", encoding="utf-8", newline=newline)
        loop_lines = []
        while True:
            line = handle.readline()
            if line == "":
                break
            loop_lines.append(line)
        print("newline readline", label, loop_lines, repr(handle.newlines))
        handle.close()
        handle = io.open(mixednl, "r", encoding="utf-8", newline=newline)
        all_lines = handle.readlines()
        print("newline readlines", label, all_lines, repr(handle.newlines))
        handle.close()

    # A CRLF pair straddling the exact 131072-byte read-ahead boundary.
    boundary = path("nl_boundary.txt")
    with io.open(boundary, "wb") as handle:
        handle.write(b"a" * 131071 + b"\r\n" + b"tail\n")
    for label, newline in newline_values:
        handle = io.open(boundary, "r", encoding="utf-8", newline=newline)
        whole = handle.read()
        print(
            "boundary read",
            label,
            len(whole),
            repr(whole[:1]),
            repr(whole[-6:]),
            repr(handle.newlines),
        )
        handle.close()
        handle = io.open(boundary, "r", encoding="utf-8", newline=newline)
        iterator = iter(handle)
        first = next(iterator)
        second = next(iterator)
        exc_type("boundary iter eof " + label, lambda: next(iterator))
        print(
            "boundary iter",
            label,
            len(first),
            repr(first[-2:]),
            len(second),
            repr(second),
            repr(handle.newlines),
        )
        handle.close()
        handle = io.open(boundary, "r", encoding="utf-8", newline=newline)
        loop_lines = []
        while True:
            line = handle.readline()
            if line == "":
                break
            loop_lines.append((len(line), line[-2:]))
        print("boundary readline", label, loop_lines, repr(handle.newlines))
        handle.close()
        handle = io.open(boundary, "r", encoding="utf-8", newline=newline)
        all_lines = handle.readlines()
        print(
            "boundary readlines",
            label,
            [(len(line), line[-2:]) for line in all_lines],
            repr(handle.newlines),
        )
        handle.close()

    # --- 4. encodings and error handlers ------------------------------------
    print("=== 4 encodings and errors")
    unipath = path("unicode.txt")
    unicode_text = "héllo € 😀\nsecond é\n"
    handle = io.open(unipath, "w", encoding="utf-8")
    print("encoding utf8 write", handle.write(unicode_text), handle.encoding)
    handle.close()
    print("encoding utf8 raw", raw_bytes(unipath))
    handle = io.open(unipath, "r", encoding="utf-8")
    print("encoding utf8 read", repr(handle.read()), handle.closed, repr(handle.newlines))
    handle.close()
    handle = io.open(unipath, "r", encoding="utf-8")
    text5 = handle.read(5)
    print("encoding utf8 read5", repr(text5), len(text5))
    handle.close()
    handle = io.open(unipath, "r", encoding="utf-8")
    print("encoding utf8 readline1", repr(handle.readline()))
    print("encoding utf8 readline2", repr(handle.readline()))
    handle.close()
    handle = io.open(unipath, "r", encoding="utf-8")
    print("encoding utf8 iter", list(handle), repr(handle.newlines))
    handle.close()
    handle = io.open(unipath, "r", encoding="utf-8")
    print("encoding utf8 readlines", handle.readlines())
    handle.close()

    for encoding, text in (("latin-1", "café £\n"), ("ascii", "plain ascii\n")):
        encpath = path("enc_" + encoding + ".txt")
        handle = io.open(encpath, "w", encoding=encoding)
        print("encoding write", encoding, handle.write(text), handle.tell(), handle.encoding)
        handle.close()
        print("encoding raw", encoding, raw_bytes(encpath))
        handle = io.open(encpath, "r", encoding=encoding)
        print("encoding read", encoding, repr(handle.read()), handle.tell(), handle.encoding)
        handle.close()

    bad_utf8 = path("bad_utf8.bin")
    bad_bytes = b"a\xffb\xc3("
    with io.open(bad_utf8, "wb") as handle:
        handle.write(bad_bytes)
    for handler in ("replace", "ignore", "backslashreplace", "surrogateescape"):
        handle = io.open(bad_utf8, "r", encoding="utf-8", errors=handler)
        decoded = handle.read()
        handle.close()
        print("errors utf8 read", handler, repr(decoded))
        handle = io.open(bad_utf8, "r", encoding="utf-8", errors=handler)
        line = handle.readline()
        handle.close()
        print("errors utf8 readline", handler, repr(line))
        if handler == "surrogateescape":
            print("errors surrogate codepoints", [ord(ch) for ch in decoded])
    exc_type_msg("errors utf8 strict", lambda: strict_read(bad_utf8, "utf-8"))

    handle = io.open(bad_utf8, "r", encoding="utf-8", errors="surrogateescape")
    escaped = handle.read()
    handle.close()
    surrogate_out = path("surrogate_roundtrip.bin")
    handle = io.open(surrogate_out, "w", encoding="utf-8", errors="surrogateescape")
    print("errors surrogate write", handle.write(escaped), len(escaped))
    handle.close()
    print(
        "errors surrogate raw",
        raw_bytes(surrogate_out),
        raw_bytes(surrogate_out) == bad_bytes,
    )

    bad_ascii = path("bad_ascii.bin")
    with io.open(bad_ascii, "wb") as handle:
        handle.write(b"a\xffb")
    for handler in ("replace", "ignore", "backslashreplace"):
        handle = io.open(bad_ascii, "r", encoding="ascii", errors=handler)
        print("errors ascii read", handler, repr(handle.read()))
        handle.close()
    exc_type_msg("errors ascii strict", lambda: strict_read(bad_ascii, "ascii"))

    boundary_bad = path("bad_boundary.bin")
    with io.open(boundary_bad, "wb") as handle:
        handle.write(b"a" * 131071 + b"\xff" + b"b")
    handle = io.open(boundary_bad, "r", encoding="utf-8", errors="replace")
    replaced = handle.read()
    handle.close()
    print(
        "errors boundary replace",
        len(replaced),
        replaced[131071] == "\ufffd",
        repr(replaced[131071:]),
        repr(replaced[:1]),
    )
    handle = io.open(boundary_bad, "r", encoding="utf-8", errors="ignore")
    ignored = handle.read()
    handle.close()
    print("errors boundary ignore", len(ignored), repr(ignored[131070:]), repr(ignored[:1]))
    exc_type("errors boundary strict", lambda: strict_read(boundary_bad, "utf-8"))

    boundary_mb = path("boundary_multibyte.bin")
    with io.open(boundary_mb, "wb") as handle:
        handle.write(b"a" * 131071 + b"\xc3\xa9" + b"b\n")
    handle = io.open(boundary_mb, "r", encoding="utf-8")
    multibyte_text = handle.read()
    handle.close()
    print(
        "encoding boundary multibyte",
        len(multibyte_text),
        multibyte_text[131071] == "é",
        repr(multibyte_text[-3:]),
        multibyte_text[-2] == "b",
    )

    # --- 5. buffering and line buffering ------------------------------------
    print("=== 5 buffering")
    bufpath = path("buf8.txt")
    handle = io.open(bufpath, "w", encoding="utf-8", buffering=8)
    print("buffering8 open raw", raw_bytes(bufpath))
    print("buffering8 write4", handle.write("abcd"), raw_bytes(bufpath))
    print("buffering8 tell", handle.tell(), raw_bytes(bufpath))
    print("buffering8 write2", handle.write("ef"), raw_bytes(bufpath))
    print("buffering8 flush", handle.flush(), raw_bytes(bufpath))
    print("buffering8 write2b", handle.write("gh"), raw_bytes(bufpath))
    print("buffering8 seek2", handle.seek(2), raw_bytes(bufpath))
    print("buffering8 write2c", handle.write("IJ"), raw_bytes(bufpath))
    print("buffering8 tell2", handle.tell(), raw_bytes(bufpath))
    handle.close()
    print("buffering8 close raw", raw_bytes(bufpath))

    linebuf = path("linebuf.txt")
    handle = io.open(linebuf, "w", encoding="utf-8", buffering=1)
    handle.write("abc")
    print("line buffering pending", raw_bytes(linebuf))
    handle.write("d\nef")
    print("line buffering after newline", raw_bytes(linebuf))
    print("line buffering flush", handle.flush(), raw_bytes(linebuf))
    handle.write("tail")
    print("line buffering tail pending", raw_bytes(linebuf))
    handle.close()
    print("line buffering close raw", raw_bytes(linebuf))

    defaultbuf = path("default_buf.txt")
    handle = io.open(defaultbuf, "w", encoding="utf-8")
    print("default write", handle.write("hello"), raw_bytes(defaultbuf))
    print("default pending", handle.write(" world\n"), raw_bytes(defaultbuf))
    print("default flush", handle.flush(), raw_bytes(defaultbuf))
    print("default tail", handle.write("tail"), raw_bytes(defaultbuf))
    handle.close()
    print("default close raw", raw_bytes(defaultbuf))
    exc_type(
        "buffering unbuffered text",
        lambda: io.open(path("unbuffered.txt"), "w", encoding="utf-8", buffering=0),
    )

    # --- 6. mixed read/write modes ------------------------------------------
    print("=== 6 mixed modes")
    rplus = path("rplus.txt")
    with io.open(rplus, "w", encoding="utf-8") as handle:
        handle.write("abcdef")
    handle = io.open(rplus, "r+", encoding="utf-8")
    print("rplus read2", repr(handle.read(2)), handle.tell())
    print("rplus seek2", handle.seek(2), handle.tell())
    print("rplus write2", handle.write("XY"), handle.tell())
    print("rplus seek0", handle.seek(0), repr(handle.read()), handle.tell())
    handle.close()
    print("rplus raw", raw_bytes(rplus))

    wplus = path("wplus.txt")
    handle = io.open(wplus, "w+", encoding="utf-8")
    print("wplus init", handle.tell())
    print("wplus write", handle.write("hello"), handle.tell())
    print("wplus seek0", handle.seek(0), handle.tell())
    print("wplus write2", handle.write("HE"), handle.tell())
    print("wplus seek0b", handle.seek(0), handle.tell(), repr(handle.read()), handle.tell())
    print("wplus seek2", handle.seek(2), handle.tell(), repr(handle.read()), handle.tell())
    handle.close()
    print("wplus raw", raw_bytes(wplus))

    appendpath = path("append.txt")
    with io.open(appendpath, "w", encoding="utf-8") as handle:
        handle.write("base\n")
    handle = io.open(appendpath, "a", encoding="utf-8")
    print("append a init", handle.tell(), handle.mode)
    print("append a seek2", handle.seek(2), handle.tell())
    print("append a write", handle.write("XY"), handle.tell())
    handle.close()
    print("append a raw", raw_bytes(appendpath))
    with io.open(appendpath, "w", encoding="utf-8") as handle:
        handle.write("base\n")
    handle = io.open(appendpath, "a+", encoding="utf-8")
    print("append a+ init", handle.tell(), handle.mode)
    print("append a+ seek0", handle.seek(0), handle.tell())
    print("append a+ read", repr(handle.read()), handle.tell())
    print("append a+ write", handle.write("Q"), handle.tell())
    print("append a+ read2", repr(handle.read()), handle.tell())
    handle.close()
    print("append a+ raw", raw_bytes(appendpath))

    xexisting = path("xexisting.txt")
    with io.open(xexisting, "w", encoding="utf-8") as handle:
        handle.write("keep\n")
    exc_type("x existing", lambda: io.open(xexisting, "x", encoding="utf-8"))
    print("x existing raw", raw_bytes(xexisting))

    unirplus = path("unicode_rplus.txt")
    with io.open(unirplus, "w", encoding="utf-8") as handle:
        handle.write("héllo\nwörld\n")
    handle = io.open(unirplus, "r+", encoding="utf-8")
    line = handle.readline()
    print("unicode rplus line1", len(line), repr(line), handle.closed)
    print("unicode rplus seek0", handle.seek(0))
    part = handle.read(2)
    print("unicode rplus read2", repr(part), len(part))
    part = handle.read(3)
    print("unicode rplus read3", repr(part), len(part))
    part = handle.read(1)
    print("unicode rplus read1", repr(part))
    part = handle.read(2)
    print("unicode rplus read2b", repr(part))
    print("unicode rplus overwrite seek0", handle.seek(0))
    print("unicode rplus overwrite write", handle.write("X"))
    print("unicode rplus overwrite seek0b", handle.seek(0))
    print("unicode rplus overwrite read", repr(handle.read()), handle.closed)
    handle.close()
    print(
        "unicode rplus raw",
        raw_bytes(unirplus),
        raw_bytes(unirplus) == "Xéllo\nwörld\n".encode("utf-8"),
        len(raw_bytes(unirplus)),
    )

    mixed_boundary = path("mixed_boundary.txt")
    tail = "TAIL-original-é-text\n"
    with io.open(mixed_boundary, "wb") as handle:
        handle.write(b"a" * 131071 + b"\r\n" + tail.encode("utf-8"))
    handle = io.open(mixed_boundary, "r+", encoding="utf-8", newline="\n")
    line = handle.readline()
    print("mixed boundary line1", len(line), repr(line[-2:]), handle.tell())
    print("mixed boundary seek", handle.seek(131073), handle.tell())
    print("mixed boundary write", handle.write("XYZ"), handle.tell())
    print("mixed boundary seek0", handle.seek(0), handle.tell())
    whole = handle.read()
    print(
        "mixed boundary read",
        len(whole),
        repr(whole[131065:131085]),
        repr(whole[-8:]),
        handle.closed,
    )
    handle.close()
    mixed_raw = raw_bytes(mixed_boundary)
    print("mixed boundary raw", len(mixed_raw), mixed_raw[131070:131080], mixed_raw[-8:])

    # --- 7. text/binary mix-ups ---------------------------------------------
    print("=== 7 text/binary mix-ups")
    mixup = path("mixup.txt")
    handle = io.open(mixup, "w", encoding="utf-8")
    exc_type("mixup text write bytes", lambda: handle.write(b"x"))
    handle.close()
    binpath = path("mixup.bin")
    handle = io.open(binpath, "wb")
    exc_type("mixup binary write str", lambda: handle.write("x"))
    print("mixup binary write bytes", handle.write(b"abc"), handle.tell())
    handle.close()
    with io.open(mixup, "w", encoding="utf-8") as handle:
        handle.write("hé")
    handle = io.open(mixup, "r", encoding="utf-8")
    text_data = handle.read()
    print("mixup text read", type(text_data).__name__, repr(text_data), len(text_data), handle.closed)
    exc_type("mixup text readinto", lambda: handle.readinto(bytearray(2)))
    handle.close()
    handle = io.open(binpath, "rb")
    binary_data = handle.read()
    print("mixup binary read", type(binary_data).__name__, binary_data, handle.tell())
    handle.close()

    # --- 8. fileno and descriptor-backed streams ----------------------------
    print("=== 8 fileno and descriptors")
    fd_read_path = path("fd_read.txt")
    with io.open(fd_read_path, "w", encoding="utf-8") as handle:
        handle.write("fd-text-héllo\n")
    fd = os.open(fd_read_path, os.O_RDONLY)
    handle = io.open(fd, "r", encoding="utf-8")
    data = handle.read()
    print(
        "fd read",
        repr(data),
        len(data),
        isinstance(handle.fileno(), int),
        isinstance(handle.name, int),
        handle.closed,
    )
    handle.close()
    exc_type("fd read closed", lambda: os.fstat(fd))

    fd_write_path = path("fd_write.txt")
    fd = os.open(fd_write_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    handle = io.open(fd, "w", encoding="utf-8")
    print(
        "fd write",
        handle.write("fd-write-é"),
        handle.closed,
        handle.name == fd,
        isinstance(handle.name, int),
    )
    handle.close()
    print("fd write raw", raw_bytes(fd_write_path))
    exc_type("fd write closed", lambda: os.fstat(fd))

    fd = os.open(fd_read_path, os.O_RDONLY)
    handle = io.open(fd, "r", encoding="utf-8", closefd=False)
    data = handle.read()
    print("fd closefd false read", repr(data), isinstance(handle.name, int))
    handle.close()
    print("fd closefd false still open", os.fstat(fd).st_size)
    os.close(fd)

    # --- 9. subclassing -----------------------------------------------------
    print("=== 9 subclassing")

    class CustomTextWrapper(io.TextIOWrapper):
        def __init__(self, raw, tag="T"):
            super().__init__(raw, encoding="utf-8")
            self.tag = tag

        def shout(self, text):
            return self.write(text.upper())

    raw_buffer = io.BytesIO()
    wrapper = CustomTextWrapper(raw_buffer, "custom")
    print(
        "subclass text init",
        type(wrapper).__name__,
        isinstance(wrapper, io.TextIOWrapper),
        isinstance(wrapper, io.TextIOBase),
        wrapper.tag,
        wrapper.encoding,
        wrapper.closed,
    )
    print("subclass text write", wrapper.shout("héllo\n"))
    print("subclass text flush", wrapper.flush(), wrapper.closed)
    print("subclass text raw", raw_buffer.getvalue())
    wrapper.close()
    print("subclass text closed", wrapper.closed, raw_buffer.closed)

    class CustomString(io.StringIO):
        def __init__(self, initial, tag="S"):
            super().__init__(initial)
            self.tag = tag

        def wrap(self):
            return "<" + self.getvalue() + ">"

    class CustomBytes(io.BytesIO):
        def __init__(self, initial, tag="B"):
            super().__init__(initial)
            self.tag = tag

        def wrap(self):
            return b"<" + self.getvalue() + b">"

    text_copy = CustomString("ab", "S")
    print(
        "subclass string basics",
        type(text_copy).__name__,
        text_copy.tag,
        repr(text_copy.wrap()),
        isinstance(text_copy, io.TextIOBase),
        text_copy.closed,
    )
    text_copy.seek(0)
    print("subclass string read", repr(text_copy.read()), text_copy.tell())
    text_copy.close()
    bytes_copy = CustomBytes(b"ab", "B")
    print(
        "subclass bytes basics",
        type(bytes_copy).__name__,
        bytes_copy.tag,
        bytes_copy.wrap(),
        isinstance(bytes_copy, io.BufferedIOBase),
        bytes_copy.closed,
    )
    bytes_copy.seek(1)
    print("subclass bytes read", bytes_copy.read(), bytes_copy.tell())
    bytes_copy.close()

    open_type = path("open_type.txt")
    with io.open(open_type, "w", encoding="utf-8") as handle:
        print(
            "open type text write",
            type(handle).__name__,
            isinstance(handle, io.TextIOWrapper),
            isinstance(handle, io.TextIOBase),
            isinstance(handle, io.BufferedIOBase),
            isinstance(handle, io.IOBase),
        )
        handle.write("type\n")
    with io.open(open_type, "r", encoding="utf-8") as handle:
        print(
            "open type text read",
            type(handle).__name__,
            isinstance(handle, io.TextIOWrapper),
            isinstance(handle, io.TextIOBase),
        )
    with io.open(open_type, "rb") as handle:
        print(
            "open type binary read",
            type(handle).__name__,
            isinstance(handle, io.BufferedReader),
            isinstance(handle, io.BufferedIOBase),
            isinstance(handle, io.IOBase),
        )
    with io.open(open_type, "wb") as handle:
        print(
            "open type binary write",
            type(handle).__name__,
            isinstance(handle, io.BufferedWriter),
            isinstance(handle, io.BufferedIOBase),
        )

    # --- 10. files larger than the read-ahead buffer ------------------------
    print("=== 10 larger than buffer")
    bigpath = path("big.txt")
    tail_rows = "".join(("row %04d é€😀\n" % index) for index in range(2500))
    big_bytes = b"a" * 131071 + b"\r\n" + tail_rows.encode("utf-8")
    with io.open(bigpath, "wb") as handle:
        handle.write(big_bytes)
    print("large size", len(big_bytes))

    handle = io.open(bigpath, "r", encoding="utf-8")
    all_lines = handle.readlines()
    print(
        "large readlines",
        len(all_lines),
        sum(len(line) for line in all_lines),
        len(all_lines[0]),
        repr(all_lines[0][-2:]),
        repr(all_lines[1]),
        repr(all_lines[1250]),
        repr(all_lines[-1]),
        handle.closed,
        repr(handle.newlines),
    )
    handle.close()

    handle = io.open(bigpath, "r", encoding="utf-8")
    iterator = iter(handle)
    first_line = next(iterator)
    rest_lines = list(iterator)
    exc_type("large iter stop", lambda: next(iterator))
    print(
        "large iter",
        len(rest_lines) + 1,
        len(first_line),
        repr(first_line[-2:]),
        repr(rest_lines[0]),
        repr(rest_lines[1249]),
        repr(rest_lines[-1]),
        handle.closed,
        repr(handle.newlines),
    )
    handle.close()

    handle = io.open(bigpath, "r", encoding="utf-8")
    count = 0
    total = 0
    first_len = 0
    first_tail = ""
    second_line = ""
    middle_line = ""
    last_line = ""
    while True:
        line = handle.readline()
        if line == "":
            break
        count += 1
        total += len(line)
        if count == 1:
            first_len = len(line)
            first_tail = line[-2:]
        elif count == 2:
            second_line = line
        elif count == 1251:
            middle_line = line
        last_line = line
    print(
        "large readline",
        count,
        total,
        first_len,
        repr(first_tail),
        repr(second_line),
        repr(middle_line),
        repr(last_line),
        handle.closed,
        repr(handle.newlines),
    )
    handle.close()

    handle = io.open(bigpath, "r", encoding="utf-8")
    whole = handle.read()
    print(
        "large read",
        len(whole),
        repr(whole[:1]),
        repr(whole[131070:131074]),
        repr(whole[-10:]),
        whole.count("\n"),
        handle.closed,
        repr(handle.newlines),
    )
    handle.close()

    bigwrite = path("bigwrite.txt")
    out_text = "".join(("wrow %04d é€😀\n" % index) for index in range(2500))
    handle = io.open(bigwrite, "w", encoding="utf-8")
    print("large write", handle.write(out_text), len(out_text), handle.closed)
    handle.close()
    out_raw = raw_bytes(bigwrite)
    print(
        "large write raw",
        len(out_raw),
        out_raw[:5],
        out_raw[-5:],
        out_raw == out_text.encode("utf-8"),
    )
    handle = io.open(bigwrite, "r", encoding="utf-8")
    back = handle.read()
    print(
        "large write readback",
        len(back),
        back == out_text,
        handle.closed,
        repr(handle.newlines),
    )
    handle.close()

    # --- 11. drop and GC churn ---------------------------------------------
    print("=== 11 GC churn")
    droppath = path("drop.txt")

    def write_and_drop():
        drop_handle = io.open(droppath, "w", encoding="utf-8")
        drop_handle.write("dropped ünïcode\n")
        del drop_handle

    write_and_drop()
    gc.collect()
    print("gc drop raw", raw_bytes(droppath))

    livepath = path("live.txt")
    live = io.open(livepath, "w", encoding="utf-8")
    live.write("live-start\n")
    churnpath = path("churn.txt")
    last_churn = ""
    for index in range(50):
        churn = io.open(churnpath, "w", encoding="utf-8")
        churn.write("churn-%02d\n" % index)
        churn.close()
        last_churn = "churn-%02d\n" % index
    dropped_paths = []
    for index in range(12):
        drop_path = path("drop_%02d.txt" % index)
        dropped_paths.append(drop_path)
        dropped = io.open(drop_path, "w", encoding="utf-8")
        dropped.write("drop-%02d-é\n" % index)
        del dropped
    gc.collect()
    live.write("live-end\n")
    live.flush()
    print(
        "gc churn closed",
        raw_bytes(churnpath) == last_churn.encode("utf-8"),
        last_churn.strip(),
    )
    dropped_sum = 0
    for drop_path in dropped_paths:
        dropped_sum += len(raw_bytes(drop_path))
    dropped_first = raw_bytes(dropped_paths[0])
    dropped_last = raw_bytes(dropped_paths[-1])
    print(
        "gc churn dropped",
        len(dropped_paths),
        dropped_sum,
        repr(dropped_first),
        repr(dropped_last),
    )
    print("gc churn live open", live.closed, live.tell(), raw_bytes(livepath))
    live.close()
    print(
        "gc churn live raw",
        raw_bytes(livepath),
        raw_bytes(livepath) == "live-start\nlive-end\n".encode("utf-8"),
    )
