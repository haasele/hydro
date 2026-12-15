//! Shared function/constant tables used by more than one module spec.
//!
//! Keeping them here lets each `specs/<module>.rs` stay self-contained while
//! the paired wrapper/accelerator tables never drift.

use super::{c, f, kw, kw_dynamic, ConstantSpec, FunctionSpec};
use crate::Type;

pub(crate) static FUNCTOOLS_FUNCTIONS: [FunctionSpec; 18] = [
    f("reduce", 2, 3, Type::Any),
    f("cache", 1, 1, Type::Any),
    kw("lru_cache", 0, 2, Type::Any, &["maxsize", "typed"]),
    // `wraps(wrapped, assigned=..., updated=...)`: the decorator factory
    // binds `wrapped`/`assigned`/`updated` on a `functools.partial` of the
    // internal `_wraps_apply` helper, whose call form is therefore
    // `_wraps_apply(wrapped, assigned, updated, wrapper)`.
    kw(
        "wraps",
        1,
        3,
        Type::Any,
        &["wrapped", "assigned", "updated"],
    ),
    // `update_wrapper(wrapper, wrapped, assigned=..., updated=...)`: copies
    // the wrapped callable's metadata onto the wrapper and records
    // `wrapper.__wrapped__`. `wraps` applies it through the internal
    // `_wraps_apply` helper, which receives the wrapper last.
    kw(
        "update_wrapper",
        2,
        4,
        Type::Any,
        &["wrapper", "wrapped", "assigned", "updated"],
    ),
    f("_wraps_apply", 4, 4, Type::Any),
    // `partial(func, *args, **kwargs)`: the extra keyword names are forwarded
    // to the wrapped callee and therefore kept by name.
    kw_dynamic("partial", 1, usize::MAX, Type::Any, &["func"]),
    // Pure-Python `functools` internals used by `inspect`: unwrap a
    // `functools.partial` chain / a `partialmethod` descriptor, and resolve
    // the callable behind a `singledispatchmethod` descriptor. The last name
    // is also a real class value at runtime (`isinstance` in `inspect`), while
    // its call form takes `(unbound, obj, cls)`.
    f("_unwrap_partial", 1, 1, Type::Any),
    f("_unwrap_partialmethod", 1, 1, Type::Any),
    f("_singledispatchmethod_get", 1, 3, Type::Any),
    // `cached_property(func)`: a real descriptor class at runtime (see the
    // runtime `functools` module); the module entry builds the same instance
    // for module-call lowering. `func` may also be passed by keyword, exactly
    // like CPython's `__init__(self, func)`, which is why the entry is
    // keyword-dynamic: the module dispatcher rejects every keyword call whose
    // spec is not dynamic. The runtime still validates the name and rejects an
    // unknown one with `__init__`'s `TypeError`.
    kw_dynamic("cached_property", 1, 1, Type::Any, &["func"]),
    // `partialmethod(func, /, *args, **keywords)`: a real descriptor at
    // runtime (`module_get` returns the cached class so `isinstance` works);
    // the module entry builds the same instance for module-call lowering.
    // `func` is positional-only in CPython, so the parameter list stays empty:
    // every keyword name (including `func=` when `func` was passed positionally)
    // is forwarded to the wrapped callable and stored on the descriptor.
    kw_dynamic("partialmethod", 1, usize::MAX, Type::Any, &[]),
    // Single-dispatch generic functions: `singledispatch(func)` returns the
    // dispatcher object (a native class instance with `register`/`dispatch`),
    // `singledispatchmethod(func)` the descriptor, and `total_ordering(cls)`
    // installs the missing comparison methods on the class. CPython accepts
    // each single argument by name, so the entries are keyword-dynamic.
    kw_dynamic("singledispatch", 1, 1, Type::Any, &["func"]),
    kw_dynamic("singledispatchmethod", 1, 1, Type::Any, &["func"]),
    kw_dynamic("total_ordering", 1, 1, Type::Any, &["cls"]),
    // Target of the decorator `register(cls)` returns: a partial binds the
    // dispatcher and the class, so the decorated function arrives last.
    f("_singledispatch_register_apply", 3, 3, Type::Any),
    // Target of the partial each generated `total_ordering` method installs:
    // the partial binds the source operation's name and the installed method
    // name, so the call supplies `(self, other)`.
    f("_total_ordering_compare", 4, 4, Type::Any),
    // `cmp_to_key(mycmp)`: wraps an old-style two-argument comparison
    // function into a key function object.
    f("cmp_to_key", 1, 1, Type::Any),
];

pub(crate) static OPERATOR_FUNCTIONS: [FunctionSpec; 106] = [
    f("add", 2, 2, Type::Any),
    f("sub", 2, 2, Type::Any),
    f("mul", 2, 2, Type::Any),
    f("truediv", 2, 2, Type::Any),
    f("floordiv", 2, 2, Type::Any),
    f("mod", 2, 2, Type::Any),
    f("pow", 2, 2, Type::Any),
    f("eq", 2, 2, Type::Bool),
    f("ne", 2, 2, Type::Bool),
    f("lt", 2, 2, Type::Bool),
    f("le", 2, 2, Type::Bool),
    f("gt", 2, 2, Type::Bool),
    f("ge", 2, 2, Type::Bool),
    // `operator.or_(a, b)`: bitwise/logical OR (`a | b`).
    f("or_", 2, 2, Type::Any),
    // `operator.and_(a, b)` / `operator.xor(a, b)`: bitwise AND/XOR (`&`, `^`).
    f("and_", 2, 2, Type::Any),
    f("xor", 2, 2, Type::Any),
    f("neg", 1, 1, Type::Any),
    f("pos", 1, 1, Type::Any),
    f("invert", 1, 1, Type::Any),
    f("inv", 1, 1, Type::Any),
    f("abs", 1, 1, Type::Any),
    f("not_", 1, 1, Type::Bool),
    f("truth", 1, 1, Type::Bool),
    // `operator.index(a)`: `a.__index__()`, or `a` itself for exact integers.
    f("index", 1, 1, Type::Int),
    // `operator.contains(a, b)`: the membership test `b in a` (note the
    // reversed operands).
    f("contains", 2, 2, Type::Bool),
    // `operator.countOf(a, b)`: the number of items in `a` that are `b` by
    // identity or equality.
    f("countOf", 2, 2, Type::Int),
    // `operator.getitem(a, b)`: the subscript `a[b]`.
    f("getitem", 2, 2, Type::Any),
    // `operator.setitem(a, b, v)`: the assignment `a[b] = v`, returning `None`.
    f("setitem", 3, 3, Type::None),
    // `operator.delitem(a, b)`: the deletion `del a[b]`, returning `None`.
    f("delitem", 2, 2, Type::None),
    f("attrgetter", 1, usize::MAX, Type::Function),
    f("itemgetter", 1, usize::MAX, Type::Function),
    // `methodcaller(name, /, *args, **kwargs)`: a callable that invokes the
    // named method. The runtime currently binds the name only (the `six`
    // dictionary-view helpers); extra arguments are rejected at call time.
    // `methodcaller(name, /, *args, **kwargs)`: a callable that invokes the
    // named method, forwarding the stored and call-site arguments.
    f("methodcaller", 1, usize::MAX, Type::Function),
    // `_compare_digest(a, b)`: the timing-safe comparison `hmac`/`secrets`
    // import from `_operator`.
    f("_compare_digest", 2, 2, Type::Bool),
    // `length_hint(obj, default=0)`: the object's declared length hint.
    f("length_hint", 1, 2, Type::Int),
    // `call(obj, /, *args, **kwargs)`: `obj(*args, **kwargs)` (3.11+). The
    // trailing positional and keyword arguments are forwarded to `obj`.
    kw_dynamic("call", 1, usize::MAX, Type::Any, &["obj"]),
    // `aiter(obj)`/`next(it[, default])`: the builtin spellings (3.11+).
    f("aiter", 1, 1, Type::Any),
    f("next", 1, 2, Type::Any),
    // `concat(a, b)`/`iconcat(a, b)`: sequence concatenation (`a + b` and the
    // in-place `a += b`).
    f("concat", 2, 2, Type::Any),
    f("iconcat", 2, 2, Type::Any),
    // `indexOf(a, b)`: the index of the first occurrence, the same callable
    // as `index`.
    f("indexOf", 2, 2, Type::Int),
    // Identity predicates and shifts.
    f("is_", 2, 2, Type::Bool),
    f("is_not", 2, 2, Type::Bool),
    f("is_none", 1, 1, Type::Bool),
    f("is_not_none", 1, 1, Type::Bool),
    f("lshift", 2, 2, Type::Any),
    f("rshift", 2, 2, Type::Any),
    // The in-place operators (`operator.iadd(a, b)` etc.).
    f("iadd", 2, 2, Type::Any),
    f("iand", 2, 2, Type::Any),
    f("ifloordiv", 2, 2, Type::Any),
    f("ilshift", 2, 2, Type::Any),
    f("imatmul", 2, 2, Type::Any),
    f("imod", 2, 2, Type::Any),
    f("imul", 2, 2, Type::Any),
    f("ior", 2, 2, Type::Any),
    f("ipow", 2, 2, Type::Any),
    f("irshift", 2, 2, Type::Any),
    f("isub", 2, 2, Type::Any),
    f("itruediv", 2, 2, Type::Any),
    f("ixor", 2, 2, Type::Any),
    // `matmul(a, b)`: the `@` operator.
    f("matmul", 2, 2, Type::Any),
    // The double-underscore aliases CPython assigns for every operator
    // (`operator.__lt__ is operator.lt`, ...). Attribute resolution maps each
    // alias to the canonical entry below, so the two spellings are one
    // function value; the canonical arity is repeated here for arity
    // validation of a direct `operator.__lt__(...)` call.
    f("__abs__", 1, 1, Type::Any),
    f("__add__", 2, 2, Type::Any),
    f("__and__", 2, 2, Type::Any),
    f("__call__", 1, usize::MAX, Type::Any),
    f("__concat__", 2, 2, Type::Any),
    f("__contains__", 2, 2, Type::Bool),
    f("__delitem__", 2, 2, Type::None),
    f("__eq__", 2, 2, Type::Bool),
    f("__floordiv__", 2, 2, Type::Any),
    f("__ge__", 2, 2, Type::Bool),
    f("__getitem__", 2, 2, Type::Any),
    f("__gt__", 2, 2, Type::Bool),
    f("__iadd__", 2, 2, Type::Any),
    f("__iand__", 2, 2, Type::Any),
    f("__iconcat__", 2, 2, Type::Any),
    f("__ifloordiv__", 2, 2, Type::Any),
    f("__ilshift__", 2, 2, Type::Any),
    f("__imatmul__", 2, 2, Type::Any),
    f("__imod__", 2, 2, Type::Any),
    f("__imul__", 2, 2, Type::Any),
    f("__index__", 1, 1, Type::Int),
    f("__inv__", 1, 1, Type::Any),
    f("__invert__", 1, 1, Type::Any),
    f("__ior__", 2, 2, Type::Any),
    f("__ipow__", 2, 2, Type::Any),
    f("__irshift__", 2, 2, Type::Any),
    f("__isub__", 2, 2, Type::Any),
    f("__itruediv__", 2, 2, Type::Any),
    f("__ixor__", 2, 2, Type::Any),
    f("__le__", 2, 2, Type::Bool),
    f("__lshift__", 2, 2, Type::Any),
    f("__lt__", 2, 2, Type::Bool),
    f("__matmul__", 2, 2, Type::Any),
    f("__mod__", 2, 2, Type::Any),
    f("__mul__", 2, 2, Type::Any),
    f("__ne__", 2, 2, Type::Bool),
    f("__neg__", 1, 1, Type::Any),
    f("__not__", 1, 1, Type::Bool),
    f("__or__", 2, 2, Type::Any),
    f("__pos__", 1, 1, Type::Any),
    f("__pow__", 2, 2, Type::Any),
    f("__rshift__", 2, 2, Type::Any),
    f("__setitem__", 3, 3, Type::None),
    f("__sub__", 2, 2, Type::Any),
    f("__truediv__", 2, 2, Type::Any),
    f("__xor__", 2, 2, Type::Any),
];

pub(crate) static IO_FUNCTIONS: [FunctionSpec; 19] = [
    // `open(file, mode='r', buffering=-1, encoding=None, errors=None,
    // newline=None, closefd=True, opener=None)`: every CPython parameter is
    // declared in signature order so keyword calls bind to the right slot.
    kw(
        "open",
        1,
        8,
        Type::Any,
        &[
            "file",
            "mode",
            "buffering",
            "encoding",
            "errors",
            "newline",
            "closefd",
            "opener",
        ],
    ),
    // In-memory text and binary streams. Declared as functions so
    // `io.StringIO(...)` lowers as a module call; the runtime value is the
    // cached class (identity, `isinstance` and method binding need a class).
    kw("StringIO", 0, 2, Type::Any, &["initial_value", "newline"]),
    kw("BytesIO", 0, 1, Type::Any, &["initial_value"]),
    // Binary stream classes. `FileIO(file, mode='r', closefd=True,
    // opener=None)` opens a raw binary file; the buffered wrappers take an
    // existing binary stream and expose it with the matching class identity.
    kw(
        "FileIO",
        1,
        4,
        Type::Any,
        &["file", "mode", "closefd", "opener"],
    ),
    kw("BufferedReader", 1, 2, Type::Any, &["raw", "buffer_size"]),
    kw("BufferedWriter", 1, 2, Type::Any, &["raw", "buffer_size"]),
    // Read/write buffered stream over a seekable binary raw stream; the
    // runtime maps it to the same read/write file view.
    kw("BufferedRandom", 1, 2, Type::Any, &["raw", "buffer_size"]),
    // Buffered read/write pair over independent reader and writer streams.
    kw(
        "BufferedRWPair",
        2,
        3,
        Type::Any,
        &["reader", "writer", "buffer_size"],
    ),
    // `TextIOWrapper(buffer, encoding=None, errors=None, newline=None,
    // line_buffering=False, write_through=False)`: declared as a function so
    // calls lower as module calls; the runtime value is the cached class.
    kw(
        "TextIOWrapper",
        1,
        6,
        Type::Any,
        &[
            "buffer",
            "encoding",
            "errors",
            "newline",
            "line_buffering",
            "write_through",
        ],
    ),
    // `IncrementalNewlineDecoder(decoder, translate, errors='strict')`: the
    // universal-newline codec wrapper CPython's `io` module exposes (`doctest`
    // imports it). Declared as a function so calls lower as module calls; the
    // runtime value is the cached class.
    kw(
        "IncrementalNewlineDecoder",
        2,
        3,
        Type::Any,
        &["decoder", "translate", "errors"],
    ),
    // CPython's `_io` exposes the C implementation classes under underscore
    // names; the runtime maps them to the same cached class objects as the
    // public `io` spellings.
    kw("_IOBase", 0, 0, Type::Any, &[]),
    kw("_RawIOBase", 0, 0, Type::Any, &[]),
    kw("_TextIOBase", 0, 0, Type::Any, &[]),
    kw("_BufferedIOBase", 0, 0, Type::Any, &[]),
    kw("_BytesIO", 0, 1, Type::Any, &["initial_value"]),
    kw("_StringIO", 0, 2, Type::Any, &["initial_value", "newline"]),
    kw(
        "_TextIOWrapper",
        1,
        6,
        Type::Any,
        &[
            "buffer",
            "encoding",
            "errors",
            "newline",
            "line_buffering",
            "write_through",
        ],
    ),
    // `text_encoding(encoding, stacklevel=2)`: reports the encoding a call
    // would use, falling back to the locale when `encoding` is `None`.
    kw("text_encoding", 1, 2, Type::Str, &["encoding"]),
    // `open_code(path)`: opens a binary source file for the import system.
    f("open_code", 1, 1, Type::Any),
];

pub(crate) static SOCKET_FUNCTIONS: [FunctionSpec; 28] = [
    // The runtime binds these keyword names itself, so the spec keeps the
    // parameter list empty (the frontend still validates the arity).
    kw_dynamic("socket", 0, 3, Type::Any, &[]),
    f("getdefaulttimeout", 0, 0, Type::Any),
    // `has_dualstack_ipv6()`: whether `AF_INET6` sockets accept IPv4
    // mappings by default.
    f("has_dualstack_ipv6", 0, 0, Type::Bool),
    f("setdefaulttimeout", 1, 1, Type::Any),
    kw_dynamic(
        "create_connection",
        1,
        3,
        Type::Any,
        &["address", "timeout", "source_address"],
    ),
    // `create_server(address, *, family=AF_INET, backlog=None,
    // reuse_port=False, dualstack_ipv6=False)`: a listening socket. The
    // runtime binds the keyword-only options itself, like
    // `create_connection`.
    kw_dynamic("create_server", 1, 1, Type::Any, &[]),
    // `fromfd(fd, family, type, proto=0)`: socket.py's descriptor wrapper.
    // The runtime duplicates the descriptor (close-on-exec) and adopts the
    // duplicate, so the socket and `_socket` spellings stay interchangeable.
    kw(
        "fromfd",
        3,
        4,
        Type::Any,
        &["fd", "family", "type", "proto"],
    ),
    // `CMSG_SPACE(length)`/`CMSG_LEN(length)`: ancillary-data buffer sizes
    // computed by the platform's cmsg macros. `multiprocessing.reduction`
    // passes `CMSG_SPACE(bytes_size)` to `recvmsg`.
    f("CMSG_SPACE", 1, 1, Type::Int),
    f("CMSG_LEN", 1, 1, Type::Int),
    f("gethostname", 0, 0, Type::Str),
    // `sethostname(name)`: sets the host name (str or bytes) and returns
    // `None`. CPython exposes it from the `_socket` C module.
    f("sethostname", 1, 1, Type::None),
    f("socketpair", 0, 3, Type::Any),
    f("getaddrinfo", 2, 6, Type::List),
    kw("getnameinfo", 1, 2, Type::Tuple, &["sockaddr", "flags"]),
    f("gethostbyname", 1, 1, Type::Str),
    // `getfqdn([name])`: the fully qualified domain name; the optional name
    // binds by keyword in CPython's Python-level wrapper.
    kw("getfqdn", 0, 1, Type::Str, &["name"]),
    f("inet_pton", 2, 2, Type::Bytes),
    f("inet_ntop", 2, 2, Type::Str),
    // Legacy IPv4 conversions: `inet_aton` returns the packed 4-byte address,
    // `inet_ntoa` the dotted string.
    f("inet_aton", 1, 1, Type::Bytes),
    f("inet_ntoa", 1, 1, Type::Str),
    // Host/network byte-order conversions.
    f("htons", 1, 1, Type::Int),
    f("htonl", 1, 1, Type::Int),
    f("ntohs", 1, 1, Type::Int),
    f("ntohl", 1, 1, Type::Int),
    // `getservbyname(servicename, protocolname=None)` /
    // `getservbyport(port, protocolname=None)`.
    kw(
        "getservbyname",
        1,
        2,
        Type::Int,
        &["servicename", "protocolname"],
    ),
    kw("getservbyport", 1, 2, Type::Str, &["port", "protocolname"]),
    // `gethostbyname_ex(name)` / `gethostbyaddr(ip_address)` return the
    // `(name, aliases, addresses)` triple.
    f("gethostbyname_ex", 1, 1, Type::Tuple),
    f("gethostbyaddr", 1, 1, Type::Tuple),
];

pub(crate) static SOCKET_CONSTANTS: [ConstantSpec; 103] = [
    c("AF_UNSPEC", Type::Int),
    c("AF_UNIX", Type::Int),
    c("AF_INET", Type::Int),
    c("AF_INET6", Type::Int),
    c("AF_ALG", Type::Int),
    c("AF_CAN", Type::Int),
    c("AF_RDS", Type::Int),
    c("AF_TIPC", Type::Int),
    c("AF_VSOCK", Type::Int),
    c("SOCK_STREAM", Type::Int),
    c("SOCK_DGRAM", Type::Int),
    c("SOCK_RAW", Type::Int),
    c("SOCK_RDM", Type::Int),
    c("SOCK_SEQPACKET", Type::Int),
    c("SOCK_NONBLOCK", Type::Int),
    c("SOCK_CLOEXEC", Type::Int),
    c("SOL_SOCKET", Type::Int),
    c("SOL_TCP", Type::Int),
    c("SO_REUSEADDR", Type::Int),
    c("SO_REUSEPORT", Type::Int),
    c("SO_ERROR", Type::Int),
    c("SO_OOBINLINE", Type::Int),
    c("SO_RCVBUF", Type::Int),
    c("SO_SNDBUF", Type::Int),
    c("SO_LINGER", Type::Int),
    c("SO_ACCEPTCONN", Type::Int),
    c("SO_BROADCAST", Type::Int),
    c("SO_DONTROUTE", Type::Int),
    c("SO_KEEPALIVE", Type::Int),
    c("SO_TYPE", Type::Int),
    // VM sockets (AF_VSOCK) ioctls and address sentinels.
    c("IOCTL_VM_SOCKETS_GET_LOCAL_CID", Type::Int),
    c("SO_VM_SOCKETS_BUFFER_SIZE", Type::Int),
    c("SO_VM_SOCKETS_BUFFER_MIN_SIZE", Type::Int),
    c("SO_VM_SOCKETS_BUFFER_MAX_SIZE", Type::Int),
    c("VMADDR_CID_ANY", Type::Int),
    c("VMADDR_CID_HOST", Type::Int),
    c("VMADDR_CID_LOCAL", Type::Int),
    c("VMADDR_PORT_ANY", Type::Int),
    c("VM_SOCKETS_INVALID_VERSION", Type::Int),
    // Resolution flags: `getaddrinfo` and `getnameinfo` option bits.
    c("AI_PASSIVE", Type::Int),
    c("AI_NUMERICHOST", Type::Int),
    c("AI_NUMERICSERV", Type::Int),
    c("NI_NUMERICHOST", Type::Int),
    c("NI_NUMERICSERV", Type::Int),
    // Ancillary-data message types for `sendmsg`/`recvmsg`. The stdlib's
    // `multiprocessing.reduction` passes file descriptors with `SCM_RIGHTS`
    // and probes it with `hasattr` at import time.
    c("SCM_RIGHTS", Type::Int),
    c("SCM_CREDENTIALS", Type::Int),
    c("IPPROTO_IP", Type::Int),
    c("IPPROTO_TCP", Type::Int),
    c("IPPROTO_UDP", Type::Int),
    c("IPPROTO_IPV6", Type::Int),
    c("IPPROTO_SCTP", Type::Int),
    c("IPPROTO_UDPLITE", Type::Int),
    // IPv6-level options.
    c("IPV6_V6ONLY", Type::Int),
    c("IPV6_HOPLIMIT", Type::Int),
    c("IPV6_RECVHOPLIMIT", Type::Int),
    c("IPV6_TCLASS", Type::Int),
    c("IPV6_RECVTCLASS", Type::Int),
    c("IPV6_MULTICAST_HOPS", Type::Int),
    c("IPV6_MULTICAST_LOOP", Type::Int),
    c("IPV6_MULTICAST_IF", Type::Int),
    c("IPV6_UNICAST_HOPS", Type::Int),
    c("IPV6_JOIN_GROUP", Type::Int),
    c("IPV6_LEAVE_GROUP", Type::Int),
    // TCP-level options (`setsockopt(IPPROTO_TCP, ...)`). The Linux/Android
    // extras are the knobs long-lived clients tune.
    c("TCP_NODELAY", Type::Int),
    c("TCP_MAXSEG", Type::Int),
    c("TCP_CORK", Type::Int),
    c("TCP_KEEPIDLE", Type::Int),
    c("TCP_KEEPINTVL", Type::Int),
    c("TCP_KEEPCNT", Type::Int),
    c("TCP_SYNCNT", Type::Int),
    c("TCP_LINGER2", Type::Int),
    c("TCP_DEFER_ACCEPT", Type::Int),
    c("TCP_WINDOW_CLAMP", Type::Int),
    c("TCP_INFO", Type::Int),
    c("TCP_QUICKACK", Type::Int),
    c("TCP_CONGESTION", Type::Int),
    c("TCP_USER_TIMEOUT", Type::Int),
    c("TCP_FASTOPEN", Type::Int),
    c("TCP_FASTOPEN_CONNECT", Type::Int),
    c("TCP_ULP", Type::Int),
    c("TCP_NOTSENT_LOWAT", Type::Int),
    c("TCP_INQ", Type::Int),
    c("SHUT_RD", Type::Int),
    c("SHUT_WR", Type::Int),
    c("SHUT_RDWR", Type::Int),
    c("MSG_OOB", Type::Int),
    c("MSG_PEEK", Type::Int),
    c("MSG_DONTWAIT", Type::Int),
    c("MSG_WAITALL", Type::Int),
    c("MSG_NOSIGNAL", Type::Int),
    c("MSG_CTRUNC", Type::Int),
    c("MSG_EOR", Type::Int),
    c("MSG_MORE", Type::Int),
    c("MSG_TRUNC", Type::Int),
    c("SocketType", Type::Any),
    // `socket.AddressFamily`/`socket.SocketKind`: CPython's IntEnum classes
    // over the AF_* and SOCK_* constants (anyio imports both by name and reads
    // their members).
    c("AddressFamily", Type::Any),
    c("SocketKind", Type::Any),
    // `socket.has_ipv6`: CPython exposes the build-time IPv6 support flag.
    c("has_ipv6", Type::Bool),
    // `socket._GLOBAL_DEFAULT_TIMEOUT`: the sentinel socket wrappers treat as
    // "use the global default".
    c("_GLOBAL_DEFAULT_TIMEOUT", Type::Any),
    c("error", Type::Any),
    c("gaierror", Type::Any),
    c("herror", Type::Any),
    c("timeout", Type::Any),
];

pub(crate) static RE_CONSTANTS: [ConstantSpec; 16] = [
    c("MAGIC", Type::Int),
    c("MAXREPEAT", Type::Int),
    c("MAXGROUPS", Type::Int),
    c("SRE_FLAG_IGNORECASE", Type::Int),
    c("SRE_FLAG_LOCALE", Type::Int),
    c("SRE_FLAG_MULTILINE", Type::Int),
    c("SRE_FLAG_DOTALL", Type::Int),
    c("SRE_FLAG_UNICODE", Type::Int),
    c("SRE_FLAG_VERBOSE", Type::Int),
    c("SRE_FLAG_DEBUG", Type::Int),
    c("SRE_FLAG_ASCII", Type::Int),
    c("SRE_INFO_PREFIX", Type::Int),
    c("SRE_INFO_LITERAL", Type::Int),
    c("SRE_INFO_CHARSET", Type::Int),
    c("PatternError", Type::Any),
    c("error", Type::Any),
];

pub(crate) static BISECT_FUNCTIONS: [FunctionSpec; 6] = [
    kw(
        "bisect_left",
        2,
        5,
        Type::Int,
        &["a", "x", "lo", "hi", "key"],
    ),
    kw(
        "bisect_right",
        2,
        5,
        Type::Int,
        &["a", "x", "lo", "hi", "key"],
    ),
    kw("bisect", 2, 5, Type::Int, &["a", "x", "lo", "hi", "key"]),
    kw(
        "insort_left",
        2,
        5,
        Type::None,
        &["a", "x", "lo", "hi", "key"],
    ),
    kw(
        "insort_right",
        2,
        5,
        Type::None,
        &["a", "x", "lo", "hi", "key"],
    ),
    kw("insort", 2, 5, Type::None, &["a", "x", "lo", "hi", "key"]),
];

pub(crate) static HEAPQ_FUNCTIONS: [FunctionSpec; 13] = [
    f("heappush", 2, 2, Type::None),
    f("heappop", 1, 1, Type::Any),
    f("heapify", 1, 1, Type::None),
    f("heappushpop", 2, 2, Type::Any),
    f("heapreplace", 2, 2, Type::Any),
    kw("nlargest", 2, 3, Type::List, &["n", "iterable", "key"]),
    kw("nsmallest", 2, 3, Type::List, &["n", "iterable", "key"]),
    // `merge(*iterables, key=None, reverse=False)`: the merged iterator
    // (materialised by this runtime), whose keyword names are keyword-only.
    kw_dynamic("merge", 0, usize::MAX, Type::List, &[]),
    // The max-heap variants (3.14+).
    f("heappush_max", 2, 2, Type::None),
    f("heappop_max", 1, 1, Type::Any),
    f("heapify_max", 1, 1, Type::None),
    f("heapreplace_max", 2, 2, Type::Any),
    f("heappushpop_max", 2, 2, Type::Any),
];

pub(crate) static STAT_FUNCTIONS: [FunctionSpec; 13] = [
    f("S_IMODE", 1, 1, Type::Int),
    f("S_IFMT", 1, 1, Type::Int),
    f("S_ISDIR", 1, 1, Type::Bool),
    f("S_ISCHR", 1, 1, Type::Bool),
    f("S_ISBLK", 1, 1, Type::Bool),
    f("S_ISREG", 1, 1, Type::Bool),
    f("S_ISFIFO", 1, 1, Type::Bool),
    f("S_ISLNK", 1, 1, Type::Bool),
    f("S_ISSOCK", 1, 1, Type::Bool),
    f("S_ISDOOR", 1, 1, Type::Bool),
    f("S_ISPORT", 1, 1, Type::Bool),
    f("S_ISWHT", 1, 1, Type::Bool),
    f("filemode", 1, 1, Type::Str),
];

pub(crate) static STAT_CONSTANTS: [ConstantSpec; 75] = [
    c("FILE_ATTRIBUTE_ARCHIVE", Type::Int),
    c("FILE_ATTRIBUTE_COMPRESSED", Type::Int),
    c("FILE_ATTRIBUTE_DEVICE", Type::Int),
    c("FILE_ATTRIBUTE_DIRECTORY", Type::Int),
    c("FILE_ATTRIBUTE_ENCRYPTED", Type::Int),
    c("FILE_ATTRIBUTE_HIDDEN", Type::Int),
    c("FILE_ATTRIBUTE_INTEGRITY_STREAM", Type::Int),
    c("FILE_ATTRIBUTE_NORMAL", Type::Int),
    c("FILE_ATTRIBUTE_NOT_CONTENT_INDEXED", Type::Int),
    c("FILE_ATTRIBUTE_NO_SCRUB_DATA", Type::Int),
    c("FILE_ATTRIBUTE_OFFLINE", Type::Int),
    c("FILE_ATTRIBUTE_READONLY", Type::Int),
    c("FILE_ATTRIBUTE_REPARSE_POINT", Type::Int),
    c("FILE_ATTRIBUTE_SPARSE_FILE", Type::Int),
    c("FILE_ATTRIBUTE_SYSTEM", Type::Int),
    c("FILE_ATTRIBUTE_TEMPORARY", Type::Int),
    c("FILE_ATTRIBUTE_VIRTUAL", Type::Int),
    c("SF_APPEND", Type::Int),
    c("SF_ARCHIVED", Type::Int),
    c("SF_DATALESS", Type::Int),
    c("SF_FIRMLINK", Type::Int),
    c("SF_IMMUTABLE", Type::Int),
    c("SF_NOUNLINK", Type::Int),
    c("SF_RESTRICTED", Type::Int),
    c("SF_SETTABLE", Type::Int),
    c("SF_SNAPSHOT", Type::Int),
    c("ST_ATIME", Type::Int),
    c("ST_CTIME", Type::Int),
    c("ST_DEV", Type::Int),
    c("ST_GID", Type::Int),
    c("ST_INO", Type::Int),
    c("ST_MODE", Type::Int),
    c("ST_MTIME", Type::Int),
    c("ST_NLINK", Type::Int),
    c("ST_SIZE", Type::Int),
    c("ST_UID", Type::Int),
    c("S_ENFMT", Type::Int),
    c("S_IEXEC", Type::Int),
    c("S_IFBLK", Type::Int),
    c("S_IFCHR", Type::Int),
    c("S_IFDIR", Type::Int),
    c("S_IFDOOR", Type::Int),
    c("S_IFIFO", Type::Int),
    c("S_IFLNK", Type::Int),
    c("S_IFPORT", Type::Int),
    c("S_IFREG", Type::Int),
    c("S_IFSOCK", Type::Int),
    c("S_IFWHT", Type::Int),
    c("S_IREAD", Type::Int),
    c("S_IRGRP", Type::Int),
    c("S_IROTH", Type::Int),
    c("S_IRUSR", Type::Int),
    c("S_IRWXG", Type::Int),
    c("S_IRWXO", Type::Int),
    c("S_IRWXU", Type::Int),
    c("S_ISGID", Type::Int),
    c("S_ISUID", Type::Int),
    c("S_ISVTX", Type::Int),
    c("S_IWGRP", Type::Int),
    c("S_IWOTH", Type::Int),
    c("S_IWRITE", Type::Int),
    c("S_IWUSR", Type::Int),
    c("S_IXGRP", Type::Int),
    c("S_IXOTH", Type::Int),
    c("S_IXUSR", Type::Int),
    c("UF_APPEND", Type::Int),
    c("UF_COMPRESSED", Type::Int),
    c("UF_DATAVAULT", Type::Int),
    c("UF_HIDDEN", Type::Int),
    c("UF_IMMUTABLE", Type::Int),
    c("UF_NODUMP", Type::Int),
    c("UF_NOUNLINK", Type::Int),
    c("UF_OPAQUE", Type::Int),
    c("UF_SETTABLE", Type::Int),
    c("UF_TRACKED", Type::Int),
];

pub(crate) static WARNING_FUNCTIONS: [FunctionSpec; 13] = [
    // `warn(message, category=None, stacklevel=1, source=None, *,
    // skip_file_prefixes=())`: the four positional-or-keyword parameters keep
    // their slots, while the keyword-only `skip_file_prefixes` is bound by the
    // runtime (`dynamic` keywords), which validates the tuple and rejects
    // unknown names.
    kw_dynamic(
        "warn",
        1,
        4,
        Type::None,
        &["message", "category", "stacklevel", "source"],
    ),
    kw(
        "warn_explicit",
        4,
        7,
        Type::None,
        &[
            "message",
            "category",
            "filename",
            "lineno",
            "module",
            "registry",
            "module_globals",
        ],
    ),
    kw(
        "filterwarnings",
        1,
        6,
        Type::None,
        &[
            "action", "message", "category", "module", "lineno", "append",
        ],
    ),
    kw(
        "simplefilter",
        1,
        4,
        Type::None,
        &["action", "category", "lineno", "append"],
    ),
    f("resetwarnings", 0, 0, Type::None),
    // `_warnings._get_filters()`: the installed filter tuples (CPython's
    // `warnings.filters` list). `_filters_mutated()` bumps the mutation
    // counter programs compare to invalidate their cached filters.
    f("_get_filters", 0, 0, Type::List),
    f("_filters_mutated", 0, 0, Type::None),
    // Natives behind the `catch_warnings` instance.
    f("_catch_warnings_enter", 1, 1, Type::Any),
    f("_catch_warnings_exit", 4, 4, Type::None),
    // `catch_warnings(*, record=False, module=None, action=None, append=False)`
    // and the private `_deprecated` helper used by `annotationlib`. The runtime
    // module parses the keyword names so skipped leading slots stay correct.
    kw_dynamic("catch_warnings", 0, 4, Type::Any, &[]),
    kw_dynamic("_deprecated", 0, 8, Type::None, &[]),
    kw(
        "showwarning",
        4,
        6,
        Type::None,
        &["message", "category", "filename", "lineno", "file", "line"],
    ),
    kw(
        "formatwarning",
        4,
        5,
        Type::Str,
        &["message", "category", "filename", "lineno", "line"],
    ),
];

pub(crate) static CONTEXTVARS_FUNCTIONS: [FunctionSpec; 22] = [
    // `ContextVar()` / extra arguments raise CPython's `TypeError` at
    // runtime, so the minimum is 0 here rather than 1.
    kw("ContextVar", 0, 2, Type::Any, &["name", "default"]),
    f("copy_context", 0, 0, Type::Any),
    f("_contextvars_var_get", 1, 1, Type::Any),
    f("_contextvars_var_set", 2, 2, Type::Any),
    f("_contextvars_var_reset", 2, 2, Type::None),
    f("_contextvars_var_repr", 1, 1, Type::Str),
    f("_contextvars_token_init", 1, usize::MAX, Type::None),
    f("_contextvars_token_repr", 1, 1, Type::Str),
    f("_contextvars_ctx_init", 1, usize::MAX, Type::None),
    f("_contextvars_ctx_run", 2, usize::MAX, Type::Any),
    f("_contextvars_ctx_copy", 1, 1, Type::Any),
    f("_contextvars_ctx_get", 2, 3, Type::Any),
    f("_contextvars_ctx_getitem", 2, 2, Type::Any),
    f("_contextvars_ctx_setitem", 3, 3, Type::None),
    f("_contextvars_ctx_delitem", 2, 2, Type::None),
    f("_contextvars_ctx_contains", 2, 2, Type::Bool),
    f("_contextvars_ctx_len", 1, 1, Type::Int),
    f("_contextvars_ctx_keys", 1, 1, Type::List),
    f("_contextvars_ctx_values", 1, 1, Type::List),
    f("_contextvars_ctx_items", 1, 1, Type::List),
    f("_contextvars_ctx_repr", 1, 1, Type::Str),
    f("_contextvars_missing_repr", 1, 1, Type::Str),
];

pub(crate) static CONTEXTVARS_CONSTANTS: [ConstantSpec; 2] =
    [c("Context", Type::Any), c("Token", Type::Any)];

pub(crate) static CTYPES_FUNCTIONS: [FunctionSpec; 54] = [
    f("sizeof", 1, 1, Type::Int),
    f("alignment", 1, 1, Type::Int),
    f("offsetof", 2, 2, Type::Int),
    f("POINTER", 1, 1, Type::Any),
    f("pointer", 1, 1, Type::Any),
    f("byref", 1, 1, Type::Any),
    f("cast", 2, 2, Type::Any),
    f("addressof", 1, 1, Type::Int),
    f("string_at", 1, 2, Type::Bytes),
    f("wstring_at", 1, 2, Type::Str),
    f("memmove", 3, 3, Type::None),
    f("memset", 3, 3, Type::None),
    f("resize", 2, 2, Type::None),
    f("create_string_buffer", 1, 2, Type::Any),
    f("create_unicode_buffer", 1, 2, Type::Any),
    f("CFUNCTYPE", 1, usize::MAX, Type::Any),
    f("WINFUNCTYPE", 1, usize::MAX, Type::Any),
    f("PYFUNCTYPE", 1, usize::MAX, Type::Any),
    f("get_last_error", 0, 0, Type::Int),
    f("set_last_error", 1, 1, Type::None),
    f("get_errno", 0, 0, Type::Int),
    f("set_errno", 1, 1, Type::None),
    f("dlopen", 1, 2, Type::Int),
    f("FreeLibrary", 1, 1, Type::None),
    f("GetLastError", 0, 0, Type::Int),
    f("WinError", 0, 2, Type::Any),
    f("_cfield_init", 1, usize::MAX, Type::None),
    f("_cfield_get", 2, 3, Type::Any),
    f("_cfield_set", 3, 3, Type::None),
    f("_cfield_repr", 1, 1, Type::Str),
    f("_cdata_init", 1, usize::MAX, Type::Any),
    f("_cdata_get_value", 1, 1, Type::Any),
    f("_cdata_set_value", 2, 2, Type::None),
    f("_cdata_get_contents", 1, 1, Type::Any),
    f("_cdata_get_raw", 1, 1, Type::Bytes),
    f("_cdata_set_raw", 2, 2, Type::None),
    f("_cdata_len", 1, 1, Type::Int),
    f("_cdata_getitem", 2, 2, Type::Any),
    f("_cdata_setitem", 3, 3, Type::None),
    f("_cdata_str", 1, 1, Type::Str),
    f("_cdata_repr", 1, 1, Type::Str),
    f("_cdata_call", 1, usize::MAX, Type::Any),
    f("_cdata_add", 2, 2, Type::Any),
    f("_cdata_radd", 2, 2, Type::Any),
    f("_cdll_init", 1, 6, Type::None),
    f("_cdll_getitem", 2, 2, Type::Any),
    f("_loader_init", 1, 2, Type::None),
    f("_loader_load", 2, 2, Type::Any),
    f("_loader_getitem", 2, 2, Type::Any),
    // `_ctypes.COMError(hresult, text, details)`: the three read-only members
    // expose the constructor arguments stored in the exception payload.
    f("_com_error_hresult", 1, 1, Type::Any),
    f("_com_error_text", 1, 1, Type::Any),
    f("_com_error_details", 1, 1, Type::Any),
    // Windows COM helpers that `ctypes/__init__.py` imports under
    // `os.name == "nt"`. They exist but report the platform restriction when
    // called on POSIX.
    f("CopyComPointer", 2, 2, Type::Int),
    f("FormatError", 0, 1, Type::Str),
];

pub(crate) static CTYPES_CONSTANTS: [ConstantSpec; 60] = [
    c("_CData", Type::Any),
    c("_SimpleCData", Type::Any),
    c("_Pointer", Type::Any),
    c("Array", Type::Any),
    c("Structure", Type::Any),
    c("Union", Type::Any),
    c("CFuncPtr", Type::Any),
    c("_CFuncPtr", Type::Any),
    c("CDLL", Type::Any),
    c("PyDLL", Type::Any),
    // `ctypes.WinDLL`: the `stdcall` calling-convention DLL class (a `CDLL`
    // subclass on Windows; exposed so cross-platform code resolves the name).
    c("WinDLL", Type::Any),
    c("LibraryLoader", Type::Any),
    c("ArgumentError", Type::Any),
    c("CField", Type::Any),
    c("wintypes", Type::Any),
    c("c_bool", Type::Any),
    c("c_byte", Type::Any),
    c("c_int8", Type::Any),
    c("c_ubyte", Type::Any),
    c("c_uint8", Type::Any),
    c("c_char", Type::Any),
    c("c_wchar", Type::Any),
    c("c_short", Type::Any),
    c("c_int16", Type::Any),
    c("c_ushort", Type::Any),
    c("c_uint16", Type::Any),
    c("c_int", Type::Any),
    c("c_int32", Type::Any),
    c("c_uint", Type::Any),
    c("c_uint32", Type::Any),
    c("c_long", Type::Any),
    c("c_int64", Type::Any),
    c("c_ssize_t", Type::Any),
    c("c_ptrdiff_t", Type::Any),
    c("c_ulong", Type::Any),
    c("c_uint64", Type::Any),
    c("c_size_t", Type::Any),
    c("c_longlong", Type::Any),
    c("c_ulonglong", Type::Any),
    c("c_intp", Type::Any),
    c("c_float", Type::Any),
    c("c_double", Type::Any),
    c("c_longdouble", Type::Any),
    c("c_void_p", Type::Any),
    // `ctypes.c_voidp` is CPython's spelling alias of `c_void_p`.
    c("c_voidp", Type::Any),
    c("c_char_p", Type::Any),
    c("c_wchar_p", Type::Any),
    c("py_object", Type::Any),
    c("cdll", Type::Any),
    c("pythonapi", Type::Any),
    c("RTLD_LOCAL", Type::Int),
    c("RTLD_GLOBAL", Type::Int),
    c("DEFAULT_MODE", Type::Int),
    c("FUNCFLAG_CDECL", Type::Int),
    c("FUNCFLAG_PYTHONAPI", Type::Int),
    c("FUNCFLAG_USE_ERRNO", Type::Int),
    c("FUNCFLAG_USE_LASTERROR", Type::Int),
    c("SIZEOF_TIME_T", Type::Int),
    c("__version__", Type::Str),
    // `_ctypes.COMError`: the `OSError` subclass a failed COM call raises.
    // `ctypes` re-exports it only on Windows, but the accelerator defines it on
    // every build so guarded `from _ctypes import COMError` resolves.
    c("COMError", Type::Any),
];

pub(crate) static DECIMAL_FUNCTIONS: [FunctionSpec; 40] = [
    f("_decimal_init", 1, 2, Type::None),
    f("_decimal_str", 1, 1, Type::Str),
    f("_decimal_repr", 1, 1, Type::Str),
    f("_decimal_as_tuple", 1, 1, Type::Tuple),
    f("_decimal_eq", 2, 2, Type::Bool),
    f("_decimal_ne", 2, 2, Type::Bool),
    f("_decimal_lt", 2, 2, Type::Bool),
    f("_decimal_le", 2, 2, Type::Bool),
    f("_decimal_gt", 2, 2, Type::Bool),
    f("_decimal_ge", 2, 2, Type::Bool),
    f("_decimal_add", 2, 2, Type::Any),
    f("_decimal_radd", 2, 2, Type::Any),
    f("_decimal_subtract", 2, 2, Type::Any),
    f("_decimal_multiply", 2, 2, Type::Any),
    f("_decimal_divide", 2, 2, Type::Any),
    f("_decimal_neg", 1, 1, Type::Any),
    f("_decimal_pos", 1, 1, Type::Any),
    f("_decimal_abs", 1, 1, Type::Any),
    f("_decimal_quantize", 2, 2, Type::Any),
    f("_decimal_compare", 2, 2, Type::Any),
    f("_decimal_copy_abs", 1, 1, Type::Any),
    f("_decimal_copy_negate", 1, 1, Type::Any),
    f("_decimal_copy_sign", 2, 2, Type::Any),
    f("_decimal_adjusted", 1, 1, Type::Int),
    f("_decimal_is_nan", 1, 1, Type::Bool),
    f("_decimal_is_qnan", 1, 1, Type::Bool),
    f("_decimal_is_snan", 1, 1, Type::Bool),
    f("_decimal_is_finite", 1, 1, Type::Bool),
    f("_decimal_is_infinite", 1, 1, Type::Bool),
    f("_decimal_is_zero", 1, 1, Type::Bool),
    f("_decimal_is_signed", 1, 1, Type::Bool),
    f("_decimal_to_integral_value", 1, 1, Type::Any),
    f("getcontext", 0, 0, Type::Any),
    f("setcontext", 1, 1, Type::None),
    f("localcontext", 0, 1, Type::Any),
    // `Context(prec=..., rounding=..., ...)`: the constructor binds every
    // attribute by name as well as by position.
    kw_dynamic(
        "_context_init",
        1,
        9,
        Type::None,
        &[
            "self", "prec", "rounding", "Emin", "Emax", "capitals", "clamp", "flags", "traps",
        ],
    ),
    f("_context_enter", 1, 1, Type::Any),
    f("_context_exit", 1, 4, Type::None),
    f("_context_copy", 1, 1, Type::Any),
    kw_dynamic("_localcontext_init", 1, 2, Type::None, &["self", "context"]),
];

pub(crate) static DECIMAL_CONSTANTS: [ConstantSpec; 30] = [
    c("Decimal", Type::Any),
    c("Context", Type::Any),
    c("DefaultContext", Type::Any),
    c("DecimalException", Type::Any),
    c("InvalidOperation", Type::Any),
    c("DivisionByZero", Type::Any),
    c("DivisionUndefined", Type::Any),
    c("DivisionImpossible", Type::Any),
    c("InvalidContext", Type::Any),
    c("Overflow", Type::Any),
    c("Underflow", Type::Any),
    c("Inexact", Type::Any),
    c("Rounded", Type::Any),
    c("Subnormal", Type::Any),
    c("Clamped", Type::Any),
    c("FloatOperation", Type::Any),
    c("ConversionSyntax", Type::Any),
    c("ROUND_CEILING", Type::Str),
    c("ROUND_DOWN", Type::Str),
    c("ROUND_FLOOR", Type::Str),
    c("ROUND_HALF_DOWN", Type::Str),
    c("ROUND_HALF_EVEN", Type::Str),
    c("ROUND_HALF_UP", Type::Str),
    c("ROUND_UP", Type::Str),
    c("ROUND_05UP", Type::Str),
    c("__libmpdec_version__", Type::Str),
    c("MAX_PREC", Type::Int),
    c("MAX_EMAX", Type::Int),
    c("MIN_EMIN", Type::Int),
    c("MIN_ETINY", Type::Int),
];
