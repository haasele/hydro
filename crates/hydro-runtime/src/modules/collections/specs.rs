//! `collections` / `_collections` supplemental call specs.
//!
//! Native class-method bodies (`OrderedDict`, `Counter`, `UserDict`,
//! `UserList`, `UserString`) plus the cached `__repr__` bodies of the
//! placeholder classes; `collections::call` dispatches them.

use hydro_ir::stdlib;

use super::*;

/// The names the central spec table does not declare.
pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "OrderedDict.__init__",
        native_member("OrderedDict.__init__", 1, usize::MAX),
    ),
    (
        "OrderedDict.fromkeys",
        native_member("OrderedDict.fromkeys", 2, 3),
    ),
    (
        "OrderedDict.__getitem__",
        native_member("OrderedDict.__getitem__", 2, 2),
    ),
    (
        "OrderedDict.__setitem__",
        native_member("OrderedDict.__setitem__", 3, 3),
    ),
    (
        "OrderedDict.__delitem__",
        native_member("OrderedDict.__delitem__", 2, 2),
    ),
    (
        "OrderedDict.__iter__",
        native_member("OrderedDict.__iter__", 1, 1),
    ),
    (
        "OrderedDict.__reversed__",
        native_member("OrderedDict.__reversed__", 1, 1),
    ),
    (
        "OrderedDict.__len__",
        native_member("OrderedDict.__len__", 1, 1),
    ),
    (
        "OrderedDict.__contains__",
        native_member("OrderedDict.__contains__", 2, 2),
    ),
    (
        "OrderedDict.__eq__",
        native_member("OrderedDict.__eq__", 2, 2),
    ),
    (
        "OrderedDict.__repr__",
        native_member("OrderedDict.__repr__", 1, 1),
    ),
    (
        "OrderedDict.get",
        native_member("OrderedDict.get", 2, 3),
    ),
    (
        "OrderedDict.keys",
        native_member("OrderedDict.keys", 1, 1),
    ),
    (
        "OrderedDict.values",
        native_member("OrderedDict.values", 1, 1),
    ),
    (
        "OrderedDict.items",
        native_member("OrderedDict.items", 1, 1),
    ),
    (
        "OrderedDict.move_to_end",
        native_member("OrderedDict.move_to_end", 2, 3),
    ),
    (
        "OrderedDict.popitem",
        native_member("OrderedDict.popitem", 1, 2),
    ),
    (
        "OrderedDict.pop",
        native_member("OrderedDict.pop", 2, 3),
    ),
    (
        "OrderedDict.update",
        native_member("OrderedDict.update", 1, 2),
    ),
    (
        "OrderedDict.setdefault",
        native_member("OrderedDict.setdefault", 2, 3),
    ),
    (
        "OrderedDict.copy",
        native_member("OrderedDict.copy", 1, 1),
    ),
    (
        "OrderedDict.clear",
        native_member("OrderedDict.clear", 1, 1),
    ),
    (
        "Counter.__init__",
        native_member("Counter.__init__", 1, 2),
    ),
    (
        "Counter.__getitem__",
        native_member("Counter.__getitem__", 2, 2),
    ),
    (
        "Counter.__missing__",
        native_member("Counter.__missing__", 2, 2),
    ),
    (
        "Counter.__setitem__",
        native_member("Counter.__setitem__", 3, 3),
    ),
    (
        "Counter.__delitem__",
        native_member("Counter.__delitem__", 2, 2),
    ),
    (
        "Counter.__iter__",
        native_member("Counter.__iter__", 1, 1),
    ),
    (
        "Counter.__len__",
        native_member("Counter.__len__", 1, 1),
    ),
    (
        "Counter.__contains__",
        native_member("Counter.__contains__", 2, 2),
    ),
    (
        "Counter.__eq__",
        native_member("Counter.__eq__", 2, 2),
    ),
    (
        "Counter.__ne__",
        native_member("Counter.__ne__", 2, 2),
    ),
    (
        "Counter.__add__",
        native_member("Counter.__add__", 2, 2),
    ),
    (
        "Counter.__sub__",
        native_member("Counter.__sub__", 2, 2),
    ),
    (
        "Counter.__and__",
        native_member("Counter.__and__", 2, 2),
    ),
    (
        "Counter.__or__",
        native_member("Counter.__or__", 2, 2),
    ),
    (
        "Counter.__pos__",
        native_member("Counter.__pos__", 1, 1),
    ),
    (
        "Counter.__neg__",
        native_member("Counter.__neg__", 1, 1),
    ),
    (
        "Counter.fromkeys",
        native_member("Counter.fromkeys", 1, 3),
    ),
    (
        "Counter.__repr__",
        native_member("Counter.__repr__", 1, 1),
    ),
    (
        "Counter.__str__",
        native_member("Counter.__str__", 1, 1),
    ),
    (
        "Counter.get",
        native_member("Counter.get", 2, 3),
    ),
    (
        "Counter.keys",
        native_member("Counter.keys", 1, 1),
    ),
    (
        "Counter.values",
        native_member("Counter.values", 1, 1),
    ),
    (
        "Counter.items",
        native_member("Counter.items", 1, 1),
    ),
    (
        "Counter.update",
        native_dynamic_member("Counter.update", 1, 2, &[]),
    ),
    (
        "Counter.subtract",
        native_dynamic_member("Counter.subtract", 1, 2, &[]),
    ),
    (
        "Counter.elements",
        native_member("Counter.elements", 1, 1),
    ),
    (
        "Counter.most_common",
        native_member("Counter.most_common", 1, 2),
    ),
    (
        "Counter.total",
        native_member("Counter.total", 1, 1),
    ),
    (
        "Counter.copy",
        native_member("Counter.copy", 1, 1),
    ),
    (
        "Counter.clear",
        native_member("Counter.clear", 1, 1),
    ),
    (
        "Counter.pop",
        native_member("Counter.pop", 2, 3),
    ),
    (
        "Counter.popitem",
        native_member("Counter.popitem", 1, 1),
    ),
    (
        "Counter.setdefault",
        native_member("Counter.setdefault", 2, 3),
    ),
    (
        "UserDict.__init__",
        native_member("UserDict.__init__", 1, 3),
    ),
    (
        "UserDict.fromkeys",
        native_member("UserDict.fromkeys", 2, 3),
    ),
    (
        "UserDict.__or__",
        native_member("UserDict.__or__", 2, 2),
    ),
    (
        "UserDict.__ror__",
        native_member("UserDict.__ror__", 2, 2),
    ),
    (
        "UserDict.__ior__",
        native_member("UserDict.__ior__", 2, 2),
    ),
    (
        "UserDict.__getitem__",
        native_member("UserDict.__getitem__", 2, 2),
    ),
    (
        "UserDict.__setitem__",
        native_member("UserDict.__setitem__", 3, 3),
    ),
    (
        "UserDict.__delitem__",
        native_member("UserDict.__delitem__", 2, 2),
    ),
    (
        "UserDict.__iter__",
        native_member("UserDict.__iter__", 1, 1),
    ),
    (
        "UserDict.__len__",
        native_member("UserDict.__len__", 1, 1),
    ),
    (
        "UserDict.__contains__",
        native_member("UserDict.__contains__", 2, 2),
    ),
    (
        "UserDict.__eq__",
        native_member("UserDict.__eq__", 2, 2),
    ),
    (
        "UserDict.__repr__",
        native_member("UserDict.__repr__", 1, 1),
    ),
    (
        "UserDict.get",
        native_member("UserDict.get", 2, 3),
    ),
    (
        "UserDict.keys",
        native_member("UserDict.keys", 1, 1),
    ),
    (
        "UserDict.values",
        native_member("UserDict.values", 1, 1),
    ),
    (
        "UserDict.items",
        native_member("UserDict.items", 1, 1),
    ),
    (
        "UserDict.update",
        native_member("UserDict.update", 1, 2),
    ),
    (
        "UserDict.pop",
        native_member("UserDict.pop", 2, 3),
    ),
    (
        "UserDict.popitem",
        native_member("UserDict.popitem", 1, 2),
    ),
    (
        "UserDict.setdefault",
        native_member("UserDict.setdefault", 2, 3),
    ),
    (
        "UserDict.copy",
        native_member("UserDict.copy", 1, 1),
    ),
    (
        "UserDict.clear",
        native_member("UserDict.clear", 1, 1),
    ),
    // `collections.UserList`'s native method bodies (arity includes `self`).
    (
        "UserList.__init__",
        native_member("UserList.__init__", 1, 2),
    ),
    (
        "UserList.__repr__",
        native_member("UserList.__repr__", 1, 1),
    ),
    (
        "UserList.__len__",
        native_member("UserList.__len__", 1, 1),
    ),
    (
        "UserList.__iter__",
        native_member("UserList.__iter__", 1, 1),
    ),
    (
        "UserList.__contains__",
        native_member("UserList.__contains__", 2, 2),
    ),
    (
        "UserList.__getitem__",
        native_member("UserList.__getitem__", 2, 2),
    ),
    (
        "UserList.__setitem__",
        native_member("UserList.__setitem__", 3, 3),
    ),
    (
        "UserList.__delitem__",
        native_member("UserList.__delitem__", 2, 2),
    ),
    (
        "UserList.__eq__",
        native_member("UserList.__eq__", 2, 2),
    ),
    (
        "UserList.__ne__",
        native_member("UserList.__ne__", 2, 2),
    ),
    (
        "UserList.__add__",
        native_member("UserList.__add__", 2, 2),
    ),
    (
        "UserList.__radd__",
        native_member("UserList.__radd__", 2, 2),
    ),
    (
        "UserList.__iadd__",
        native_member("UserList.__iadd__", 2, 2),
    ),
    (
        "UserList.__mul__",
        native_member("UserList.__mul__", 2, 2),
    ),
    (
        "UserList.__rmul__",
        native_member("UserList.__rmul__", 2, 2),
    ),
    (
        "UserList.__imul__",
        native_member("UserList.__imul__", 2, 2),
    ),
    (
        "UserList.__copy__",
        native_member("UserList.__copy__", 1, 1),
    ),
    (
        "UserList.append",
        native_member("UserList.append", 2, 2),
    ),
    (
        "UserList.insert",
        native_member("UserList.insert", 3, 3),
    ),
    (
        "UserList.pop",
        native_member("UserList.pop", 1, 2),
    ),
    (
        "UserList.remove",
        native_member("UserList.remove", 2, 2),
    ),
    (
        "UserList.clear",
        native_member("UserList.clear", 1, 1),
    ),
    (
        "UserList.copy",
        native_member("UserList.copy", 1, 1),
    ),
    (
        "UserList.count",
        native_member("UserList.count", 2, 2),
    ),
    (
        "UserList.index",
        native_member("UserList.index", 2, 4),
    ),
    (
        "UserList.reverse",
        native_member("UserList.reverse", 1, 1),
    ),
    (
        "UserList.sort",
        native_member("UserList.sort", 1, 3),
    ),
    (
        "UserList.extend",
        native_member("UserList.extend", 2, 2),
    ),
    // `collections.UserString`'s native method bodies.
    (
        "UserString.__init__",
        native_member("UserString.__init__", 1, 2),
    ),
    (
        "UserString.__str__",
        native_member("UserString.__str__", 1, 1),
    ),
    (
        "UserString.__repr__",
        native_member("UserString.__repr__", 1, 1),
    ),
    (
        "UserString.__len__",
        native_member("UserString.__len__", 1, 1),
    ),
    (
        "UserString.__iter__",
        native_member("UserString.__iter__", 1, 1),
    ),
    (
        "UserString.__contains__",
        native_member("UserString.__contains__", 2, 2),
    ),
    (
        "UserString.__getitem__",
        native_member("UserString.__getitem__", 2, 2),
    ),
    (
        "UserString.__eq__",
        native_member("UserString.__eq__", 2, 2),
    ),
    (
        "UserString.__add__",
        native_member("UserString.__add__", 2, 2),
    ),
    (
        "UserString.__radd__",
        native_member("UserString.__radd__", 2, 2),
    ),
    (
        "UserString.__mul__",
        native_member("UserString.__mul__", 2, 2),
    ),
    (
        "UserString.__rmul__",
        native_member("UserString.__rmul__", 2, 2),
    ),
    (
        "UserString.capitalize",
        native_member("UserString.capitalize", 1, 4),
    ),
    (
        "UserString.casefold",
        native_member("UserString.casefold", 1, 4),
    ),
    (
        "UserString.center",
        native_member("UserString.center", 1, 4),
    ),
    (
        "UserString.count",
        native_member("UserString.count", 1, 4),
    ),
    (
        "UserString.encode",
        native_member("UserString.encode", 1, 4),
    ),
    (
        "UserString.endswith",
        native_member("UserString.endswith", 1, 4),
    ),
    (
        "UserString.expandtabs",
        native_member("UserString.expandtabs", 1, 4),
    ),
    (
        "UserString.find",
        native_member("UserString.find", 1, 4),
    ),
    (
        "UserString.index",
        native_member("UserString.index", 1, 4),
    ),
    (
        "UserString.isalnum",
        native_member("UserString.isalnum", 1, 4),
    ),
    (
        "UserString.isalpha",
        native_member("UserString.isalpha", 1, 4),
    ),
    (
        "UserString.isascii",
        native_member("UserString.isascii", 1, 4),
    ),
    (
        "UserString.isdecimal",
        native_member("UserString.isdecimal", 1, 4),
    ),
    (
        "UserString.isdigit",
        native_member("UserString.isdigit", 1, 4),
    ),
    (
        "UserString.isidentifier",
        native_member("UserString.isidentifier", 1, 4),
    ),
    (
        "UserString.islower",
        native_member("UserString.islower", 1, 4),
    ),
    (
        "UserString.isnumeric",
        native_member("UserString.isnumeric", 1, 4),
    ),
    (
        "UserString.isprintable",
        native_member("UserString.isprintable", 1, 4),
    ),
    (
        "UserString.isspace",
        native_member("UserString.isspace", 1, 4),
    ),
    (
        "UserString.istitle",
        native_member("UserString.istitle", 1, 4),
    ),
    (
        "UserString.isupper",
        native_member("UserString.isupper", 1, 4),
    ),
    (
        "UserString.join",
        native_member("UserString.join", 1, 4),
    ),
    (
        "UserString.ljust",
        native_member("UserString.ljust", 1, 4),
    ),
    (
        "UserString.lower",
        native_member("UserString.lower", 1, 4),
    ),
    (
        "UserString.lstrip",
        native_member("UserString.lstrip", 1, 4),
    ),
    (
        "UserString.partition",
        native_member("UserString.partition", 1, 4),
    ),
    (
        "UserString.removeprefix",
        native_member("UserString.removeprefix", 1, 4),
    ),
    (
        "UserString.removesuffix",
        native_member("UserString.removesuffix", 1, 4),
    ),
    (
        "UserString.replace",
        native_member("UserString.replace", 1, 4),
    ),
    (
        "UserString.rfind",
        native_member("UserString.rfind", 1, 4),
    ),
    (
        "UserString.rindex",
        native_member("UserString.rindex", 1, 4),
    ),
    (
        "UserString.rjust",
        native_member("UserString.rjust", 1, 4),
    ),
    (
        "UserString.rpartition",
        native_member("UserString.rpartition", 1, 4),
    ),
    (
        "UserString.rsplit",
        native_member("UserString.rsplit", 1, 4),
    ),
    (
        "UserString.rstrip",
        native_member("UserString.rstrip", 1, 4),
    ),
    (
        "UserString.split",
        native_member("UserString.split", 1, 4),
    ),
    (
        "UserString.splitlines",
        native_member("UserString.splitlines", 1, 4),
    ),
    (
        "UserString.startswith",
        native_member("UserString.startswith", 1, 4),
    ),
    (
        "UserString.strip",
        native_member("UserString.strip", 1, 4),
    ),
    (
        "UserString.swapcase",
        native_member("UserString.swapcase", 1, 4),
    ),
    (
        "UserString.title",
        native_member("UserString.title", 1, 4),
    ),
    (
        "UserString.translate",
        native_member("UserString.translate", 1, 4),
    ),
    (
        "UserString.upper",
        native_member("UserString.upper", 1, 4),
    ),
    (
        "UserString.zfill",
        native_member("UserString.zfill", 1, 4),
    ),
    (
        "defaultdict.__repr__",
        native_member("defaultdict.__repr__", 1, 1),
    ),
    (
        "deque.__repr__",
        native_member("deque.__repr__", 1, 1),
    ),
    (
        "ChainMap.__repr__",
        native_member("ChainMap.__repr__", 1, 1),
    ),
    (
        "_namedtuple_new",
        native_member("_namedtuple_new", 2, usize::MAX),
    ),
];

/// Resolves a supplemental entry by its module-prefixed suffix.
pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
