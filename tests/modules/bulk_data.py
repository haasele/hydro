"""Differential semantics for sorting, base64/zlib/pickle, concatenation aliasing,
and regular-expression operations.

Output is deterministic: no addresses, ids, timings, or unordered iteration.
"""

import sys

# Hydro runs this script with tests/modules on sys.path, where sibling test
# scripts such as pickle.py, re.py and zlib.py live; drop it so the stdlib
# modules are imported instead of those sibling files.
if sys.path and sys.path[0].replace("\\", "/").endswith("/tests/modules"):
    sys.path.pop(0)

import base64
import binascii
import gc
import pickle
import re
import zlib


def exc_type(label, fn):
    try:
        fn()
    except Exception as exc:
        print(label, type(exc).__name__)
    else:
        print(label, "no-error")


def fmt_num(value):
    return "nan" if value != value else repr(value)


def fmt_nums(values):
    return [fmt_num(v) for v in values]


# Helpers with untyped parameters keep intentional runtime-error probes out of
# the static type checker; they still raise the same errors at runtime.
def add_values(left, right):
    return left + right


def iadd_value(value, extra):
    value += extra
    return value


def call_iadd(target, other):
    return target.__iadd__(other)


def dynamic_list(first, second):
    return [first, second]


def call_sorted(values):
    return sorted(values)


def sort_in_place(values):
    values.sort()
    return None


def call_b64encode(data):
    return base64.b64encode(data)


def call_b64decode(data):
    return base64.b64decode(data)


def call_b2a_base64(data):
    return binascii.b2a_base64(data)


def call_re_compile(pattern):
    return re.compile(pattern)


def call_re_findall(pattern, text):
    return re.findall(pattern, text)


def call_compiled_findall(pattern, text):
    return re.compile(pattern).findall(text)


def call_re_sub(pattern, repl, text):
    return re.sub(pattern, repl, text)


def call_zlib_compress(data, level):
    return zlib.compress(data, level)


def call_zlib_decompress(data, wbits):
    return zlib.decompress(data, wbits)


# ---------------------------------------------------------------- sorting


def sort_section():
    print("sort-stability-ints", sorted([2, 1, 1, 2, 1]))
    print("sort-stability-reverse", sorted([2, 1, 1, 2, 1], reverse=True))

    pairs = [(1, "a"), (1, "b"), (0, "c"), (1, "d"), (0, "e")]
    print("sort-stability-tuples", sorted(pairs))
    print("sort-stability-tuples-reverse", sorted(pairs, reverse=True))

    records = [(2, "x"), (1, "a"), (2, "y"), (1, "b"), (2, "z")]
    print("sort-key-equal", [r[1] for r in sorted(records, key=lambda r: r[0])])
    print(
        "sort-key-equal-reverse",
        [r[1] for r in sorted(records, key=lambda r: r[0], reverse=True)],
    )
    print(
        "sort-key-neg-reverse",
        [r[1] for r in sorted(records, key=lambda r: -r[0])],
    )
    print(
        "sort-attr-equal",
        [r[1] for r in sorted(records, key=lambda r: r[0], reverse=True)],
    )

    calls = []

    def counted(value):
        calls.append(value)
        return -value

    data = [3, 1, 2, 1, 3]
    print("sort-key-count-result", sorted(data, key=counted))
    print("sort-key-count-calls", len(calls))
    calls.clear()
    print("sort-key-count-reverse", sorted(data, key=counted, reverse=True))
    print("sort-key-count-calls-reverse", len(calls))

    # key exception restores the list unchanged
    restored = [4, 3, 2, 1]
    seen = []

    def bad_key(value):
        if len(seen) == 2:
            raise RuntimeError("bad key")
        seen.append(value)
        return value

    exc_type("sort-key-exception", lambda: restored.sort(key=bad_key))
    print("sort-key-exception-list", restored)

    # key mutating the list length -> ValueError
    mut_key = [3, 1, 2]

    def mutating_key(value):
        mut_key.append(value)
        return value

    exc_type("sort-key-modifies-list", lambda: mut_key.sort(key=mutating_key))

    # __lt__ mutating the list length -> ValueError
    mut_lt = []

    class MutatingCompare:
        def __init__(self, value):
            self.value = value

        def __lt__(self, other):
            mut_lt.append(self.value)
            return self.value < other.value

    mut_lt.extend([MutatingCompare(3), MutatingCompare(1), MutatingCompare(2)])
    exc_type("sort-lt-modifies-list", lambda: mut_lt.sort())

    # sorted() copies first: mutating the source during key evaluation is fine
    source = [3, 1, 2]

    def source_key(value):
        source.append(value)
        return value

    sorted_copy = sorted(source, key=source_key)
    print("sort-sorted-copy-result", sorted_copy)
    print("sort-sorted-copy-source", source)
    exc_type("sort-sorted-copy-no-error", lambda: sorted([1, 2, 0]))

    # mixed-type unorderable -> TypeError
    exc_type("sort-mixed-type", lambda: call_sorted(dynamic_list(1, "a")))
    exc_type("sort-mixed-key-missing", lambda: call_sorted(dynamic_list(1, None)))
    exc_type("sort-none-with-int", lambda: sort_in_place(dynamic_list(None, 1)))

    # NaN comparisons and sorting
    nan = float("nan")
    print("nan-lt", nan < 1.0, 1.0 < nan, nan > 1.0)
    print("nan-eq", nan == nan, nan != nan)
    print("sort-nan-1", fmt_nums(sorted([nan, 1.0, 2.0])))
    print("sort-nan-2", fmt_nums(sorted([2.0, nan, 1.0])))
    print("sort-nan-3", fmt_nums(sorted([1.0, nan, nan, 0.5])))
    print("sort-nan-reverse", fmt_nums(sorted([nan, 2.0, 1.0], reverse=True)))
    print("sort-nan-tuples", sorted([(1, "a"), (0, "b")]))

    # __lt__-only objects
    class OnlyLt:
        def __init__(self, value):
            self.value = value

        def __lt__(self, other):
            return self.value < other.value

    class NoLt:
        def __init__(self, value):
            self.value = value

    objs = [OnlyLt(3), OnlyLt(1), OnlyLt(2), OnlyLt(1)]
    sorted_objs = sorted(objs)
    print("sort-lt-only", [o.value for o in sorted_objs])
    print("sort-lt-only-reverse", [o.value for o in sorted(objs, reverse=True)])
    exc_type("sort-no-lt", lambda: sorted([NoLt(1), NoLt(2)]))

    # empty and one-element lists
    print("sort-empty", sorted([]))
    print("sort-one", sorted([7]))
    single = [7]
    print("sort-empty-reverse", sorted([], reverse=True))
    print("sort-one-reverse", sorted([5], reverse=True))
    print("sort-in-place-returns", single.sort())
    print("sort-in-place-single", single)

    # diverse key types
    print("sort-ints", sorted([5, -1, 3, 0, -10]))
    print("sort-floats", [fmt_num(v) for v in sorted([2.5, -1.5, 0.0, 1.0])])
    print("sort-strs", sorted(["pear", "Apple", "banana", ""]))
    print("sort-strs-lower-key", sorted(["pear", "Apple", "banana"], key=str.lower))
    print("sort-bytes", sorted([b"b", b"a", b"aa"]))
    print("sort-tuples-ints", sorted([(2, 3), (2, 1), (1, 9), (2, 2)]))
    print("sort-key-tuple", sorted([(1, "b"), (1, "a"), (0, "z")], key=lambda t: t[0]))

    # huge list
    huge = list(range(50000, 0, -1))
    huge_sorted = sorted(huge)
    print("sort-huge", len(huge_sorted), huge_sorted[0], huge_sorted[-1], sum(huge_sorted))
    rev_huge = sorted(huge_sorted, reverse=True)
    print("sort-huge-reverse", rev_huge[0], rev_huge[-1], len(rev_huge))
    huge_tuples = [(i % 7, i) for i in range(10000)]
    huge_stable = sorted(huge_tuples, key=lambda t: t[0])
    print(
        "sort-huge-stable",
        len(huge_stable),
        huge_stable[0][1],
        huge_stable[-1][1],
        all(huge_stable[i][1] < huge_stable[i + 1][1]
            for i in range(len(huge_stable) - 1) if huge_stable[i][0] == huge_stable[i + 1][0]),
    )


# ---------------------------------------------------------- base64 / binascii


def base64_section():
    for length in range(5):
        raw = bytes(range(length))
        encoded = base64.b64encode(raw)
        decoded = base64.b64decode(encoded)
        print("b64-len", length, encoded, decoded, decoded == raw)

    payload = bytes((i * 37 + 11) % 256 for i in range(257))
    encoded = base64.b64encode(payload)
    print("b64-large", len(encoded), base64.b64decode(encoded) == payload)
    print("b64-4bytes", base64.b64encode(b"\xfb\xff\xbf\x00"))
    print("b64-urlsafe", base64.urlsafe_b64encode(b"\xfb\xff\xbf\x00"))
    print("b64-urlsafe-decode", base64.urlsafe_b64decode(b"-_--AA=="))
    exc_type("b64-urlsafe-nopad", lambda: base64.urlsafe_b64decode(b"-_--AA"))
    print("b64-altchars", base64.b64encode(b"\xfb\xff", altchars=b"-_"))
    print("b64-altchars-decode", base64.b64decode(b"-_8=", altchars=b"-_"))
    print("b64-standard-alphabet", base64.b64encode(b"\xfb\xff"))
    print("b64-validate-ok", base64.b64decode(b"YWJj", validate=True))
    exc_type("b64-validate-bad", lambda: base64.b64decode(b"YW!j", validate=True))
    exc_type("b64-validate-bad-len", lambda: base64.b64decode(b"YQ=", validate=True))
    print("b64-novalidate-ignores", base64.b64decode(b"YWJj!!", validate=False))
    exc_type("b64-invalid-length", lambda: base64.b64decode(b"a"))
    exc_type("b64-bad-padding", lambda: base64.b64decode(b"YQ="))
    exc_type("b64-encode-nonascii-str", lambda: call_b64encode("\xe9"))
    exc_type("b64-decode-nonascii-str", lambda: call_b64decode("\xe9"))
    exc_type("b64-encode-str", lambda: call_b64encode("YWJj"))
    print("b64-decode-str-ascii", base64.b64decode("YWJj"))

    raw = b"\x00\x01\xfe\xff"
    print("b64-bytearray", type(base64.b64encode(bytearray(raw))).__name__,
          base64.b64encode(bytearray(raw)))
    print("b64-memoryview", type(base64.b64encode(memoryview(raw))).__name__,
          base64.b64encode(memoryview(raw)))
    print("b64-decode-bytearray", base64.b64decode(bytearray(b"YWJj")))
    print("b64-decode-memoryview", base64.b64decode(memoryview(b"YWJj")))
    print("b64-encode-empty-memoryview", base64.b64encode(memoryview(b"")))

    print("b64-b2a", binascii.b2a_base64(b"abc"))
    print("b64-b2a-nonewline", binascii.b2a_base64(b"abc", newline=False))
    print("b64-b2a-empty", binascii.b2a_base64(b""))
    print("b64-a2b", binascii.a2b_base64(b"YWJj"))
    print("b64-a2b-newline", binascii.a2b_base64(b"YWJj\n"))
    print("b64-a2b-empty", binascii.a2b_base64(b""))
    exc_type("b64-a2b-bad", lambda: binascii.a2b_base64(b"!!!", strict_mode=True))
    print("b64-a2b-lenient", binascii.a2b_base64(b"YWJj!!"))
    exc_type("b64-a2b-padding", lambda: binascii.a2b_base64(b"YQ="))
    exc_type("b64-b2a-nonascii-str", lambda: call_b2a_base64("\xe9"))


# -------------------------------------------------------------------- zlib


def zlib_section():
    data = b"hydro bulk data zlib payload " * 20
    for level in (0, 1, 6, 9):
        compressed = zlib.compress(data, level)
        out = zlib.decompress(compressed)
        print("zlib-level", level, type(compressed).__name__, out == data, len(out))

    empty_compressed = zlib.compress(b"")
    print("zlib-empty", type(empty_compressed).__name__, zlib.decompress(empty_compressed))
    print("zlib-empty-level", zlib.decompress(zlib.compress(b"", 9)))

    gz = zlib.compress(data, 6, 31)
    print("zlib-gzip", zlib.decompress(gz, 31) == data)
    print("zlib-gzip-auto", zlib.decompress(gz, 47) == data)
    print("zlib-zlib-auto", zlib.decompress(zlib.compress(data), 47) == data)

    co = zlib.compressobj(wbits=-15)
    raw_deflate = co.compress(data) + co.flush()
    do = zlib.decompressobj(wbits=-15)
    print("zlib-raw-deflate", do.decompress(raw_deflate) + do.flush() == data)

    dict_data = b"common dictionary phrase repeated; common dictionary phrase repeated"
    co = zlib.compressobj(9, zlib.DEFLATED, 15, 8, zlib.Z_DEFAULT_STRATEGY, dict_data)
    with_dict = co.compress(dict_data + b"!") + co.flush()
    do = zlib.decompressobj(zdict=dict_data)
    out = do.decompress(with_dict) + do.flush()
    print("zlib-dict", out)
    print("zlib-dict-eof", do.eof, do.unused_data)

    # streaming compressobj / decompressobj with partial input
    stream = zlib.compressobj(6)
    chunks = [stream.compress(data[:100]), stream.compress(data[100:]),
              stream.flush(zlib.Z_SYNC_FLUSH), stream.compress(b"tail"), stream.flush()]
    compressed_stream = b"".join(chunks)
    dec = zlib.decompressobj()
    outputs = []
    for i in range(0, len(compressed_stream), 13):
        outputs.append(dec.decompress(compressed_stream[i:i + 13]))
    outputs.append(dec.flush())
    joined = b"".join(outputs)
    print("zlib-stream", joined == data + b"tail", dec.eof, dec.unused_data)
    print("zlib-stream-compressed-type", type(compressed_stream).__name__)
    print("zlib-stream-length-positive", len(compressed_stream) > 0)

    # empty input via decompressobj and unconsumed data
    dec = zlib.decompressobj()
    first = dec.decompress(b"")
    print("zlib-decompressobj-empty", first, dec.eof)
    tail = zlib.decompressobj().decompress(compressed_stream + b"EXTRA")
    print("zlib-unused-tail-handled", tail == data + b"tail")

    exc_type("zlib-corrupt", lambda: zlib.decompress(b"garbage"))
    exc_type("zlib-corrupt-2", lambda: zlib.decompress(b"\x78\x9c\xff\xff"))
    exc_type("zlib-bad-wbits", lambda: call_zlib_decompress(zlib.compress(data), 7))
    exc_type("zlib-dict-missing", lambda: zlib.decompress(with_dict))
    exc_type("zlib-compress-bad-level", lambda: call_zlib_compress(b"x", 42))
    exc_type("zlib-compressobj-stream-end",
              lambda: (lambda o: (o.flush(), o.flush()))(zlib.compressobj()))


# ------------------------------------------------------------------ pickle


def pickle_section():
    record = {
        "id": 12345,
        "name": "hydro-\u00e9",
        "score": 0.125,
        "active": True,
        "missing": None,
        "tags": ["alpha", "beta", ("nested", 7, False)],
        "child": {"x": [1, 2, 3], "y": (4, 5), "z": {"deep": "value"}},
    }
    max_proto = pickle.HIGHEST_PROTOCOL
    print("pickle-highest", max_proto)
    for proto in range(0, max_proto + 1):
        blob = pickle.dumps(record, protocol=proto)
        loaded = pickle.loads(blob)
        print("pickle-proto", proto, type(blob).__name__, loaded == record)
        print("pickle-proto-repr", proto, loaded["name"], loaded["tags"][2],
              loaded["child"]["y"], loaded["child"]["z"]["deep"])

    # cyclic list and cyclic dict
    cyc_list = []
    cyc_list.append(cyc_list)
    cyc_list.append("leaf")
    loaded_list = pickle.loads(pickle.dumps(cyc_list))
    print("pickle-cycle-list", loaded_list[0] is loaded_list, loaded_list[1])

    cyc_dict = {}
    cyc_dict["self"] = cyc_dict
    cyc_dict["items"] = [1, 2, 3]
    loaded_dict = pickle.loads(pickle.dumps(cyc_dict, protocol=max_proto))
    print("pickle-cycle-dict", loaded_dict["self"] is loaded_dict, loaded_dict["items"])

    # shared references preserved through memo
    shared = ["shared", 1]
    container = [shared, shared, {"a": shared}]
    loaded_shared = pickle.loads(pickle.dumps(container, protocol=max_proto))
    print("pickle-memo-identity",
          loaded_shared[0] is loaded_shared[1],
          loaded_shared[0] is loaded_shared[2]["a"],
          loaded_shared[0] == shared)
    for proto in range(0, max_proto + 1):
        rec = pickle.loads(pickle.dumps(container, protocol=proto))
        print("pickle-memo-all", proto, rec[0] is rec[1], rec[0] is rec[2]["a"])

    # corrupt data -> UnpicklingError
    exc_type("pickle-corrupt", lambda: pickle.loads(b"garbage"))
    exc_type("pickle-corrupt-empty", lambda: pickle.loads(b""))
    exc_type("pickle-corrupt-invalid-op", lambda: pickle.loads(b"\x80\x04\xff"))

    # unsupported objects -> PicklingError
    class LocalOnly:
        pass

    exc_type("pickle-unsupported-lambda", lambda: pickle.dumps(lambda: None))
    exc_type("pickle-unsupported-local-class", lambda: pickle.dumps(LocalOnly()))
    print("pickle-roundtrip-builtins", pickle.loads(pickle.dumps([b"bytes", 1, 2.5, True])))

    # GC stress with cyclic pickled/unpickled structures
    for i in range(30):
        cycle = {"i": i}
        cycle["loop"] = cycle
        cycle["list"] = [cycle, [cycle]]
        clone = pickle.loads(pickle.dumps(cycle))
        if clone["loop"] is not clone or clone["list"][0] is not clone:
            print("pickle-gc-broken", i)
        del cycle, clone
    gc.collect()
    print("pickle-gc-ok", True)


# ------------------------------------------------- concatenation aliasing


def concat_section():
    s = "ab"
    t = s
    s += "cd"
    print("concat-strings", s, t, s is t, s is s, t == "ab")

    loop = ""
    for i in range(6):
        loop += str(i)
    print("concat-loop", loop)

    empty = ""
    empty += ""
    print("concat-empty", repr(empty), empty == "")
    print("concat-unicode", "h\u00e9llo " + "\u4e16\u754c")
    print("concat-unicode-iadd", ("\u03b1" * 3) + "\u03b2")

    before = "keep"

    exc_type("concat-nonstr-add", lambda: add_values("x", 1))
    exc_type("concat-nonstr-iadd", lambda: iadd_value(before, 1))
    print("concat-nonstr-unchanged", before)

    a = b = bytearray(b"x")
    a += b"y"
    print("concat-bytearray-shared", bytes(a), bytes(b), a is b)
    a += bytearray(b"z")
    print("concat-bytearray-ba", bytes(a), bytes(b), a is b)
    mv = memoryview(b"mv")
    a += mv
    print("concat-bytearray-mv", bytes(a), bytes(b), a is b)

    self_alias = bytearray(b"ab")
    alias = self_alias
    exc_type("concat-bytearray-self", lambda: call_iadd(self_alias, self_alias))
    print("concat-bytearray-self-unchanged", bytes(self_alias), bytes(alias),
          self_alias is alias)

    other = bytearray(b"cd")
    self_alias += other
    other += b"!"
    print("concat-bytearray-other-alias", bytes(self_alias), bytes(other))

    ba_loop = bytearray()
    for i in range(5):
        ba_loop += b"ab"
    print("concat-bytearray-loop", bytes(ba_loop))

    other_before = bytearray(b"stay")
    exc_type("concat-bytearray-str", lambda: call_iadd(other_before, "no"))
    exc_type("concat-bytearray-int", lambda: call_iadd(other_before, 3))
    print("concat-bytearray-unchanged", bytes(other_before))
    exc_type("concat-bytearray-operator-str",
             lambda: call_iadd(bytearray(b"a"), "b"))


# ------------------------------------------------------------------- regex


def regex_section():
    compiled = re.compile(r"(\w+)=(\d+)", re.IGNORECASE | re.ASCII)
    print("re-pattern-attr", compiled.pattern, int(compiled.flags), compiled.groups)
    text = "A=10 bb=200 C=3"
    print("re-findall-compiled", compiled.findall(text))
    one_group = re.compile(r"(\w+)=")
    print("re-findall-one", one_group.findall(text))
    zero_group = re.compile(r"\w+=")
    print("re-findall-zero", zero_group.findall(text))
    print("re-findall-three-groups", re.findall(r"(\w)(=)(\d+)", "A=10 b=2"))
    print("re-findall-unmatched-group", re.findall(r"(a)?b", "b ab b"))
    print("re-findall-unmatched-multi", re.findall(r"(a)?(b)", "b ab"))
    print("re-findall-named", re.findall(r"(?P<k>\w+)=(?P<v>\d+)", text))
    print("re-findall-str", re.findall(r"\d+", "a1b23c456"))
    print("re-findall-bytes", re.findall(rb"\d+", b"a1b23c456"))
    print("re-findall-bytes-group", re.findall(rb"(a)(b)?", b"ab a"))
    print("re-findall-empty", re.findall(r"\d*", "a1b"))

    exc_type("re-domain-bytes-pat-str", lambda: call_re_findall(rb"a", "abc"))
    exc_type("re-domain-str-pat-bytes", lambda: call_re_findall(r"\w", b"abc"))
    exc_type("re-domain-compiled", lambda: call_compiled_findall(rb"a", "abc"))

    print("re-empty-star", re.findall(r"a*", "baa"))
    print("re-empty-star-empty", re.findall(r"a*", ""))
    print("re-empty-sub", re.sub(r"a*", "-", "baa"))
    print("re-empty-split", re.split(r",", "a,b,,c"))

    print("re-sub-basic", re.sub(r"\d+", "#", "a1b23c456"))
    print("re-sub-count", re.sub(r"\d+", "#", "12 34 56", count=1))
    print("re-sub-count-zero", re.sub(r"\d+", "#", "12 34 56", count=0))
    print("re-subn", re.subn(r"\d+", "#", "12 34 56", count=2))
    print("re-sub-bytes", re.sub(rb"\d+", b"#", b"a1b23"))
    print("re-sub-bytes-count", re.subn(rb"a", b"X", b"banana", count=2))
    print("re-sub-template-backref", re.sub(r"(a)(b)", r"\2\1", "ab ab"))
    print("re-sub-template-named", re.sub(r"(?P<word>\w+)", r"[\g<word>]", "hi there"))
    print("re-sub-template-escaped", re.sub(r"a", r"\g<0>\\", "ba"))

    def upper_match(match):
        return match.group(0).upper()

    print("re-sub-callable-str", re.sub(r"[a-z]+", upper_match, "one two"))
    print("re-sub-callable-bytes",
          re.sub(rb"[a-z]+", lambda m: m.group(0).upper(), b"one two"))

    def raising_repl(match):
        raise ValueError("replacement failed")

    exc_type("re-sub-callable-raises", lambda: call_re_sub(r"a", raising_repl, "banana"))
    exc_type("re-sub-callable-wrong-type",
             lambda: call_re_sub(r"a", lambda m: 42, "banana"))
    exc_type("re-sub-bytes-wrong-type",
             lambda: call_re_sub(rb"a", lambda m: "x", b"banana"))

    print("re-finditer", [
        (m.start(), m.end(), m.group(0)) for m in re.finditer(r"\d+", "a12b345")
    ])
    print("re-finditer-groups", [
        (m.group(1), m.group(2), m.span())
        for m in re.finditer(r"(?P<k>[a-z]+)(?P<v>\d+)", "a1 bc23")
    ])
    print("re-finditer-empty", [
        (m.start(), m.end(), m.group(0)) for m in re.finditer(r"a*", "baa")
    ])

    compiled2 = re.compile(r"(x)(y)?", 0)
    print("re-attrs", compiled2.pattern, int(compiled2.flags), compiled2.groups)
    print("re-fullmatch", bool(re.fullmatch(r"\d+", "123")),
          bool(re.fullmatch(r"\d+", "12a")))
    print("re-match", re.match(r"(\w+)", "hello world").group(1))
    print("re-search", re.search(r"\d+", "abc123def").group(0))
    print("re-escape", re.escape("a.b[c]+d"))
    print("re-verbose-flags", bool(re.match(r"(?i)abc", "ABC")),
          bool(re.search(r"(?m)^b", "a\nb")))

    exc_type("re-invalid-pattern", lambda: call_re_compile(r"("))
    exc_type("re-invalid-pattern-bracket", lambda: call_re_compile(r"[a-"))
    exc_type("re-invalid-pattern-times", lambda: call_re_compile(r"*a"))
    exc_type("re-invalid-group-ref", lambda: call_re_compile(r"(?P=x)"))
    exc_type("re-invalid-bytes-pattern", lambda: call_re_compile(rb"("))
    exc_type("re-invalid-replace-backref", lambda: call_re_sub(r"a", r"\9", "a"))


def main():
    sort_section()
    gc.collect()
    base64_section()
    gc.collect()
    zlib_section()
    gc.collect()
    pickle_section()
    gc.collect()
    concat_section()
    gc.collect()
    regex_section()
    gc.collect()
    print("done")


main()
