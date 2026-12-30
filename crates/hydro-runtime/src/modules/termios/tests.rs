#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable integer")
}

fn number(value_arg: i64) -> i64 {
    value::as_integer(value_arg).expect("integer result")
}

/// Opens a PTY pair, or returns `None` when the platform cannot provide
/// one (the test then skips cleanly).
#[cfg(unix)]
fn open_pty() -> Option<(i32, i32)> {
    // SAFETY: every call below uses plain descriptors and fixed-size
    // buffers owned by this frame; failures are reported, never assumed.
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
fn constants_match_linux_termios() {
    exc::init();
    assert_eq!(number(constant("NCCS")), i64::from(libc::NCCS as u32));
    assert_eq!(number(constant("B9600")), 9600);
    assert_eq!(number(constant("B38400")), 38400);
    assert_eq!(number(constant("IGNBRK")), 1);
    assert_eq!(number(constant("OPOST")), 1);
    assert_eq!(number(constant("ECHO")), 8);
    assert_eq!(number(constant("CS8")), 48);
    assert_eq!(number(constant("VMIN")), 6);
    assert_eq!(number(constant("VTIME")), 5);
    assert_eq!(number(constant("VDISCARD")), 13);
    assert_eq!(number(constant("TCSANOW")), 0);
    assert_eq!(number(constant("TCSAFLUSH")), 2);
    assert_eq!(number(constant("TCIOFLUSH")), 2);
    assert_eq!(number(constant("TIOCGWINSZ")), 21523);
    assert_eq!(number(constant("TIOCSWINSZ")), 21524);
    assert!(!exc::pending());
}

#[test]
fn rejects_invalid_descriptors_and_attributes() {
    exc::init();

    call("tcgetattr", &[int(-1)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    call("tcgetattr", &[value::str_alloc("x".to_string())]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call("tcgetattr", &[]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    call(
        "tcsetattr",
        &[int(0), int(0), value::str_alloc("x".to_string())],
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call(
        "tcsetattr",
        &[int(0), int(0), value::list_new(vec![int(0); 6])],
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    // An unknown `when` reaches the kernel and is reported as
    // `termios.error` (EINVAL on a terminal, ENOTTY otherwise).
    let controls = value::list_new(vec![int(0); libc::NCCS]);
    let attributes = value::list_new(vec![
        int(0),
        int(0),
        int(0),
        int(0),
        int(0),
        int(0),
        controls,
    ]);
    call("tcsetattr", &[int(0), int(99), attributes]);
    assert_eq!(exc::pending_tag(), EXCEPTION as i64);
    exc::clear();

    call("tcflush", &[int(-1), int(0)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    call("tcflow", &[int(-1), int(0)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();

    call("tcsetwinsize", &[int(0), value::list_new(vec![int(1)])]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    call(
        "tcsetwinsize",
        &[int(0), value::list_new(vec![int(70_000), int(1)])],
    );
    assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
}

#[test]
fn pty_round_trip() {
    exc::init();
    let Some((master, slave)) = open_pty() else {
        return;
    };
    let fd = int(i64::from(slave));

    let attributes = call("tcgetattr", &[fd]);
    assert!(!exc::pending(), "tcgetattr failed on a PTY");
    let values = value::as_list(attributes).expect("7 element list").to_vec();
    assert_eq!(values.len(), 7);
    let roots = heap::root_values(&values);

    let controls = value::as_list(values[6]).expect("cc list");
    assert_eq!(controls.len(), libc::NCCS);
    assert_eq!(
        value::as_bytes(controls[0]).map(|bytes| bytes.len()),
        Some(1)
    );

    // Clearing ECHO must be visible in a fresh tcgetattr.
    let lflag = value::as_integer(values[3]).expect("lflag");
    let mut updated = values.clone();
    updated[3] = int(lflag & !8);
    call("tcsetattr", &[fd, int(0), value::list_new(updated)]);
    assert!(!exc::pending(), "tcsetattr failed on a PTY");
    let reread = call("tcgetattr", &[fd]);
    assert!(!exc::pending());
    let reread = value::as_list(reread).expect("list");
    assert_eq!(value::as_integer(reread[3]).expect("lflag") & 8, 0);

    call(
        "tcsetwinsize",
        &[fd, value::tuple_new(vec![int(24), int(80)])],
    );
    assert!(!exc::pending());
    let winsize = call("tcgetwinsize", &[fd]);
    assert!(!exc::pending());
    let winsize = value::as_tuple(winsize).expect("two-item tuple");
    assert_eq!(value::as_integer(winsize[0]), Some(24));
    assert_eq!(value::as_integer(winsize[1]), Some(80));

    call("tcdrain", &[fd]);
    assert!(!exc::pending());
    call("tcflush", &[fd, int(2)]);
    assert!(!exc::pending());
    call("tcflow", &[fd, int(1)]);
    assert!(!exc::pending());
    call("tcsendbreak", &[fd, int(0)]);
    assert!(!exc::pending());

    // The kernel rejects an unknown `when` with EINVAL, which is reported
    // as `termios.error` (an Exception subclass).
    call("tcsetattr", &[fd, int(99), value::list_new(values)]);
    assert_eq!(exc::pending_tag(), EXCEPTION as i64);
    exc::clear();

    heap::release_roots(roots);
    // SAFETY: both descriptors came from `open_pty` and are closed once.
    unsafe {
        libc::close(master);
        libc::close(slave);
    }
}
