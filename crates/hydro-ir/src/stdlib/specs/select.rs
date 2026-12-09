//! `select` stdlib module spec.

use super::super::prelude::*;

/// `select`: readiness on descriptors without external dependencies.
pub static SELECT: ModuleSpec = ModuleSpec {
    name: "select",
    functions: &[
        kw_dynamic("select", 3, 4, Type::Any, &[]),
        f("poll", 0, 0, Type::Any),
        // Native methods of the `poll` object. The receiver is the first
        // argument, exactly as for builtin methods.
        f("_poll_register", 2, 3, Type::Any),
        f("_poll_unregister", 2, 2, Type::Any),
        f("_poll_modify", 3, 3, Type::Any),
        f("_poll_poll", 1, 2, Type::List),
        f("_poll_close", 1, 1, Type::Any),
        f("_poll_enter", 1, 1, Type::Any),
        f("_poll_exit", 1, 4, Type::Any),
        f("_poll_init", 1, 1, Type::Any),
        // Native methods of the `epoll` object (Linux/Android). `epoll`
        // itself is a constant class value so `epoll.fromfd` resolves.
        kw_dynamic(
            "_epoll_init",
            1,
            3,
            Type::Any,
            &["self", "sizehint", "flags"],
        ),
        f("_epoll_register", 2, 3, Type::Any),
        f("_epoll_unregister", 2, 2, Type::Any),
        f("_epoll_modify", 3, 3, Type::Any),
        kw_dynamic(
            "_epoll_poll",
            1,
            3,
            Type::List,
            &["self", "timeout", "maxevents"],
        ),
        f("_epoll_fileno", 1, 1, Type::Int),
        f("_epoll_close", 1, 1, Type::Any),
        f("_epoll_enter", 1, 1, Type::Any),
        f("_epoll_exit", 1, 4, Type::Any),
        f("_epoll_fromfd", 1, 1, Type::Any),
    ],
    constants: &[
        c("POLLIN", Type::Int),
        c("POLLPRI", Type::Int),
        c("POLLOUT", Type::Int),
        c("POLLERR", Type::Int),
        c("POLLHUP", Type::Int),
        c("POLLNVAL", Type::Int),
        c("error", Type::Any),
        // The `epoll` class value (a Linux/Android epoll object) and its
        // event mask bits.
        c("epoll", Type::Any),
        c("EPOLLIN", Type::Int),
        c("EPOLLOUT", Type::Int),
        c("EPOLLPRI", Type::Int),
        c("EPOLLERR", Type::Int),
        c("EPOLLHUP", Type::Int),
        c("EPOLLRDHUP", Type::Int),
        c("EPOLLET", Type::Int),
        c("EPOLLONESHOT", Type::Int),
        c("EPOLLEXCLUSIVE", Type::Int),
        c("EPOLLRDNORM", Type::Int),
        c("EPOLLRDBAND", Type::Int),
        c("EPOLLWRNORM", Type::Int),
        c("EPOLLWRBAND", Type::Int),
        c("EPOLLMSG", Type::Int),
        c("EPOLLWAKEUP", Type::Int),
        c("EPOLL_CLOEXEC", Type::Int),
    ],
};
