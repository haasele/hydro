//! `syslog` stdlib module spec.

use super::super::prelude::*;

/// `syslog`: the Unix system logger. Constants are the priorities, facilities
/// and `openlog` options.
pub static SYSLOG: ModuleSpec = ModuleSpec {
    name: "syslog",
    functions: &[
        f("openlog", 0, 3, Type::None),
        f("syslog", 1, 2, Type::None),
        f("closelog", 0, 0, Type::None),
        f("setlogmask", 1, 1, Type::Int),
        // `LOG_MASK(pri)` / `LOG_UPTO(pri)`: the mask helpers.
        f("LOG_MASK", 1, 1, Type::Int),
        f("LOG_UPTO", 1, 1, Type::Int),
    ],
    constants: &[
        // Priorities.
        c("LOG_EMERG", Type::Int),
        c("LOG_ALERT", Type::Int),
        c("LOG_CRIT", Type::Int),
        c("LOG_ERR", Type::Int),
        c("LOG_WARNING", Type::Int),
        c("LOG_NOTICE", Type::Int),
        c("LOG_INFO", Type::Int),
        c("LOG_DEBUG", Type::Int),
        // Facilities.
        c("LOG_KERN", Type::Int),
        c("LOG_USER", Type::Int),
        c("LOG_MAIL", Type::Int),
        c("LOG_DAEMON", Type::Int),
        c("LOG_AUTH", Type::Int),
        c("LOG_SYSLOG", Type::Int),
        c("LOG_LPR", Type::Int),
        c("LOG_NEWS", Type::Int),
        c("LOG_UUCP", Type::Int),
        c("LOG_CRON", Type::Int),
        c("LOG_AUTHPRIV", Type::Int),
        c("LOG_FTP", Type::Int),
        c("LOG_LOCAL0", Type::Int),
        c("LOG_LOCAL1", Type::Int),
        c("LOG_LOCAL2", Type::Int),
        c("LOG_LOCAL3", Type::Int),
        c("LOG_LOCAL4", Type::Int),
        c("LOG_LOCAL5", Type::Int),
        c("LOG_LOCAL6", Type::Int),
        c("LOG_LOCAL7", Type::Int),
        // `openlog` options.
        c("LOG_PID", Type::Int),
        c("LOG_CONS", Type::Int),
        c("LOG_ODELAY", Type::Int),
        c("LOG_NDELAY", Type::Int),
        c("LOG_NOWAIT", Type::Int),
        c("LOG_PERROR", Type::Int),
    ],
};
