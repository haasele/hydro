"""What an object owns outside the heap goes away with the object."""
import bz2
import functools
import gc
import lzma
import mimetypes
import mmap
import os
import threading
import time
import types
import weakref
import zlib
from xml.parsers import expat


def resident():
    with open("/proc/self/statm") as statm:
        return int(statm.read().split()[1]) * os.sysconf("SC_PAGE_SIZE")


def mappings():
    with open("/proc/self/maps") as maps:
        return sum(1 for _ in maps)


def growth(measure, work, rounds):
    """How much `rounds` calls add after a warm-up of the same size."""
    for _ in range(rounds):
        work()
    gc.collect()
    before = measure()
    for _ in range(rounds):
        work()
    gc.collect()
    return measure() - before


MB = 1024 * 1024


def compress():
    codec = zlib.compressobj()
    codec.compress(b"x" * 100)


def decompress():
    codec = zlib.decompressobj()
    codec.decompress(zlib.compress(b"x" * 100))


def bz2_compress():
    bz2.BZ2Compressor(1).compress(b"x" * 100)


def lzma_compress():
    lzma.LZMACompressor(preset=0).compress(b"x" * 100)


def parse():
    parser = expat.ParserCreate()
    parser.Parse(b"<a><b/></a>", True)


# Each of these held between 10 KB and 1 MB per object for good.
print("zlib.compressobj", growth(resident, compress, 1500) < 64 * MB)
print("zlib.decompressobj", growth(resident, decompress, 4000) < 16 * MB)
print("bz2", growth(resident, bz2_compress, 100) < 32 * MB)
print("lzma", growth(resident, lzma_compress, 60) < 32 * MB)
print("expat", growth(resident, parse, 2000) < 16 * MB)
print("mimetypes", growth(resident, mimetypes.MimeTypes, 200) < 16 * MB)


def map_anonymous():
    mmap.mmap(-1, 4096)[0:1]


print("mmap", growth(mappings, map_anonymous, 500) < 100)


# A codec is usable for as long as any reference to it is.
def pack(parts):
    codec = zlib.compressobj()
    copy = codec.copy()
    out = b"".join([codec.compress(part) for part in parts]) + codec.flush()
    del codec
    gc.collect()
    return zlib.decompress(out), zlib.decompress(copy.compress(b"copy") + copy.flush())


print(pack([b"a", b"b"]))


# An external entity parser outlives the parser it came from.
def entity_parser():
    seen = []
    parser = expat.ParserCreate()
    children = []

    def external(context, base, system_id, public_id):
        child = parser.ExternalEntityParserCreate(context)
        child.CharacterDataHandler = seen.append
        children.append(child)
        child.Parse(b"inner", True)
        return 1

    parser.ExternalEntityRefHandler = external
    parser.Parse(b'<!DOCTYPE a [<!ENTITY e SYSTEM "x">]><a>&e;</a>', True)
    return seen, children


seen, children = entity_parser()
gc.collect()
print(seen, len(children), children[0].ErrorCode)
del children
gc.collect()


# Threads: joined ones, and ones nobody waits for.
def joined():
    thread = threading.Thread(target=int)
    thread.join_marker = Marker()
    markers.append(weakref.ref(thread.join_marker))
    thread.start()
    thread.join()


class Marker:
    pass


markers = []
for _ in range(100):
    joined()
gc.collect()
print("joined threads", sum(ref() is not None for ref in markers) < 10)


def fire_and_forget():
    done = threading.Event()
    threading.Thread(target=done.set, daemon=True).start()
    done.wait()


print("unjoined threads", growth(mappings, fire_and_forget, 100) < 60)
thread = threading.Thread(target=int, name="late")
thread.start()
while thread.is_alive():
    time.sleep(0.001)
for _ in range(60):
    fire_and_forget()
thread.join()
print(thread.name, thread.is_alive())


# What a function closes over, once its code object was looked at.
closed = []


def make(marker):
    @functools.wraps(make)
    def inner(value=marker):
        return marker

    assert inner.__code__.co_freevars == ("marker",)
    closed.append(weakref.ref(marker))
    return inner


for _ in range(200):
    make(Marker())
gc.collect()
print("closure", sum(ref() is not None for ref in closed) < 20)


# A code object keeps what it needs while the function is gone.
def source(factor):
    def scale(value, offset=1):
        return value * factor + offset

    return scale


code = source(1).__code__
gc.collect()
print(code.co_freevars, code.co_varnames, code.co_name)


def plain(value, offset=1):
    return value + offset


def other():
    return None


plain_code = types.FunctionType(plain.__code__, {"name": Marker()})
pair = (3, 4)
other.__code__ = plain.__code__
gc.collect()
renamed = other
print(plain_code(1, 2), renamed(*pair), sorted(plain_code.__globals__)[-1])
print(plain.__code__ is plain.__code__, other.__code__ is plain.__code__)

spaces = []
for _ in range(100):
    marker = Marker()
    spaces.append(weakref.ref(marker))
    types.FunctionType(plain.__code__, {"marker": marker})(1, 2)
del marker
gc.collect()
print("globals", sum(ref() is not None for ref in spaces) < 10)
