from cffi import FFI

ffi = FFI()
ffi.cdef(
    """
    int abs(int);
    size_t strlen(const char *);
    """
)
libc = ffi.dlopen(None)
print("abs", libc.abs(-7))
print("strlen", libc.strlen(b"hydro"))

buffer = ffi.new("char[]", b"hello")
print("string", ffi.string(buffer))
print("length", len(buffer), ffi.sizeof("int"))
numbers = ffi.new("int[]", [1, 2, 3])
print("numbers", [numbers[index] for index in range(3)])
print("cast", ffi.cast("unsigned int", -1))
