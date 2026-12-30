#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

use crate::exc::{self, ATTRIBUTE_ERROR, EXCEPTION, TYPE_ERROR};
use crate::heap;
use crate::value;

/// ncurses keeps process-global terminal state, so tests that touch it
/// must not overlap.
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable integer")
}

fn text(text: &str) -> i64 {
    value::str_alloc(text.to_string())
}

fn number(v: i64) -> i64 {
    value::as_integer(v).expect("integer result")
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Opens a PTY pair, or returns `None` when the platform cannot.
fn open_pty() -> Option<(i32, i32)> {
    // SAFETY: plain descriptor calls with fixed buffers owned here.
    unsafe {
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if master < 0 {
            return None;
        }
        if libc::grantpt(master) != 0 || libc::unlockpt(master) != 0 {
            libc::close(master);
            return None;
        }
        let mut name = [0 as libc::c_char; 128];
        if libc::ptsname_r(master, name.as_mut_ptr(), name.len()) != 0 {
            libc::close(master);
            return None;
        }
        let slave = libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
        if slave < 0 {
            libc::close(master);
            return None;
        }
        Some((master, slave))
    }
}

#[test]
fn library_availability_is_honest() {
    exc::init();
    // On this platform the ncurses library is expected; a missing
    // library skips rather than faking a surface.
    if !available() {
        return;
    }
    let _guard = lock();
    // Calling a real no-argument entry point proves symbol resolution.
    let result = call("isendwin", &[]);
    assert!(!exc::pending(), "isendwin failed");
    assert!(value::type_name(result) == "bool");
}

#[test]
fn constants_match_ncurses() {
    exc::init();
    if !available() {
        return;
    }
    assert_eq!(number(constant("KEY_DOWN")), 258);
    assert_eq!(number(constant("KEY_RESIZE")), 410);
    assert_eq!(number(constant("KEY_MAX")), 511);
    assert_eq!(number(constant("KEY_F1")), 265);
    assert_eq!(number(constant("KEY_F63")), 327);
    assert_eq!(number(constant("A_CHARTEXT")), 255);
    assert_eq!(number(constant("A_ATTRIBUTES")), 4_294_967_040);
    assert_eq!(number(constant("A_BOLD")), 2_097_152);
    assert_eq!(number(constant("A_ITALIC")), 2_147_483_648);
    assert!(!exc::pending());

    // `curses` imports the ACS/size constants eagerly, so the
    // non-interactive fallback is available before `initscr`.
    assert_eq!(number(constant("LINES")), 24);
    assert_eq!(number(constant("COLS")), 80);
    assert_eq!(number(constant("COLORS")), 256);
    assert_eq!(number(constant("COLOR_PAIRS")), 256);
    assert_eq!(number(constant("ACS_HLINE")), i64::from(b'q'));
    constant("not_a_constant");
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
}

#[test]
fn rejects_invalid_arguments_without_touching_ncurses() {
    exc::init();
    if !available() {
        return;
    }
    call("initscr", &[int(1)]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    call("newwin", &[]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    call("window.addstr", &[int(1), text("x")]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    call("window.addstr", &[]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    call("tigetstr", &[]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    call("keyname", &[int(-1)]);
    // `keyname` requires initscr in CPython, so the state error wins
    // before the argument check.
    assert_eq!(exc::pending_tag(), EXCEPTION as i64);
    exc::clear();
}

#[test]
fn window_and_error_classes_are_stable() {
    exc::init();
    let window = class_value("_curses", "window").expect("window class");
    assert_eq!(class_value("_curses", "window"), Some(window));
    let error = class_value("_curses", "error").expect("error class");
    assert_eq!(class_value("_curses", "error"), Some(error));
    assert!(class_value("_curses", "missing").is_none());
    assert!(value::class_lookup(window, "addstr").is_some());
    assert!(value::class_lookup(window, "getmaxyx").is_some());
}

#[test]
fn setupterm_on_a_dumb_terminal() {
    exc::init();
    if !available() {
        return;
    }
    let _guard = lock();
    let Some((master, slave)) = open_pty() else {
        return;
    };
    let term = text("dumb");
    let fd = int(i64::from(slave));
    let roots = heap::root_values(&[term, fd]);
    call("setupterm", &[term, fd]);
    heap::release_roots(roots);
    assert!(!exc::pending(), "setupterm(dumb) failed");

    // A second setupterm is a no-op, like CPython.
    let term = text("dumb");
    let fd = int(i64::from(slave));
    let roots = heap::root_values(&[term, fd]);
    call("setupterm", &[term, fd]);
    heap::release_roots(roots);
    assert!(!exc::pending());

    let capability = text("colors");
    let roots = heap::root_values(&[capability]);
    let colors = call("tigetnum", &[capability]);
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert!(value::as_integer(colors).is_some());

    let capability = text("cnorm");
    let roots = heap::root_values(&[capability]);
    let flag = call("tigetflag", &[capability]);
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert!(value::as_integer(flag).is_some());

    // SAFETY: both descriptors came from `open_pty` and close once.
    unsafe {
        libc::close(master);
        libc::close(slave);
    }
}
