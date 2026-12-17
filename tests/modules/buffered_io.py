import gc
import io
import os
import tempfile


def raw_bytes(path):
    with io.open(path, "rb") as handle:
        return handle.read()


def write_and_drop(path):
    handle = io.open(path, "w", encoding="utf-8")
    handle.write("dropped\n")
    del handle
    gc.collect()


with tempfile.TemporaryDirectory() as directory:
    newline_labels = ["none", "empty", "lf", "cr", "crlf"]
    newline_values = [None, "", "\n", "\r", "\r\n"]

    # Write-side newline translation.
    for index in range(len(newline_labels)):
        label = newline_labels[index]
        newline = newline_values[index]
        path = os.path.join(directory, "newline_write_" + label + ".txt")
        with io.open(path, "w", encoding="utf-8", newline=newline) as handle:
            written = handle.write("a\nb\n")
        print("newline write", label, written, raw_bytes(path))

    # Read-side translation and line splitting.
    mixed = os.path.join(directory, "newline_mixed.txt")
    with io.open(mixed, "wb") as handle:
        handle.write(b"a\r\nb\rc\nd\r\n")
    for index in range(len(newline_labels)):
        label = newline_labels[index]
        newline = newline_values[index]
        with io.open(mixed, "r", encoding="utf-8", newline=newline) as handle:
            whole = handle.read()
        with io.open(mixed, "r", encoding="utf-8", newline=newline) as handle:
            iterated = list(handle)
        with io.open(mixed, "r", encoding="utf-8", newline=newline) as handle:
            readlines = []
            while True:
                line = handle.readline()
                if line == "":
                    break
                readlines.append(line)
        print("newline read", label, repr(whole), iterated, readlines)

    # Decode failures from invalid UTF-8 at position 1.
    invalid_utf8 = os.path.join(directory, "invalid_utf8.bin")
    with io.open(invalid_utf8, "wb") as handle:
        handle.write(b"a\xffb")
    decode_handlers = ["strict", "ignore", "replace", "backslashreplace"]
    for index in range(len(decode_handlers)):
        handler = decode_handlers[index]
        try:
            with io.open(
                invalid_utf8, "r", encoding="utf-8", errors=handler
            ) as handle:
                decoded = handle.read()
            print("decode utf-8", handler, repr(decoded))
        except Exception as exc:
            print("decode utf-8", handler, type(exc).__name__, str(exc))

    # Decode failures from an out-of-range byte in ASCII.
    invalid_ascii = os.path.join(directory, "invalid_ascii.bin")
    with io.open(invalid_ascii, "wb") as handle:
        handle.write(b"a\xffb")
    for index in range(len(decode_handlers)):
        handler = decode_handlers[index]
        try:
            with io.open(
                invalid_ascii, "r", encoding="ascii", errors=handler
            ) as handle:
                decoded = handle.read()
            print("decode ascii", handler, repr(decoded))
        except Exception as exc:
            print("decode ascii", handler, type(exc).__name__, str(exc))

    # surrogateescape round-trips the invalid byte through a lone surrogate.
    roundtrip = os.path.join(directory, "surrogateescape.bin")
    with io.open(
        invalid_utf8, "r", encoding="utf-8", errors="surrogateescape"
    ) as handle:
        escaped = handle.read()
    with io.open(
        roundtrip, "w", encoding="utf-8", errors="surrogateescape"
    ) as handle:
        handle.write(escaped)
    print("surrogateescape roundtrip", raw_bytes(roundtrip))

    # Encode failures from an unrepresentable character in ASCII.
    encode_handlers = [
        "strict",
        "ignore",
        "replace",
        "backslashreplace",
        "xmlcharrefreplace",
        "namereplace",
    ]
    for index in range(len(encode_handlers)):
        handler = encode_handlers[index]
        path = os.path.join(directory, "encode_" + handler + ".bin")
        try:
            with io.open(path, "w", encoding="ascii", errors=handler) as handle:
                written = handle.write("a\u00e9")
            print("encode ascii", handler, written, raw_bytes(path))
        except Exception as exc:
            print(
                "encode ascii",
                handler,
                type(exc).__name__,
                str(exc),
                raw_bytes(path),
            )

    # Unknown error handlers are looked up lazily, only when an error occurs.
    valid = os.path.join(directory, "unknown_valid.txt")
    with io.open(valid, "w", encoding="utf-8") as handle:
        handle.write("ok")
    handle = io.open(valid, "r", encoding="utf-8", errors="bogus")
    print("unknown valid read", repr(handle.read()))
    handle.close()

    handle = io.open(invalid_utf8, "r", encoding="utf-8", errors="bogus")
    try:
        handle.read()
    except Exception as exc:
        print("unknown decode", type(exc).__name__, str(exc))
    handle.close()

    unknown_encode = os.path.join(directory, "unknown_encode.txt")
    handle = io.open(unknown_encode, "w", encoding="ascii", errors="bogus")
    try:
        handle.write("\u00e9")
    except Exception as exc:
        print("unknown encode", type(exc).__name__, str(exc))
    handle.close()
    print("unknown encode raw", raw_bytes(unknown_encode))

    # Append mode: cursor starts at EOF and every write lands at EOF.
    path = os.path.join(directory, "mode_a.txt")
    with io.open(path, "w", encoding="utf-8") as handle:
        handle.write("head\n")
    with io.open(path, "a", encoding="utf-8") as handle:
        print("a initial tell", handle.tell())
        handle.seek(1)
        print("a seek tell", handle.tell())
        written = handle.write("tail")
        print("a write", written, "tell", handle.tell())
        print("a raw after tell", raw_bytes(path))
    print("a raw after close", raw_bytes(path))

    # Append update mode: initial tell at EOF, reads seek freely, writes append.
    with io.open(path, "w", encoding="utf-8") as handle:
        handle.write("head\n")
    with io.open(path, "a+", encoding="utf-8") as handle:
        print("a+ initial tell", handle.tell())
        handle.seek(0)
        print("a+ seek0 tell", handle.tell())
        print("a+ read2", repr(handle.read(2)), "tell", handle.tell())
        written = handle.write("X")
        print("a+ write", written, "tell", handle.tell())
        print("a+ raw after tell", raw_bytes(path))
        handle.seek(0)
        print("a+ read all", repr(handle.read()), "tell", handle.tell())
    print("a+ raw after close", raw_bytes(path))

    # Exclusive creation mode.
    exclusive = os.path.join(directory, "mode_x.txt")
    with io.open(exclusive, "x", encoding="utf-8") as handle:
        print("x write", handle.write("created\n"))
    print("x raw", raw_bytes(exclusive))
    try:
        io.open(exclusive, "x", encoding="utf-8")
        print("x existing", "no error")
    except Exception as exc:
        print("x existing", type(exc).__name__)
    print("x raw after failure", raw_bytes(exclusive))

    # Read/write interleaving in text mode with explicit seeks.
    path = os.path.join(directory, "mode_rplus.txt")
    with io.open(path, "w", encoding="utf-8") as handle:
        handle.write("0123456789")
    with io.open(path, "r+", encoding="utf-8") as handle:
        print("r+ initial tell", handle.tell())
        print("r+ read3", repr(handle.read(3)), "tell", handle.tell())
        handle.seek(2)
        print("r+ seek2 tell", handle.tell())
        written = handle.write("AB")
        print("r+ write", written, "tell", handle.tell())
        print("r+ raw after tell", raw_bytes(path))
        handle.seek(0)
        print("r+ read all", repr(handle.read()), "tell", handle.tell())
    print("r+ raw after close", raw_bytes(path))

    # Binary read/write interleaving: a write after a read replaces bytes at
    # the logical cursor (read-ahead is discarded and the descriptor repositioned).
    path = os.path.join(directory, "mode_rplusb.bin")
    with io.open(path, "wb") as handle:
        handle.write(b"0123456789")
    with io.open(path, "r+b") as handle:
        print("r+b read3", repr(handle.read(3)), "tell", handle.tell())
        written = handle.write(b"AB")
        print("r+b write", written, "tell", handle.tell())
        handle.flush()
        print("r+b raw after flush", raw_bytes(path))
        handle.seek(0)
        print("r+b raw after seek", raw_bytes(path))
        print("r+b read all", repr(handle.read()), "tell", handle.tell())
    print("r+b raw after close", raw_bytes(path))

    # Write/read truncating update mode.
    path = os.path.join(directory, "mode_wplus.txt")
    with io.open(path, "w", encoding="utf-8") as handle:
        handle.write("old")
    with io.open(path, "w+", encoding="utf-8") as handle:
        print("w+ initial tell", handle.tell())
        written = handle.write("xyz")
        print("w+ write", written, "tell", handle.tell())
        print("w+ raw after tell", raw_bytes(path))
        handle.seek(0)
        print("w+ read", repr(handle.read()), "tell", handle.tell())
        handle.seek(1)
        written = handle.write("Q")
        print("w+ write at1", written, "tell", handle.tell())
        print("w+ raw after tell2", raw_bytes(path))
        handle.seek(0)
        print("w+ read all", repr(handle.read()), "tell", handle.tell())
    print("w+ raw after close", raw_bytes(path))

    # Closed state, idempotent close, and context-manager close.
    path = os.path.join(directory, "closed.txt")
    with io.open(path, "w", encoding="utf-8") as handle:
        print("context enter closed", handle.closed)
        handle.write("context\n")
    print("context exit closed", handle.closed, raw_bytes(path))

    handle = io.open(path, "r", encoding="utf-8")
    print("closed initial", handle.closed)
    handle.close()
    print("closed after close", handle.closed)
    handle.close()
    print("closed idempotent", handle.closed)
    try:
        handle.read()
    except Exception as exc:
        print("closed read", type(exc).__name__)
    try:
        handle.write("x")
    except Exception as exc:
        print("closed write", type(exc).__name__)
    try:
        handle.flush()
    except Exception as exc:
        print("closed flush", type(exc).__name__)
    try:
        handle.tell()
    except Exception as exc:
        print("closed tell", type(exc).__name__)

    # Binary buffering=0 is raw and unbuffered.
    path = os.path.join(directory, "buffer_zero.bin")
    handle = io.open(path, "wb", buffering=0)
    print("unbuffered write", handle.write(b"raw\n"), raw_bytes(path))
    handle.close()
    handle = io.open(path, "rb", buffering=0)
    print("unbuffered read", repr(handle.read()))
    handle.close()

    # Text mode refuses buffering=0.
    path = os.path.join(directory, "text_zero.txt")
    try:
        io.open(path, "w", buffering=0, encoding="utf-8")
        print("text unbuffered", "no error")
    except Exception as exc:
        print("text unbuffered", type(exc).__name__, str(exc))

    # Explicit binary buffer size: buffering, flush, seek and tell behavior.
    path = os.path.join(directory, "buffer_eight.bin")
    handle = io.open(path, "wb", buffering=8)
    print("buffer8 write", handle.write(b"1234"))
    print("buffer8 raw before flush", raw_bytes(path))
    print("buffer8 tell", handle.tell())
    handle.flush()
    print("buffer8 raw after flush", raw_bytes(path))
    print("buffer8 write5", handle.write(b"56789"))
    print("buffer8 raw pending", raw_bytes(path))
    handle.seek(0)
    print("buffer8 seek tell", handle.tell(), "raw", raw_bytes(path))
    print("buffer8 write overwrite", handle.write(b"ZZ"), "tell", handle.tell())
    handle.close()
    print("buffer8 raw after close", raw_bytes(path))

    # Explicit text buffer size: text pending data, tell flush and seek.
    path = os.path.join(directory, "text_eight.txt")
    handle = io.open(path, "w", buffering=8, encoding="utf-8")
    print("text8 write", handle.write("hello"))
    print("text8 raw before tell", raw_bytes(path))
    print("text8 tell", handle.tell())
    print("text8 raw after tell", raw_bytes(path))
    print("text8 write2", handle.write(" world"))
    print("text8 raw pending", raw_bytes(path))
    handle.flush()
    print("text8 raw after flush", raw_bytes(path))
    handle.seek(0)
    print("text8 seek tell", handle.tell())
    handle.close()
    print("text8 raw after close", raw_bytes(path))

    # Text line buffering flushes on newline.
    path = os.path.join(directory, "text_line.txt")
    handle = io.open(path, "w", buffering=1, encoding="utf-8")
    print("line write", handle.write("line"))
    print("line raw no newline", raw_bytes(path))
    print("line write2", handle.write("1\n"))
    print("line raw after newline", raw_bytes(path))
    print("line write3", handle.write("tail"))
    print("line raw pending tail", raw_bytes(path))
    print("line tell", handle.tell())
    print("line raw after tell", raw_bytes(path))
    handle.close()
    print("line raw after close", raw_bytes(path))

    # Default text stream: tell reports and flushes the exact cursor.
    path = os.path.join(directory, "text_default.txt")
    handle = io.open(path, "w", encoding="utf-8")
    print("default write", handle.write("abc"))
    print("default raw before tell", raw_bytes(path))
    print("default tell", handle.tell())
    print("default raw after tell", raw_bytes(path))
    handle.close()
    print("default raw after close", raw_bytes(path))

    # Default binary stream: tell reports the exact byte cursor.
    path = os.path.join(directory, "binary_default.bin")
    handle = io.open(path, "wb")
    print("binary default write", handle.write(b"abc"), "tell", handle.tell())
    handle.close()
    print("binary default raw", raw_bytes(path))

    # Dropping the last reference flushes buffered data.
    path = os.path.join(directory, "drop.txt")
    write_and_drop(path)
    gc.collect()
    print("drop raw", raw_bytes(path))

    # open(fd) with closefd=False leaves the caller's descriptor open.
    fd, mkpath = tempfile.mkstemp()
    os.write(fd, b"mkstemp-fd")
    os.lseek(fd, 0, os.SEEK_SET)
    handle = io.open(fd, "rb", closefd=False)
    print("mkstemp read", repr(handle.read()))
    handle.close()
    print("mkstemp fd open", os.fstat(fd).st_size)
    os.close(fd)
    os.unlink(mkpath)

    # open(fd) with closefd=True owns and closes the descriptor exactly once.
    path = os.path.join(directory, "fd_read.txt")
    with io.open(path, "wb") as handle:
        handle.write(b"fd-read-content")
    fd = os.open(path, os.O_RDONLY)
    handle = io.open(fd, "rb", closefd=True)
    print("fd true read", repr(handle.read()))
    handle.close()
    try:
        os.fstat(fd)
        print("fd true after close", "open")
    except OSError as exc:
        print("fd true after close", type(exc).__name__, exc.errno)
    fd = os.open(path, os.O_RDONLY)
    print("fd reused open", os.fstat(fd).st_size)
    os.close(fd)

    # closefd=False write stream flushes on close and keeps the descriptor open.
    path = os.path.join(directory, "fd_write.txt")
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    handle = io.open(fd, "wb", closefd=False)
    print("fd write", handle.write(b"fd-write-content"))
    handle.close()
    print("fd write raw", raw_bytes(path))
    print("fd write still open", os.fstat(fd).st_size)
    os.close(fd)
