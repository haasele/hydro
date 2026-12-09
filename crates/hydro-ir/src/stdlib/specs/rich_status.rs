//! `rich.status` stdlib module spec.

use super::super::prelude::*;

pub static RICH_STATUS: ModuleSpec = ModuleSpec {
    name: "rich.status",
    functions: &[
        kw(
            "Status",
            1,
            6,
            Type::Any,
            &[
                "status",
                "console",
                "spinner",
                "spinner_style",
                "speed",
                "refresh_per_second",
            ],
        ),
        f("_status_enter", 1, 1, Type::Any),
        f("_status_exit", 1, 4, Type::None),
        f("_status_start", 1, 1, Type::None),
        f("_status_stop", 1, 1, Type::None),
        f("_status_update", 1, 3, Type::None),
    ],
    constants: &[],
};
