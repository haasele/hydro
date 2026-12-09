//! `uuid` stdlib module spec.

use super::super::prelude::*;

/// `uuid`: RFC 9562 UUID generation and parsing.
pub static UUID: ModuleSpec = ModuleSpec {
    name: "uuid",
    functions: &[
        kw("uuid1", 0, 2, Type::Any, &["node", "clock_seq"]),
        kw("uuid3", 2, 2, Type::Any, &["namespace", "name"]),
        f("uuid4", 0, 0, Type::Any),
        kw("uuid5", 2, 2, Type::Any, &["namespace", "name"]),
        kw("uuid6", 0, 2, Type::Any, &["node", "clock_seq"]),
        f("uuid7", 0, 0, Type::Any),
        kw("uuid8", 0, 3, Type::Any, &["a", "b", "c"]),
        f("getnode", 0, 0, Type::Int),
        f("main", 0, 0, Type::None),
        // The internal time/random helpers `test_uuid` exercises directly.
        f("_uuid7_get_counter_and_tail", 0, 0, Type::Tuple),
        f("_get_command_stdout", 1, usize::MAX, Type::Any),
        f("_is_universal", 1, 1, Type::Bool),
        f("_parse_mac", 1, 1, Type::Int),
        f("_find_mac_near_keyword", 4, 4, Type::Int),
        f("_find_mac_under_heading", 3, 3, Type::Int),
        f("_ifconfig_getnode", 0, 0, Type::Int),
        f("_ip_getnode", 0, 0, Type::Int),
        f("_arp_getnode", 0, 0, Type::Int),
        f("_netstat_getnode", 0, 0, Type::Int),
        f("_lanscan_getnode", 0, 0, Type::Int),
        f("_unix_getnode", 0, 0, Type::Int),
        f("_windll_getnode", 0, 0, Type::Int),
        f("_random_getnode", 0, 0, Type::Int),
    ],
    constants: &[
        c("UUID", Type::Any),
        c("SafeUUID", Type::Any),
        // The variant description strings.
        c("RESERVED_NCS", Type::Str),
        c("RFC_4122", Type::Str),
        c("RESERVED_MICROSOFT", Type::Str),
        c("RESERVED_FUTURE", Type::Str),
        // The RFC 9562 namespace UUIDs and the nil/max sentinels.
        c("NAMESPACE_DNS", Type::Any),
        c("NAMESPACE_URL", Type::Any),
        c("NAMESPACE_OID", Type::Any),
        c("NAMESPACE_X500", Type::Any),
        c("NIL", Type::Any),
        c("MAX", Type::Any),
        // Platform getter list and the version-1 native generator handle.
        c("_GETTERS", Type::List),
        c("_generate_time_safe", Type::Any),
        c("_has_stable_extractable_node", Type::Bool),
        c("_last_timestamp_v7", Type::Any),
        c("_last_counter_v7", Type::Int),
        c("__all__", Type::List),
    ],
};

