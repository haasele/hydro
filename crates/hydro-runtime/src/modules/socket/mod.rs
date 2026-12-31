//! `socket`: TCP, UDP and client/server TLS sockets over `std::net` and
//! `rustls`.
//!
//! A socket object is a childless heap object holding a mutex-protected
//! [`SocketInner`]. The native kind starts unbound, becomes a
//! [`TcpListener`] after `bind` (stream sockets) or [`UdpSocket`] after
//! `bind`/`sendto` (datagram sockets), a [`TcpStream`] after
//! `connect`/`accept`, and a [`TlsStream`] after `ssl.SSLContext.wrap_socket`;
//! dropping the object closes the underlying descriptor.
//!
//! Every operation that may block (`connect`, `accept`, `recv`, `sendall`,
//! host resolution, `poll`, the TLS handshake and TLS record I/O) parks the
//! calling thread for the collector via [`heap::blocking_enter`]/
//! [`heap::blocking_leave`]. The socket mutex is never held across such a
//! block: stream and datagram operations work on a duplicated descriptor
//! (`try_clone`) taken under the lock, and the TLS session is moved out of the
//! state for the duration of the operation. A zero timeout takes a direct
//! non-blocking path instead: the mutex is held only across the short
//! `MSG_DONTWAIT` syscall and no descriptor is cloned or prepared. A second
//! thread waiting for the mutex can therefore always reach a GC safepoint, and
//! no Python object is allocated while the thread is parked.
//!
//! Timeouts are stored on the object. `timeout=None` blocks, a finite timeout
//! applies `SO_RCVTIMEO`/`SO_SNDTIMEO` and a zero timeout puts the descriptor
//! in non-blocking mode. Non-blocking readiness failures (`EAGAIN`/`EWOULDBLOCK`)
//! raise `OSError` with errno 11 (`BlockingIOError` semantics); finite timeouts
//! raise `TimeoutError("timed out")` (the class `socket.timeout` resolves to,
//! still catchable as `OSError`). The runtime's exception registry has no
//! dedicated `BlockingIOError`/`SSLError` tags (only the fixed `ExcKind` set in
//! `hydro-ir`), so TLS failures are reported as `OSError` carrying an
//! `[SSL] ...` message.
//!
//! IPv6 sockets bind and format with the usual `(host, port, flowinfo,
//! scopeid)` 4-tuple; host strings in brackets (`[::1]`) are accepted
//! everywhere a host is accepted.
//!
//! `AF_UNIX` supports stream sockets (`SOCK_STREAM`, `proto=0`) bound to
//! filesystem paths (`str`/`bytes`) and Linux abstract-namespace paths
//! (leading NUL byte). `AF_UNIX` datagram sockets and any nonzero protocol
//! with `AF_UNIX` are rejected explicitly (`EOPNOTSUPP` /
//! `EPROTONOSUPPORT`) because only the stream data path is implemented.
//!
//! `ssl.SSLContext` follows CPython's rules: `verify_mode` and
//! `check_hostname` stay consistent (`CERT_NONE` is rejected while host-name
//! checking is enabled), `load_cert_chain`/`load_verify_locations` read real
//! PEM/DER files, `set_alpn_protocols` feeds rustls' hello and
//! `post_handshake_auth` is stored for `http.client`. A `PROTOCOL_TLS_CLIENT`
//! context verifies the peer; a `PROTOCOL_TLS_SERVER` context (or
//! `server_side=True`) serves with the certificate chain and key loaded
//! through `load_cert_chain()`. rustls never performs post-handshake
//! authentication. `_create_stdlib_context`/`_create_unverified_context` and
//! `_create_default_https_context` mirror the CPython factories the stdlib
//! uses to build client contexts.
//!
//! Host lookup covers `gethostname`, `gethostbyname`, `getaddrinfo` and
//! `getfqdn`; the last one reverse-resolves the name it is given (the local
//! host name when the argument is empty), so it reports the resolver's
//! canonical name instead of echoing its argument. `has_ipv6` reports whether
//! the platform can create IPv6 sockets, probed the first time it is read.

use super::ModuleDef;

use std::io::{self, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket,
};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, Reader, RootCertStore, ServerConfig,
    ServerConnection, SignatureScheme, Writer,
};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
    ServerName, UnixTime,
};

use hydro_ir::MethodKind;

use crate::core::globals;
use crate::exc::{
    self, ATTRIBUTE_ERROR, OS_ERROR, TIMEOUT_ERROR, TYPE_ERROR, UNICODE_ERROR, VALUE_ERROR,
};
use crate::heap;
use crate::value::{self, NONE};

/// Address families exposed by the module.
pub(crate) const AF_UNSPEC: i64 = 0;
pub(crate) const AF_UNIX: i64 = 1;
pub(crate) const AF_INET: i64 = 2;
pub(crate) const AF_INET6: i64 = 10;

/// Socket types.
pub(crate) const SOCK_STREAM: i64 = 1;
pub(crate) const SOCK_DGRAM: i64 = 2;

/// Protocol numbers.
pub(crate) const IPPROTO_IP: i64 = 0;
pub(crate) const IPPROTO_TCP: i64 = 6;
pub(crate) const IPPROTO_UDP: i64 = 17;
pub(crate) const IPPROTO_IPV6: i64 = 41;

/// IPv6 socket options.
pub(crate) const IPV6_V6ONLY: i64 = 26;

const SOL_SOCKET: i64 = 1;

#[cfg(unix)]
fn is_so_error_option(option: i32) -> bool {
    option == libc::SO_ERROR
}

#[cfg(not(unix))]
fn is_so_error_option(option: i32) -> bool {
    option == 4
}

const SHUT_RD: i64 = 0;
const SHUT_WR: i64 = 1;
const SHUT_RDWR: i64 = 2;

/// Whether this platform's socket layer supports IPv6, probed once.
///
/// CPython publishes `has_ipv6` from its build configuration; Hydro probes
/// the capability instead of assuming it, so a kernel built or configured
/// without IPv6 reports `False` and `socket.has_ipv6`-guarded tests skip
/// truthfully.
static HAS_IPV6: LazyLock<bool> =
    LazyLock::new(|| UdpSocket::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))).is_ok());

/// `socket.has_dualstack_ipv6()`.
///
/// CPython opens an `AF_INET6` stream socket and reads `IPV6_V6ONLY`; the
/// default is dual-stack when the option is `0`. Probing the live kernel
/// keeps the answer correct when `net.ipv6.bindv6only` is set.
fn has_dualstack_ipv6() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: `socket`/`getsockopt`/`close` are plain libc calls on a
        // descriptor this function owns; the option buffer is a `c_int`.
        let fd = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_STREAM, 0) };
        if fd < 0 {
            return false;
        }
        let mut value: libc::c_int = 0;
        let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::IPPROTO_IPV6,
                libc::IPV6_V6ONLY,
                &mut value as *mut _ as *mut libc::c_void,
                &mut length,
            )
        };
        unsafe { libc::close(fd) };
        status == 0 && value == 0
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// `socket.has_ipv6`: whether the platform's socket layer supports IPv6.
pub(crate) fn has_ipv6() -> bool {
    *HAS_IPV6
}

/// TLS verification modes, mirroring `ssl.CERT_*`.
const CERT_NONE: i64 = 0;
const CERT_OPTIONAL: i64 = 1;
const CERT_REQUIRED: i64 = 2;

/// `ssl.OP_ALL`: the compatibility options `SSLContext` reports.
const OP_ALL: i64 = 0x80000;

/// ALPN protocol names are length-prefixed with one byte, so a name is
/// 1..=255 bytes long.
const ALPN_MAX_LENGTH: usize = 255;

/// `SSLContext` protocol selectors.
const PROTOCOL_TLS: i64 = 2;
const PROTOCOL_TLS_CLIENT: i64 = 16;
const PROTOCOL_TLS_SERVER: i64 = 17;

/// Native socket state.
pub(crate) enum SocketKind {
    /// Created but not bound to an address yet.
    Unbound,
    /// Bound and listening for connections.
    Listener(TcpListener),
    /// A listening socket wrapped with a server-side TLS context; `accept`
    /// performs the TLS handshake on each accepted connection.
    TlsListener(TcpListener, Arc<ServerConfig>),
    /// Connected (or accepted) stream.
    Stream(TcpStream),
    /// A non-blocking connect that has not completed yet.
    Connecting(TcpStream),
    /// A datagram socket; `None` is an unbound descriptor-like socket that is
    /// bound implicitly on the first `bind`/`sendto`/`connect`.
    Datagram(Option<UdpSocket>),
    /// A client TLS session. `None` means an operation currently owns the
    /// session after moving it out of the mutex.
    Tls(Option<Box<TlsStream>>),
    /// Ownership temporarily moved out by a TLS operation.
    Busy,
}

/// Owned descriptor of a socket that has not been bound/connected yet.
///
/// CPython opens the kernel descriptor in `socket.socket()`, so `fileno()` is
/// usable before `bind`/`connect` (the `select`-based helpers in
/// `test.support.asyncore` cache it in their socket map). Hydro keeps the
/// eagerly opened descriptor here and adopts it when the object transitions
/// to a listener, stream or datagram socket.
#[cfg(unix)]
type RawSocket = Option<std::os::fd::OwnedFd>;
#[cfg(not(unix))]
type RawSocket = ();

#[cfg(unix)]
fn no_raw_socket() -> RawSocket {
    None
}
#[cfg(not(unix))]
fn no_raw_socket() -> RawSocket {}

/// Opens the kernel socket for a freshly constructed `socket` object.
#[cfg(unix)]
fn open_raw_socket(family: i64, sock_type: i64) -> io::Result<RawSocket> {
    use std::os::fd::FromRawFd;
    let domain = match family {
        AF_UNIX => libc::AF_UNIX,
        AF_INET6 => libc::AF_INET6,
        _ => libc::AF_INET,
    };
    let kind = if sock_type == SOCK_DGRAM {
        libc::SOCK_DGRAM
    } else {
        libc::SOCK_STREAM
    };
    // SAFETY: `socket` returns an owned descriptor or -1; on success the
    // descriptor is adopted by `OwnedFd`, which closes it on drop.
    let fd = unsafe { libc::socket(domain, kind | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }))
}

/// Mutex-protected payload of a `socket` object.
pub(crate) struct SocketInner {
    kind: SocketKind,
    family: i64,
    sock_type: i64,
    timeout: Option<Duration>,
    closed: bool,
    /// Values recorded by `setsockopt`, returned by `getsockopt`.
    options: Vec<((i32, i32), i64)>,
    /// Descriptor opened at construction, before `bind`/`connect` adopts it.
    raw: RawSocket,
}

/// Heap payload of a `socket` object.
pub(crate) struct SocketState {
    inner: Mutex<SocketInner>,
}

/// A TLS session layered over a connected stream.
///
/// `wrap_socket` returns the same socket object with its kind switched to
/// `SocketKind::Tls`, so the direction is stored in the connection: a
/// `PROTOCOL_TLS_CLIENT` context performs the client handshake and a
/// `PROTOCOL_TLS_SERVER` context (or `server_side=True`) performs the server
/// handshake. Both rustls connection types deref to `ConnectionCommon`, so
/// the record layer is shared.
pub(crate) struct TlsStream {
    conn: TlsConn,
    tcp: TcpStream,
}

enum TlsConn {
    Client(ClientConnection),
    Server(ServerConnection),
}

impl TlsConn {
    fn is_handshaking(&self) -> bool {
        match self {
            TlsConn::Client(conn) => conn.is_handshaking(),
            TlsConn::Server(conn) => conn.is_handshaking(),
        }
    }

    fn wants_write(&self) -> bool {
        match self {
            TlsConn::Client(conn) => conn.wants_write(),
            TlsConn::Server(conn) => conn.wants_write(),
        }
    }

    fn wants_read(&self) -> bool {
        match self {
            TlsConn::Client(conn) => conn.wants_read(),
            TlsConn::Server(conn) => conn.wants_read(),
        }
    }

    fn write_tls(&mut self, writer: &mut dyn io::Write) -> io::Result<usize> {
        match self {
            TlsConn::Client(conn) => conn.write_tls(writer),
            TlsConn::Server(conn) => conn.write_tls(writer),
        }
    }

    fn read_tls(&mut self, reader: &mut dyn io::Read) -> io::Result<usize> {
        match self {
            TlsConn::Client(conn) => conn.read_tls(reader),
            TlsConn::Server(conn) => conn.read_tls(reader),
        }
    }

    fn process_new_packets(&mut self) -> Result<(), rustls::Error> {
        match self {
            TlsConn::Client(conn) => conn.process_new_packets().map(|_| ()),
            TlsConn::Server(conn) => conn.process_new_packets().map(|_| ()),
        }
    }

    fn send_close_notify(&mut self) {
        match self {
            TlsConn::Client(conn) => conn.send_close_notify(),
            TlsConn::Server(conn) => conn.send_close_notify(),
        }
    }

    fn reader(&mut self) -> Reader<'_> {
        match self {
            TlsConn::Client(conn) => conn.reader(),
            TlsConn::Server(conn) => conn.reader(),
        }
    }

    fn writer(&mut self) -> Writer<'_> {
        match self {
            TlsConn::Client(conn) => conn.writer(),
            TlsConn::Server(conn) => conn.writer(),
        }
    }

    fn protocol_version(&self) -> Option<rustls::ProtocolVersion> {
        match self {
            TlsConn::Client(conn) => conn.protocol_version(),
            TlsConn::Server(conn) => conn.protocol_version(),
        }
    }

    fn negotiated_cipher_suite(&self) -> Option<rustls::SupportedCipherSuite> {
        match self {
            TlsConn::Client(conn) => conn.negotiated_cipher_suite(),
            TlsConn::Server(conn) => conn.negotiated_cipher_suite(),
        }
    }

    fn peer_certificates(&self) -> Option<&[CertificateDer<'static>]> {
        match self {
            TlsConn::Client(conn) => conn.peer_certificates(),
            TlsConn::Server(conn) => conn.peer_certificates(),
        }
    }

    fn alpn_protocol(&self) -> Option<&[u8]> {
        match self {
            TlsConn::Client(conn) => conn.alpn_protocol(),
            TlsConn::Server(conn) => conn.alpn_protocol(),
        }
    }
}

impl SocketState {
    /// A freshly created, unbound socket.
    pub(crate) fn unbound(family: i64, sock_type: i64, timeout: Option<Duration>) -> SocketState {
        SocketState {
            inner: Mutex::new(SocketInner {
                kind: SocketKind::Unbound,
                family,
                sock_type,
                timeout,
                closed: false,
                options: Vec::new(),
                raw: no_raw_socket(),
            }),
        }
    }

    /// A connected stream socket with the given timeout.
    pub(crate) fn stream(stream: TcpStream, family: i64, timeout: Option<Duration>) -> SocketState {
        SocketState {
            inner: Mutex::new(SocketInner {
                kind: SocketKind::Stream(stream),
                family,
                sock_type: SOCK_STREAM,
                timeout,
                closed: false,
                options: Vec::new(),
                raw: no_raw_socket(),
            }),
        }
    }

    /// A connected socket with an established TLS session.
    pub(crate) fn tls(tls: Box<TlsStream>, family: i64, timeout: Option<Duration>) -> SocketState {
        SocketState {
            inner: Mutex::new(SocketInner {
                kind: SocketKind::Tls(Some(tls)),
                family,
                sock_type: SOCK_STREAM,
                timeout,
                closed: false,
                options: Vec::new(),
                raw: no_raw_socket(),
            }),
        }
    }

    /// An unbound datagram socket.
    fn datagram(udp: Option<UdpSocket>, family: i64, timeout: Option<Duration>) -> SocketState {
        SocketState {
            inner: Mutex::new(SocketInner {
                kind: SocketKind::Datagram(udp),
                family,
                sock_type: SOCK_DGRAM,
                timeout,
                closed: false,
                options: Vec::new(),
                raw: no_raw_socket(),
            }),
        }
    }

    fn from_inner(inner: SocketInner) -> SocketState {
        SocketState {
            inner: Mutex::new(inner),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SocketInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Renders the object like CPython's `repr(socket)`.
    pub(crate) fn render(&self) -> String {
        let inner = self.lock();
        if inner.closed {
            return "<socket closed>".to_string();
        }
        match &inner.kind {
            SocketKind::Unbound => "<socket object, unbound>".to_string(),
            SocketKind::Listener(listener) | SocketKind::TlsListener(listener, _) => {
                format!(
                    "<socket object, fd={}, listening>",
                    raw_fd_listener(listener)
                )
            }
            SocketKind::Stream(stream) | SocketKind::Connecting(stream) => {
                format!("<socket object, fd={}>", raw_fd_stream(stream))
            }
            SocketKind::Datagram(Some(udp)) => {
                format!("<socket object, fd={}>", raw_fd_udp(udp))
            }
            SocketKind::Datagram(None) => "<socket object, unbound>".to_string(),
            SocketKind::Tls(Some(tls)) => {
                format!("<socket object, fd={}, TLS>", raw_fd_stream(&tls.tcp))
            }
            SocketKind::Tls(None) | SocketKind::Busy => "<socket object, busy>".to_string(),
        }
    }
}

impl SocketInner {
    fn fd(&self) -> Option<i32> {
        match &self.kind {
            SocketKind::Listener(listener) | SocketKind::TlsListener(listener, _) => {
                Some(raw_fd_listener(listener))
            }
            SocketKind::Stream(stream) | SocketKind::Connecting(stream) => {
                Some(raw_fd_stream(stream))
            }
            SocketKind::Datagram(Some(udp)) => Some(raw_fd_udp(udp)),
            SocketKind::Tls(Some(tls)) => Some(raw_fd_stream(&tls.tcp)),
            SocketKind::Unbound | SocketKind::Datagram(None) => self.raw_fd(),
            SocketKind::Tls(None) | SocketKind::Busy => None,
        }
    }

    /// Descriptor of the eagerly opened, not-yet-bound socket.
    #[cfg(unix)]
    fn raw_fd(&self) -> Option<i32> {
        use std::os::fd::AsRawFd;
        self.raw.as_ref().map(|fd| fd.as_raw_fd())
    }

    #[cfg(not(unix))]
    fn raw_fd(&self) -> Option<i32> {
        // The non-Unix build has no descriptor to expose; referencing the
        // field keeps it part of the payload layout.
        let _ = &self.raw;
        None
    }

    /// Moves the eagerly opened descriptor out for `bind`/`connect`.
    #[cfg(unix)]
    fn take_raw_fd(&mut self) -> Option<i32> {
        use std::os::fd::IntoRawFd;
        self.raw.take().map(|fd| fd.into_raw_fd())
    }

    fn nonblocking(&self) -> bool {
        self.timeout == Some(Duration::ZERO)
    }
}

impl Drop for SocketState {
    fn drop(&mut self) {
        let inner = self
            .inner
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.closed = true;
        // Dropping the payload closes the descriptor.
        inner.kind = SocketKind::Unbound;
    }
}

/// Descriptor number of a live socket, used by `select`.
pub(crate) fn descriptor(state: &SocketState) -> Option<i32> {
    let inner = state.lock();
    if inner.closed {
        return None;
    }
    inner.fd()
}

#[cfg(unix)]
fn raw_fd_listener(listener: &TcpListener) -> i32 {
    use std::os::unix::io::AsRawFd;
    listener.as_raw_fd()
}

#[cfg(not(unix))]
fn raw_fd_listener(_listener: &TcpListener) -> i32 {
    -1
}

#[cfg(unix)]
fn raw_fd_stream(stream: &TcpStream) -> i32 {
    use std::os::unix::io::AsRawFd;
    stream.as_raw_fd()
}

#[cfg(not(unix))]
fn raw_fd_stream(_stream: &TcpStream) -> i32 {
    -1
}

#[cfg(unix)]
fn raw_fd_udp(udp: &UdpSocket) -> i32 {
    use std::os::unix::io::AsRawFd;
    udp.as_raw_fd()
}

#[cfg(not(unix))]
fn raw_fd_udp(_udp: &UdpSocket) -> i32 {
    -1
}

fn os_error(message: &str) -> i64 {
    exc::raise_with_message(OS_ERROR, message)
}

/// Python-style `OSError` text, e.g. `[Errno 111] Connection refused`.
fn io_error(error: io::Error) -> i64 {
    let text = error.to_string();
    match error.raw_os_error() {
        Some(code) => {
            let detail = text.split(" (os error").next().unwrap_or(text.as_str());
            os_error(&format!("[Errno {code}] {detail}"))
        }
        None => os_error(&text),
    }
}

/// A host-name resolution failure, as CPython's `getaddrinfo` reports it.
///
/// `socket.connect` resolves the peer before opening the connection, and a
/// name that does not resolve raises the module's `gaierror` (an `OSError`
/// subclass), not the plain `OSError` a failed `connect(2)` returns.
fn resolver_error(error: io::Error) -> i64 {
    let class = socket_error_class("gaierror");
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    // CPython's getaddrinfo failure carries `EAI_NONAME` (-2) and the
    // resolver's message as `args`.
    let code = encode_int(-2);
    let message = sock_text(detail);
    let roots = heap::root_values(&[code, message]);
    let arguments = [code, message];
    let instance = exc::exception_new_from_class(class, &arguments, &[]);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    exc::raise_value(instance)
}

/// Finite socket timeouts. CPython raises `TimeoutError` (the value
/// `socket.timeout` resolves to); the `OSError` inheritance keeps
/// `except OSError:` handlers working.
fn timeout_error() -> i64 {
    exc::raise_with_message(TIMEOUT_ERROR, "timed out")
}

/// `BlockingIOError`-style failure. The exception registry has no dedicated
/// tag, so this is an `OSError` carrying errno 11, which `except OSError`
/// catches exactly like CPython's `BlockingIOError` subclass.
fn blocking_error() -> i64 {
    // CPython's `BlockingIOError` carries `args == (errno, strerror)` so
    // handlers can compare `e.args[0]` with `errno.EAGAIN`.
    exc::raise_os_error_with_members(
        "[Errno 11] Resource temporarily unavailable",
        11,
        "Resource temporarily unavailable",
        None,
    )
}

/// `connect()` on a non-blocking socket reports `EINPROGRESS`, which CPython
/// raises as `BlockingIOError(115, "Operation now in progress")`.
fn connect_in_progress_error() -> i64 {
    exc::raise_os_error_with_members(
        "[Errno 115] Operation now in progress",
        i64::from(libc::EINPROGRESS),
        "Operation now in progress",
        None,
    )
}

fn ssl_error(message: &str) -> i64 {
    raise_ssl_exception(
        ssl_exception_class("SSLError"),
        "SSLError",
        &format!("[SSL] {message}"),
    )
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Maps a network error using the socket's timeout mode: a non-blocking
/// descriptor reports `BlockingIOError` semantics, a finite timeout reports
/// `TimeoutError("timed out")`, and any other failure keeps its errno text.
fn map_net_error(error: io::Error, timeout: Option<Duration>) -> i64 {
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
            if timeout == Some(Duration::ZERO)
                || (error.kind() == io::ErrorKind::WouldBlock && timeout.is_none())
            {
                blocking_error()
            } else {
                timeout_error()
            }
        }
        _ => {
            let text = error.to_string();
            if text.contains("[SSL: CERTIFICATE_VERIFY_FAILED]") {
                return ssl_certificate_error(&text);
            }
            if text.starts_with("[SSL] ") {
                return raise_ssl_exception(ssl_exception_class("SSLError"), "SSLError", &text);
            }
            io_error(error)
        }
    }
}

fn descriptor_error() -> i64 {
    os_error("[Errno 9] Bad file descriptor")
}

fn not_connected_io() -> io::Error {
    io::Error::from_raw_os_error(107)
}

fn invalid_argument_error() -> i64 {
    os_error("[Errno 22] Invalid argument")
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

fn value_error(message: &str) -> i64 {
    exc::raise_with_message(VALUE_ERROR, message)
}

fn encode_int(n: i64) -> i64 {
    value::encode_int(n)
        .unwrap_or_else(|| exc::raise_with_message(crate::exc::OVERFLOW_ERROR, "integer overflow"))
}

fn arity(method: &str, args: &[i64], min: usize, max: usize) -> Option<i64> {
    if args.len() >= min && args.len() <= max {
        return None;
    }
    let detail = if min == max {
        if min == 1 {
            "exactly one argument".to_string()
        } else {
            format!("exactly {min} arguments")
        }
    } else {
        format!("{min} to {max} arguments")
    };
    Some(type_error(&format!(
        "socket.{method}() takes {detail} ({} given)",
        args.len()
    )))
}

fn int_argument(v: i64, position: &str) -> Result<i64, i64> {
    value::as_integer(v).ok_or_else(|| {
        type_error(&format!(
            "{position} must be an integer, not {}",
            value::type_name(v)
        ))
    })
}

fn optional_int(args: &[i64], index: usize, name: &str, default: i64) -> Result<i64, i64> {
    match args.get(index) {
        Some(&v) if v != NONE => int_argument(v, name),
        _ => Ok(default),
    }
}

/// A decoded socket address: host text plus optional IPv6 scope id.
struct Address {
    host: String,
    port: u16,
    scope_id: u32,
}

/// Decodes a 2-tuple `(host, port)` or a 4-tuple `(host, port, flowinfo,
/// scopeid)` (which is what IPv6 `getsockname`/`getpeername` return).
fn address_argument(v: i64) -> Result<Address, i64> {
    let items = value::as_tuple(v).or_else(|| value::as_list(v));
    let Some(items) = items else {
        return Err(type_error(&format!(
            "address must be a pair (host, port), not {}",
            value::type_name(v)
        )));
    };
    if items.len() != 2 && items.len() != 4 {
        return Err(os_error("address must be a 2-tuple (host, port)"));
    }
    let host = if items[0] == NONE {
        ""
    } else {
        value::as_str(items[0]).ok_or_else(|| {
            type_error(&format!(
                "host must be str, not {}",
                value::type_name(items[0])
            ))
        })?
    };
    let port = int_argument(items[1], "port")?;
    let port = u16::try_from(port).map_err(|_| os_error("port must be 0-65535"))?;
    let scope_id = if items.len() == 4 {
        let scope = int_argument(items[3], "scopeid")?;
        u32::try_from(scope).map_err(|_| os_error("scopeid must be 0-4294967295"))?
    } else {
        0
    };
    Ok(Address {
        host: host.to_string(),
        port,
        scope_id,
    })
}

/// Decodes `None` or a non-negative number of seconds.
fn timeout_argument(v: i64) -> Result<Option<Duration>, i64> {
    // `_GLOBAL_DEFAULT_TIMEOUT` is a sentinel, not a duration: passing it
    // means "use the module default", exactly like `None`.
    if v == NONE || v == global_default_timeout() {
        return Ok(None);
    }
    let seconds = if let Some(integer) = value::as_integer(v) {
        integer as f64
    } else if let Some(float) = value::as_float(v) {
        float
    } else {
        return Err(type_error(&format!(
            "timeout must be a float or None, not {}",
            value::type_name(v)
        )));
    };
    if seconds.is_nan() || seconds < 0.0 || !seconds.is_finite() || seconds >= u64::MAX as f64 {
        return Err(value_error("Timeout value out of range"));
    }
    Ok(Some(Duration::from_secs_f64(seconds)))
}

fn tuple_addr(addr: SocketAddr) -> i64 {
    let host = value::str_alloc(addr.ip().to_string());
    let port = encode_int(addr.port() as i64);
    match addr {
        SocketAddr::V4(_) => value::tuple_new(vec![host, port]),
        SocketAddr::V6(v6) => value::tuple_new(vec![
            host,
            port,
            encode_int(v6.flowinfo() as i64),
            encode_int(v6.scope_id() as i64),
        ]),
    }
}

fn family_of(addr: &SocketAddr) -> i64 {
    if addr.is_ipv4() {
        AF_INET
    } else {
        AF_INET6
    }
}

fn family_matches(ip: IpAddr, family: i64) -> bool {
    match family {
        AF_INET => ip.is_ipv4(),
        AF_INET6 => ip.is_ipv6(),
        _ => true,
    }
}

fn wildcard(family: i64) -> &'static str {
    if family == AF_INET6 {
        "::"
    } else {
        "0.0.0.0"
    }
}

/// Strips the brackets CPython accepts around IPv6 literals (`[::1]`).
fn strip_brackets(host: &str) -> &str {
    let bytes = host.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'[' && bytes[bytes.len() - 1] == b']' {
        &host[1..host.len() - 1]
    } else {
        host
    }
}

/// Resolves `host`/`port`, parking for the collector while the resolver runs.
fn resolve(host: &str, port: u16, family: i64) -> Result<Vec<SocketAddr>, io::Error> {
    let host = strip_brackets(host);
    let host = if host.is_empty() {
        wildcard(family)
    } else {
        host
    };
    // A literal address needs no resolver, and `ToSocketAddrs` would accept it
    // anyway; handling it directly keeps the common case allocation-light and
    // preserves malformed-literal errors.
    if let Ok(ip) = host.parse::<IpAddr>() {
        if family_matches(ip, family) || family == AF_UNSPEC {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Name or service not known: {host}"),
        ));
    }
    // A colon can only appear inside a numeric IPv6 address; anything else
    // naming one is a malformed literal, not a DNS name. Fail without a
    // resolver round trip, which is what CPython's `gethostbyname`/
    // `gethostbyaddr` do (a nameless DNS query would otherwise block for
    // seconds per call, as `test_socket`'s malformed-address cases show).
    if host.contains(':') {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Name or service not known: {host}"),
        ));
    }
    heap::blocking_enter();
    let resolved = (host, port).to_socket_addrs();
    heap::blocking_leave();
    let mut addrs: Vec<SocketAddr> = resolved?
        .filter(|addr| family_matches(addr.ip(), family))
        .collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Name or service not known: {host}"),
        ));
    }
    addrs.shrink_to_fit();
    Ok(addrs)
}

fn scope_address(addr: SocketAddr, scope_id: u32) -> SocketAddr {
    match addr {
        SocketAddr::V6(mut v6) if scope_id != 0 => {
            v6.set_scope_id(scope_id);
            SocketAddr::V6(v6)
        }
        other => other,
    }
}
// --- AF_UNIX address handling -------------------------------------------

/// Decodes an `AF_UNIX` address argument into raw path bytes.
///
/// `str` addresses use the platform filesystem encoding (no lossy step), and
/// `bytes`/`bytearray` addresses are taken verbatim so non-UTF-8 paths and
/// abstract-namespace names survive unchanged.
#[cfg(unix)]
fn unix_path_from_value(v: i64) -> Result<Vec<u8>, i64> {
    use std::os::unix::ffi::OsStrExt;
    if let Some(text) = value::as_str(v) {
        return Ok(std::ffi::OsStr::new(text).as_bytes().to_vec());
    }
    if let Some(bytes) = value::as_bytes(v) {
        return Ok(bytes.to_vec());
    }
    Err(type_error(&format!(
        "AF_UNIX address must be str or bytes, not {}",
        value::type_name(v)
    )))
}

/// Builds the `(host, port)`/IPv6 4-tuple-style Python address for an
/// `AF_UNIX` socket name.
///
/// Filesystem pathnames become `str` (matching CPython's fs-decoding of
/// `getsockname`/`getpeername`); Linux abstract names are binary and become
/// `bytes` including their leading NUL; an unnamed endpoint is `""`.
#[cfg(unix)]
fn unix_name_value(raw: Vec<u8>) -> i64 {
    if raw.is_empty() {
        return value::str_alloc(String::new());
    }
    if raw[0] == 0 {
        return value::bytes_new(raw);
    }
    value::str_alloc(String::from_utf8_lossy(&raw).into_owned())
}

/// Fills a `sockaddr_un` from `path` and returns it (cast into a
/// `sockaddr_storage`) plus the address length for `bind`/`connect`.
///
/// A leading NUL selects Linux's abstract namespace, where the full byte
/// string is significant and the length includes the leading NUL. Otherwise
/// the path is a filesystem pathname and is copied as a NUL-terminated C
/// string; a path longer than `sun_path` (with its terminator) fails with
/// CPython's `AF_UNIX path too long` message.
#[cfg(unix)]
fn unix_sockaddr_storage(path: &[u8]) -> io::Result<(libc::sockaddr_storage, libc::socklen_t)> {
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut sun: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let offset = std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let max = sun.sun_path.len();
    let (copy_len, address_len) = if path.is_empty() {
        // An empty pathname lets Linux autobind an abstract name; include the
        // empty C-string byte in the address length like CPython does.
        (0, offset + 1)
    } else if path[0] == 0 {
        if path.len() > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "AF_UNIX path too long",
            ));
        }
        (path.len(), offset + path.len())
    } else {
        let end = path.iter().position(|&byte| byte == 0).unwrap_or(path.len());
        let filesystem = &path[..end];
        if filesystem.len() > max - 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "AF_UNIX path too long",
            ));
        }
        (filesystem.len(), offset + filesystem.len() + 1)
    };
    sun.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in sun.sun_path.iter_mut().take(copy_len).zip(&path[..copy_len]) {
        *slot = *byte as libc::c_char;
    }
    // SAFETY: `sockaddr_storage` is large enough and suitably aligned for
    // `sockaddr_un`; its remaining bytes stay zeroed.
    unsafe {
        std::ptr::write(
            &mut storage as *mut libc::sockaddr_storage as *mut libc::sockaddr_un,
            sun,
        );
    }
    Ok((storage, address_len as libc::socklen_t))
}

/// Converts a kernel `sockaddr_un` back into raw address bytes.
///
/// Empty pathnames stay empty; abstract names keep their leading NUL; a
/// filesystem pathname is truncated at its C-string terminator.
#[cfg(unix)]
fn decode_unix_sockaddr(
    storage: &libc::sockaddr_storage,
    length: libc::socklen_t,
) -> io::Result<Vec<u8>> {
    // SAFETY: `storage` was filled by the kernel with a `sockaddr` of at most
    // `length` bytes and `sockaddr_un` is the union member for AF_UNIX.
    let sun = unsafe {
        &*(storage as *const libc::sockaddr_storage as *const libc::sockaddr_un)
    };
    if sun.sun_family != libc::AF_UNIX as libc::sa_family_t {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid argument",
        ));
    }
    let offset = std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let total = (length as usize)
        .saturating_sub(offset)
        .min(sun.sun_path.len());
    // SAFETY: `sun.sun_path` holds `total` initialized bytes; `c_char` and
    // `u8` have the same size.
    let bytes =
        unsafe { std::slice::from_raw_parts(sun.sun_path.as_ptr() as *const u8, total) };
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes[0] == 0 {
        return Ok(bytes.to_vec());
    }
    let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
    Ok(bytes[..end].to_vec())
}

/// Reads `getsockname`/`getpeername` from `fd` as raw `AF_UNIX` name bytes.
#[cfg(unix)]
fn unix_name_bytes(fd: i32, peer: bool) -> io::Result<Vec<u8>> {
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: both out-parameters are valid for `storage`'s size; `fd` is an
    // open socket descriptor owned by the caller.
    let result = unsafe {
        if peer {
            libc::getpeername(
                fd,
                &mut storage as *mut _ as *mut libc::sockaddr,
                &mut length,
            )
        } else {
            libc::getsockname(
                fd,
                &mut storage as *mut _ as *mut libc::sockaddr,
                &mut length,
            )
        }
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    decode_unix_sockaddr(&storage, length)
}

/// Whether `fd` is an `AF_UNIX` stream that has a connected peer.
#[cfg(unix)]
fn unix_peer_connected(fd: i32) -> bool {
    unix_name_bytes(fd, true).is_ok()
}

#[cfg(not(unix))]
fn unix_peer_connected(_fd: i32) -> bool {
    false
}

/// Whether a connected/connecting stream's kernel peer is established.
///
/// `AF_UNIX` addresses are not understood by `TcpStream::peer_addr`, so they
/// are checked through the raw `getpeername` path instead.
fn stream_peer_connected(stream: &TcpStream, family: i64) -> bool {
    if family == AF_UNIX {
        #[cfg(unix)]
        {
            unix_peer_connected(raw_fd_stream(stream))
        }
        #[cfg(not(unix))]
        {
            false
        }
    } else {
        stream.peer_addr().is_ok()
    }
}

/// Opens a fresh `AF_UNIX`/`SOCK_STREAM` descriptor when a socket object did
/// not already carry the eagerly opened one.
#[cfg(unix)]
fn open_unix_stream_fd() -> io::Result<i32> {
    // SAFETY: `socket` returns an owned descriptor or -1.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(fd)
    }
}

/// Non-blocking `AF_UNIX` connects may report `EINPROGRESS`, `EAGAIN` or
/// `EWOULDBLOCK`; all mean the connection is still in progress.
#[cfg(unix)]
fn connect_pending(error: &io::Error) -> bool {
    match error.raw_os_error() {
        Some(code) => {
            code == libc::EINPROGRESS || code == libc::EAGAIN || code == libc::EWOULDBLOCK
        }
        None => false,
    }
}

/// Runs `operation` while parked for the collector unless the timeout is zero
/// (a zero timeout makes the descriptor non-blocking, so the call returns
/// immediately without waiting).
fn parked<T>(timeout: Option<Duration>, operation: impl FnOnce() -> T) -> T {
    if timeout.is_none_or(|limit| !limit.is_zero()) {
        heap::blocking_enter();
        let result = operation();
        heap::blocking_leave();
        result
    } else {
        operation()
    }
}

/// Runs Python signal handlers recorded since the last drain.
///
/// Returns `true` when a handler raised, leaving an exception pending. A signal
/// can be recorded between two writes (or while the thread is parked for the
/// collector), so every blocking loop drains before issuing the next syscall;
/// otherwise a blocking call would park with the handler still undelivered.
fn dispatch_interrupted() -> bool {
    crate::modules::signal_mod::dispatch_pending();
    crate::exc::pending()
}

/// `Err` reported after a handler raised while a syscall was interrupted.
fn handler_interrupted() -> io::Error {
    io::Error::from(io::ErrorKind::Interrupted)
}

/// Writes all of `data`, running Python handlers for interrupts.
fn write_all_interruptible(
    stream: &mut TcpStream,
    data: &[u8],
    timeout: Option<Duration>,
) -> io::Result<()> {
    let mut written = 0;
    while written < data.len() {
        if dispatch_interrupted() {
            return Err(handler_interrupted());
        }
        let chunk = &data[written..];
        match parked(timeout, || stream.write(chunk)) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write")),
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if dispatch_interrupted() {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Sends at most one bufferful, retrying only when a handler interrupts it.
fn send_interruptible(
    stream: &mut TcpStream,
    data: &[u8],
    timeout: Option<Duration>,
) -> io::Result<usize> {
    loop {
        if dispatch_interrupted() {
            return Err(handler_interrupted());
        }
        match parked(timeout, || stream.write(data)) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if dispatch_interrupted() {
                    return Err(error);
                }
            }
            other => return other,
        }
    }
}

/// Reads into `buffer`, retrying interrupted calls after running handlers.
fn read_interruptible(
    stream: &mut TcpStream,
    buffer: &mut [u8],
    timeout: Option<Duration>,
) -> io::Result<usize> {
    loop {
        if dispatch_interrupted() {
            return Err(handler_interrupted());
        }
        match parked(timeout, || stream.read(buffer)) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if dispatch_interrupted() {
                    return Err(error);
                }
            }
            other => return other,
        }
    }
}

/// Reads into an uninitialized buffer once, without zeroing its bytes.
#[cfg(unix)]
fn recv_uninit_once(
    fd: i32,
    size: usize,
    os_flags: i32,
    timeout: Option<Duration>,
) -> io::Result<Vec<u8>> {
    let mut buffer = Vec::with_capacity(size);
    let result = parked(timeout, || {
        let spare = buffer.spare_capacity_mut();
        // SAFETY: `spare` provides `size` writable uninitialized bytes and
        // `fd` is an open socket descriptor; `recv` initializes the first
        // `read` bytes it reports.
        let result = unsafe {
            libc::recv(
                fd,
                spare.as_mut_ptr() as *mut libc::c_void,
                size,
                os_flags,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        let read = result as usize;
        // SAFETY: the kernel initialized exactly `read` bytes.
        unsafe { buffer.set_len(read) };
        Ok(())
    });
    match result {
        Ok(()) => Ok(buffer),
        Err(error) => Err(error),
    }
}

/// Reads into an uninitialized buffer, retrying interrupted calls after
/// running Python signal handlers.
#[cfg(unix)]
fn recv_uninit_interruptible(
    fd: i32,
    size: usize,
    os_flags: i32,
    timeout: Option<Duration>,
) -> io::Result<Vec<u8>> {
    loop {
        if dispatch_interrupted() {
            return Err(handler_interrupted());
        }
        let mut buffer = Vec::with_capacity(size);
        let result = parked(timeout, || {
            let spare = buffer.spare_capacity_mut();
            // SAFETY: `spare` provides `size` writable uninitialized bytes
            // and `fd` is an open socket descriptor.
            let result = unsafe {
                libc::recv(
                    fd,
                    spare.as_mut_ptr() as *mut libc::c_void,
                    size,
                    os_flags,
                )
            };
            if result < 0 {
                return Err(io::Error::last_os_error());
            }
            let read = result as usize;
            // SAFETY: the kernel initialized exactly `read` bytes.
            unsafe { buffer.set_len(read) };
            Ok(())
        });
        match result {
            Ok(()) => return Ok(buffer),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if dispatch_interrupted() {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Applies `timeout` to a duplicated stream before a read/write operation.
fn prepare(stream: &TcpStream, timeout: Option<Duration>, read: bool) -> Result<(), i64> {
    let result = match timeout {
        None => {
            let result = stream.set_nonblocking(false);
            result.and_then(|_| {
                if read {
                    stream.set_read_timeout(None)
                } else {
                    stream.set_write_timeout(None)
                }
            })
        }
        Some(limit) if limit.is_zero() => stream.set_nonblocking(true),
        Some(limit) => {
            let result = stream.set_nonblocking(false);
            result.and_then(|_| {
                if read {
                    stream.set_read_timeout(Some(limit))
                } else {
                    stream.set_write_timeout(Some(limit))
                }
            })
        }
    };
    result.map_err(io_error)
}

/// Applies the timeout to both directions, as the TLS handshake and record
/// layer may read and write in the same call.
fn prepare_both(stream: &TcpStream, timeout: Option<Duration>) -> Result<(), i64> {
    prepare(stream, timeout, true)?;
    prepare(stream, timeout, false)
}

fn prepare_udp(udp: &UdpSocket, timeout: Option<Duration>, read: bool) -> Result<(), i64> {
    let result = match timeout {
        None => {
            let result = udp.set_nonblocking(false);
            result.and_then(|_| {
                if read {
                    udp.set_read_timeout(None)
                } else {
                    udp.set_write_timeout(None)
                }
            })
        }
        Some(limit) if limit.is_zero() => udp.set_nonblocking(true),
        Some(limit) => {
            let result = udp.set_nonblocking(false);
            result.and_then(|_| {
                if read {
                    udp.set_read_timeout(Some(limit))
                } else {
                    udp.set_write_timeout(Some(limit))
                }
            })
        }
    };
    result.map_err(io_error)
}

enum NonblockingConnect {
    Connected(TcpStream),
    Pending(TcpStream),
}

#[cfg(unix)]
fn raw_sockaddr(addr: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    match addr {
        SocketAddr::V4(v4) => {
            // SAFETY: `storage` is large enough for a `sockaddr_in`.
            let sin = unsafe { &mut *(&mut storage as *mut _ as *mut libc::sockaddr_in) };
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_port = v4.port().to_be();
            // Network byte order stored in memory.
            sin.sin_addr.s_addr = u32::from_ne_bytes(v4.ip().octets());
            (
                storage,
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        }
        SocketAddr::V6(v6) => {
            // SAFETY: `storage` is large enough for a `sockaddr_in6`.
            let sin6 = unsafe { &mut *(&mut storage as *mut _ as *mut libc::sockaddr_in6) };
            sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sin6.sin6_port = v6.port().to_be();
            sin6.sin6_flowinfo = v6.flowinfo();
            sin6.sin6_addr.s6_addr = v6.ip().octets();
            sin6.sin6_scope_id = v6.scope_id();
            (
                storage,
                std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
            )
        }
    }
}

/// Decodes a kernel-filled `sockaddr_storage` into a Rust [`SocketAddr`].
#[cfg(unix)]
fn decode_socket_addr(
    storage: &libc::sockaddr_storage,
    length: libc::socklen_t,
) -> io::Result<SocketAddr> {
    if (length as usize) < std::mem::size_of::<libc::sa_family_t>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid socket address",
        ));
    }
    match storage.ss_family as i32 {
        libc::AF_INET => {
            // SAFETY: the kernel filled an `AF_INET` `sockaddr_in` in
            // `storage`.
            let sin = unsafe {
                &*(storage as *const libc::sockaddr_storage as *const libc::sockaddr_in)
            };
            let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
            Ok(SocketAddr::from((ip, u16::from_be(sin.sin_port))))
        }
        libc::AF_INET6 => {
            // SAFETY: the kernel filled an `AF_INET6` `sockaddr_in6` in
            // `storage`.
            let sin6 = unsafe {
                &*(storage as *const libc::sockaddr_storage as *const libc::sockaddr_in6)
            };
            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
            Ok(SocketAddr::V6(std::net::SocketAddrV6::new(
                ip,
                u16::from_be(sin6.sin6_port),
                sin6.sin6_flowinfo,
                sin6.sin6_scope_id,
            )))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported socket address family",
        )),
    }
}

#[cfg(unix)]
fn connect_nonblocking(addr: SocketAddr) -> io::Result<NonblockingConnect> {
    use std::os::unix::io::FromRawFd;
    let domain = if addr.is_ipv4() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    // SAFETY: `socket` returns an owned descriptor or -1.
    let fd = unsafe { libc::socket(domain, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh owned stream descriptor.
    let stream = unsafe { TcpStream::from_raw_fd(fd) };
    stream.set_nonblocking(true)?;
    let (storage, length) = raw_sockaddr(addr);
    // SAFETY: `storage` holds an initialized sockaddr of `length` bytes.
    let result =
        unsafe { libc::connect(fd, &storage as *const _ as *const libc::sockaddr, length) };
    if result == 0 {
        return Ok(NonblockingConnect::Connected(stream));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EINPROGRESS) {
        Ok(NonblockingConnect::Pending(stream))
    } else {
        Err(error)
    }
}

#[cfg(not(unix))]
fn connect_nonblocking(addr: SocketAddr) -> io::Result<NonblockingConnect> {
    match TcpStream::connect_timeout(&addr, Duration::from_micros(1)) {
        Ok(stream) => Ok(NonblockingConnect::Connected(stream)),
        Err(error) => Err(error),
    }
}

/// Connects to the first reachable address, honouring the timeout.
fn connect_stream(
    host: &str,
    port: u16,
    family: i64,
    timeout: Option<Duration>,
) -> io::Result<NonblockingConnect> {
    let addrs = resolve(host, port, family)?;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address to connect to");
    match timeout {
        None => {
            heap::blocking_enter();
            for addr in &addrs {
                match TcpStream::connect(*addr) {
                    Ok(stream) => {
                        heap::blocking_leave();
                        return Ok(NonblockingConnect::Connected(stream));
                    }
                    Err(error) => last = error,
                }
            }
            heap::blocking_leave();
            Err(last)
        }
        Some(limit) if limit.is_zero() => {
            for addr in &addrs {
                match connect_nonblocking(*addr) {
                    Ok(outcome) => return Ok(outcome),
                    Err(error) => last = error,
                }
            }
            Err(last)
        }
        Some(limit) => {
            let deadline = Instant::now().checked_add(limit);
            for addr in &addrs {
                let remaining = match deadline {
                    Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                    None => limit,
                };
                if remaining.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
                }
                heap::blocking_enter();
                let result = TcpStream::connect_timeout(addr, remaining);
                heap::blocking_leave();
                match result {
                    Ok(stream) => return Ok(NonblockingConnect::Connected(stream)),
                    Err(error) => last = error,
                }
            }
            if is_timeout(&last) {
                Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"))
            } else {
                Err(last)
            }
        }
    }
}

/// Connects the descriptor opened by `socket.socket()` to `addr`.
///
/// Adopting the existing descriptor keeps `fileno()` stable across `connect`
/// (CPython never replaces the socket's descriptor) and preserves the timeout
/// semantics of [`connect_stream`].
#[cfg(unix)]
fn connect_with_descriptor(
    raw: i32,
    addr: SocketAddr,
    timeout: Option<Duration>,
) -> io::Result<NonblockingConnect> {
    use std::os::unix::io::FromRawFd;
    // SAFETY: `raw` is an owned stream descriptor transferred by the caller.
    let stream = unsafe { TcpStream::from_raw_fd(raw) };
    let (storage, length) = raw_sockaddr(addr);
    // SAFETY: `storage` holds an initialized sockaddr of `length` bytes.
    let connect = || unsafe {
        libc::connect(
            raw,
            &storage as *const _ as *const libc::sockaddr,
            length,
        )
    };
    match timeout {
        None => {
            heap::blocking_enter();
            let result = connect();
            heap::blocking_leave();
            if result == 0 {
                Ok(NonblockingConnect::Connected(stream))
            } else {
                Err(io::Error::last_os_error())
            }
        }
        Some(limit) if limit.is_zero() => {
            stream.set_nonblocking(true)?;
            if connect() == 0 {
                Ok(NonblockingConnect::Connected(stream))
            } else {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINPROGRESS) {
                    Ok(NonblockingConnect::Pending(stream))
                } else {
                    Err(error)
                }
            }
        }
        Some(limit) => {
            stream.set_nonblocking(true)?;
            if connect() != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EINPROGRESS) {
                    return Err(error);
                }
                wait_connected(raw, limit)?;
            }
            // Match `TcpStream::connect_timeout` (the fallback path), which
            // leaves the stream blocking after the poll completes.
            stream.set_nonblocking(false)?;
            Ok(NonblockingConnect::Connected(stream))
        }
    }
}

/// Connects an `AF_UNIX` descriptor opened by `socket.socket()` to
/// `sockaddr_un`-prepared `storage`, keeping `fileno()` stable and following
/// the same timeout contract as [`connect_with_descriptor`].
#[cfg(unix)]
fn connect_unix_with_descriptor(
    raw: i32,
    storage: &libc::sockaddr_storage,
    length: libc::socklen_t,
    timeout: Option<Duration>,
) -> io::Result<NonblockingConnect> {
    use std::os::unix::io::FromRawFd;
    // SAFETY: `raw` is an owned stream descriptor transferred by the caller.
    let stream = unsafe { TcpStream::from_raw_fd(raw) };
    // SAFETY: `storage` holds an initialized `sockaddr_un` of `length` bytes.
    let connect = || unsafe {
        libc::connect(
            raw,
            storage as *const libc::sockaddr_storage as *const libc::sockaddr,
            length,
        )
    };
    match timeout {
        None => {
            heap::blocking_enter();
            let result = connect();
            heap::blocking_leave();
            if result == 0 {
                Ok(NonblockingConnect::Connected(stream))
            } else {
                Err(io::Error::last_os_error())
            }
        }
        Some(limit) if limit.is_zero() => {
            stream.set_nonblocking(true)?;
            if connect() == 0 {
                Ok(NonblockingConnect::Connected(stream))
            } else {
                let error = io::Error::last_os_error();
                if connect_pending(&error) {
                    Ok(NonblockingConnect::Pending(stream))
                } else {
                    Err(error)
                }
            }
        }
        Some(limit) => {
            stream.set_nonblocking(true)?;
            if connect() != 0 {
                let error = io::Error::last_os_error();
                if !connect_pending(&error) {
                    return Err(error);
                }
                wait_connected(raw, limit)?;
            }
            // Match the TCP path: a finite-timeout connect leaves the stream
            // blocking after the poll completes.
            stream.set_nonblocking(false)?;
            Ok(NonblockingConnect::Connected(stream))
        }
    }
}

/// Creates a socket, binds it to `source`, then connects to `addr`, preserving
/// the timeout semantics of [`connect_stream`] (`None` blocks, zero parks the
/// connection in the returned [`NonblockingConnect::Pending`], a finite limit
/// polls until the deadline).
#[cfg(unix)]
fn connect_bound(
    addr: SocketAddr,
    source: SocketAddr,
    timeout: Option<Duration>,
) -> io::Result<NonblockingConnect> {
    use std::os::unix::io::FromRawFd;
    let domain = if addr.is_ipv4() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    // SAFETY: `socket` returns an owned descriptor or -1.
    let fd = unsafe { libc::socket(domain, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh owned stream descriptor.
    let stream = unsafe { TcpStream::from_raw_fd(fd) };
    let (storage, length) = raw_sockaddr(source);
    // SAFETY: `storage` holds an initialized sockaddr of `length` bytes.
    if unsafe { libc::bind(fd, &storage as *const _ as *const libc::sockaddr, length) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let (storage, length) = raw_sockaddr(addr);
    // SAFETY: `storage` is initialized for this call.
    let connect =
        || unsafe { libc::connect(fd, &storage as *const _ as *const libc::sockaddr, length) };
    match timeout {
        None => {
            heap::blocking_enter();
            let result = connect();
            heap::blocking_leave();
            if result == 0 {
                Ok(NonblockingConnect::Connected(stream))
            } else {
                Err(io::Error::last_os_error())
            }
        }
        Some(limit) if limit.is_zero() => {
            stream.set_nonblocking(true)?;
            if connect() == 0 {
                Ok(NonblockingConnect::Connected(stream))
            } else {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINPROGRESS) {
                    Ok(NonblockingConnect::Pending(stream))
                } else {
                    Err(error)
                }
            }
        }
        Some(limit) => {
            stream.set_nonblocking(true)?;
            if connect() != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EINPROGRESS) {
                    return Err(error);
                }
                wait_connected(fd, limit)?;
            }
            // `TcpStream::connect_timeout` (the unbound path) leaves the
            // stream blocking; match it after the poll completes.
            stream.set_nonblocking(false)?;
            Ok(NonblockingConnect::Connected(stream))
        }
    }
}

/// Waits for a non-blocking `connect` to finish and reports its `SO_ERROR`.
#[cfg(unix)]
fn wait_connected(fd: libc::c_int, limit: Duration) -> io::Result<()> {
    let deadline = Instant::now().checked_add(limit);
    loop {
        let remaining = match deadline {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()),
            None => limit,
        };
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }
        let millis = remaining.as_millis().min(i32::MAX as u128) as i32;
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pollfd` is one writable element for the duration of `poll`.
        let ready = parked(Some(remaining), || unsafe {
            libc::poll(&mut pollfd, 1, millis.max(1))
        });
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        if ready == 0 {
            continue;
        }
        let mut error: libc::c_int = 0;
        let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: the option buffer is one `c_int`; `length` is its size.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                &mut error as *mut _ as *mut libc::c_void,
                &mut length,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        return Ok(());
    }
}

/// Like [`connect_stream`], but binds every candidate socket to `source`
/// first (CPython's `create_connection(..., source_address=...)`).
#[cfg(unix)]
fn connect_stream_from(
    host: &str,
    port: u16,
    family: i64,
    timeout: Option<Duration>,
    source: &Address,
) -> io::Result<NonblockingConnect> {
    let addrs = resolve(host, port, family)?;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address to connect to");
    for addr in &addrs {
        let source_family = if addr.is_ipv4() { AF_INET } else { AF_INET6 };
        let sources = match resolve(&source.host, source.port, source_family) {
            Ok(sources) => sources,
            Err(error) => {
                last = error;
                continue;
            }
        };
        let local = scope_address(sources[0], source.scope_id);
        match connect_bound(*addr, local, timeout) {
            Ok(outcome) => return Ok(outcome),
            Err(error) => last = error,
        }
    }
    Err(last)
}

#[cfg(not(unix))]
fn connect_stream_from(
    _host: &str,
    _port: u16,
    _family: i64,
    _timeout: Option<Duration>,
    _source: &Address,
) -> io::Result<NonblockingConnect> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "binding source_address is not supported on this platform",
    ))
}

static DEFAULT_TIMEOUT: std::sync::Mutex<Option<f64>> = std::sync::Mutex::new(None);

fn default_timeout() -> Option<Duration> {
    (*DEFAULT_TIMEOUT
        .lock()
        .unwrap_or_else(|error| error.into_inner()))
    .map(|seconds| Duration::from_secs_f64(seconds.max(0.0)))
}

fn getdefaulttimeout() -> i64 {
    match *DEFAULT_TIMEOUT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
    {
        None => NONE,
        Some(seconds) => value::float_new(seconds),
    }
}

fn setdefaulttimeout(args: &[i64]) -> i64 {
    let previous = getdefaulttimeout();
    let Some(&value_arg) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "setdefaulttimeout() missing argument");
    };
    // CPython accepts any real number (an `int` is as valid as a `float`);
    // only `None` clears the default.
    let seconds = if value_arg == NONE {
        None
    } else if let Some(integer) = value::as_integer(value_arg) {
        Some(integer as f64)
    } else if let Some(float) = value::as_float(value_arg) {
        Some(float)
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "setdefaulttimeout() argument must be a float or None",
        );
    };
    let mut default = DEFAULT_TIMEOUT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match seconds {
        Some(seconds) => {
            if seconds.is_nan() || seconds < 0.0 || !seconds.is_finite() || seconds >= u64::MAX as f64
            {
                return exc::raise_with_message(VALUE_ERROR, "Timeout value out of range");
            }
            *default = Some(seconds);
        }
        None => *default = None,
    }
    previous
}

/// Progress view of `socket()` validation.
fn construct_kind(family: i64, sock_type: i64, proto: i64, timeout: Option<Duration>) -> i64 {
    let base_type = sock_type & 0xF;
    if family != AF_INET && family != AF_INET6 && family != AF_UNIX {
        return os_error("[Errno 97] Address family not supported by protocol");
    }
    if base_type != SOCK_STREAM && base_type != SOCK_DGRAM {
        return os_error("[Errno 93] Protocol not supported");
    }
    if family == AF_UNIX {
        // Only AF_UNIX stream sockets are implemented. Explicit errors keep a
        // datagram or nonzero-protocol request from silently becoming a
        // connected-looking stream (CPython implements AF_UNIX datagrams;
        // this runtime intentionally does not).
        if base_type != SOCK_STREAM {
            return os_error("[Errno 95] Operation not supported");
        }
        if proto != 0 {
            return os_error("[Errno 93] Protocol not supported");
        }
    }
    let expected = if base_type == SOCK_DGRAM {
        IPPROTO_UDP
    } else {
        IPPROTO_TCP
    };
    if proto != 0 && proto != expected {
        return os_error("[Errno 93] Protocol not supported");
    }
    let state = if base_type == SOCK_DGRAM {
        SocketState::datagram(None, family, timeout)
    } else {
        SocketState::unbound(family, SOCK_STREAM, timeout)
    };
    // CPython opens the descriptor in `socket.socket()`. Doing the same keeps
    // `fileno()`/`select()` valid before `bind`/`connect`; the object adopts
    // this descriptor when it transitions below.
    #[cfg(unix)]
    {
        let raw = match open_raw_socket(family, base_type) {
            Ok(raw) => raw,
            Err(error) => return io_error(error),
        };
        state.lock().raw = raw;
    }
    allocate_socket(state)
}

fn construct(args: &[i64]) -> i64 {
    let family = match args.first() {
        Some(&v) if v != NONE => match int_argument(v, "family") {
            Ok(family) => family,
            Err(err) => return err,
        },
        _ => AF_INET,
    };
    let raw_type = match args.get(1) {
        Some(&v) if v != NONE => match int_argument(v, "type") {
            Ok(kind) => kind,
            Err(err) => return err,
        },
        _ => SOCK_STREAM,
    };
    let proto = match args.get(2) {
        Some(&v) if v != NONE => match int_argument(v, "proto") {
            Ok(proto) => proto,
            Err(err) => return err,
        },
        _ => 0,
    };
    // `SOCK_NONBLOCK`/`SOCK_CLOEXEC` may be OR-ed into the type; the runtime
    // only models the non-blocking bit, as a zero timeout.
    let nonblock = raw_type & 0o4000 != 0;
    let timeout = if nonblock {
        Some(Duration::ZERO)
    } else {
        default_timeout()
    };
    construct_kind(family, raw_type, proto, timeout)
}

/// `socket.fromfd(fd, family, type, proto=0)`.
///
/// CPython's Python-level wrapper duplicates `fd` with close-on-exec (like
/// `os.dup`) and wraps the duplicate in a socket object, so the caller keeps
/// ownership of its own descriptor. The duplicate is validated with
/// `getsockopt(SO_TYPE)`, which is also what CPython does when a socket is
/// constructed from an existing descriptor: a pipe or regular file reports
/// `ENOTSOCK` instead of masquerading as an unconnected stream socket.
fn fromfd(args: &[i64]) -> i64 {
    let Some(&fd_value) = args.first() else {
        return type_error("fromfd() missing required argument 'fd'");
    };
    let fd = match int_argument(fd_value, "fd") {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let family = match args.get(1) {
        Some(&value) => match int_argument(value, "family") {
            Ok(family) => family,
            Err(err) => return err,
        },
        None => return type_error("fromfd() missing required argument 'family'"),
    };
    let raw_type = match args.get(2) {
        Some(&value) => match int_argument(value, "type") {
            Ok(kind) => kind,
            Err(err) => return err,
        },
        None => return type_error("fromfd() missing required argument 'type'"),
    };
    if let Err(err) = optional_int(args, 3, "proto", 0) {
        return err;
    }
    if fd < 0 {
        return exc::raise_with_message(VALUE_ERROR, "negative file descriptor");
    }
    #[cfg(unix)]
    {
        use std::os::unix::io::FromRawFd;

        let Ok(descriptor) = libc::c_int::try_from(fd) else {
            return exc::raise_with_message(
                crate::exc::OVERFLOW_ERROR,
                "Python int too large to convert to C int",
            );
        };
        // `os.dup()` duplicates close-on-exec so a spawned process does not
        // inherit a descriptor the caller never marked inheritable.
        // SAFETY: `dup` only reads the descriptor number; failure is reported
        // through errno.
        let duplicate = unsafe { libc::dup(descriptor) };
        if duplicate < 0 {
            return io_error(io::Error::last_os_error());
        }
        // SAFETY: setting close-on-exec on the duplicate this function owns.
        unsafe {
            libc::fcntl(duplicate, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut kernel_type: libc::c_int = 0;
        let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `duplicate` is open and both out-parameters are valid for a
        // SOL_SOCKET/SO_TYPE query.
        let queried = unsafe {
            libc::getsockopt(
                duplicate,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                &mut kernel_type as *mut libc::c_int as *mut libc::c_void,
                &mut length,
            )
        };
        if queried != 0 {
            let error = io::Error::last_os_error();
            // SAFETY: the duplicate is owned here and was not adopted.
            unsafe { libc::close(duplicate) };
            return io_error(error);
        }
        // `SOCK_NONBLOCK`/`SOCK_CLOEXEC` may be OR-ed into the type; only the
        // non-blocking bit changes the runtime state, as a zero timeout.
        let requested = raw_type & 0xF;
        let base_type = if requested == 0 {
            i64::from(kernel_type)
        } else {
            requested
        };
        let timeout = if raw_type & 0o4000 != 0 {
            Some(Duration::ZERO)
        } else {
            default_timeout()
        };
        let state = match base_type {
            // SAFETY: `duplicate` is an owned socket descriptor of this kind.
            SOCK_STREAM => unsafe {
                SocketState::stream(TcpStream::from_raw_fd(duplicate), family, timeout)
            },
            SOCK_DGRAM => unsafe {
                SocketState::datagram(Some(UdpSocket::from_raw_fd(duplicate)), family, timeout)
            },
            _ => {
                // SAFETY: the duplicate was not adopted; close what we made.
                unsafe { libc::close(duplicate) };
                return os_error("[Errno 93] Protocol not supported");
            }
        };
        allocate_socket(state)
    }
    #[cfg(not(unix))]
    {
        let _ = (family, raw_type);
        os_error("[Errno 95] Operation not supported")
    }
}

/// `socket.CMSG_SPACE(length)`/`socket.CMSG_LEN(length)`.
///
/// CPython computes both with the platform `CMSG_*` macros and rejects
/// lengths outside the `socklen_t` range with `OverflowError`. Using the
/// libc macros keeps the padding rules of each platform (for example
/// Darwin's 4-byte alignment) exactly right.
#[cfg(unix)]
fn cmsg_size(args: &[i64], space: bool) -> i64 {
    let name = if space { "CMSG_SPACE" } else { "CMSG_LEN" };
    let Some(&length_value) = args.first() else {
        return type_error(&format!("{name}() missing required argument 'length'"));
    };
    let Some(length) = value::as_integer(length_value) else {
        return type_error(&format!(
            "{name}() argument must be an integer, not {}",
            value::type_name(length_value)
        ));
    };
    // CPython's `SOCKLEN_T_LIMIT` (socketmodule.c): the largest value the C
    // socket API accepts for a `socklen_t`.
    const SOCKLEN_T_LIMIT: u64 = i32::MAX as u64;
    // The header plus one data byte (or the header alone for `CMSG_LEN`) is
    // reserved first so a length that would overflow `socklen_t` is rejected
    // before the macro runs.
    // SAFETY: both macros are pure arithmetic on their argument.
    let reserved = unsafe {
        if space {
            libc::CMSG_SPACE(1)
        } else {
            libc::CMSG_LEN(0)
        }
    } as u64;
    if length < 0 || length as u64 > SOCKLEN_T_LIMIT - reserved {
        return cmsg_overflow(name);
    }
    // SAFETY: `length` is in the range the macros accept.
    let result = unsafe {
        if space {
            libc::CMSG_SPACE(length as libc::c_uint)
        } else {
            libc::CMSG_LEN(length as libc::c_uint)
        }
    } as u64;
    if result > SOCKLEN_T_LIMIT || result < length as u64 {
        return cmsg_overflow(name);
    }
    encode_int(result as i64)
}

#[cfg(unix)]
fn cmsg_overflow(name: &str) -> i64 {
    exc::raise_with_message(
        crate::exc::OVERFLOW_ERROR,
        &format!("{name}() argument out of range"),
    )
}

/// `socket.create_connection(address, timeout=_GLOBAL_DEFAULT_TIMEOUT,
/// source_address=None)`. A non-`None` `source_address` binds the local
/// endpoint before connecting, exactly like CPython's implementation.
fn create_connection(args: &[i64]) -> i64 {
    let Some(&address_value) = args.first() else {
        return type_error("create_connection() missing required argument 'address'");
    };
    let address = match address_argument(address_value) {
        Ok(address) => address,
        Err(err) => return err,
    };
    let timeout = match args.get(1) {
        Some(&v) => match timeout_argument(v) {
            Ok(timeout) => timeout,
            Err(err) => return err,
        },
        None => None,
    };
    let mut address = address;
    if address.host.is_empty() {
        address.host = "localhost".to_string();
    }
    let source = match args.get(2).copied() {
        None | Some(NONE) => None,
        Some(value_in) => match address_argument(value_in) {
            Ok(address) => Some(address),
            Err(err) => return err,
        },
    };
    let family = if address.host.contains(':') || address.host.starts_with('[') {
        AF_INET6
    } else {
        AF_UNSPEC
    };
    let outcome = match &source {
        Some(source) => connect_stream_from(&address.host, address.port, family, timeout, source),
        None => connect_stream(&address.host, address.port, family, timeout),
    };
    match outcome {
        Ok(NonblockingConnect::Connected(stream)) => {
            let family = family_of(
                &stream
                    .local_addr()
                    .unwrap_or_else(|_| SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)),
            );
            allocate_socket(SocketState::stream(stream, family, timeout))
        }
        Ok(NonblockingConnect::Pending(_)) => blocking_error(),
        Err(error) => io_error(error),
    }
}

/// Keyword-only options of `socket.create_server`. The module call path
/// (`create_server(address)`) leaves the CPython defaults in place; the
/// keyword path in [`call_kw`] fills them.
#[derive(Clone, Copy)]
struct ServerOptions {
    family: i64,
    /// `None` means `SOMAXCONN`, like CPython's `backlog=None`.
    backlog: Option<i64>,
    reuse_port: bool,
    dualstack_ipv6: bool,
}

impl ServerOptions {
    const DEFAULT: ServerOptions = ServerOptions {
        family: AF_INET,
        backlog: None,
        reuse_port: false,
        dualstack_ipv6: false,
    };
}

/// `socket.create_server(address, *, family=AF_INET, backlog=None,
/// reuse_port=False, dualstack_ipv6=False)`.
///
/// Creates, configures, binds and listens on a TCP server socket, returning
/// it in the listening state — exactly the sequence of the CPython helper:
/// `SO_REUSEADDR` is always set before `bind`, `SO_REUSEPORT` is set before
/// `bind` when `reuse_port` is true, and `IPV6_V6ONLY` is written for IPv6
/// sockets (0 for a dual-stack server, 1 otherwise). Any failure closes the
/// descriptor and raises the underlying `OSError`/`ValueError`.
fn create_server(args: &[i64]) -> i64 {
    if args.len() > 1 {
        return type_error(&format!(
            "create_server() takes 1 positional argument but {} were given",
            args.len()
        ));
    }
    let Some(&address) = args.first() else {
        return type_error("create_server() missing 1 required positional argument: 'address'");
    };
    create_server_impl(address, ServerOptions::DEFAULT)
}

fn create_server_impl(address_value: i64, options: ServerOptions) -> i64 {
    if options.dualstack_ipv6 && options.family != AF_INET6 {
        return exc::raise_with_message(VALUE_ERROR, "dualstack_ipv6 requires AF_INET6 family");
    }
    let address = match address_argument(address_value) {
        Ok(address) => address,
        Err(err) => return err,
    };
    let addrs = match resolve(&address.host, address.port, options.family) {
        Ok(addrs) => addrs,
        Err(error) => return io_error(error),
    };
    let addr = scope_address(addrs[0], address.scope_id);
    let backlog = match options.backlog {
        None => libc::SOMAXCONN as i64,
        Some(backlog) => match libc::c_int::try_from(backlog) {
            Ok(backlog) => i64::from(backlog),
            Err(_) => {
                return exc::raise_with_message(
                    crate::exc::OVERFLOW_ERROR,
                    "Python int too large to convert to C int",
                )
            }
        },
    };
    create_listener(addr, options, backlog as libc::c_int)
}

#[cfg(unix)]
fn create_listener(addr: SocketAddr, options: ServerOptions, backlog: libc::c_int) -> i64 {
    use std::os::unix::io::FromRawFd;

    let domain = if addr.is_ipv4() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    // SAFETY: `socket` returns an owned descriptor or -1.
    let fd = unsafe { libc::socket(domain, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return io_error(io::Error::last_os_error());
    }
    let mut stored: Vec<((i32, i32), i64)> = Vec::new();
    let mut configure = |level: i32, option: i32, value: i64| -> io::Result<()> {
        apply_option(fd, level, option, value)?;
        stored.push(((level, option), value));
        Ok(())
    };
    // CPython always requests address reuse before binding; `reuse_port` must
    // also reach the kernel before `bind` to participate in the port group.
    if let Err(error) = configure(libc::SOL_SOCKET, libc::SO_REUSEADDR, 1) {
        // SAFETY: `fd` is still owned here and has not been handed to a Rust
        // wrapper; closing it releases the failed socket.
        unsafe { libc::close(fd) };
        return io_error(error);
    }
    if options.reuse_port {
        if let Err(error) = configure(libc::SOL_SOCKET, libc::SO_REUSEPORT, 1) {
            // SAFETY: as above.
            unsafe { libc::close(fd) };
            return io_error(error);
        }
    }
    if !addr.is_ipv4() {
        let dual_stack = i64::from(options.dualstack_ipv6);
        if let Err(error) = configure(IPPROTO_IPV6 as i32, IPV6_V6ONLY as i32, dual_stack) {
            // SAFETY: as above.
            unsafe { libc::close(fd) };
            return io_error(error);
        }
    }
    let (storage, length) = raw_sockaddr(addr);
    // SAFETY: `storage` holds an initialized sockaddr of `length` bytes and
    // `fd` is a live stream descriptor.
    let bound = unsafe { libc::bind(fd, &storage as *const _ as *const libc::sockaddr, length) };
    if bound != 0 {
        let error = io::Error::last_os_error();
        // SAFETY: as above.
        unsafe { libc::close(fd) };
        return io_error(error);
    }
    // SAFETY: `fd` is a bound stream descriptor owned by this function.
    let listening = unsafe { libc::listen(fd, backlog) };
    if listening != 0 {
        let error = io::Error::last_os_error();
        // SAFETY: as above.
        unsafe { libc::close(fd) };
        return io_error(error);
    }
    // SAFETY: ownership of the configured, bound, listening descriptor moves
    // into the `TcpListener`; the runtime state closes it on drop.
    let listener = unsafe { TcpListener::from_raw_fd(fd) };
    let family = family_of(&addr);
    allocate_socket(SocketState::from_inner(SocketInner {
        kind: SocketKind::Listener(listener),
        family,
        sock_type: SOCK_STREAM,
        timeout: None,
        closed: false,
        options: stored,
        raw: no_raw_socket(),
    }))
}

#[cfg(not(unix))]
fn create_listener(addr: SocketAddr, options: ServerOptions, backlog: libc::c_int) -> i64 {
    // No descriptor-level API on this target: bind through `std` and report
    // the reuse options as stored socket options. `std` already binds with
    // safe reuse defaults, so the listening socket is truthful; the
    // `SO_REUSEPORT` group semantics are the documented limitation.
    let listener = match TcpListener::bind(addr) {
        Ok(listener) => listener,
        Err(error) => return io_error(error),
    };
    let _ = backlog;
    let mut stored = vec![((1, 2), 1)];
    if options.reuse_port {
        stored.push(((1, 15), 1));
    }
    let family = family_of(&addr);
    allocate_socket(SocketState::from_inner(SocketInner {
        kind: SocketKind::Listener(listener),
        family,
        sock_type: SOCK_STREAM,
        timeout: None,
        closed: false,
        options: stored,
        raw: no_raw_socket(),
    }))
}

/// `socket.gethostname()`: the kernel host name, or `"localhost"`.
fn gethostname() -> String {
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        // SAFETY: the buffer and length are valid for the call; `gethostname`
        // writes at most `len` bytes and the result is treated as a C string.
        let result = unsafe {
            libc::gethostname(
                buffer.as_mut_ptr() as *mut libc::c_char,
                buffer.len() as libc::size_t,
            )
        };
        if result == 0 {
            let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
            if end > 0 {
                return String::from_utf8_lossy(&buffer[..end]).into_owned();
            }
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "localhost".to_string())
}

/// `socket.socketpair(family=AF_UNIX, type=SOCK_STREAM, proto=0)`.
fn socketpair(args: &[i64]) -> i64 {
    let family = match optional_int(args, 0, "family", AF_UNIX) {
        Ok(family) => family,
        Err(err) => return err,
    };
    let sock_type = match optional_int(args, 1, "type", SOCK_STREAM) {
        Ok(kind) => kind,
        Err(err) => return err,
    };
    let proto = match optional_int(args, 2, "proto", 0) {
        Ok(proto) => proto,
        Err(err) => return err,
    };
    if family != AF_UNIX {
        return os_error("[Errno 97] Address family not supported by protocol");
    }
    if sock_type & 0xF != SOCK_STREAM || (proto != 0 && proto != IPPROTO_TCP) {
        return os_error("[Errno 93] Protocol not supported");
    }
    #[cfg(unix)]
    {
        use std::os::unix::io::FromRawFd;
        let mut fds = [0i32; 2];
        // SAFETY: `fds` is a valid two-element array for `socketpair`.
        let result =
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
        if result != 0 {
            return io_error(io::Error::last_os_error());
        }
        // SAFETY: both descriptors are fresh and owned by the two streams.
        let first = unsafe { TcpStream::from_raw_fd(fds[0]) };
        // SAFETY: see above.
        let second = unsafe { TcpStream::from_raw_fd(fds[1]) };
        let left = allocate_socket(SocketState::stream(first, AF_UNIX, None));
        let right = allocate_socket(SocketState::stream(second, AF_UNIX, None));
        value::tuple_new(vec![left, right])
    }
    #[cfg(not(unix))]
    {
        os_error("[Errno 95] Operation not supported")
    }
}

/// `socket.getaddrinfo(host, port, family=0, type=0, proto=0, flags=0)`.
fn getaddrinfo(args: &[i64]) -> i64 {
    let family = match optional_int(args, 2, "family", AF_UNSPEC) {
        Ok(family) => family,
        Err(err) => return err,
    };
    let sock_type = match optional_int(args, 3, "type", 0) {
        Ok(kind) => kind,
        Err(err) => return err,
    };
    let proto = match optional_int(args, 4, "proto", 0) {
        Ok(proto) => proto,
        Err(err) => return err,
    };
    let host = match args[0] {
        v if v == NONE => wildcard(family).to_string(),
        v => match value::as_str(v) {
            Some(host) if !host.is_empty() => host.to_string(),
            Some(_) => wildcard(family).to_string(),
            None => {
                return type_error(&format!(
                    "host must be str or None, not {}",
                    value::type_name(v)
                ))
            }
        },
    };
    let port = match args[1] {
        v if v == NONE => 0u16,
        v => match int_argument(v, "port") {
            Ok(port) => match u16::try_from(port) {
                Ok(port) => port,
                Err(_) => return os_error("port must be 0-65535"),
            },
            Err(_) => match value::as_str(v).and_then(|text| text.parse::<u16>().ok()) {
                Some(port) => port,
                None => return os_error("Servname not supported for ai_socktype"),
            },
        },
    };
    let addrs = match resolve(&host, port, family) {
        Ok(addrs) => addrs,
        Err(error) => return io_error(error),
    };
    let effective_type = if sock_type == 0 {
        SOCK_STREAM
    } else {
        sock_type & 0xF
    };
    let effective_proto = if proto != 0 {
        proto
    } else if effective_type == SOCK_DGRAM {
        IPPROTO_UDP
    } else {
        IPPROTO_TCP
    };
    let mut entries = Vec::with_capacity(addrs.len());
    for addr in addrs {
        entries.push(value::tuple_new(vec![
            encode_int(family_of(&addr)),
            encode_int(effective_type),
            encode_int(effective_proto),
            value::str_alloc(String::new()),
            tuple_addr(addr),
        ]));
    }
    value::list_new(entries)
}

/// `socket.getnameinfo(sockaddr, flags=0)`: resolves a socket address to
/// `(host, port)` using the platform resolver. The `NI_*` flags are passed
/// through to `getnameinfo(3)`.
fn getnameinfo_call(args: &[i64]) -> i64 {
    let Some(&address_value) = args.first() else {
        return type_error("getnameinfo() missing required argument 'sockaddr'");
    };
    let address = match address_argument(address_value) {
        Ok(address) => address,
        Err(err) => return err,
    };
    let flags = match optional_int(args, 1, "flags", 0) {
        Ok(flags) => flags,
        Err(err) => return err,
    };
    let family = if address.host.contains(':') {
        AF_INET6
    } else {
        AF_INET
    };
    let addresses = match resolve(&address.host, address.port, family) {
        Ok(addresses) => addresses,
        Err(error) => return resolver_error(error),
    };
    let Some(addr) = addresses.first().copied() else {
        return resolver_error(io::Error::new(
            io::ErrorKind::NotFound,
            "Name or service not known",
        ));
    };
    #[cfg(unix)]
    {
        let (storage, length) = raw_sockaddr(addr);
        let mut host = [0u8; 1025];
        let mut service = [0u8; 1025];
        heap::blocking_enter();
        // SAFETY: buffers are writable and sized for NI_MAXHOST/NI_MAXSERV;
        // the sockaddr storage is initialized by `raw_sockaddr`.
        let status = unsafe {
            getnameinfo(
                &storage as *const libc::sockaddr_storage as *const libc::sockaddr,
                length,
                host.as_mut_ptr() as *mut libc::c_char,
                host.len() as libc::socklen_t,
                service.as_mut_ptr() as *mut libc::c_char,
                service.len() as libc::socklen_t,
                flags as libc::c_int,
            )
        };
        heap::blocking_leave();
        if status != 0 {
            return os_error("[Errno -2] Name or service not known");
        }
        let text = |buffer: &[u8]| {
            let end = buffer.iter().position(|&byte| byte == 0).unwrap_or(buffer.len());
            value::str_from_bytes(&buffer[..end])
        };
        value::tuple_new(vec![text(&host), text(&service)])
    }
    #[cfg(not(unix))]
    {
        let _ = addr;
        let _ = flags;
        os_error("[Errno 97] Address family not supported by protocol")
    }
}

/// `socket.gethostbyname(host)`.
fn gethostbyname(host: &str) -> i64 {
    if let Ok(ip) = strip_brackets(host).parse::<Ipv4Addr>() {
        return value::str_alloc(ip.to_string());
    }
    match resolve(host, 0, AF_INET) {
        Ok(addrs) => match addrs.iter().find(|addr| addr.is_ipv4()) {
            Some(addr) => value::str_alloc(addr.ip().to_string()),
            None => os_error("[Errno -2] Name or service not known"),
        },
        Err(_) => os_error("[Errno -2] Name or service not known"),
    }
}

// The reverse resolver `libc` does not declare for linux-gnu:
// `getnameinfo(3)` is the call CPython's `gethostbyaddr` ends in. The symbol
// exists in every Unix libc and its ABI is fixed, so the declaration lives
// here instead of being faked with a forward lookup.
#[cfg(unix)]
extern "C" {
    fn getnameinfo(
        addr: *const libc::sockaddr,
        addrlen: libc::socklen_t,
        host: *mut libc::c_char,
        hostlen: libc::socklen_t,
        serv: *mut libc::c_char,
        servlen: libc::socklen_t,
        flags: libc::c_int,
    ) -> libc::c_int;
}

/// Reverse-resolves `host` the way `gethostbyaddr` does: turn the text into an
/// address (a literal needs no lookup), then ask the resolver for the name
/// recorded for that address.
///
/// The alias list `gethostbyaddr` also returns is not reachable through
/// `getnameinfo`, so the official name is the only candidate and
/// `getfqdn`'s "prefer the first alias containing a dot" step reduces to it.
/// `None` means the lookup failed, which `getfqdn` treats like CPython's
/// `gaierror` fallback.
#[cfg(unix)]
fn reverse_lookup(host: &str) -> Option<String> {
    // CPython's `gethostbyaddr(name)` resolves a *host name* through
    // `gethostbyname`, which is IPv4-only, before the reverse lookup. Asking
    // for AF_UNSPEC first can pick an IPv6 address whose PTR record differs
    // from the IPv4 one (`getfqdn()` on the local host then returns a
    // different name per call). Prefer IPv4 and fall back to IPv6 literals.
    let addresses = match resolve(host, 0, AF_INET) {
        Ok(addresses) if !addresses.is_empty() => addresses,
        _ => resolve(host, 0, AF_UNSPEC).ok()?,
    };
    let addr = *addresses.first()?;
    let (storage, length) = raw_sockaddr(addr);
    // `NI_MAXHOST` is 1025 in glibc and 255 in musl; one buffer covers both.
    let mut buffer = [0u8; 1025];
    heap::blocking_enter();
    // SAFETY: `storage` holds an initialized sockaddr of `length` bytes and
    // `buffer` is a writable array of `buffer.len()` bytes.
    let status = unsafe {
        getnameinfo(
            &storage as *const libc::sockaddr_storage as *const libc::sockaddr,
            length,
            buffer.as_mut_ptr() as *mut libc::c_char,
            buffer.len() as libc::socklen_t,
            std::ptr::null_mut(),
            0,
            0,
        )
    };
    heap::blocking_leave();
    if status != 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(buffer.len());
    let name = String::from_utf8_lossy(&buffer[..end]).into_owned();
    // Without `NI_NAMEREQD` a missing PTR record yields the numeric host;
    // CPython's `gethostbyaddr` raises `gaierror` there instead.
    if name.is_empty() || name == addr.ip().to_string() {
        return None;
    }
    Some(name)
}

#[cfg(not(unix))]
fn reverse_lookup(_host: &str) -> Option<String> {
    None
}

/// `socket.getfqdn(name='')`: the fully qualified name the resolver records
/// for `name`, or the local host name when the argument is empty (CPython
/// also treats the `0.0.0.0` wildcard that way). A failed lookup returns the
/// name unchanged, exactly like CPython's `gaierror` fallback.
fn getfqdn(name: &str) -> String {
    let host = name.trim().to_string();
    if host.is_empty() || host == "0.0.0.0" {
        return local_fqdn();
    }
    if host == gethostname() {
        return local_fqdn();
    }
    // The system resolver may return different PTR records for the same
    // address on consecutive calls (a machine with several aliases can answer
    // with either name). Callers expect one answer per process, so cache the
    // resolved name for the given host. The lock is held across the lookup so
    // concurrent calls agree on the first answer.
    static CACHE: LazyLock<Mutex<HashMap<String, String>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cached) = cache.get(&host) {
        return cached.clone();
    }
    let result = reverse_lookup(&host).unwrap_or_else(|| host.clone());
    cache.insert(host, result.clone());
    result
}

/// The local host's fully qualified name, resolved once per thread.
///
/// Repeated `getfqdn()` calls for the local host would otherwise issue a
/// fresh name-service query each time; a multi-homed resolver can return a
/// different PTR name for the same host, so the answer is cached to keep
/// `getfqdn()`, `getfqdn('')` and `getfqdn('0.0.0.0')` consistent.
fn local_fqdn() -> String {
    thread_local! {
        static LOCAL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }
    LOCAL.with(|cached| {
        let mut cached = cached.borrow_mut();
        if let Some(name) = cached.as_ref() {
            return name.clone();
        }
        let host = gethostname();
        let name = reverse_lookup(&host).unwrap_or(host);
        *cached = Some(name.clone());
        name
    })
}

fn inet_pton(args: &[i64]) -> i64 {
    let family = match int_argument(args[0], "family") {
        Ok(family) => family,
        Err(err) => return err,
    };
    let Some(text) = value::as_str(args[1]) else {
        return type_error(&format!(
            "inet_pton() argument 2 must be str, not {}",
            value::type_name(args[1])
        ));
    };
    match family {
        AF_INET => match text.parse::<Ipv4Addr>() {
            Ok(ip) => value::bytes_new(ip.octets().to_vec()),
            Err(_) => os_error("[Errno 22] Invalid argument"),
        },
        AF_INET6 => match text.parse::<Ipv6Addr>() {
            Ok(ip) => value::bytes_new(ip.octets().to_vec()),
            Err(_) => os_error("[Errno 22] Invalid argument"),
        },
        _ => os_error("[Errno 97] Address family not supported by protocol"),
    }
}

fn inet_ntop(args: &[i64]) -> i64 {
    let family = match int_argument(args[0], "family") {
        Ok(family) => family,
        Err(err) => return err,
    };
    let Some(packed) = value::as_bytes(args[1]) else {
        return type_error(&format!(
            "inet_ntop() argument 2 must be bytes, not {}",
            value::type_name(args[1])
        ));
    };
    match family {
        AF_INET if packed.len() == 4 => {
            value::str_alloc(Ipv4Addr::new(packed[0], packed[1], packed[2], packed[3]).to_string())
        }
        AF_INET6 if packed.len() == 16 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(packed);
            value::str_alloc(Ipv6Addr::from(octets).to_string())
        }
        AF_INET | AF_INET6 => os_error("[Errno 22] Invalid argument"),
        _ => os_error("[Errno 97] Address family not supported by protocol"),
    }
}

/// Converts a `str`/bytes argument to text for the address helpers.
fn address_text(item: i64, function: &str) -> Result<String, i64> {
    if let Some(text) = value::as_str(item) {
        return Ok(text.to_string());
    }
    if let Some(bytes) = value::as_bytes(item) {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }
    Err(type_error(&format!(
        "{function}() argument 1 must be str, not {}",
        value::type_name(item)
    )))
}

/// One dotted component of an `inet_aton(3)` address: decimal, `0x`/`0X`
/// hexadecimal or leading-`0` octal, exactly the radices the C function
/// accepts.
fn ipv4_component(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    let (digits, radix) =
        if let Some(rest) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            (rest, 16)
        } else if part.len() > 1 && part.starts_with('0') {
            (&part[1..], 8)
        } else {
            (part, 10)
        };
    if digits.is_empty() {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

/// Parses the address forms `inet_aton(3)` accepts into four packed bytes.
///
/// `a`, `a.b`, `a.b.c` and `a.b.c.d` are the legal shapes, where the last
/// component fills the remaining low-order bytes; trailing whitespace is
/// ignored like the C implementation. `None` means the string is not an
/// address.
fn parse_ipv4_aton(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end();
    if text.is_empty() {
        return None;
    }
    let mut numbers: Vec<u64> = Vec::with_capacity(4);
    for part in text.split('.') {
        numbers.push(ipv4_component(part)?);
    }
    let packed = match numbers.as_slice() {
        [a] if *a <= 0xFFFF_FFFF => *a,
        [a, b] if *a <= 0xFF && *b <= 0x00FF_FFFF => (a << 24) | b,
        [a, b, c] if *a <= 0xFF && *b <= 0xFF && *c <= 0xFFFF => (a << 24) | (b << 16) | c,
        [a, b, c, d] if *a <= 0xFF && *b <= 0xFF && *c <= 0xFF && *d <= 0xFF => {
            (a << 24) | (b << 16) | (c << 8) | d
        }
        _ => return None,
    };
    Some((packed as u32).to_be_bytes().to_vec())
}

fn byte_order_conversion(args: &[i64], name: &str) -> i64 {
    let Some(raw) = args.first().copied().and_then(value::as_integer) else {
        return type_error(&format!(
            "{name}() argument must be an integer, not {}",
            value::type_name(args.first().copied().unwrap_or(NONE))
        ));
    };
    if raw < 0 {
        return exc::raise_with_message(VALUE_ERROR, "Cannot convert negative int");
    }
    match name {
        "htons" | "ntohs" => {
            let Ok(value) = u16::try_from(raw) else {
                return exc::raise_with_message(
                    crate::exc::OVERFLOW_ERROR,
                    "Python int too large for C uint16_t",
                );
            };
            encode_int(value.to_be() as i64)
        }
        _ => {
            let Ok(value) = u32::try_from(raw) else {
                return exc::raise_with_message(
                    crate::exc::OVERFLOW_ERROR,
                    "Python int too large for C uint32_t",
                );
            };
            encode_int(value.to_be() as i64)
        }
    }
}

/// `socket.inet_aton(ip_string)`: the 4-byte packed IPv4 address.
///
/// The conversion follows `inet_aton(3)`, so the short forms CPython accepts
/// (`"1"`, `"127.1"`) parse identically. An address that does not parse is
/// the `OSError` CPython raises.
fn inet_aton(text: &str) -> i64 {
    match parse_ipv4_aton(text) {
        Some(bytes) => value::bytes_new(bytes),
        None => os_error("illegal IP address string passed to inet_aton"),
    }
}

/// `socket.inet_ntoa(packed_ip)`: the dotted-quad text of 4 packed bytes.
fn inet_ntoa(packed: i64) -> i64 {
    let Some(bytes) = value::as_bytes(packed) else {
        return type_error(&format!(
            "inet_ntoa() argument must be bytes-like, not {}",
            value::type_name(packed)
        ));
    };
    if bytes.len() != 4 {
        return os_error("packed IP wrong length for inet_ntoa");
    }
    value::str_alloc(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string())
}

/// Builds the `[address, ...]` list of a `gethostby*` result.
fn host_address_list(addresses: &[String]) -> i64 {
    let list = value::list_new(Vec::new());
    let root = heap::root_values(std::slice::from_ref(&list));
    for address in addresses {
        let item = value::str_alloc(address.clone());
        let item_root = heap::root_values(std::slice::from_ref(&item));
        crate::container::list_append(list, item);
        heap::release_roots(item_root);
    }
    heap::release_roots(root);
    list
}

/// Builds `(hostname, aliases, addresses)` with both lists rooted.
fn host_entry(name: &str, addresses: &[String]) -> i64 {
    let address_list = host_address_list(addresses);
    let alias_list = value::list_new(Vec::new());
    let root = heap::root_values(&[address_list, alias_list]);
    let entry = value::tuple_new(vec![
        value::str_alloc(name.to_string()),
        alias_list,
        address_list,
    ]);
    heap::release_roots(root);
    entry
}

/// `socket.gethostbyname_ex(host)`: `(hostname, aliases, IPv4 addresses)`.
///
/// The resolver's alias list is not exposed by `getaddrinfo`, so `aliases` is
/// empty and the canonical name comes from the reverse lookup, exactly like
/// `getfqdn`'s fallback.
fn gethostbyname_ex(host: &str) -> i64 {
    let addrs = match resolve(host, 0, AF_INET) {
        Ok(addrs) => addrs,
        Err(_) => return os_error("[Errno -2] Name or service not known"),
    };
    let mut addresses: Vec<String> = Vec::new();
    for addr in &addrs {
        let text = addr.ip().to_string();
        if !addresses.contains(&text) {
            addresses.push(text);
        }
    }
    if addresses.is_empty() {
        return os_error("[Errno -2] Name or service not known");
    }
    let canonical = reverse_lookup(&addresses[0]).unwrap_or_else(|| host.to_string());
    host_entry(&canonical, &addresses)
}

/// `socket.gethostbyaddr(host)`: reverse lookup of an IPv4/IPv6 address.
fn gethostbyaddr(host: &str) -> i64 {
    let addrs = match resolve(host, 0, AF_UNSPEC) {
        Ok(addrs) => addrs,
        Err(_) => return os_error("[Errno 1] Unknown host"),
    };
    let mut addresses: Vec<String> = Vec::new();
    for addr in &addrs {
        let text = addr.ip().to_string();
        if !addresses.contains(&text) {
            addresses.push(text);
        }
    }
    if addresses.is_empty() {
        return os_error("[Errno 1] Unknown host");
    }
    let numeric = addresses[0].as_str();
    let canonical = match reverse_lookup(numeric) {
        Some(name) => name,
        // `NI_NAMEREQD` semantics: a purely numeric answer means the address
        // has no PTR record, which CPython reports as `herror`.
        None => return os_error("[Errno 1] Unknown host"),
    };
    host_entry(&canonical, &addresses)
}

/// Reads the optional `protocolname` of `getservbyname`/`getservbyport`.
#[cfg(unix)]
fn service_protocol(item: Option<&i64>) -> Result<Option<std::ffi::CString>, i64> {
    match item {
        Some(&value) if value != NONE => match value::as_str(value) {
            Some(text) => std::ffi::CString::new(text)
                .map(Some)
                .map_err(|_| os_error("[Errno 22] Invalid argument")),
            None => Err(type_error(&format!(
                "protocolname must be str or None, not {}",
                value::type_name(value)
            ))),
        },
        _ => Ok(None),
    }
}

/// `socket.getservbyname(servicename, protocolname=None)`.
fn getservbyname(service: &str, protocol: Option<&i64>) -> i64 {
    #[cfg(unix)]
    {
        let Ok(name) = std::ffi::CString::new(service) else {
            return os_error("[Errno 22] Invalid argument");
        };
        let proto = match service_protocol(protocol) {
            Ok(proto) => proto,
            Err(err) => return err,
        };
        let proto_ptr = proto
            .as_ref()
            .map(|text| text.as_ptr())
            .unwrap_or(std::ptr::null());
        heap::blocking_enter();
        // SAFETY: both pointers are valid NUL-terminated strings (or null).
        let entry = unsafe { libc::getservbyname(name.as_ptr(), proto_ptr) };
        heap::blocking_leave();
        if entry.is_null() {
            return os_error("[Errno 2] Servname not supported for ai_socktype");
        }
        // SAFETY: a non-null answer points at a static `servent`.
        let port = unsafe { (*entry).s_port };
        // `s_port` is a network-order integer in an `int`.
        encode_int(u16::from_be(port as u16) as i64)
    }
    #[cfg(not(unix))]
    {
        let _ = (service, protocol);
        os_error("[Errno 2] Servname not supported for ai_socktype")
    }
}

/// `socket.getservbyport(port, protocolname=None)`.
fn getservbyport(port: i64, protocol: Option<&i64>) -> i64 {
    if !(0..=65535).contains(&port) {
        return exc::raise_with_message(exc::OVERFLOW_ERROR, "getservbyport: port must be 0-65535");
    }
    #[cfg(unix)]
    {
        let proto = match service_protocol(protocol) {
            Ok(proto) => proto,
            Err(err) => return err,
        };
        let proto_ptr = proto
            .as_ref()
            .map(|text| text.as_ptr())
            .unwrap_or(std::ptr::null());
        let network_port = (port as u16).to_be() as libc::c_int;
        heap::blocking_enter();
        // SAFETY: the port is in network byte order and `proto_ptr` is a
        // valid NUL-terminated string (or null).
        let entry = unsafe { libc::getservbyport(network_port, proto_ptr) };
        heap::blocking_leave();
        if entry.is_null() {
            return os_error("[Errno 2] Servname not supported for ai_socktype");
        }
        // SAFETY: a non-null answer points at a static `servent`.
        let name = unsafe { (*entry).s_name };
        if name.is_null() {
            return os_error("[Errno 2] Servname not supported for ai_socktype");
        }
        // SAFETY: `s_name` is a NUL-terminated C string.
        let name = unsafe { std::ffi::CStr::from_ptr(name) };
        value::str_alloc(name.to_string_lossy().into_owned())
    }
    #[cfg(not(unix))]
    {
        let _ = protocol;
        os_error("[Errno 2] Servname not supported for ai_socktype")
    }
}

/// `socket.sethostname(name)`: the real `sethostname(2)`.
fn sethostname(name: &[u8]) -> i64 {
    #[cfg(unix)]
    {
        heap::blocking_enter();
        // SAFETY: `name` is a valid byte slice of the given length and is not
        // retained by the kernel after the call.
        let result = unsafe {
            libc::sethostname(
                name.as_ptr() as *const libc::c_char,
                name.len() as libc::size_t,
            )
        };
        heap::blocking_leave();
        if result == 0 {
            return NONE;
        }
        io_error(io::Error::last_os_error())
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        os_error("[Errno 95] Operation not supported")
    }
}

/// Module-level function dispatch shared by `socket` and `_socket`.
pub(crate) fn call(module: &str, function: &str, args: &[i64]) -> i64 {
    match function {
        "socket" => construct(args),
        "getdefaulttimeout" => getdefaulttimeout(),
        // `has_dualstack_ipv6()`: whether an `AF_INET6` stream socket is
        // dual-stack by default (IPv6 sockets accept IPv4 mappings).
        "has_dualstack_ipv6" => value::bool_value(has_dualstack_ipv6()),
        "setdefaulttimeout" => setdefaulttimeout(args),
        "create_connection" => create_connection(args),
        "create_server" => create_server(args),
        "fromfd" => fromfd(args),
        #[cfg(unix)]
        "CMSG_SPACE" => cmsg_size(args, true),
        #[cfg(unix)]
        "CMSG_LEN" => cmsg_size(args, false),
        "gethostname" => value::str_alloc(gethostname()),
        "socketpair" => socketpair(args),
        "getaddrinfo" => getaddrinfo(args),
        "getnameinfo" => getnameinfo_call(args),
        "gethostbyname" => match value::as_str(args[0]) {
            Some(host) => gethostbyname(host),
            None => type_error("gethostbyname() argument must be str"),
        },
        // `getfqdn` is pure Python upstream and its first statement is
        // `name.strip()`, so a non-str argument fails with `AttributeError`
        // rather than a `TypeError`.
        "getfqdn" => match args.first() {
            None => value::str_alloc(getfqdn("")),
            Some(&v) => match value::as_str(v) {
                Some(name) => value::str_alloc(getfqdn(name)),
                None => exc::raise_with_message(
                    ATTRIBUTE_ERROR,
                    &format!("'{}' object has no attribute 'strip'", value::type_name(v)),
                ),
            },
        },
        "inet_pton" => inet_pton(args),
        "inet_ntop" => inet_ntop(args),
        "inet_aton" => match address_text(args.first().copied().unwrap_or(NONE), "inet_aton") {
            Ok(text) => inet_aton(&text),
            Err(err) => err,
        },
        "inet_ntoa" => match args.first() {
            Some(&packed) => inet_ntoa(packed),
            None => type_error("inet_ntoa() missing required argument 'packed_ip'"),
        },
        "htons" | "htonl" | "ntohs" | "ntohl" => byte_order_conversion(args, function),
        "gethostbyname_ex" => {
            match address_text(args.first().copied().unwrap_or(NONE), "gethostbyname_ex") {
                Ok(host) => gethostbyname_ex(&host),
                Err(err) => err,
            }
        }
        "gethostbyaddr" => {
            match address_text(args.first().copied().unwrap_or(NONE), "gethostbyaddr") {
                Ok(host) => gethostbyaddr(&host),
                Err(err) => err,
            }
        }
        "getservbyname" => {
            let Some(service) = args.first().and_then(|&v| value::as_str(v)) else {
                return type_error(&format!(
                    "getservbyname() argument 1 must be str, not {}",
                    value::type_name(args.first().copied().unwrap_or(NONE))
                ));
            };
            let service = service.to_string();
            getservbyname(&service, args.get(1))
        }
        "getservbyport" => {
            let Some(port) = args.first().and_then(|&v| value::as_integer(v)) else {
                return type_error(&format!(
                    "getservbyport() argument 1 must be int, not {}",
                    value::type_name(args.first().copied().unwrap_or(NONE))
                ));
            };
            getservbyport(port, args.get(1))
        }
        "sethostname" => {
            let name = match args.first() {
                Some(&item) => {
                    if let Some(text) = value::as_str(item) {
                        text.as_bytes().to_vec()
                    } else if let Some(bytes) = value::as_bytes(item) {
                        bytes.to_vec()
                    } else {
                        return type_error(&format!(
                            "sethostname() argument 1 must be str or bytes, not {}",
                            value::type_name(item)
                        ));
                    }
                }
                None => return type_error("sethostname() missing required argument 'name'"),
            };
            sethostname(&name)
        }
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '{module}' has no attribute '{function}'"),
        ),
    }
}

/// Keyword-aware module calls: `socket.socket(family=..., type=..., proto=...)`
/// and `socket.create_connection(address=..., timeout=...)`.
pub(crate) fn call_kw(
    module: &str,
    function: &str,
    args: &[i64],
    keywords: Vec<(String, i64)>,
) -> i64 {
    // `create_server`'s options are keyword-only. They are bound here instead
    // of into positional slots, so a second positional argument (which CPython
    // rejects) cannot be mistaken for `family`.
    if function == "create_server" {
        if args.len() > 1 {
            return type_error(&format!(
                "create_server() takes 1 positional argument but {} were given",
                args.len()
            ));
        }
        let Some(&address) = args.first() else {
            return type_error("create_server() missing 1 required positional argument: 'address'");
        };
        let mut options = ServerOptions::DEFAULT;
        for (name, item) in keywords {
            match name.as_str() {
                "family" => match int_argument(item, "family") {
                    Ok(family) => options.family = family,
                    Err(err) => return err,
                },
                "backlog" => {
                    options.backlog = if item == NONE {
                        None
                    } else {
                        match value::as_integer(item) {
                            Some(backlog) => Some(backlog),
                            None => {
                                return type_error(&format!(
                                    "'{}' object cannot be interpreted as an integer",
                                    value::type_name(item)
                                ))
                            }
                        }
                    }
                }
                "reuse_port" => options.reuse_port = value::truthy(item),
                "dualstack_ipv6" => options.dualstack_ipv6 = value::truthy(item),
                _ => {
                    return type_error(&format!(
                        "{module}.{function}() got an unexpected keyword argument '{name}'"
                    ))
                }
            }
        }
        return create_server_impl(address, options);
    }
    let mut bound = args.to_vec();
    for (name, item) in keywords {
        let index = match (function, name.as_str()) {
            ("socket", "family") => 0,
            ("socket", "type") => 1,
            ("socket", "proto") => 2,
            ("create_connection", "address") => 0,
            ("create_connection", "timeout") => 1,
            ("getfqdn", "name") => 0,
            ("getnameinfo", "sockaddr") => 0,
            ("getnameinfo", "flags") => 1,
            ("fromfd", "fd") => 0,
            ("fromfd", "family") => 1,
            ("fromfd", "type") => 2,
            ("fromfd", "proto") => 3,
            _ => {
                return type_error(&format!(
                    "{module}.{function}() got an unexpected keyword argument '{name}'"
                ))
            }
        };
        while bound.len() <= index {
            bound.push(NONE);
        }
        if bound[index] != NONE {
            return type_error(&format!(
                "{module}.{function}() got multiple values for argument '{name}'"
            ));
        }
        bound[index] = item;
    }
    call(module, function, &bound)
}

/// `socket._GLOBAL_DEFAULT_TIMEOUT`: the cached sentinel `CPython` uses when a
/// wrapper's timeout argument was not supplied.
///
/// The value is a plain `object()` instance stored in the globals registry, so
/// every module read returns the same identity. It is never interpreted as a
/// duration: [`timeout_argument`] maps it to `None`.
fn global_default_timeout() -> i64 {
    const KEY: &str = "socket._GLOBAL_DEFAULT_TIMEOUT";
    if let Some(value) = globals::registry_get(KEY) {
        return value;
    }
    let sentinel = value::instance_new(value::object_class());
    let roots = heap::root_values(&[sentinel]);
    globals::registry_set(KEY, sentinel);
    heap::release_roots(roots);
    sentinel
}

/// Module-level constants shared by `socket` and `_socket`.
pub(crate) fn constant(module: &str, name: &str) -> i64 {
    match name {
        "_GLOBAL_DEFAULT_TIMEOUT" => global_default_timeout(),
        // `socket.has_ipv6`: platform IPv6 capability, the same flag the
        // stdlib tests guard their IPv6 cases with.
        "has_ipv6" => value::bool_value(has_ipv6()),
        // `socket.AddressFamily`/`socket.SocketKind`: identity-stable IntEnum
        // stand-ins whose members carry the AF_*/SOCK_* integer values.
        "AddressFamily" | "SocketKind" => socket_enum_class(name),
        "AF_UNSPEC" => encode_int(AF_UNSPEC),
        "AF_UNIX" => encode_int(AF_UNIX),
        "AF_INET" => encode_int(AF_INET),
        "AF_INET6" => encode_int(AF_INET6),
        "SOCK_STREAM" => encode_int(SOCK_STREAM),
        "SOCK_DGRAM" => encode_int(SOCK_DGRAM),
        "SOCK_NONBLOCK" => encode_int(0o4000),
        "SOCK_CLOEXEC" => encode_int(0o2000000),
        "SOL_SOCKET" => encode_int(SOL_SOCKET),
        "SO_REUSEADDR" => encode_int(2),
        "SO_REUSEPORT" => encode_int(15),
        "SO_ERROR" => encode_int(4),
        // Ancillary-data message types for `sendmsg`/`recvmsg`, which the
        // stdlib's `multiprocessing.reduction` uses to pass file descriptors
        // over an `AF_UNIX` socket.
        #[cfg(unix)]
        "SCM_RIGHTS" => encode_int(libc::SCM_RIGHTS as i64),
        // Linux's credential-passing type; other Unix platforms either lack
        // it or expose credentials under a different constant.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "SCM_CREDENTIALS" => encode_int(libc::SCM_CREDENTIALS as i64),
        "IPPROTO_IP" => encode_int(IPPROTO_IP),
        "IPPROTO_TCP" => encode_int(IPPROTO_TCP),
        "IPPROTO_UDP" => encode_int(IPPROTO_UDP),
        "IPPROTO_IPV6" => encode_int(IPPROTO_IPV6),
        "IPV6_V6ONLY" => encode_int(IPV6_V6ONLY),
        // TCP-level options. `TCP_NODELAY` is what `socketserver` and
        // `http.client` set so a small write is not held back by Nagle; the
        // remaining entries are the Linux/Android knobs long-lived clients
        // tune. Every value comes from libc, so it follows the target ABI
        // instead of being restated here.
        #[cfg(unix)]
        "TCP_NODELAY" => encode_int(libc::TCP_NODELAY as i64),
        // Winsock's `TCP_NODELAY` is the same bit.
        #[cfg(not(unix))]
        "TCP_NODELAY" => encode_int(1),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_MAXSEG" => encode_int(libc::TCP_MAXSEG as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_CORK" => encode_int(libc::TCP_CORK as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_KEEPIDLE" => encode_int(libc::TCP_KEEPIDLE as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_KEEPINTVL" => encode_int(libc::TCP_KEEPINTVL as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_KEEPCNT" => encode_int(libc::TCP_KEEPCNT as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_SYNCNT" => encode_int(libc::TCP_SYNCNT as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_LINGER2" => encode_int(libc::TCP_LINGER2 as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_DEFER_ACCEPT" => encode_int(libc::TCP_DEFER_ACCEPT as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_WINDOW_CLAMP" => encode_int(libc::TCP_WINDOW_CLAMP as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_INFO" => encode_int(libc::TCP_INFO as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_QUICKACK" => encode_int(libc::TCP_QUICKACK as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_CONGESTION" => encode_int(libc::TCP_CONGESTION as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_USER_TIMEOUT" => encode_int(libc::TCP_USER_TIMEOUT as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_FASTOPEN" => encode_int(libc::TCP_FASTOPEN as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_FASTOPEN_CONNECT" => encode_int(libc::TCP_FASTOPEN_CONNECT as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_ULP" => encode_int(libc::TCP_ULP as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_NOTSENT_LOWAT" => encode_int(libc::TCP_NOTSENT_LOWAT as i64),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "TCP_INQ" => encode_int(libc::TCP_INQ as i64),
        "SHUT_RD" => encode_int(SHUT_RD),
        "SHUT_WR" => encode_int(SHUT_WR),
        "SHUT_RDWR" => encode_int(SHUT_RDWR),
        "MSG_OOB" => encode_int(1),
        "MSG_PEEK" => encode_int(2),
        "MSG_DONTWAIT" => encode_int(64),
        "MSG_WAITALL" => encode_int(256),
        "MSG_NOSIGNAL" => encode_int(16384),
        "MSG_CTRUNC" => encode_int(8),
        "MSG_EOR" => encode_int(128),
        "MSG_MORE" => encode_int(32768),
        "MSG_TRUNC" => encode_int(32),
        // Additional address families the Linux socket ABI exposes. Values
        // match the host CPython build so `hasattr` probes agree.
        "AF_ALG" => encode_int(38),
        "AF_CAN" => encode_int(29),
        "AF_RDS" => encode_int(21),
        "AF_TIPC" => encode_int(30),
        "AF_VSOCK" => encode_int(40),
        "SOCK_RAW" => encode_int(3),
        "SOCK_RDM" => encode_int(4),
        "SOCK_SEQPACKET" => encode_int(5),
        "SOL_TCP" => encode_int(6),
        "SO_OOBINLINE" => encode_int(10),
        "SO_RCVBUF" => encode_int(8),
        "SO_SNDBUF" => encode_int(7),
        "SO_LINGER" => encode_int(13),
        "SO_ACCEPTCONN" => encode_int(30),
        "SO_BROADCAST" => encode_int(6),
        "SO_DONTROUTE" => encode_int(5),
        "SO_KEEPALIVE" => encode_int(9),
        "SO_TYPE" => encode_int(3),
        // VM sockets (AF_VSOCK) ioctls and address sentinels.
        "IOCTL_VM_SOCKETS_GET_LOCAL_CID" => encode_int(1977),
        "SO_VM_SOCKETS_BUFFER_SIZE" => encode_int(0),
        "SO_VM_SOCKETS_BUFFER_MIN_SIZE" => encode_int(1),
        "SO_VM_SOCKETS_BUFFER_MAX_SIZE" => encode_int(2),
        "VMADDR_CID_ANY" => encode_int(0xFFFF_FFFF),
        "VMADDR_CID_HOST" => encode_int(2),
        "VMADDR_CID_LOCAL" => encode_int(1),
        "VMADDR_PORT_ANY" => encode_int(0xFFFF_FFFF),
        "VM_SOCKETS_INVALID_VERSION" => encode_int(0xFFFF_FFFF),
        // `getaddrinfo`/`getnameinfo` option bits.
        "AI_PASSIVE" => encode_int(1),
        "AI_NUMERICHOST" => encode_int(4),
        "AI_NUMERICSERV" => encode_int(1024),
        "NI_NUMERICHOST" => encode_int(1),
        "NI_NUMERICSERV" => encode_int(2),
        "NI_NOFQDN" => encode_int(4),
        "NI_NAMEREQD" => encode_int(8),
        "NI_DGRAM" => encode_int(16),
        "IPPROTO_SCTP" => encode_int(132),
        "IPPROTO_UDPLITE" => encode_int(136),
        // IPv6-level options.
        "IPV6_HOPLIMIT" => encode_int(52),
        "IPV6_RECVHOPLIMIT" => encode_int(51),
        "IPV6_TCLASS" => encode_int(67),
        "IPV6_RECVTCLASS" => encode_int(66),
        "IPV6_MULTICAST_HOPS" => encode_int(18),
        "IPV6_MULTICAST_LOOP" => encode_int(19),
        "IPV6_MULTICAST_IF" => encode_int(17),
        "IPV6_UNICAST_HOPS" => encode_int(16),
        "IPV6_JOIN_GROUP" => encode_int(20),
        "IPV6_LEAVE_GROUP" => encode_int(21),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '{module}' has no attribute '{name}'"),
        ),
    }
}

/// Class values exported by `socket` and `_socket`.
///
/// `socket`/`SocketType` resolve to the cached class `type()` reports for a
/// socket object, so identity, `isinstance` and construction through the
/// class all work.
///
/// The exception attributes follow CPython 3.14 exactly: `error` *is*
/// `OSError` (an alias, not a subclass), `timeout` *is* `TimeoutError`, and
/// `gaierror`/`herror` are distinct `OSError` subclasses so `repr`, `raise`
/// and `except socket.gaierror:` keep their identity. They inherit
/// `OSError`'s constructor, so `gaierror(errno, strerror)` reports the errno
/// members like CPython's resolver classes.
pub(crate) fn class_value(module: &str, name: &str) -> Option<i64> {
    if module == "ssl" {
        // The module's classes are reachable as attributes so their
        // classmethods/attributes resolve (`ssl.SSLContext.load_cert_chain`);
        // calling the class still routes through [`ssl_context`].
        return match name {
            "SSLContext" => Some(ssl_context_class()),
            "SSLSocket" => Some(ssl_socket_class()),
            _ => None,
        };
    }
    if !matches!(module, "socket" | "_socket") {
        return None;
    }
    match name {
        "socket" | "SocketType" => Some(socket_type_class()),
        "error" => Some(exc::exception_class(OS_ERROR)),
        "timeout" => Some(exc::exception_class(TIMEOUT_ERROR)),
        "gaierror" => Some(socket_error_class("gaierror")),
        "herror" => Some(socket_error_class("herror")),
        _ => None,
    }
}

/// Whether `name` is a method served by [`method`].
///
/// A socket value is a native object, not a `KIND_INSTANCE`, so its method
/// surface is synthesized on attribute access to keep the dispatch in
/// [`method`] the single implementation. Every name here must have an arm
/// there; the reverse is enforced by the tests below.
pub(crate) fn method_name(name: &str) -> bool {
    matches!(
        name,
        "bind"
            | "listen"
            | "accept"
            | "connect"
            | "connect_ex"
            | "send"
            | "sendall"
            | "sendfile"
            | "sendto"
            | "recv"
            | "recvfrom"
            | "close"
            | "shutdown"
            | "settimeout"
            | "gettimeout"
            | "setblocking"
            | "getblocking"
            | "setsockopt"
            | "getsockopt"
            | "getsockname"
            | "getpeername"
            | "fileno"
            | "detach"
            | "makefile"
            | "dup"
            | "do_handshake"
            | "unwrap"
            | "getpeercert"
            | "version"
            | "cipher"
            | "selected_alpn_protocol"
            | "__enter__"
            | "__exit__"
    )
}

/// Method dispatch for a `socket` object.
pub(crate) fn method(obj: i64, name: &str, args: &[i64]) -> i64 {
    let Some(state) = value::as_socket(obj) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'socket' object has no attribute '{name}'"),
        );
    };
    match name {
        "bind" => {
            if let Some(err) = arity(name, args, 1, 1) {
                return err;
            }
            bind(state, args[0])
        }
        "listen" => {
            if let Some(err) = arity(name, args, 0, 1) {
                return err;
            }
            if let Some(&backlog) = args.first() {
                if value::as_integer(backlog).is_none() {
                    return type_error("backlog must be an integer");
                }
            }
            let inner = state.lock();
            if inner.closed {
                return descriptor_error();
            }
            match &inner.kind {
                SocketKind::Listener(_) | SocketKind::TlsListener(..) => NONE,
                SocketKind::Datagram(_) => os_error("[Errno 95] Operation not supported"),
                _ => invalid_argument_error(),
            }
        }
        "accept" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            accept(state)
        }
        "connect" => {
            if let Some(err) = arity(name, args, 1, 1) {
                return err;
            }
            let unix = {
                let inner = state.lock();
                inner.family == AF_UNIX
            };
            if unix {
                connect_unix(state, args[0])
            } else {
                let address = match address_argument(args[0]) {
                    Ok(address) => address,
                    Err(err) => return err,
                };
                connect(state, address)
            }
        }
        "connect_ex" => {
            if let Some(err) = arity(name, args, 1, 1) {
                return err;
            }
            let unix = {
                let inner = state.lock();
                inner.family == AF_UNIX
            };
            if unix {
                connect_ex_unix(state, args[0])
            } else {
                let address = match address_argument(args[0]) {
                    Ok(address) => address,
                    Err(_) => return encode_int(libc_einval()),
                };
                connect_ex(state, address)
            }
        }
        "send" => {
            if let Some(err) = arity(name, args, 1, 2) {
                return err;
            }
            send(state, args)
        }
        "sendall" => {
            if let Some(err) = arity(name, args, 1, 2) {
                return err;
            }
            send_all(state, args)
        }
        // `socket.sendfile(file, offset=0, count=None)`: CPython's fallback
        // path. The file object is read through its Python `read` method and
        // the bytes are sent in chunks, which keeps TLS/datagram sockets and
        // user file-likes working.
        "sendfile" => {
            if let Some(err) = arity(name, args, 1, 3) {
                return err;
            }
            sendfile(state, args)
        }
        "sendto" => {
            if let Some(err) = arity(name, args, 2, 3) {
                return err;
            }
            send_to(state, args)
        }
        "recv" => {
            if let Some(err) = arity(name, args, 1, 2) {
                return err;
            }
            recv(state, args)
        }
        "recvfrom" => {
            if let Some(err) = arity(name, args, 1, 2) {
                return err;
            }
            recv_from(state, args)
        }
        "close" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            let mut inner = state.lock();
            inner.closed = true;
            inner.kind = SocketKind::Unbound;
            // Close the eagerly opened descriptor immediately instead of
            // leaving it for the object's Drop.
            inner.raw = no_raw_socket();
            NONE
        }
        "shutdown" => {
            if let Some(err) = arity(name, args, 1, 1) {
                return err;
            }
            shutdown(state, args[0])
        }
        "settimeout" => {
            if let Some(err) = arity(name, args, 1, 1) {
                return err;
            }
            let timeout = match timeout_argument(args[0]) {
                Ok(timeout) => timeout,
                Err(err) => return err,
            };
            state.lock().timeout = timeout;
            NONE
        }
        "gettimeout" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            let timeout = state.lock().timeout;
            match timeout {
                Some(limit) => value::float_new(limit.as_secs_f64()),
                None => NONE,
            }
        }
        "setblocking" => {
            if let Some(err) = arity(name, args, 1, 1) {
                return err;
            }
            let blocking = value::truthy(args[0]);
            state.lock().timeout = if blocking { None } else { Some(Duration::ZERO) };
            NONE
        }
        "getblocking" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            let nonblocking = state.lock().nonblocking();
            value::bool_value(!nonblocking)
        }
        "setsockopt" => {
            if let Some(err) = arity(name, args, 3, 3) {
                return err;
            }
            let level = match int_argument(args[0], "level") {
                Ok(level) => level as i32,
                Err(err) => return err,
            };
            let option = match int_argument(args[1], "optname") {
                Ok(option) => option as i32,
                Err(err) => return err,
            };
            let stored = if let Some(integer) = value::as_integer(args[2]) {
                integer
            } else if value::as_bytes(args[2]).is_some() {
                1
            } else {
                return type_error(&format!(
                    "a bytes-like object or integer is required, not {}",
                    value::type_name(args[2])
                ));
            };
            let mut inner = state.lock();
            if inner.closed {
                drop(inner);
                return descriptor_error();
            }
            // Apply socket-level options to the live descriptor immediately
            // where one exists (SO_REUSEADDR must reach the kernel before a
            // later bind, so binding code re-applies every stored option).
            if let Some(fd) = inner.fd() {
                if let Err(error) = apply_option(fd, level, option, stored) {
                    drop(inner);
                    return io_error(error);
                }
            }
            let existing = inner
                .options
                .iter()
                .position(|((stored_level, stored_option), _)| {
                    *stored_level == level && *stored_option == option
                });
            match existing {
                Some(index) => inner.options[index].1 = stored,
                None => inner.options.push(((level, option), stored)),
            }
            NONE
        }
        "getsockopt" => {
            if let Some(err) = arity(name, args, 2, 2) {
                return err;
            }
            let level = match int_argument(args[0], "level") {
                Ok(level) => level as i32,
                Err(err) => return err,
            };
            let option = match int_argument(args[1], "optname") {
                Ok(option) => option as i32,
                Err(err) => return err,
            };
            let value = {
                let mut inner = state.lock();
                if level == SOL_SOCKET as i32
                    && is_so_error_option(option)
                    && matches!(&inner.kind, SocketKind::Connecting(_))
                {
                    let family = inner.family;
                    let (error, connected) = {
                        match &inner.kind {
                            SocketKind::Connecting(stream) => {
                                let error = match stream.take_error() {
                                    Ok(error) => error,
                                    Err(error) => Some(error),
                                };
                                if error.is_some() {
                                    (error, false)
                                } else {
                                    (None, stream_peer_connected(stream, family))
                                }
                            }
                            _ => unreachable!(),
                        }
                    };
                    if let Some(error) = error {
                        errno_of(&error)
                    } else if connected {
                        let previous =
                            std::mem::replace(&mut inner.kind, SocketKind::Unbound);
                        if let SocketKind::Connecting(stream) = previous {
                            inner.kind = SocketKind::Stream(stream);
                        }
                        0
                    } else {
                        0
                    }
                } else {
                    inner
                        .options
                        .iter()
                        .find(|((stored_level, stored_option), _)| {
                            *stored_level == level && *stored_option == option
                        })
                        .map(|(_, value)| *value)
                        .unwrap_or(0)
                }
            };
            encode_int(value)
        }
        "getsockname" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            getsockname(state)
        }
        "getpeername" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            getpeername(state)
        }
        "fileno" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            let fd = {
                let inner = state.lock();
                if inner.closed {
                    None
                } else {
                    inner.fd()
                }
            };
            match fd {
                Some(fd) => encode_int(fd as i64),
                // A closed socket keeps CPython's `-1` sentinel; other
                // operations raise `OSError(EBADF)` instead.
                None => encode_int(-1),
            }
        }
        "detach" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            detach(state)
        }
        "makefile" => {
            if let Some(err) = arity(name, args, 0, 5) {
                return err;
            }
            makefile(obj, args)
        }
        "dup" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            duplicate(state)
        }
        // Drives a deferred handshake (`wrap_socket(...,
        // do_handshake_on_connect=False)`). The asyncore TLS helper calls it
        // from its non-blocking readiness loop until rustls stops handshaking.
        "do_handshake" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            let (mut tls, timeout) = {
                let mut inner = state.lock();
                if inner.closed {
                    return descriptor_error();
                }
                let timeout = inner.timeout;
                match std::mem::replace(&mut inner.kind, SocketKind::Busy) {
                    SocketKind::Tls(Some(tls)) => (tls, timeout),
                    other => {
                        inner.kind = other;
                        return ssl_error("do_handshake() requires a TLS socket");
                    }
                }
            };
            let result = parked(timeout, || tls.handshake());
            let mut inner = state.lock();
            if !inner.closed {
                inner.kind = SocketKind::Tls(Some(tls));
            }
            match result {
                Ok(()) => NONE,
                Err(error) => map_net_error(error, timeout),
            }
        }
        "unwrap" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            unwrap_tls(obj, state)
        }
        "getpeercert" => {
            if let Some(err) = arity(name, args, 0, 1) {
                return err;
            }
            let binary = args.first().copied().map(value::truthy).unwrap_or(false);
            tls_peer_cert(state, binary)
        }
        "version" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            tls_version(state)
        }
        "cipher" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            tls_cipher(state)
        }
        "selected_alpn_protocol" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            tls_selected_alpn(state)
        }
        "__enter__" => {
            if let Some(err) = arity(name, args, 0, 0) {
                return err;
            }
            if state.lock().closed {
                return descriptor_error();
            }
            obj
        }
        "__exit__" => {
            if let Some(err) = arity(name, args, 0, 3) {
                return err;
            }
            let mut inner = state.lock();
            inner.closed = true;
            inner.kind = SocketKind::Unbound;
            inner.raw = no_raw_socket();
            NONE
        }
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'socket' object has no attribute '{name}'"),
        ),
    }
}

/// Attribute read on a native socket instance.
///
/// Socket objects are native values, so [`crate::core::methods::getattr`] has
/// no class dictionary to consult. This exposes the data attributes CPython's
/// `socket` carries (`family`, `type`, `proto`, `timeout`, `_closed`) and
/// returns a bound native method for every callable the socket dispatcher
/// implements, so `sock.close`, `addCleanup(sock.fileno)` and similar
/// attribute reads work.
pub(crate) fn attribute(obj: i64, name: &str) -> Option<i64> {
    const METHODS: &[&str] = &[
        "bind",
        "listen",
        "accept",
        "connect",
        "connect_ex",
        "send",
        "sendall",
        "sendfile",
        "sendto",
        "recv",
        "recvfrom",
        "close",
        "shutdown",
        "settimeout",
        "gettimeout",
        "setblocking",
        "getblocking",
        "setsockopt",
        "getsockopt",
        "getsockname",
        "getpeername",
        "fileno",
        "detach",
        "makefile",
        "dup",
        "do_handshake",
        "unwrap",
        "getpeercert",
        "version",
        "cipher",
        "selected_alpn_protocol",
        "__enter__",
        "__exit__",
    ];
    let state = value::as_socket(obj)?;
    match name {
        "family" => {
            let inner = state.lock();
            Some(encode_int(inner.family))
        }
        "type" => {
            let inner = state.lock();
            Some(encode_int(inner.sock_type))
        }
        "proto" => Some(encode_int(0)),
        "timeout" => {
            let inner = state.lock();
            Some(match inner.timeout {
                Some(limit) => value::float_new(limit.as_secs_f64()),
                None => NONE,
            })
        }
        "_closed" => {
            let inner = state.lock();
            Some(value::bool_value(inner.closed))
        }
        _ if METHODS.contains(&name) => Some(value::bound_method_new(obj, name.to_string())),
        _ => None,
    }
}

// -------------------------------------------------------------------------
// `socket.socket` as a class
// -------------------------------------------------------------------------
//
// A socket object is a native value, so `type(sock)` is the cached native
// class rather than a class statement. CPython resolves the special methods on
// the type — `unittest._enter_context` reads `type(cm).__enter__` and calls it
// with the receiver explicitly — so the cached class carries the
// context-manager pair as ordinary (unbound) functions.

/// Registry key recording which class value already carries the protocol, so
/// a class that was re-created after a collection is enriched again.
const SOCKET_PROTOCOL_KEY: &str = "socket.class.protocol";

fn socket_self_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "self".to_string(),
        kind: hydro_ir::ParamKind::Positional,
        default: None,
    }
}

fn socket_optional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: hydro_ir::ParamKind::Positional,
        default: Some(NONE),
    }
}

/// A method value of the cached `socket` class.
///
/// The body is an ordinary wrapper with full parameter metadata, so a call
/// binds and pads the declared slots and then runs `entry` with exactly
/// `params.len()` values, the receiver first.
fn socket_type_method(
    name: &str,
    params: Vec<value::ParamMeta>,
    entry: extern "C" fn(*const i64) -> i64,
) -> i64 {
    let function = value::function_new_with_flags(0, usize::MAX, name.to_string(), 0);
    value::function_set_signature(function, params);
    value::function_set_full_entry(function, entry as *const () as usize);
    function
}

extern "C" fn socket_enter_method(argv: *const i64) -> i64 {
    // SAFETY: `socket_type_method` declares one slot: `self`.
    let receiver = unsafe { *argv };
    method(receiver, "__enter__", &[])
}

extern "C" fn socket_exit_method(argv: *const i64) -> i64 {
    // SAFETY: the declared slots are `self, exc_type, exc_value, traceback`.
    let receiver = unsafe { *argv };
    let args = unsafe { std::slice::from_raw_parts(argv.add(1), 3) };
    method(receiver, "__exit__", args)
}

/// The cached `socket` class, with the context-manager protocol installed.
///
/// Idempotent; see [`SOCKET_PROTOCOL_KEY`].
fn socket_type_class() -> i64 {
    let class = value::socket_class();
    if class == NONE || globals::registry_get(SOCKET_PROTOCOL_KEY) == Some(class) {
        return class;
    }
    let roots = heap::root_values(&[class]);
    let enter = socket_type_method(
        "__enter__",
        vec![socket_self_parameter()],
        socket_enter_method,
    );
    let enter_roots = heap::root_values(&[enter]);
    let _ = value::class_set_attr(class, "__enter__".to_string(), enter);
    heap::release_roots(enter_roots);
    let exit = socket_type_method(
        "__exit__",
        vec![
            socket_self_parameter(),
            socket_optional_parameter("exc_type"),
            socket_optional_parameter("exc_value"),
            socket_optional_parameter("traceback"),
        ],
        socket_exit_method,
    );
    let exit_roots = heap::root_values(&[exit]);
    let _ = value::class_set_attr(class, "__exit__".to_string(), exit);
    heap::release_roots(exit_roots);
    globals::registry_set(SOCKET_PROTOCOL_KEY, class);
    heap::release_roots(roots);
    class
}

/// Allocates a socket value, ensuring its type carries the protocol first:
/// `type(sock).__enter__` must resolve before the socket is used.
fn allocate_socket(state: SocketState) -> i64 {
    socket_type_class();
    value::socket_new(state)
}

// -------------------------------------------------------------------------
// `socket.makefile()`: buffered binary and text streams
// -------------------------------------------------------------------------
//
// CPython's `socket.socket.makefile` layers `io.BufferedReader`/
// `BufferedWriter`/`TextIOWrapper` over a `SocketIO` raw object. The runtime
// has no composable raw-object protocol, so `SocketIO` itself carries the
// buffering and (for text mode) the codec state. Reads and writes go through
// the socket object's `recv`/`sendall`, which keeps timeouts, non-blocking
// semantics and the native TLS session exactly as the socket surface defines
// them. Closing the stream never closes the socket, matching CPython's
// `_io_refs` accounting.

/// `io.DEFAULT_BUFFER_SIZE`.
const SOCKETIO_DEFAULT_BUFFER: i64 = 8192;

fn sock_text(text: &str) -> i64 {
    value::str_alloc(text.to_string())
}

fn sio_attr(instance: i64, name: &str) -> i64 {
    value::instance_attr(instance, name).unwrap_or(NONE)
}

fn sio_set(instance: i64, name: &str, item: i64) {
    let root = heap::root_values(std::slice::from_ref(&item));
    value::instance_setattr(instance, name.to_string(), item);
    heap::release_roots(root);
}

fn sio_flag(instance: i64, name: &str) -> bool {
    value::truthy(sio_attr(instance, name))
}

fn sio_int(instance: i64, name: &str, default: i64) -> i64 {
    value::as_integer(sio_attr(instance, name)).unwrap_or(default)
}

fn sio_buffer(instance: i64, name: &str) -> Vec<u8> {
    value::as_bytes(sio_attr(instance, name))
        .map(|bytes| bytes.to_vec())
        .unwrap_or_default()
}

fn sio_store_buffer(instance: i64, name: &str, data: &[u8]) {
    sio_set(instance, name, value::bytes_new(data.to_vec()));
}

fn sio_closed(instance: i64) -> bool {
    sio_flag(instance, "_closed")
}

/// Raises CPython's closed-file error; `Some(err)` means the raised value.
fn sio_require_open(instance: i64) -> Option<i64> {
    if sio_closed(instance) {
        return Some(value_error("I/O operation on closed file"));
    }
    None
}

/// `SocketIO.read` at the socket: one `recv` of at most `amount` bytes.
fn sio_recv(instance: i64, amount: usize) -> Result<Vec<u8>, i64> {
    let sock = sio_attr(instance, "_sock");
    if sock == NONE {
        return Err(descriptor_error());
    }
    let argument = encode_int(amount as i64);
    let root = heap::root_values(&[sock, argument]);
    let result = crate::methods::call(sock, b"recv".as_ptr(), 4, 1, &argument as *const i64);
    heap::release_roots(root);
    if exc::pending() {
        return Err(NONE);
    }
    Ok(value::as_bytes(result)
        .map(|bytes| bytes.to_vec())
        .unwrap_or_default())
}

/// `sendall` of one fully encoded write.
fn sio_send_raw(instance: i64, data: &[u8]) -> i64 {
    let sock = sio_attr(instance, "_sock");
    if sock == NONE {
        return descriptor_error();
    }
    let payload = value::bytes_new(data.to_vec());
    let root = heap::root_values(&[sock, payload]);
    let result = crate::methods::call(sock, b"sendall".as_ptr(), 7, 1, &payload as *const i64);
    heap::release_roots(root);
    if exc::pending() {
        return NONE;
    }
    result
}

/// Binary read with buffering: `read(n)` returns exactly `n` bytes unless the
/// stream ends first, `read()` drains to EOF.
fn sio_read_binary(instance: i64, n: i64) -> Result<Vec<u8>, i64> {
    if let Some(err) = sio_require_open(instance) {
        return Err(err);
    }
    if !sio_flag(instance, "_readable") {
        return Err(value_error("read"));
    }
    let mut data = sio_buffer(instance, "_rbuf");
    if n < 0 {
        sio_store_buffer(instance, "_rbuf", &[]);
        loop {
            let chunk = sio_recv(instance, SOCKETIO_DEFAULT_BUFFER as usize)?;
            if chunk.is_empty() {
                break;
            }
            data.extend_from_slice(&chunk);
        }
        return Ok(data);
    }
    let want = n as usize;
    while data.len() < want {
        let chunk = sio_recv(instance, (want - data.len()).max(1))?;
        if chunk.is_empty() {
            break;
        }
        data.extend_from_slice(&chunk);
    }
    let rest = if data.len() > want {
        data.split_off(want)
    } else {
        Vec::new()
    };
    sio_store_buffer(instance, "_rbuf", &rest);
    Ok(data)
}

fn sio_readline_binary(instance: i64, limit: i64) -> Result<Vec<u8>, i64> {
    if let Some(err) = sio_require_open(instance) {
        return Err(err);
    }
    if !sio_flag(instance, "_readable") {
        return Err(value_error("readline"));
    }
    let mut data = sio_buffer(instance, "_rbuf");
    loop {
        if data.contains(&b'\n') {
            break;
        }
        if limit >= 0 && data.len() as i64 >= limit {
            break;
        }
        let want = if limit < 0 {
            SOCKETIO_DEFAULT_BUFFER
        } else {
            (limit - data.len() as i64).clamp(1, SOCKETIO_DEFAULT_BUFFER)
        };
        let chunk = sio_recv(instance, want as usize)?;
        if chunk.is_empty() {
            break;
        }
        data.extend_from_slice(&chunk);
    }
    let mut end = data
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|index| index + 1)
        .unwrap_or(data.len());
    if limit >= 0 && end as i64 > limit {
        end = limit.max(0) as usize;
    }
    let rest = data.split_off(end.min(data.len()));
    sio_store_buffer(instance, "_rbuf", &rest);
    Ok(data)
}

fn sio_read1_binary(instance: i64, n: i64) -> Result<Vec<u8>, i64> {
    if let Some(err) = sio_require_open(instance) {
        return Err(err);
    }
    if !sio_flag(instance, "_readable") {
        return Err(value_error("read1"));
    }
    let mut data = sio_buffer(instance, "_rbuf");
    if !data.is_empty() {
        let take = if n < 0 {
            data.len()
        } else {
            (n as usize).min(data.len())
        };
        let rest = data.split_off(take);
        sio_store_buffer(instance, "_rbuf", &rest);
        return Ok(data);
    }
    let want = if n < 0 { SOCKETIO_DEFAULT_BUFFER } else { n };
    sio_recv(instance, want.max(1) as usize)
}

/// `peek(n)`: fill the read buffer and return it without consuming.
fn sio_peek(instance: i64, n: i64) -> Result<Vec<u8>, i64> {
    if let Some(err) = sio_require_open(instance) {
        return Err(err);
    }
    if !sio_flag(instance, "_readable") {
        return Err(value_error("peek"));
    }
    let mut data = sio_buffer(instance, "_rbuf");
    if data.is_empty() {
        let want = if n < 0 { SOCKETIO_DEFAULT_BUFFER } else { n };
        if want > 0 {
            let chunk = sio_recv(instance, want as usize)?;
            data.extend_from_slice(&chunk);
            sio_store_buffer(instance, "_rbuf", &data);
        }
    }
    Ok(data)
}

/// Writable length of a `bytearray` or `memoryview` buffer.
fn sio_writable_len(buffer: i64) -> Option<usize> {
    if let Some(bytes) = value::as_bytearray(buffer) {
        return Some(bytes.len());
    }
    if let Some(state) = value::as_memoryview(buffer) {
        if state.released || state.readonly {
            return None;
        }
        return Some(state.len());
    }
    None
}

/// Copies `data` into a writable buffer, returning the byte count.
fn sio_write_buffer(buffer: i64, data: &[u8]) -> usize {
    if let Some(bytes) = value::bytearray_bytes_mut(buffer) {
        let count = data.len().min(bytes.len());
        bytes[..count].copy_from_slice(&data[..count]);
        return count;
    }
    let Some(state) = value::as_memoryview(buffer) else {
        return 0;
    };
    if state.released || state.readonly {
        return 0;
    }
    let count = state.len().min(data.len());
    let offset = state.offset as isize;
    let stride = state.stride;
    let exporter = state.buffer;
    let Some(bytes) = value::bytearray_bytes_mut(exporter) else {
        return 0;
    };
    let mut written = 0;
    #[allow(clippy::needless_range_loop)]
    for index in 0..count {
        let at = offset + stride * index as isize;
        if at < 0 || at as usize >= bytes.len() {
            break;
        }
        bytes[at as usize] = data[index];
        written += 1;
    }
    written
}

/// Encodes text for this stream with its `encoding`/`errors` attributes.
fn sio_encode_text(instance: i64, text: &str) -> Result<Vec<u8>, i64> {
    let object = sock_text(text);
    let root = heap::root_values(std::slice::from_ref(&object));
    let encoding = sio_attr(instance, "_encoding");
    let errors = sio_attr(instance, "_errors");
    let mut arguments: Vec<i64> = Vec::new();
    if encoding != NONE {
        arguments.push(encoding);
    }
    if errors != NONE {
        if arguments.is_empty() {
            arguments.push(sock_text("utf-8"));
        }
        arguments.push(errors);
    }
    let arguments_root = heap::root_values(&arguments);
    let result = if arguments.is_empty() {
        crate::methods::call(object, b"encode".as_ptr(), 6, 0, std::ptr::null())
    } else {
        crate::methods::call(
            object,
            b"encode".as_ptr(),
            6,
            arguments.len(),
            arguments.as_ptr(),
        )
    };
    heap::release_roots(arguments_root);
    heap::release_roots(root);
    if exc::pending() {
        return Err(NONE);
    }
    Ok(value::as_bytes(result)
        .map(|bytes| bytes.to_vec())
        .unwrap_or_default())
}

/// Decodes bytes with this stream's `encoding`/`errors` attributes.
fn sio_decode_text(instance: i64, data: &[u8]) -> Result<String, i64> {
    let object = value::bytes_new(data.to_vec());
    let root = heap::root_values(std::slice::from_ref(&object));
    let encoding = sio_attr(instance, "_encoding");
    let errors = sio_attr(instance, "_errors");
    let mut arguments: Vec<i64> = Vec::new();
    if encoding != NONE {
        arguments.push(encoding);
    }
    if errors != NONE {
        if arguments.is_empty() {
            arguments.push(sock_text("utf-8"));
        }
        arguments.push(errors);
    }
    let arguments_root = heap::root_values(&arguments);
    let result = if arguments.is_empty() {
        crate::methods::call(object, b"decode".as_ptr(), 6, 0, std::ptr::null())
    } else {
        crate::methods::call(
            object,
            b"decode".as_ptr(),
            6,
            arguments.len(),
            arguments.as_ptr(),
        )
    };
    heap::release_roots(arguments_root);
    heap::release_roots(root);
    if exc::pending() {
        return Err(NONE);
    }
    Ok(value::as_str(result)
        .map(str::to_string)
        .unwrap_or_default())
}

/// Universal-newline translation for text reads (`newline=None` only).
fn sio_read_newlines(instance: i64, text: String) -> String {
    if sio_attr(instance, "_newline") != NONE {
        return text;
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Write-side newline translation for text streams.
fn sio_write_newlines(instance: i64, text: &str) -> String {
    match value::as_str(sio_attr(instance, "_newline")) {
        Some("\r") => text.replace('\n', "\r"),
        Some("\r\n") => text.replace('\n', "\r\n"),
        // `None` translates to `os.linesep`, which is `"\n"` on this target;
        // `""` and `"\n"` disable translation.
        _ => text.to_string(),
    }
}

fn sio_text_read(instance: i64, n: i64) -> i64 {
    let data = match sio_read_binary(instance, n) {
        Ok(data) => data,
        Err(err) => return err,
    };
    match sio_decode_text(instance, &data) {
        Ok(text) => sock_text(&sio_read_newlines(instance, text)),
        Err(err) => err,
    }
}

fn sio_text_readline(instance: i64, limit: i64) -> i64 {
    let data = match sio_readline_binary(instance, limit) {
        Ok(data) => data,
        Err(err) => return err,
    };
    match sio_decode_text(instance, &data) {
        Ok(text) => sock_text(&sio_read_newlines(instance, text)),
        Err(err) => err,
    }
}

fn sio_write_bytes(instance: i64, payload: &[u8]) -> i64 {
    if sio_int(instance, "_buffering", SOCKETIO_DEFAULT_BUFFER) == 0 {
        sio_send_raw(instance, payload)
    } else {
        let mut pending = sio_buffer(instance, "_wbuf");
        pending.extend_from_slice(payload);
        sio_store_buffer(instance, "_wbuf", &pending);
        NONE
    }
}

fn sio_flush_pending(instance: i64) -> i64 {
    let pending = sio_buffer(instance, "_wbuf");
    if pending.is_empty() {
        return NONE;
    }
    sio_store_buffer(instance, "_wbuf", &[]);
    sio_send_raw(instance, &pending)
}

fn sio_write(instance: i64, data: i64) -> i64 {
    if let Some(err) = sio_require_open(instance) {
        return err;
    }
    if !sio_flag(instance, "_writable") {
        return value_error("write");
    }
    if sio_flag(instance, "_binary") {
        let Some(bytes) = value::as_bytes(data) else {
            return type_error(&format!(
                "a bytes-like object is required, not '{}'",
                value::type_name(data)
            ));
        };
        let payload = bytes.to_vec();
        let count = encode_int(payload.len() as i64);
        let result = sio_write_bytes(instance, &payload);
        if exc::pending() {
            return NONE;
        }
        let _ = result;
        count
    } else {
        let Some(text) = value::as_str(data) else {
            return type_error(&format!(
                "write() argument must be str, not {}",
                value::type_name(data)
            ));
        };
        let translated = sio_write_newlines(instance, text);
        let payload = match sio_encode_text(instance, &translated) {
            Ok(payload) => payload,
            Err(err) => return err,
        };
        let count = encode_int(text.chars().count() as i64);
        let result = sio_write_bytes(instance, &payload);
        if exc::pending() {
            return NONE;
        }
        let _ = result;
        count
    }
}

fn sio_close(instance: i64) -> i64 {
    if sio_closed(instance) {
        return NONE;
    }
    let mut outcome = NONE;
    if sio_flag(instance, "_writable") {
        outcome = sio_flush_pending(instance);
    }
    sio_set(instance, "_closed", value::TRUE);
    sio_set(instance, "closed", value::TRUE);
    sio_store_buffer(instance, "_rbuf", &[]);
    sio_store_buffer(instance, "_wbuf", &[]);
    outcome
}

fn sio_method(
    name: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    params: Vec<value::ParamMeta>,
) -> i64 {
    let arity = params.len();
    let function = value::native_function_new("socket", name, arity);
    value::function_set_signature(function, params);
    value::function_set_full_entry(function, entry as *const () as usize);
    function
}

fn sio_param(name: &str, default: Option<i64>) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: hydro_ir::ParamKind::Positional,
        default,
    }
}

fn sio_required(name: &str) -> value::ParamMeta {
    sio_param(name, None)
}

fn sio_optional(name: &str, default: i64) -> value::ParamMeta {
    sio_param(name, Some(default))
}

/// The cached `socket.SocketIO` class: the object `makefile` returns.
fn socketio_class() -> i64 {
    if let Some(class) = globals::registry_get("socket.SocketIO") {
        return class;
    }
    let definitions: Vec<(
        &'static str,
        Vec<value::ParamMeta>,
        extern "C" fn(*const i64) -> i64,
    )> = vec![
        (
            "read",
            vec![
                sio_required("self"),
                sio_optional("size", encode_int(-1)),
            ],
            sio_read_entry,
        ),
        (
            "read1",
            vec![
                sio_required("self"),
                sio_optional("size", encode_int(-1)),
            ],
            sio_read1_entry,
        ),
        (
            "readline",
            vec![
                sio_required("self"),
                sio_optional("size", encode_int(-1)),
            ],
            sio_readline_entry,
        ),
        (
            "readlines",
            vec![
                sio_required("self"),
                sio_optional("hint", encode_int(-1)),
            ],
            sio_readlines_entry,
        ),
        (
            "readinto",
            vec![sio_required("self"), sio_required("buffer")],
            sio_readinto_entry,
        ),
        (
            "peek",
            vec![
                sio_required("self"),
                sio_optional("size", encode_int(-1)),
            ],
            sio_peek_entry,
        ),
        (
            "write",
            vec![sio_required("self"), sio_required("data")],
            sio_write_entry,
        ),
        (
            "writelines",
            vec![sio_required("self"), sio_required("lines")],
            sio_writelines_entry,
        ),
        ("flush", vec![sio_required("self")], sio_flush_entry),
        ("close", vec![sio_required("self")], sio_close_entry),
        ("fileno", vec![sio_required("self")], sio_fileno_entry),
        ("readable", vec![sio_required("self")], sio_readable_entry),
        ("writable", vec![sio_required("self")], sio_writable_entry),
        ("seekable", vec![sio_required("self")], sio_seekable_entry),
        ("isatty", vec![sio_required("self")], sio_isatty_entry),
        ("__enter__", vec![sio_required("self")], sio_enter_entry),
        (
            "__exit__",
            vec![
                sio_required("self"),
                sio_optional("exc_type", NONE),
                sio_optional("exc_value", NONE),
                sio_optional("traceback", NONE),
            ],
            sio_exit_entry,
        ),
        ("__iter__", vec![sio_required("self")], sio_enter_entry),
        ("__next__", vec![sio_required("self")], sio_next_entry),
    ];
    let mut functions = Vec::with_capacity(definitions.len());
    let mut methods = Vec::with_capacity(definitions.len());
    for (name, params, entry) in definitions {
        let function = sio_method(name, entry, params);
        functions.push(function);
        methods.push((name.to_string(), function, MethodKind::Normal));
    }
    let module = sock_text("socket");
    let root = heap::root_values(&functions);
    let extra = heap::root_values(std::slice::from_ref(&module));
    let class = value::class_new_full(
        "SocketIO".to_string(),
        NONE,
        methods,
        vec![("__module__".to_string(), module)],
    );
    if class != NONE {
        globals::registry_set("socket.SocketIO", class);
    }
    heap::release_roots(extra);
    heap::release_roots(root);
    class
}

/// `socket.makefile(mode="r", buffering=None, *, encoding=None, errors=None,
/// newline=None)`.
fn makefile(obj: i64, args: &[i64]) -> i64 {
    let mode = match args.first() {
        Some(&item) if item != NONE => match value::as_str(item) {
            Some(text) => text.to_string(),
            None => {
                return type_error(&format!(
                    "makefile() argument 1 must be str, not {}",
                    value::type_name(item)
                ))
            }
        },
        _ => "r".to_string(),
    };
    if !mode.chars().all(|ch| matches!(ch, 'r' | 'w' | 'b')) {
        return value_error(&format!("invalid mode: '{mode}'"));
    }
    let writable = mode.contains('w');
    let readable = mode.contains('r') || !writable;
    let binary = mode.contains('b');
    let buffering = match args.get(1) {
        Some(&item) if item != NONE => match value::as_integer(item) {
            Some(number) => number,
            None => {
                return type_error(&format!(
                    "an integer is required (got type {})",
                    value::type_name(item)
                ))
            }
        },
        _ => -1,
    };
    if buffering == 0 && !binary {
        return value_error("unbuffered streams must be binary");
    }
    let encoding = args.get(2).copied().unwrap_or(NONE);
    let errors = args.get(3).copied().unwrap_or(NONE);
    let newline = args.get(4).copied().unwrap_or(NONE);
    if !binary {
        if encoding != NONE && value::as_str(encoding).is_none() {
            return type_error("encoding must be str");
        }
        if errors != NONE && value::as_str(errors).is_none() {
            return type_error("errors must be str");
        }
        if newline != NONE {
            let legal = value::as_str(newline)
                .is_some_and(|text| matches!(text, "" | "\n" | "\r" | "\r\n"));
            if !legal {
                return value_error("illegal newline value");
            }
        }
    }
    let stream = value::instance_new(socketio_class());
    let root = heap::root_values(&[stream, obj, encoding, errors, newline]);
    sio_set(stream, "_sock", obj);
    sio_store_buffer(stream, "_rbuf", &[]);
    sio_store_buffer(stream, "_wbuf", &[]);
    sio_set(stream, "_binary", value::bool_value(binary));
    sio_set(stream, "_encoding", if binary { NONE } else { encoding });
    sio_set(stream, "_errors", if binary { NONE } else { errors });
    sio_set(stream, "_newline", if binary { NONE } else { newline });
    sio_set(
        stream,
        "_buffering",
        encode_int(if buffering < 0 {
            SOCKETIO_DEFAULT_BUFFER
        } else {
            buffering
        }),
    );
    sio_set(stream, "_readable", value::bool_value(readable));
    sio_set(stream, "_writable", value::bool_value(writable));
    sio_set(stream, "_closed", value::FALSE);
    sio_set(stream, "closed", value::FALSE);
    let mode_value = sock_text(&mode);
    let mode_root = heap::root_values(std::slice::from_ref(&mode_value));
    sio_set(stream, "mode", mode_value);
    heap::release_roots(mode_root);
    heap::release_roots(root);
    stream
}

extern "C" fn sio_read_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self then `size`.
    let instance = unsafe { *argv };
    let n = value::as_integer(unsafe { *argv.add(1) }).unwrap_or(-1);
    if sio_flag(instance, "_binary") {
        match sio_read_binary(instance, n) {
            Ok(data) => value::bytes_new(data),
            Err(err) => err,
        }
    } else {
        sio_text_read(instance, n)
    }
}

extern "C" fn sio_read1_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self then `size`.
    let instance = unsafe { *argv };
    let n = value::as_integer(unsafe { *argv.add(1) }).unwrap_or(-1);
    let data = match sio_read1_binary(instance, n) {
        Ok(data) => data,
        Err(err) => return err,
    };
    if sio_flag(instance, "_binary") {
        value::bytes_new(data)
    } else {
        match sio_decode_text(instance, &data) {
            Ok(text) => sock_text(&sio_read_newlines(instance, text)),
            Err(err) => err,
        }
    }
}

extern "C" fn sio_readline_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self then `size`.
    let instance = unsafe { *argv };
    let limit = value::as_integer(unsafe { *argv.add(1) }).unwrap_or(-1);
    if sio_flag(instance, "_binary") {
        match sio_readline_binary(instance, limit) {
            Ok(data) => value::bytes_new(data),
            Err(err) => err,
        }
    } else {
        sio_text_readline(instance, limit)
    }
}

extern "C" fn sio_readlines_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self then `hint`.
    let instance = unsafe { *argv };
    let hint = value::as_integer(unsafe { *argv.add(1) }).unwrap_or(-1);
    let root = heap::root_values(std::slice::from_ref(&instance));
    let binary = sio_flag(instance, "_binary");
    let mut items: Vec<i64> = Vec::new();
    let mut total = 0i64;
    loop {
        let line = if binary {
            match sio_readline_binary(instance, -1) {
                Ok(data) => value::bytes_new(data),
                Err(err) => {
                    heap::release_roots(root);
                    return err;
                }
            }
        } else {
            sio_text_readline(instance, -1)
        };
        if exc::pending() {
            heap::release_roots(root);
            return NONE;
        }
        let empty = if binary {
            value::as_bytes(line).is_some_and(|bytes| bytes.is_empty())
        } else {
            value::as_str(line).is_some_and(|text| text.is_empty())
        };
        if empty {
            break;
        }
        let length = if binary {
            value::as_bytes(line).map(|bytes| bytes.len()).unwrap_or(0)
        } else {
            value::as_str(line).map(str::len).unwrap_or(0)
        };
        total += length as i64;
        items.push(line);
        if hint > 0 && total >= hint {
            break;
        }
    }
    let list = value::list_new(items);
    heap::release_roots(root);
    list
}

extern "C" fn sio_readinto_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self then the buffer.
    let instance = unsafe { *argv };
    let buffer = unsafe { *argv.add(1) };
    if let Some(err) = sio_require_open(instance) {
        return err;
    }
    if !sio_flag(instance, "_binary") {
        return value_error("readinto");
    }
    let Some(capacity) = sio_writable_len(buffer) else {
        return type_error(&format!(
            "readinto() argument must be read-write bytes-like object, not {}",
            value::type_name(buffer)
        ));
    };
    if capacity == 0 {
        return encode_int(0);
    }
    let data = match sio_read_binary(instance, capacity as i64) {
        Ok(data) => data,
        Err(err) => return err,
    };
    encode_int(sio_write_buffer(buffer, &data) as i64)
}

extern "C" fn sio_peek_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self then `size`.
    let instance = unsafe { *argv };
    let n = value::as_integer(unsafe { *argv.add(1) }).unwrap_or(-1);
    match sio_peek(instance, n) {
        Ok(data) => value::bytes_new(data),
        Err(err) => err,
    }
}

extern "C" fn sio_write_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self then the data.
    let instance = unsafe { *argv };
    let data = unsafe { *argv.add(1) };
    let root = heap::root_values(&[instance, data]);
    let result = sio_write(instance, data);
    heap::release_roots(root);
    result
}

extern "C" fn sio_writelines_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self then the iterable.
    let instance = unsafe { *argv };
    let lines = unsafe { *argv.add(1) };
    let root = heap::root_values(&[instance, lines]);
    let items: Vec<i64> = if let Some(items) = value::as_list(lines) {
        items.to_vec()
    } else if let Some(items) = value::as_tuple(lines) {
        items.to_vec()
    } else {
        heap::release_roots(root);
        return type_error(&format!(
            "writelines() argument must be a sequence, not {}",
            value::type_name(lines)
        ));
    };
    for line in items {
        let inner = heap::root_values(&[line]);
        let result = sio_write(instance, line);
        heap::release_roots(inner);
        if exc::pending() {
            let _ = result;
            heap::release_roots(root);
            return NONE;
        }
    }
    heap::release_roots(root);
    NONE
}

extern "C" fn sio_flush_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self.
    let instance = unsafe { *argv };
    if let Some(err) = sio_require_open(instance) {
        return err;
    }
    if !sio_flag(instance, "_writable") {
        return NONE;
    }
    sio_flush_pending(instance)
}

extern "C" fn sio_close_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self.
    let instance = unsafe { *argv };
    sio_close(instance)
}

extern "C" fn sio_fileno_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self.
    let instance = unsafe { *argv };
    if let Some(err) = sio_require_open(instance) {
        return err;
    }
    let sock = sio_attr(instance, "_sock");
    if sock == NONE {
        return descriptor_error();
    }
    let root = heap::root_values(std::slice::from_ref(&sock));
    let result = crate::methods::call(sock, b"fileno".as_ptr(), 6, 0, std::ptr::null());
    heap::release_roots(root);
    result
}

extern "C" fn sio_readable_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self.
    let instance = unsafe { *argv };
    value::bool_value(!sio_closed(instance) && sio_flag(instance, "_readable"))
}

extern "C" fn sio_writable_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self.
    let instance = unsafe { *argv };
    value::bool_value(!sio_closed(instance) && sio_flag(instance, "_writable"))
}

extern "C" fn sio_seekable_entry(_argv: *const i64) -> i64 {
    value::FALSE
}

extern "C" fn sio_isatty_entry(_argv: *const i64) -> i64 {
    value::FALSE
}

extern "C" fn sio_enter_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self.
    unsafe { *argv }
}

extern "C" fn sio_exit_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self and the exc info.
    let instance = unsafe { *argv };
    sio_close(instance);
    NONE
}

extern "C" fn sio_next_entry(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes self.
    let instance = unsafe { *argv };
    let binary = sio_flag(instance, "_binary");
    let line = if binary {
        match sio_readline_binary(instance, -1) {
            Ok(data) => value::bytes_new(data),
            Err(err) => return err,
        }
    } else {
        sio_text_readline(instance, -1)
    };
    if exc::pending() {
        return NONE;
    }
    let empty = if binary {
        value::as_bytes(line).is_some_and(|bytes| bytes.is_empty())
    } else {
        value::as_str(line).is_some_and(|text| text.is_empty())
    };
    if empty {
        return exc::raise_with_message(exc::STOP_ITERATION, "");
    }
    line
}

fn libc_einval() -> i64 {
    22
}

#[cfg(unix)]
fn apply_option(fd: i32, level: i32, option: i32, stored: i64) -> io::Result<()> {
    let value: i32 = stored as i32;
    // SAFETY: `value` points to an `i32` of the length passed.
    let result = unsafe {
        libc::setsockopt(
            fd,
            level,
            option,
            &value as *const i32 as *const libc::c_void,
            std::mem::size_of::<i32>() as libc::socklen_t,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn apply_option(_fd: i32, _level: i32, _option: i32, _stored: i64) -> io::Result<()> {
    Ok(())
}

fn apply_stored_options(fd: i32, options: &[((i32, i32), i64)]) -> io::Result<()> {
    for &((level, option), stored) in options {
        apply_option(fd, level, option, stored)?;
    }
    Ok(())
}

/// Binds an `AF_UNIX` stream socket to a filesystem or abstract path and
/// starts listening.
#[cfg(unix)]
fn bind_unix(state: &SocketState, address_value: i64) -> i64 {
    use std::os::unix::io::{FromRawFd, IntoRawFd};
    let path = match unix_path_from_value(address_value) {
        Ok(path) => path,
        Err(err) => return err,
    };
    let (storage, length) = match unix_sockaddr_storage(&path) {
        Ok(value) => value,
        Err(error) => return io_error(error),
    };
    let mut inner = state.lock();
    if inner.closed {
        drop(inner);
        return descriptor_error();
    }
    if !matches!(&inner.kind, SocketKind::Unbound) {
        drop(inner);
        return invalid_argument_error();
    }
    if inner.sock_type != SOCK_STREAM {
        drop(inner);
        return os_error("[Errno 95] Operation not supported");
    }
    let options = inner.options.clone();
    let owns_raw = inner.raw_fd().is_some();
    let fd = match inner.raw_fd() {
        Some(fd) => fd,
        None => match open_unix_stream_fd() {
            Ok(fd) => fd,
            Err(error) => return io_error(error),
        },
    };
    // SAFETY: `storage` holds an initialized `sockaddr_un` of `length` bytes
    // and `fd` is a live descriptor owned here or by `inner.raw`.
    if unsafe { libc::bind(fd, &storage as *const _ as *const libc::sockaddr, length) } != 0 {
        let error = io::Error::last_os_error();
        if !owns_raw {
            // SAFETY: `fd` was opened above and is not stored anywhere else.
            unsafe { libc::close(fd) };
        }
        drop(inner);
        return io_error(error);
    }
    // Match the stream `bind` path, where binding a listener implicitly starts
    // listening with the default backlog; `listen()` remains a validation call.
    // SAFETY: `fd` is a live stream descriptor.
    if unsafe { libc::listen(fd, 128) } != 0 {
        let error = io::Error::last_os_error();
        if !owns_raw {
            // SAFETY: `fd` was opened above and is not stored anywhere else.
            unsafe { libc::close(fd) };
        }
        drop(inner);
        return io_error(error);
    }
    if owns_raw {
        if let Some(raw) = inner.raw.take() {
            // Ownership moves from `raw` into `TcpListener` below.
            let _ = raw.into_raw_fd();
        }
    }
    // SAFETY: `fd` is an owned AF_UNIX stream descriptor bound and listening;
    // ownership is transferred here.
    let listener = unsafe { TcpListener::from_raw_fd(fd) };
    if let Err(error) = apply_stored_options(fd, &options) {
        drop(listener);
        drop(inner);
        return io_error(error);
    }
    inner.kind = SocketKind::Listener(listener);
    NONE
}

#[cfg(not(unix))]
fn bind_unix(_state: &SocketState, _address_value: i64) -> i64 {
    os_error("[Errno 95] Operation not supported")
}

fn bind(state: &SocketState, address: i64) -> i64 {
    let unix = {
        let inner = state.lock();
        inner.family == AF_UNIX
    };
    if unix {
        return bind_unix(state, address);
    }
    let address = match address_argument(address) {
        Ok(address) => address,
        Err(err) => return err,
    };
    let inner = state.lock();
    if inner.closed {
        drop(inner);
        return descriptor_error();
    }
    if !matches!(
        &inner.kind,
        SocketKind::Unbound | SocketKind::Datagram(None)
    ) {
        drop(inner);
        return invalid_argument_error();
    }
    let family = inner.family;
    let sock_type = inner.sock_type;
    let options = inner.options.clone();
    drop(inner);
    let addrs = match resolve(&address.host, address.port, family) {
        Ok(addrs) => addrs,
        Err(error) => return io_error(error),
    };
    let addr = scope_address(addrs[0], address.scope_id);
    let mut inner = state.lock();
    if inner.closed {
        drop(inner);
        return descriptor_error();
    }
    if !matches!(
        &inner.kind,
        SocketKind::Unbound | SocketKind::Datagram(None)
    ) {
        drop(inner);
        return invalid_argument_error();
    }
    match sock_type {
        SOCK_STREAM => {
            // Adopt the descriptor opened by `socket.socket()` so the fd seen
            // by `fileno()` before `bind()` stays the one used by the
            // listener (CPython never changes it under the caller).
            #[cfg(unix)]
            if let Some(fd) = inner.raw_fd() {
                use std::os::unix::io::{FromRawFd, IntoRawFd};
                let (storage, length) = raw_sockaddr(addr);
                // SAFETY: `storage` holds an initialized sockaddr of `length`
                // bytes and `fd` is the live descriptor owned by `inner`.
                let bound = unsafe {
                    libc::bind(fd, &storage as *const _ as *const libc::sockaddr, length)
                };
                if bound != 0 {
                    drop(inner);
                    return io_error(io::Error::last_os_error());
                }
                // `TcpListener::bind` used to listen implicitly; keep that
                // observable behaviour for callers that accept immediately.
                // SAFETY: `fd` is a live stream descriptor.
                if unsafe { libc::listen(fd, 128) } != 0 {
                    drop(inner);
                    return io_error(io::Error::last_os_error());
                }
                if let Some(raw) = inner.raw.take() {
                    // Ownership moves from `raw` into `TcpListener` below.
                    let _ = raw.into_raw_fd();
                }
                // SAFETY: `fd` is an owned stream descriptor bound and
                // listening; ownership is transferred here.
                let listener = unsafe { TcpListener::from_raw_fd(fd) };
                if let Err(error) = apply_stored_options(fd, &options) {
                    drop(listener);
                    drop(inner);
                    return io_error(error);
                }
                inner.kind = SocketKind::Listener(listener);
                return NONE;
            }
            match TcpListener::bind(addr) {
                Ok(listener) => {
                    let rebuild = {
                        let fd = raw_fd_listener(&listener);
                        apply_stored_options(fd, &options).err()
                    };
                    if let Some(error) = rebuild {
                        drop(inner);
                        return io_error(error);
                    }
                    inner.kind = SocketKind::Listener(listener);
                    NONE
                }
                Err(error) => {
                    drop(inner);
                    io_error(error)
                }
            }
        }
        _ => {
            #[cfg(unix)]
            if let Some(fd) = inner.raw_fd() {
                use std::os::unix::io::{FromRawFd, IntoRawFd};
                let (storage, length) = raw_sockaddr(addr);
                // SAFETY: `storage` holds an initialized sockaddr of `length`
                // bytes and `fd` is the live descriptor owned by `inner`.
                let bound = unsafe {
                    libc::bind(fd, &storage as *const _ as *const libc::sockaddr, length)
                };
                if bound != 0 {
                    drop(inner);
                    return io_error(io::Error::last_os_error());
                }
                if let Some(raw) = inner.raw.take() {
                    let _ = raw.into_raw_fd();
                }
                // SAFETY: `fd` is an owned datagram descriptor bound above;
                // ownership is transferred here.
                let udp = unsafe { UdpSocket::from_raw_fd(fd) };
                if let Err(error) = apply_stored_options(fd, &options) {
                    drop(udp);
                    drop(inner);
                    return io_error(error);
                }
                inner.kind = SocketKind::Datagram(Some(udp));
                return NONE;
            }
            match UdpSocket::bind(addr) {
                Ok(udp) => {
                    if let Err(error) = apply_stored_options(raw_fd_udp(&udp), &options) {
                        drop(inner);
                        return io_error(error);
                    }
                    inner.kind = SocketKind::Datagram(Some(udp));
                    NONE
                }
                Err(error) => {
                    drop(inner);
                    io_error(error)
                }
            }
        }
    }
}

fn ensure_datagram_bound(inner: &mut SocketInner) -> io::Result<()> {
    if let SocketKind::Datagram(None) = &inner.kind {
        if inner.family == AF_UNIX {
            return Err(io::Error::from_raw_os_error(95));
        }
        // Binding a wildcard literal needs no resolver, and this runs under
        // the socket mutex: never park (or allocate through DNS) here.
        let addr = if inner.family == AF_INET6 {
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
        } else {
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
        };
        #[cfg(unix)]
        if let Some(fd) = inner.raw_fd() {
            use std::os::unix::io::{FromRawFd, IntoRawFd};
            let (storage, length) = raw_sockaddr(addr);
            // SAFETY: `storage` is an initialized wildcard sockaddr and `fd`
            // is the live descriptor owned by `inner`.
            if unsafe { libc::bind(fd, &storage as *const _ as *const libc::sockaddr, length) }
                != 0
            {
                return Err(io::Error::last_os_error());
            }
            if let Some(raw) = inner.raw.take() {
                let _ = raw.into_raw_fd();
            }
            // SAFETY: `fd` is an owned datagram descriptor bound above.
            let udp = unsafe { UdpSocket::from_raw_fd(fd) };
            inner.kind = SocketKind::Datagram(Some(udp));
            return Ok(());
        }
        let udp = UdpSocket::bind(addr)?;
        inner.kind = SocketKind::Datagram(Some(udp));
    }
    Ok(())
}

fn accept(state: &SocketState) -> i64 {
    let snapshot = {
        let inner = state.lock();
        if inner.closed {
            None
        } else {
            match &inner.kind {
                SocketKind::Listener(listener) => Some(
                    listener
                        .try_clone()
                        .map(|copy| (copy, inner.timeout, inner.family, None)),
                ),
                SocketKind::TlsListener(listener, config) => Some(
                    listener.try_clone().map(|copy| {
                        (copy, inner.timeout, inner.family, Some(Arc::clone(config)))
                    }),
                ),
                SocketKind::Datagram(_) => Some(Err(io::Error::from_raw_os_error(95))),
                _ => Some(Err(io::Error::from_raw_os_error(22))),
            }
        }
    };
    let (listener, timeout, family, server_config) = match snapshot {
        None => return descriptor_error(),
        Some(Ok(snapshot)) => snapshot,
        Some(Err(error)) => return io_error(error),
    };
    let result: io::Result<(TcpStream, i64)> = if family == AF_UNIX {
        #[cfg(unix)]
        {
            accept_unix(&listener, timeout)
                .map(|(stream, raw)| (stream, unix_name_value(raw)))
        }
        #[cfg(not(unix))]
        {
            let _ = (&listener, timeout);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "AF_UNIX sockets are not supported on this platform",
            ))
        }
    } else {
        let outcome = match timeout {
            None => parked(None, || listener.accept()),
            Some(limit) if limit.is_zero() => {
                let _ = listener.set_nonblocking(true);
                let result = listener.accept();
                // The duplicate shares the listening descriptor, so a
                // zero-timeout accept must not leave it permanently
                // non-blocking.
                let _ = listener.set_nonblocking(false);
                result
            }
            Some(limit) => accept_with_timeout(&listener, limit),
        };
        outcome.map(|(stream, addr)| (stream, tuple_addr(addr)))
    };
    match result {
        Ok((stream, address)) => {
            let sock = if let Some(config) = server_config {
                let connection = match ServerConnection::new(config) {
                    Ok(connection) => TlsConn::Server(connection),
                    Err(error) => {
                        drop(stream);
                        return map_net_error(
                            io::Error::other(format!("[SSL] {error}")),
                            timeout,
                        );
                    }
                };
                let tls = match establish_tls(stream, connection, timeout) {
                    Ok(tls) => tls,
                    Err(error) => return map_net_error(error, timeout),
                };
                allocate_socket(SocketState::tls(tls, family, None))
            } else {
                allocate_socket(SocketState::stream(stream, family, None))
            };
            value::tuple_new(vec![sock, address])
        }
        Err(error) => map_net_error(error, timeout),
    }
}

/// Accepts one `AF_UNIX` connection from `listener`, returning the connected
/// stream and the peer's raw address bytes.
#[cfg(unix)]
fn accept_unix(
    listener: &TcpListener,
    timeout: Option<Duration>,
) -> io::Result<(TcpStream, Vec<u8>)> {
    let fd = raw_fd_listener(listener);
    match timeout {
        None => parked(None, || accept_unix_fd(fd)),
        Some(limit) if limit.is_zero() => {
            let _ = listener.set_nonblocking(true);
            let result = accept_unix_fd(fd);
            // The duplicate shares the listening descriptor's status flags.
            let _ = listener.set_nonblocking(false);
            result
        }
        Some(limit) => {
            let deadline = Instant::now().checked_add(limit);
            loop {
                let wait = match deadline {
                    Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                    None => limit,
                };
                if let Some(deadline) = deadline {
                    if Instant::now() >= deadline && !limit.is_zero() {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
                    }
                }
                let ready = poll_readable(listener, wait)?;
                if ready {
                    return parked(None, || accept_unix_fd(fd));
                }
                if limit.is_zero() {
                    return Err(io::Error::from_raw_os_error(11));
                }
            }
        }
    }
}

/// Performs the raw `accept(2)` on an `AF_UNIX` listener descriptor.
#[cfg(unix)]
fn accept_unix_fd(fd: i32) -> io::Result<(TcpStream, Vec<u8>)> {
    use std::os::unix::io::FromRawFd;
    loop {
        let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        // SAFETY: `storage`/`length` are valid out-parameters and `fd` is an
        // open listening socket descriptor.
        let accepted = unsafe {
            libc::accept(
                fd,
                &mut storage as *mut _ as *mut libc::sockaddr,
                &mut length,
            )
        };
        if accepted < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        // Keep accepted descriptors close-on-exec; CPython sets `SOCK_CLOEXEC`
        // atomically where the platform supports `accept4`.
        // SAFETY: `accepted` is a fresh descriptor owned by this call.
        let _ = unsafe { libc::fcntl(accepted, libc::F_SETFD, libc::FD_CLOEXEC) };
        // SAFETY: `accepted` is an owned AF_UNIX stream descriptor.
        let stream = unsafe { TcpStream::from_raw_fd(accepted) };
        let address = decode_unix_sockaddr(&storage, length)?;
        return Ok((stream, address));
    }
}

/// Accepts with a finite timeout by polling the listener.
fn accept_with_timeout(
    listener: &TcpListener,
    limit: Duration,
) -> io::Result<(TcpStream, SocketAddr)> {
    let deadline = Instant::now().checked_add(limit);
    loop {
        let wait = match deadline {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()),
            None => limit,
        };
        if let Some(deadline) = deadline {
            if Instant::now() >= deadline && !limit.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
            }
        }
        let ready = poll_readable(listener, wait)?;
        if ready {
            return parked(None, || listener.accept());
        }
        if limit.is_zero() {
            return Err(io::Error::from_raw_os_error(11));
        }
    }
}

/// Waits until the listener is readable or `timeout` expires.
fn poll_readable(listener: &TcpListener, timeout: Duration) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = listener.as_raw_fd();
        let millis = timeout
            .as_nanos()
            .saturating_add(999_999)
            .checked_div(1_000_000)
            .unwrap_or(0)
            .min(i32::MAX as u128) as i32;
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let blocking = !timeout.is_zero();
            if blocking {
                heap::blocking_enter();
            }
            // SAFETY: `pollfd` is a valid single-element array.
            let result = unsafe { libc::poll(&mut pollfd, 1, millis) };
            if blocking {
                heap::blocking_leave();
            }
            if result > 0 {
                return Ok(pollfd.revents & libc::POLLIN != 0);
            }
            if result == 0 {
                return Ok(false);
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = listener;
        parked(Some(timeout), || std::thread::sleep(timeout));
        Ok(true)
    }
}

/// Connects an `AF_UNIX` stream socket to a filesystem or abstract path.
#[cfg(unix)]
fn connect_unix(state: &SocketState, address_value: i64) -> i64 {
    let (kind, timeout) = {
        let inner = state.lock();
        if inner.closed {
            drop(inner);
            return descriptor_error();
        }
        let kind = match &inner.kind {
            SocketKind::Unbound => 0,
            SocketKind::Datagram(_) => 1,
            SocketKind::Stream(_) => 2,
            SocketKind::Listener(_) | SocketKind::TlsListener(..) => 3,
            SocketKind::Connecting(_) => 4,
            SocketKind::Tls(_) | SocketKind::Busy => 5,
        };
        (kind, inner.timeout)
    };
    match kind {
        2 => return os_error("[Errno 106] Transport endpoint is already connected"),
        3 => return os_error("[Errno 95] Operation not supported"),
        4 => return os_error("[Errno 114] Operation already in progress"),
        5 => {
            return exc::raise_with_message(
                crate::exc::RUNTIME_ERROR,
                "socket is busy with a TLS operation",
            )
        }
        1 => return os_error("[Errno 95] Operation not supported"),
        _ => {}
    }
    let path = match unix_path_from_value(address_value) {
        Ok(path) => path,
        Err(err) => return err,
    };
    let (storage, length) = match unix_sockaddr_storage(&path) {
        Ok(value) => value,
        Err(error) => return io_error(error),
    };
    let fd = match state.lock().take_raw_fd() {
        Some(fd) => fd,
        None => match open_unix_stream_fd() {
            Ok(fd) => fd,
            Err(error) => return io_error(error),
        },
    };
    let outcome = connect_unix_with_descriptor(fd, &storage, length, timeout);
    match outcome {
        Ok(NonblockingConnect::Connected(stream)) => {
            let mut inner = state.lock();
            if inner.closed {
                return descriptor_error();
            }
            inner.kind = SocketKind::Stream(stream);
            NONE
        }
        Ok(NonblockingConnect::Pending(stream)) => {
            let mut inner = state.lock();
            if inner.closed {
                return descriptor_error();
            }
            inner.kind = SocketKind::Connecting(stream);
            connect_in_progress_error()
        }
        Err(error) => io_error(error),
    }
}

#[cfg(not(unix))]
fn connect_unix(_state: &SocketState, _address_value: i64) -> i64 {
    os_error("[Errno 95] Operation not supported")
}

fn connect(state: &SocketState, address: Address) -> i64 {
    let (kind, family, timeout) = {
        let inner = state.lock();
        if inner.closed {
            drop(inner);
            return descriptor_error();
        }
        let kind = match &inner.kind {
            SocketKind::Unbound => 0,
            SocketKind::Datagram(_) => 1,
            SocketKind::Stream(_) => 2,
            SocketKind::Listener(_) | SocketKind::TlsListener(..) => 3,
            SocketKind::Connecting(_) => 4,
            SocketKind::Tls(_) | SocketKind::Busy => 5,
        };
        (kind, inner.family, inner.timeout)
    };
    match kind {
        2 => return os_error("[Errno 106] Transport endpoint is already connected"),
        3 => return os_error("[Errno 95] Operation not supported"),
        4 => return os_error("[Errno 114] Operation already in progress"),
        5 => {
            return exc::raise_with_message(
                crate::exc::RUNTIME_ERROR,
                "socket is busy with a TLS operation",
            )
        }
        1 => return connect_datagram(state, &address),
        _ => {}
    }
    // Resolve first so a bad host name raises `gaierror` (CPython's
    // `getaddrinfo` failure) rather than the plain `OSError` a failed
    // `connect(2)` would produce. A literal address resolves without a lookup,
    // so the common case only repeats a cheap parse.
    let addrs = match resolve(&address.host, address.port, family) {
        Ok(addrs) => addrs,
        Err(error) => return resolver_error(error),
    };
    let addr = scope_address(addrs[0], address.scope_id);
    #[cfg(unix)]
    let outcome = match state.lock().take_raw_fd() {
        Some(fd) => connect_with_descriptor(fd, addr, timeout),
        None => connect_stream(&address.host, address.port, family, timeout),
    };
    #[cfg(not(unix))]
    let outcome = {
        let _ = addr;
        connect_stream(&address.host, address.port, family, timeout)
    };
    match outcome {
        Ok(NonblockingConnect::Connected(stream)) => {
            let mut inner = state.lock();
            if inner.closed {
                return descriptor_error();
            }
            inner.kind = SocketKind::Stream(stream);
            NONE
        }
        Ok(NonblockingConnect::Pending(stream)) => {
            let mut inner = state.lock();
            if inner.closed {
                return descriptor_error();
            }
            inner.kind = SocketKind::Connecting(stream);
            connect_in_progress_error()
        }
        Err(error) => io_error(error),
    }
}

fn connect_datagram(state: &SocketState, address: &Address) -> i64 {
    let snapshot = {
        let mut inner = state.lock();
        if inner.closed {
            return descriptor_error();
        }
        if let Err(error) = ensure_datagram_bound(&mut inner) {
            return io_error(error);
        }
        match &inner.kind {
            SocketKind::Datagram(Some(udp)) => udp
                .try_clone()
                .map(|copy| (copy, inner.family, inner.timeout))
                .map_err(io_error),
            _ => Err(invalid_argument_error()),
        }
    };
    let (udp, family, timeout) = match snapshot {
        Ok(snapshot) => snapshot,
        Err(err) => return err,
    };
    let addrs = match resolve(&address.host, address.port, family) {
        Ok(addrs) => addrs,
        Err(error) => return io_error(error),
    };
    let addr = scope_address(addrs[0], address.scope_id);
    match parked(timeout, || udp.connect(addr)) {
        Ok(()) => NONE,
        Err(error) => map_net_error(error, timeout),
    }
}

/// `AF_UNIX` counterpart of [`connect_ex`]: returns the errno instead of
/// raising on a failed connection.
#[cfg(unix)]
fn connect_ex_unix(state: &SocketState, address_value: i64) -> i64 {
    let (kind, timeout) = {
        let inner = state.lock();
        if inner.closed {
            return encode_int(9);
        }
        let kind = match &inner.kind {
            SocketKind::Unbound => 0,
            SocketKind::Datagram(_) => 1,
            SocketKind::Stream(_) => 2,
            SocketKind::Listener(_) | SocketKind::TlsListener(..) => 3,
            SocketKind::Connecting(_) => 4,
            SocketKind::Tls(_) | SocketKind::Busy => 5,
        };
        (kind, inner.timeout)
    };
    match kind {
        2 => return encode_int(106),
        3 => return encode_int(95),
        5 => return encode_int(16),
        4 => {
            let mut inner = state.lock();
            let previous = std::mem::replace(&mut inner.kind, SocketKind::Unbound);
            match previous {
                SocketKind::Connecting(stream) => {
                    if let Some(error) = stream.take_error().ok().flatten() {
                        let code = errno_of(&error);
                        inner.kind = SocketKind::Unbound;
                        return encode_int(code);
                    }
                    if unix_peer_connected(raw_fd_stream(&stream)) {
                        inner.kind = SocketKind::Stream(stream);
                        return encode_int(0);
                    }
                    inner.kind = SocketKind::Connecting(stream);
                    return encode_int(libc_einprogress());
                }
                other => {
                    inner.kind = other;
                    return encode_int(22);
                }
            }
        }
        1 => return encode_int(95),
        _ => {}
    }
    let path = match unix_path_from_value(address_value) {
        Ok(path) => path,
        Err(_) => return encode_int(22),
    };
    let (storage, length) = match unix_sockaddr_storage(&path) {
        Ok(value) => value,
        Err(error) => return encode_int(errno_of(&error)),
    };
    let fd = match state.lock().take_raw_fd() {
        Some(fd) => fd,
        None => match open_unix_stream_fd() {
            Ok(fd) => fd,
            Err(error) => return encode_int(errno_of(&error)),
        },
    };
    match connect_unix_with_descriptor(fd, &storage, length, timeout) {
        Ok(NonblockingConnect::Connected(stream)) => {
            let mut inner = state.lock();
            if inner.closed {
                return encode_int(9);
            }
            inner.kind = SocketKind::Stream(stream);
            encode_int(0)
        }
        Ok(NonblockingConnect::Pending(stream)) => {
            let mut inner = state.lock();
            if inner.closed {
                return encode_int(9);
            }
            inner.kind = SocketKind::Connecting(stream);
            encode_int(libc_einprogress())
        }
        Err(error) => encode_int(errno_of(&error)),
    }
}

#[cfg(not(unix))]
fn connect_ex_unix(_state: &SocketState, _address_value: i64) -> i64 {
    encode_int(95)
}

fn connect_ex(state: &SocketState, address: Address) -> i64 {
    let (kind, family, timeout) = {
        let inner = state.lock();
        if inner.closed {
            return encode_int(9);
        }
        let kind = match &inner.kind {
            SocketKind::Unbound => 0,
            SocketKind::Datagram(_) => 1,
            SocketKind::Stream(_) => 2,
            SocketKind::Listener(_) | SocketKind::TlsListener(..) => 3,
            SocketKind::Connecting(_) => 4,
            SocketKind::Tls(_) | SocketKind::Busy => 5,
        };
        (kind, inner.family, inner.timeout)
    };
    match kind {
        2 => return encode_int(106),
        3 => return encode_int(95),
        5 => return encode_int(16),
        4 => {
            let mut inner = state.lock();
            let previous = std::mem::replace(&mut inner.kind, SocketKind::Unbound);
            match previous {
                SocketKind::Connecting(stream) => {
                    if let Some(error) = stream.take_error().ok().flatten() {
                        let code = errno_of(&error);
                        inner.kind = SocketKind::Unbound;
                        return encode_int(code);
                    }
                    if stream.peer_addr().is_ok() {
                        inner.kind = SocketKind::Stream(stream);
                        return encode_int(0);
                    }
                    inner.kind = SocketKind::Connecting(stream);
                    return encode_int(libc_einprogress());
                }
                other => {
                    inner.kind = other;
                    return encode_int(22);
                }
            }
        }
        1 => {
            let _ = connect_datagram(state, &address);
            if exc::pending() {
                let tag = exc::pending_tag();
                exc::clear();
                return encode_int(if tag == OS_ERROR as i64 { 111 } else { 22 });
            }
            return encode_int(0);
        }
        _ => {}
    }
    #[cfg(unix)]
    let outcome = match state.lock().take_raw_fd() {
        Some(fd) => {
            let addrs = match resolve(&address.host, address.port, family) {
                Ok(addrs) => addrs,
                Err(error) => return encode_int(errno_of(&error)),
            };
            let addr = scope_address(addrs[0], address.scope_id);
            connect_with_descriptor(fd, addr, timeout)
        }
        None => connect_stream(&address.host, address.port, family, timeout),
    };
    #[cfg(not(unix))]
    let outcome = connect_stream(&address.host, address.port, family, timeout);
    match outcome {
        Ok(NonblockingConnect::Connected(stream)) => {
            let mut inner = state.lock();
            if inner.closed {
                return encode_int(9);
            }
            inner.kind = SocketKind::Stream(stream);
            encode_int(0)
        }
        Ok(NonblockingConnect::Pending(stream)) => {
            let mut inner = state.lock();
            if inner.closed {
                return encode_int(9);
            }
            inner.kind = SocketKind::Connecting(stream);
            encode_int(libc_einprogress())
        }
        Err(error) => encode_int(errno_of(&error)),
    }
}

fn errno_of(error: &io::Error) -> i64 {
    match error.kind() {
        io::ErrorKind::TimedOut => 110,
        io::ErrorKind::WouldBlock => 11,
        io::ErrorKind::Interrupted => 4,
        _ => error.raw_os_error().unwrap_or(22) as i64,
    }
}

fn libc_einprogress() -> i64 {
    115
}

fn flags_value(args: &[i64]) -> Result<i64, i64> {
    match args.get(1) {
        None => Ok(0),
        Some(&flags) => {
            value::as_integer(flags).ok_or_else(|| type_error("flags must be an integer"))
        }
    }
}

enum Target {
    Stream(TcpStream, Option<Duration>),
    Datagram(UdpSocket, Option<Duration>),
    Tls(Box<TlsStream>, Option<Duration>),
}

fn take_target(state: &SocketState) -> Result<Target, i64> {
    let mut inner = state.lock();
    if inner.closed {
        return Err(descriptor_error());
    }
    let timeout = inner.timeout;
    let family = inner.family;
    let tls = matches!(&inner.kind, SocketKind::Tls(_));
    if tls {
        let previous = std::mem::replace(&mut inner.kind, SocketKind::Busy);
        return match previous {
            SocketKind::Tls(Some(tls)) => Ok(Target::Tls(tls, timeout)),
            other => {
                inner.kind = other;
                Err(io_error(not_connected_io()))
            }
        };
    }
    // A non-blocking connect may have completed without a second
    // `connect_ex` call; a successful peer lookup proves it. Transition the
    // stored state to `Stream` so later operations take the connected path.
    if matches!(&inner.kind, SocketKind::Connecting(_)) {
        let connected = match &inner.kind {
            SocketKind::Connecting(stream) => stream_peer_connected(stream, family),
            _ => unreachable!(),
        };
        if !connected {
            return Err(io_error(not_connected_io()));
        }
        let previous = std::mem::replace(&mut inner.kind, SocketKind::Unbound);
        if let SocketKind::Connecting(stream) = previous {
            let copy = match stream.try_clone() {
                Ok(copy) => copy,
                Err(error) => {
                    inner.kind = SocketKind::Connecting(stream);
                    return Err(io_error(error));
                }
            };
            inner.kind = SocketKind::Stream(stream);
            return Ok(Target::Stream(copy, timeout));
        }
        return Err(io_error(not_connected_io()));
    }
    match &inner.kind {
        SocketKind::Stream(stream) => match stream.try_clone() {
            Ok(copy) => Ok(Target::Stream(copy, timeout)),
            Err(error) => Err(io_error(error)),
        },
        SocketKind::Datagram(Some(udp)) => match udp.try_clone() {
            Ok(copy) => Ok(Target::Datagram(copy, timeout)),
            Err(error) => Err(io_error(error)),
        },
        SocketKind::Datagram(None) => Err(io_error(not_connected_io())),
        SocketKind::Tls(_) | SocketKind::Busy => Err(blocking_error()),
        SocketKind::Listener(_)
        | SocketKind::TlsListener(..)
        | SocketKind::Unbound
        | SocketKind::Connecting(_) => Err(io_error(not_connected_io())),
    }
}

fn restore_tls(state: &SocketState, tls: Box<TlsStream>) {
    let mut inner = state.lock();
    if !inner.closed && matches!(&inner.kind, SocketKind::Busy) {
        inner.kind = SocketKind::Tls(Some(tls));
    }
}

/// Which socket kinds accept a direct non-blocking operation.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum FastKinds {
    Stream,
    Datagram,
    Either,
}

#[cfg(unix)]
impl FastKinds {
    fn allows_stream(self) -> bool {
        matches!(self, FastKinds::Stream | FastKinds::Either)
    }

    fn allows_datagram(self) -> bool {
        matches!(self, FastKinds::Datagram | FastKinds::Either)
    }
}

#[cfg(unix)]
enum FastStatus {
    Slow,
    Closed,
    Ready,
}

/// Classifies whether `state` should use the direct zero-timeout path.
#[cfg(unix)]
fn fast_status(state: &SocketState, kinds: FastKinds) -> FastStatus {
    let inner = state.lock();
    if inner.closed {
        return FastStatus::Closed;
    }
    if inner.timeout != Some(Duration::ZERO) {
        return FastStatus::Slow;
    }
    let eligible = match &inner.kind {
        SocketKind::Stream(_) | SocketKind::Connecting(_) => kinds.allows_stream(),
        SocketKind::Datagram(Some(_)) => kinds.allows_datagram(),
        _ => false,
    };
    if eligible {
        FastStatus::Ready
    } else {
        FastStatus::Slow
    }
}

#[cfg(unix)]
enum FastCall<T> {
    Slow,
    Closed,
    Error(io::Error),
    Done(io::Result<T>),
}

/// Runs one short non-blocking syscall while holding the socket mutex, never
/// parking or allocating a Python value under it.
#[cfg(unix)]
fn with_fast_fd<T>(
    state: &SocketState,
    kinds: FastKinds,
    op: impl FnOnce(i32) -> io::Result<T>,
) -> FastCall<T> {
    let mut inner = state.lock();
    if inner.closed {
        return FastCall::Closed;
    }
    if inner.timeout != Some(Duration::ZERO) {
        return FastCall::Slow;
    }
    if matches!(&inner.kind, SocketKind::Connecting(_)) {
        if !kinds.allows_stream() {
            return FastCall::Slow;
        }
        let family = inner.family;
        let connected = match &inner.kind {
            SocketKind::Connecting(stream) => stream_peer_connected(stream, family),
            _ => unreachable!(),
        };
        if !connected {
            return FastCall::Error(not_connected_io());
        }
        let previous = std::mem::replace(&mut inner.kind, SocketKind::Unbound);
        if let SocketKind::Connecting(stream) = previous {
            inner.kind = SocketKind::Stream(stream);
        }
    }
    let fd = match &inner.kind {
        SocketKind::Stream(stream) if kinds.allows_stream() => raw_fd_stream(stream),
        SocketKind::Datagram(Some(udp)) if kinds.allows_datagram() => raw_fd_udp(udp),
        _ => return FastCall::Slow,
    };
    FastCall::Done(op(fd))
}

#[cfg(unix)]
enum FastResult<T> {
    Slow,
    Closed,
    Pending,
    Ok(T),
    Err(io::Error),
}

#[cfg(unix)]
fn fast_send(state: &SocketState, data: &[u8], flags: i64) -> FastResult<usize> {
    loop {
        if flags == 0 && dispatch_interrupted() {
            return FastResult::Pending;
        }
        let attempt = with_fast_fd(state, FastKinds::Either, |fd| {
            let os_flags = flags as i32 | libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
            // SAFETY: `data` is a valid readable slice and `fd` is open.
            let result = unsafe {
                libc::send(
                    fd,
                    data.as_ptr() as *const libc::c_void,
                    data.len(),
                    os_flags,
                )
            };
            if result < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(result as usize)
            }
        });
        match attempt {
            FastCall::Slow => return FastResult::Slow,
            FastCall::Closed => return FastResult::Closed,
            FastCall::Error(error) => return FastResult::Err(error),
            FastCall::Done(Ok(written)) => return FastResult::Ok(written),
            FastCall::Done(Err(error))
                if flags == 0 && error.kind() == io::ErrorKind::Interrupted =>
            {
                if dispatch_interrupted() {
                    return FastResult::Pending;
                }
            }
            FastCall::Done(Err(error)) => return FastResult::Err(error),
        }
    }
}

#[cfg(unix)]
fn fast_send_all(state: &SocketState, data: &[u8], flags: i64) -> FastResult<()> {
    if data.is_empty() {
        return match with_fast_fd(state, FastKinds::Stream, |_| Ok(())) {
            FastCall::Slow => FastResult::Slow,
            FastCall::Closed => FastResult::Closed,
            FastCall::Error(error) => FastResult::Err(error),
            FastCall::Done(Ok(())) => FastResult::Ok(()),
            FastCall::Done(Err(error)) => FastResult::Err(error),
        };
    }
    let mut written = 0;
    while written < data.len() {
        if flags == 0 && dispatch_interrupted() {
            return FastResult::Pending;
        }
        let chunk = &data[written..];
        let attempt = with_fast_fd(state, FastKinds::Stream, |fd| {
            let os_flags = flags as i32 | libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
            // SAFETY: `chunk` is a valid readable slice and `fd` is open.
            let result = unsafe {
                libc::send(
                    fd,
                    chunk.as_ptr() as *const libc::c_void,
                    chunk.len(),
                    os_flags,
                )
            };
            if result < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(result as usize)
            }
        });
        match attempt {
            FastCall::Slow => {
                if written == 0 {
                    return FastResult::Slow;
                }
                return FastResult::Err(not_connected_io());
            }
            FastCall::Closed => return FastResult::Closed,
            FastCall::Error(error) => return FastResult::Err(error),
            FastCall::Done(Ok(0)) => {
                return FastResult::Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write",
                ));
            }
            FastCall::Done(Ok(count)) => written += count,
            FastCall::Done(Err(error))
                if flags == 0 && error.kind() == io::ErrorKind::Interrupted =>
            {
                if dispatch_interrupted() {
                    return FastResult::Pending;
                }
            }
            FastCall::Done(Err(error)) => return FastResult::Err(error),
        }
    }
    FastResult::Ok(())
}

#[cfg(unix)]
fn fast_recv(state: &SocketState, size: usize, flags: i64) -> FastResult<Vec<u8>> {
    loop {
        if flags == 0 && dispatch_interrupted() {
            return FastResult::Pending;
        }
        let mut buffer = Vec::with_capacity(size);
        let attempt = with_fast_fd(state, FastKinds::Either, |fd| {
            let spare = buffer.spare_capacity_mut();
            // SAFETY: `spare` provides `size` writable uninitialized bytes
            // and `fd` is an open socket descriptor.
            let result = unsafe {
                libc::recv(
                    fd,
                    spare.as_mut_ptr() as *mut libc::c_void,
                    size,
                    flags as i32 | libc::MSG_DONTWAIT,
                )
            };
            if result < 0 {
                return Err(io::Error::last_os_error());
            }
            let read = result as usize;
            // SAFETY: the kernel initialized exactly `read` bytes.
            unsafe { buffer.set_len(read) };
            Ok(())
        });
        match attempt {
            FastCall::Slow => return FastResult::Slow,
            FastCall::Closed => return FastResult::Closed,
            FastCall::Error(error) => return FastResult::Err(error),
            FastCall::Done(Ok(())) => return FastResult::Ok(buffer),
            FastCall::Done(Err(error))
                if flags == 0 && error.kind() == io::ErrorKind::Interrupted =>
            {
                if dispatch_interrupted() {
                    return FastResult::Pending;
                }
            }
            FastCall::Done(Err(error)) => return FastResult::Err(error),
        }
    }
}

/// Outcome of [`transport_recv`], the asyncio transport read fast path.
pub(crate) enum TransportRecv {
    /// Bytes read from the socket; an empty vector means EOF.
    Ready(Vec<u8>),
    /// No data is currently available (`EAGAIN`/`EWOULDBLOCK`).
    WouldBlock,
    /// The socket is not on the direct non-blocking stream fast path (for
    /// example TLS, a nonzero timeout, or a datagram socket); callers should
    /// fall back to the ordinary `recv` method.
    Fallback,
    /// A pending Python exception was raised (fatal read error or a closed
    /// descriptor).
    Error,
}

/// Non-blocking `recv` for asyncio socket transports.
///
/// Mirrors the zero-timeout fast path of [`recv`] (raw descriptor,
/// `MSG_DONTWAIT`, uninitialized receive buffer) without allocating a Python
/// `BlockingIOError` on `EAGAIN`/`EWOULDBLOCK`. Interrupted syscalls dispatch
/// pending Python signal handlers and retry; fatal errors, including a closed
/// descriptor, leave the mapped `OSError` pending and report
/// [`TransportRecv::Error`].
///
/// The receive syscall fills a bounded stack buffer and only the bytes read
/// are copied into a `Vec`. Chunking is safe for the transport path: asyncio
/// treats each successful read as a chunk and drains until `EAGAIN`, so
/// returning at most 8 KiB per call is valid and
/// avoids allocating `size` bytes before a nonblocking read (especially the
/// final would-block probe). Generic `socket.recv(n)` keeps its full-size
/// behavior.
pub(crate) fn transport_recv(sock_obj: i64, size: usize) -> TransportRecv {
    /// Maximum bytes read per nonblocking transport syscall.
    const TRANSPORT_RECV_CHUNK: usize = 8192;

    let Some(state) = value::as_socket(sock_obj) else {
        return TransportRecv::Fallback;
    };
    if size == 0 {
        if state.lock().closed {
            descriptor_error();
            return TransportRecv::Error;
        }
        return TransportRecv::Ready(Vec::new());
    }
    #[cfg(unix)]
    loop {
        if dispatch_interrupted() {
            return TransportRecv::Error;
        }
        let want = size.min(TRANSPORT_RECV_CHUNK);
        let mut stack = [std::mem::MaybeUninit::<u8>::uninit(); TRANSPORT_RECV_CHUNK];
        let mut read = 0usize;
        let attempt = with_fast_fd(state, FastKinds::Stream, |fd| {
            // SAFETY: `stack` provides `TRANSPORT_RECV_CHUNK` writable bytes,
            // `want <= TRANSPORT_RECV_CHUNK`, and `fd` is an open stream
            // socket descriptor. `MSG_DONTWAIT` never blocks or parks.
            let result = unsafe {
                libc::recv(
                    fd,
                    stack.as_mut_ptr() as *mut libc::c_void,
                    want,
                    libc::MSG_DONTWAIT,
                )
            };
            if result < 0 {
                return Err(io::Error::last_os_error());
            }
            read = result as usize;
            Ok(())
        });
        match attempt {
            FastCall::Slow => return TransportRecv::Fallback,
            FastCall::Closed => {
                descriptor_error();
                return TransportRecv::Error;
            }
            FastCall::Error(error) => return map_transport_recv_error(error),
            FastCall::Done(Ok(())) => {
                debug_assert!(read <= want);
                // SAFETY: the kernel initialized exactly `read` bytes of
                // `stack`, and `read <= want <= TRANSPORT_RECV_CHUNK`.
                let bytes = unsafe {
                    std::slice::from_raw_parts(stack.as_ptr().cast::<u8>(), read)
                };
                return TransportRecv::Ready(bytes.to_vec());
            }
            FastCall::Done(Err(error))
                if error.kind() == io::ErrorKind::Interrupted =>
            {
                if dispatch_interrupted() {
                    return TransportRecv::Error;
                }
            }
            FastCall::Done(Err(error)) => return map_transport_recv_error(error),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (state, size);
        TransportRecv::Fallback
    }
}

#[cfg(unix)]
fn map_transport_recv_error(error: io::Error) -> TransportRecv {
    if error.kind() == io::ErrorKind::WouldBlock
        || error.raw_os_error() == Some(libc::EAGAIN)
        || error.raw_os_error() == Some(libc::EWOULDBLOCK)
    {
        return TransportRecv::WouldBlock;
    }
    if !crate::exc::pending() {
        let _ = map_net_error(error, Some(Duration::ZERO));
    }
    TransportRecv::Error
}

/// Outcome of [`transport_send`], the asyncio transport write fast path.
pub(crate) enum TransportSend {
    /// Bytes written to the socket.
    Ready(usize),
    /// The socket buffer is full (`EAGAIN`/`EWOULDBLOCK`).
    WouldBlock,
    /// The socket is not on the direct non-blocking stream fast path (for
    /// example TLS, a nonzero timeout, or a datagram socket); callers should
    /// fall back to the ordinary `send` method.
    Fallback,
    /// A pending Python exception was raised (fatal write error, signal
    /// handler exception, or a closed descriptor).
    Error,
}

/// Non-blocking `send` for asyncio socket transports.
///
/// Mirrors the zero-timeout stream fast path of [`send`] (raw descriptor,
/// `MSG_DONTWAIT`, `MSG_NOSIGNAL`) without allocating a Python
/// `BlockingIOError` on `EAGAIN`/`EWOULDBLOCK`. Interrupted syscalls dispatch
/// pending Python signal handlers and retry; fatal errors, including a closed
/// descriptor, leave the mapped `OSError` pending and report
/// [`TransportSend::Error`].
pub(crate) fn transport_send(sock_obj: i64, data: &[u8]) -> TransportSend {
    let Some(state) = value::as_socket(sock_obj) else {
        return TransportSend::Fallback;
    };
    if data.is_empty() {
        if state.lock().closed {
            descriptor_error();
            return TransportSend::Error;
        }
        return TransportSend::Ready(0);
    }
    #[cfg(unix)]
    loop {
        if dispatch_interrupted() {
            return TransportSend::Error;
        }
        let attempt = with_fast_fd(state, FastKinds::Stream, |fd| {
            // SAFETY: `data` is a valid readable slice and `fd` is an open
            // stream socket descriptor. `MSG_DONTWAIT` never blocks or parks.
            let result = unsafe {
                libc::send(
                    fd,
                    data.as_ptr() as *const libc::c_void,
                    data.len(),
                    libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
                )
            };
            if result < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(result as usize)
            }
        });
        match attempt {
            FastCall::Slow => return TransportSend::Fallback,
            FastCall::Closed => {
                descriptor_error();
                return TransportSend::Error;
            }
            FastCall::Error(error) => return map_transport_send_error(error),
            FastCall::Done(Ok(written)) => return TransportSend::Ready(written),
            FastCall::Done(Err(error))
                if error.kind() == io::ErrorKind::Interrupted =>
            {
                if dispatch_interrupted() {
                    return TransportSend::Error;
                }
            }
            FastCall::Done(Err(error)) => return map_transport_send_error(error),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (state, data);
        TransportSend::Fallback
    }
}

#[cfg(unix)]
fn map_transport_send_error(error: io::Error) -> TransportSend {
    if error.kind() == io::ErrorKind::WouldBlock
        || error.raw_os_error() == Some(libc::EAGAIN)
        || error.raw_os_error() == Some(libc::EWOULDBLOCK)
    {
        return TransportSend::WouldBlock;
    }
    if !crate::exc::pending() {
        let _ = map_net_error(error, Some(Duration::ZERO));
    }
    if crate::exc::pending() {
        TransportSend::Error
    } else {
        TransportSend::Fallback
    }
}

#[cfg(unix)]
fn fast_send_to(
    state: &SocketState,
    data: &[u8],
    addr: SocketAddr,
) -> FastResult<usize> {
    let (storage, length) = raw_sockaddr(addr);
    match with_fast_fd(state, FastKinds::Datagram, |fd| {
        let os_flags = libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
        // SAFETY: `data` is valid, `storage` holds an initialized sockaddr of
        // `length` bytes and `fd` is an open datagram descriptor.
        let result = unsafe {
            libc::sendto(
                fd,
                data.as_ptr() as *const libc::c_void,
                data.len(),
                os_flags,
                &storage as *const _ as *const libc::sockaddr,
                length,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result as usize)
        }
    }) {
        FastCall::Slow => FastResult::Slow,
        FastCall::Closed => FastResult::Closed,
        FastCall::Error(error) => FastResult::Err(error),
        FastCall::Done(result) => match result {
            Ok(written) => FastResult::Ok(written),
            Err(error) => FastResult::Err(error),
        },
    }
}

#[cfg(unix)]
fn fast_recv_from(state: &SocketState, size: usize) -> FastResult<(Vec<u8>, SocketAddr)> {
    let mut buffer = Vec::with_capacity(size);
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let attempt = with_fast_fd(state, FastKinds::Datagram, |fd| {
        let spare = buffer.spare_capacity_mut();
        // SAFETY: `spare` provides `size` writable uninitialized bytes,
        // `storage`/`length` are valid out-parameters and `fd` is open.
        let result = unsafe {
            libc::recvfrom(
                fd,
                spare.as_mut_ptr() as *mut libc::c_void,
                size,
                libc::MSG_DONTWAIT,
                &mut storage as *mut _ as *mut libc::sockaddr,
                &mut length,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        let read = result as usize;
        // SAFETY: the kernel initialized exactly `read` bytes.
        unsafe { buffer.set_len(read) };
        Ok(())
    });
    match attempt {
        FastCall::Slow => FastResult::Slow,
        FastCall::Closed => FastResult::Closed,
        FastCall::Error(error) => FastResult::Err(error),
        FastCall::Done(Err(error)) => FastResult::Err(error),
        FastCall::Done(Ok(())) => match decode_socket_addr(&storage, length) {
            Ok(addr) => FastResult::Ok((buffer, addr)),
            Err(error) => FastResult::Err(error),
        },
    }
}

#[cfg(unix)]
fn send_flags_stream(
    stream: &TcpStream,
    data: &[u8],
    flags: i64,
    timeout: Option<Duration>,
) -> io::Result<usize> {
    use std::os::unix::io::AsRawFd;
    let mut os_flags = flags as i32 | libc::MSG_NOSIGNAL;
    if timeout == Some(Duration::ZERO) {
        os_flags |= libc::MSG_DONTWAIT;
    }
    let fd = stream.as_raw_fd();
    parked(timeout, || {
        // SAFETY: `data` is a valid readable slice and `fd` is open.
        let result = unsafe {
            libc::send(
                fd,
                data.as_ptr() as *const libc::c_void,
                data.len(),
                os_flags,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result as usize)
        }
    })
}

#[cfg(not(unix))]
fn send_flags_stream(
    stream: &TcpStream,
    data: &[u8],
    flags: i64,
    timeout: Option<Duration>,
) -> io::Result<usize> {
    let _ = (stream, flags);
    parked(timeout, || Ok(data.len()))
}

#[cfg(unix)]
fn recv_flags_stream(
    stream: &TcpStream,
    size: usize,
    flags: i64,
    timeout: Option<Duration>,
) -> io::Result<Vec<u8>> {
    use std::os::unix::io::AsRawFd;
    let mut os_flags = flags as i32;
    if timeout == Some(Duration::ZERO) {
        os_flags |= libc::MSG_DONTWAIT;
    }
    let fd = stream.as_raw_fd();
    recv_uninit_once(fd, size, os_flags, timeout)
}

#[cfg(not(unix))]
fn recv_flags_stream(
    stream: &TcpStream,
    size: usize,
    flags: i64,
    timeout: Option<Duration>,
) -> io::Result<Vec<u8>> {
    let _ = (stream, flags);
    parked(timeout, || Ok(vec![0u8; size]))
}

#[cfg(unix)]
fn send_flags_datagram(
    udp: &UdpSocket,
    data: &[u8],
    flags: i64,
    timeout: Option<Duration>,
) -> io::Result<usize> {
    use std::os::unix::io::AsRawFd;
    let mut os_flags = flags as i32 | libc::MSG_NOSIGNAL;
    if timeout == Some(Duration::ZERO) {
        os_flags |= libc::MSG_DONTWAIT;
    }
    let fd = udp.as_raw_fd();
    parked(timeout, || {
        // SAFETY: `data` is valid and `fd` is an open datagram descriptor.
        let result = unsafe {
            libc::send(
                fd,
                data.as_ptr() as *const libc::c_void,
                data.len(),
                os_flags,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result as usize)
        }
    })
}

#[cfg(not(unix))]
fn send_flags_datagram(
    _udp: &UdpSocket,
    data: &[u8],
    _flags: i64,
    timeout: Option<Duration>,
) -> io::Result<usize> {
    parked(timeout, || Ok(data.len()))
}

#[cfg(unix)]
fn recv_flags_datagram(
    udp: &UdpSocket,
    size: usize,
    flags: i64,
    timeout: Option<Duration>,
) -> io::Result<Vec<u8>> {
    use std::os::unix::io::AsRawFd;
    let mut os_flags = flags as i32;
    if timeout == Some(Duration::ZERO) {
        os_flags |= libc::MSG_DONTWAIT;
    }
    let fd = udp.as_raw_fd();
    recv_uninit_once(fd, size, os_flags, timeout)
}

#[cfg(not(unix))]
fn recv_flags_datagram(
    _udp: &UdpSocket,
    size: usize,
    _flags: i64,
    timeout: Option<Duration>,
) -> io::Result<Vec<u8>> {
    parked(timeout, || Ok(vec![0u8; size]))
}

fn stream_write_all_flags(
    stream: &TcpStream,
    data: &[u8],
    flags: i64,
    timeout: Option<Duration>,
) -> io::Result<()> {
    let mut written = 0;
    while written < data.len() {
        let count = send_flags_stream(stream, &data[written..], flags, timeout)?;
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write"));
        }
        written += count;
    }
    Ok(())
}

fn tls_write_all(tls: &mut TlsStream, data: &[u8]) -> io::Result<()> {
    let mut written = 0;
    while written < data.len() {
        let count = tls.write(&data[written..])?;
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write"));
        }
        written += count;
    }
    Ok(())
}

/// The bytes a send call transmits: borrowed from `bytes` and `bytearray`,
/// copied into `copy` for any other object with a contiguous buffer.
fn sent_bytes(data: i64, copy: &mut Option<Vec<u8>>) -> Result<&[u8], i64> {
    if let Some(bytes) = value::as_bytes(data) {
        return Ok(bytes);
    }
    match crate::core::methods::bytes_like_bytes(data)? {
        Some(bytes) => Ok(copy.insert(bytes)),
        None => Err(type_error(&format!(
            "a bytes-like object is required, not '{}'",
            value::type_name(data)
        ))),
    }
}

fn send(state: &SocketState, args: &[i64]) -> i64 {
    let flags = match flags_value(args) {
        Ok(flags) => flags,
        Err(err) => return err,
    };
    let mut copy = None;
    let data = match sent_bytes(args[0], &mut copy) {
        Ok(data) => data,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        match fast_status(state, FastKinds::Either) {
            FastStatus::Closed => return descriptor_error(),
            FastStatus::Ready => match fast_send(state, data, flags) {
                FastResult::Slow => {}
                FastResult::Closed => return descriptor_error(),
                FastResult::Pending => return NONE,
                FastResult::Ok(written) => {
                    if crate::exc::pending() {
                        return NONE;
                    }
                    return encode_int(written as i64);
                }
                FastResult::Err(error) => {
                    if crate::exc::pending() {
                        return NONE;
                    }
                    return map_net_error(error, Some(Duration::ZERO));
                }
            },
            FastStatus::Slow => {}
        }
    }
    let data = data.to_vec();
    let target = match take_target(state) {
        Ok(target) => target,
        Err(err) => return err,
    };
    match target {
        Target::Stream(mut stream, timeout) => {
            if let Err(err) = prepare(&stream, timeout, false) {
                return err;
            }
            let result = if flags == 0 {
                send_interruptible(&mut stream, &data, timeout)
            } else {
                send_flags_stream(&stream, &data, flags, timeout)
            };
            if crate::exc::pending() {
                return NONE;
            }
            match result {
                Ok(written) => encode_int(written as i64),
                Err(error) => map_net_error(error, timeout),
            }
        }
        Target::Datagram(udp, timeout) => {
            if let Err(err) = prepare_udp(&udp, timeout, false) {
                return err;
            }
            let result = if flags == 0 {
                parked(timeout, || udp.send(&data))
            } else {
                send_flags_datagram(&udp, &data, flags, timeout)
            };
            match result {
                Ok(written) => encode_int(written as i64),
                Err(error) => map_net_error(error, timeout),
            }
        }
        Target::Tls(mut tls, timeout) => {
            if flags != 0 {
                restore_tls(state, tls);
                return os_error("[Errno 95] Flags are not supported on TLS sockets");
            }
            if let Err(err) = prepare_both(&tls.tcp, timeout) {
                restore_tls(state, tls);
                return err;
            }
            let result = parked(timeout, || tls.write(&data));
            restore_tls(state, tls);
            match result {
                Ok(written) => encode_int(written as i64),
                Err(error) => map_net_error(error, timeout),
            }
        }
    }
}

/// `socket.sendfile(file, offset=0, count=None)` fallback implementation.
///
/// Reads the file through its Python `read` method and transmits each chunk
/// with the socket's `sendall`, so binary files, TLS streams and datagram
/// sockets follow the same path.
fn sendfile(state: &SocketState, args: &[i64]) -> i64 {
    const CHUNK: i64 = 1 << 20;
    let file = args[0];
    let offset = match args.get(1).copied() {
        None | Some(value::NONE) => 0,
        Some(raw) => match value::as_integer(raw) {
            Some(offset) => offset,
            None => return type_error("offset must be an integer"),
        },
    };
    let count = match args.get(2).copied() {
        None | Some(value::NONE) => None,
        Some(raw) => match value::as_integer(raw) {
            Some(count) if count >= 0 => Some(count),
            Some(_) => return value_error("count must be a non-negative integer"),
            None => return type_error("count must be an integer"),
        },
    };
    if offset != 0 {
        let offset_value = encode_int(offset);
        let whence = encode_int(0);
        let seek_args = [offset_value, whence];
        let _ = crate::methods::call(file, b"seek".as_ptr(), 4, 2, seek_args.as_ptr());
        if crate::exc::pending() {
            return NONE;
        }
    }
    let mut total: i64 = 0;
    loop {
        let wanted = match count {
            Some(limit) if total >= limit => break,
            Some(limit) => (limit - total).min(CHUNK),
            None => CHUNK,
        };
        let size = encode_int(wanted);
        let data = crate::methods::call(file, b"read".as_ptr(), 4, 1, &size as *const i64);
        if crate::exc::pending() {
            return NONE;
        }
        let Some(length) = value::as_bytes(data).map(<[u8]>::len) else {
            return type_error("sendfile() file must be opened in binary mode");
        };
        if length == 0 {
            break;
        }
        let _ = send_all(state, &[data]);
        if crate::exc::pending() {
            return NONE;
        }
        total += length as i64;
    }
    encode_int(total)
}

fn send_all(state: &SocketState, args: &[i64]) -> i64 {
    let flags = match flags_value(args) {
        Ok(flags) => flags,
        Err(err) => return err,
    };
    let mut copy = None;
    let data = match sent_bytes(args[0], &mut copy) {
        Ok(data) => data,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        match fast_status(state, FastKinds::Stream) {
            FastStatus::Closed => return descriptor_error(),
            FastStatus::Ready => match fast_send_all(state, data, flags) {
                FastResult::Slow => {}
                FastResult::Closed => return descriptor_error(),
                FastResult::Pending => return NONE,
                FastResult::Ok(()) => {
                    if crate::exc::pending() {
                        return NONE;
                    }
                    return NONE;
                }
                FastResult::Err(error) => {
                    if crate::exc::pending() {
                        return NONE;
                    }
                    return map_net_error(error, Some(Duration::ZERO));
                }
            },
            FastStatus::Slow => {}
        }
    }
    let data = data.to_vec();
    let target = match take_target(state) {
        Ok(target) => target,
        Err(err) => return err,
    };
    match target {
        Target::Stream(mut stream, timeout) => {
            if let Err(err) = prepare(&stream, timeout, false) {
                return err;
            }
            let result = if flags == 0 {
                write_all_interruptible(&mut stream, &data, timeout)
            } else {
                stream_write_all_flags(&stream, &data, flags, timeout)
            };
            if crate::exc::pending() {
                return NONE;
            }
            match result {
                Ok(()) => NONE,
                Err(error) => map_net_error(error, timeout),
            }
        }
        Target::Datagram(_, _) => os_error("[Errno 95] Operation not supported"),
        Target::Tls(mut tls, timeout) => {
            if flags != 0 {
                restore_tls(state, tls);
                return os_error("[Errno 95] Flags are not supported on TLS sockets");
            }
            if let Err(err) = prepare_both(&tls.tcp, timeout) {
                restore_tls(state, tls);
                return err;
            }
            let result = parked(timeout, || tls_write_all(&mut tls, &data));
            restore_tls(state, tls);
            match result {
                Ok(()) => NONE,
                Err(error) => map_net_error(error, timeout),
            }
        }
    }
}

fn recv(state: &SocketState, args: &[i64]) -> i64 {
    let flags = match flags_value(args) {
        Ok(flags) => flags,
        Err(err) => return err,
    };
    let size = match int_argument(args[0], "buffersize") {
        Ok(size) => size,
        Err(err) => return err,
    };
    let size = match usize::try_from(size) {
        Ok(size) => size,
        Err(_) => return value_error("negative buffersize in recv"),
    };
    if size == 0 {
        // Match CPython: zero-length receive returns immediately without
        // touching the descriptor, but a closed socket still fails.
        if state.lock().closed {
            return descriptor_error();
        }
        return value::bytes_new(Vec::new());
    }
    #[cfg(unix)]
    {
        match fast_status(state, FastKinds::Either) {
            FastStatus::Closed => return descriptor_error(),
            FastStatus::Ready => match fast_recv(state, size, flags) {
                FastResult::Slow => {}
                FastResult::Closed => return descriptor_error(),
                FastResult::Pending => return NONE,
                FastResult::Ok(buffer) => return value::bytes_new(buffer),
                FastResult::Err(error) => {
                    if flags == 0 && crate::exc::pending() {
                        return NONE;
                    }
                    return map_net_error(error, Some(Duration::ZERO));
                }
            },
            FastStatus::Slow => {}
        }
    }
    let target = match take_target(state) {
        Ok(target) => target,
        Err(err) => return err,
    };
    match target {
        Target::Stream(stream, timeout) => {
            if let Err(err) = prepare(&stream, timeout, true) {
                return err;
            }
            if flags == 0 {
                #[cfg(unix)]
                let result = recv_uninit_interruptible(
                    raw_fd_stream(&stream),
                    size,
                    if timeout == Some(Duration::ZERO) {
                        libc::MSG_DONTWAIT
                    } else {
                        0
                    },
                    timeout,
                );
                #[cfg(not(unix))]
                let result = {
                    let mut stream = stream;
                    let mut buffer = vec![0u8; size];
                    match read_interruptible(&mut stream, &mut buffer, timeout) {
                        Ok(read) => {
                            buffer.truncate(read);
                            Ok(buffer)
                        }
                        Err(error) => Err(error),
                    }
                };
                match result {
                    Ok(buffer) => value::bytes_new(buffer),
                    Err(error) => {
                        if crate::exc::pending() {
                            NONE
                        } else {
                            map_net_error(error, timeout)
                        }
                    }
                }
            } else {
                match recv_flags_stream(&stream, size, flags, timeout) {
                    Ok(buffer) => value::bytes_new(buffer),
                    Err(error) => map_net_error(error, timeout),
                }
            }
        }
        Target::Datagram(udp, timeout) => {
            if let Err(err) = prepare_udp(&udp, timeout, true) {
                return err;
            }
            if flags == 0 {
                #[cfg(unix)]
                let result = recv_uninit_once(
                    raw_fd_udp(&udp),
                    size,
                    if timeout == Some(Duration::ZERO) {
                        libc::MSG_DONTWAIT
                    } else {
                        0
                    },
                    timeout,
                );
                #[cfg(not(unix))]
                let result = {
                    let mut buffer = vec![0u8; size];
                    match parked(timeout, || udp.recv(&mut buffer)) {
                        Ok(read) => {
                            buffer.truncate(read);
                            Ok(buffer)
                        }
                        Err(error) => Err(error),
                    }
                };
                match result {
                    Ok(buffer) => value::bytes_new(buffer),
                    Err(error) => map_net_error(error, timeout),
                }
            } else {
                match recv_flags_datagram(&udp, size, flags, timeout) {
                    Ok(buffer) => value::bytes_new(buffer),
                    Err(error) => map_net_error(error, timeout),
                }
            }
        }
        Target::Tls(mut tls, timeout) => {
            if flags != 0 {
                restore_tls(state, tls);
                return os_error("[Errno 95] Flags are not supported on TLS sockets");
            }
            if let Err(err) = prepare_both(&tls.tcp, timeout) {
                restore_tls(state, tls);
                return err;
            }
            let mut buffer = vec![0u8; size];
            let result = parked(timeout, || tls.read(&mut buffer));
            restore_tls(state, tls);
            match result {
                Ok(read) => {
                    buffer.truncate(read);
                    value::bytes_new(buffer)
                }
                Err(error) => map_net_error(error, timeout),
            }
        }
    }
}

fn send_to(state: &SocketState, args: &[i64]) -> i64 {
    // `sendto(data, address)` or `sendto(data, flags, address)`.
    let (flags, address_arg) = if args.len() == 2 {
        (0, args[1])
    } else {
        let flags = match value::as_integer(args[1]) {
            Some(flags) => flags,
            None => return type_error("flags must be an integer"),
        };
        (flags, args[2])
    };
    let mut copy = None;
    let data = match sent_bytes(args[0], &mut copy) {
        Ok(data) => data,
        Err(err) => return err,
    };
    {
        let inner = state.lock();
        if inner.family == AF_UNIX {
            if inner.closed {
                return descriptor_error();
            }
            return match &inner.kind {
                SocketKind::Stream(_) | SocketKind::Connecting(_) => {
                    os_error("[Errno 106] Transport endpoint is already connected")
                }
                _ => os_error("[Errno 95] Operation not supported"),
            };
        }
    }
    let address = match address_argument(address_arg) {
        Ok(address) => address,
        Err(err) => return err,
    };
    let snapshot = {
        let mut inner = state.lock();
        if inner.closed {
            return descriptor_error();
        }
        match &inner.kind {
            SocketKind::Datagram(_) => {}
            SocketKind::Unbound => {}
            _ => return os_error("[Errno 95] Operation not supported"),
        }
        if let Err(error) = ensure_datagram_bound(&mut inner) {
            return io_error(error);
        }
        let family = inner.family;
        let timeout = inner.timeout;
        let fast = timeout == Some(Duration::ZERO)
            && flags == 0
            && matches!(&inner.kind, SocketKind::Datagram(Some(_)));
        if fast {
            Ok((None, family, timeout))
        } else {
            match &inner.kind {
                SocketKind::Datagram(Some(udp)) => udp
                    .try_clone()
                    .map(|copy| (Some(copy), family, timeout))
                    .map_err(io_error),
                _ => Err(invalid_argument_error()),
            }
        }
    };
    let (udp, family, timeout) = match snapshot {
        Ok(snapshot) => snapshot,
        Err(err) => return err,
    };
    let addrs = match resolve(&address.host, address.port, family) {
        Ok(addrs) => addrs,
        Err(error) => return io_error(error),
    };
    let addr = scope_address(addrs[0], address.scope_id);
    if flags != 0 {
        return os_error("[Errno 95] sendto() flags are not supported");
    }
    let Some(udp) = udp else {
        #[cfg(unix)]
        {
            match fast_send_to(state, data, addr) {
                FastResult::Slow => {}
                FastResult::Closed => return descriptor_error(),
                FastResult::Pending => return NONE,
                FastResult::Ok(written) => return encode_int(written as i64),
                FastResult::Err(error) => {
                    return map_net_error(error, Some(Duration::ZERO));
                }
            }
        }
        let fallback = {
            let inner = state.lock();
            if inner.closed {
                return descriptor_error();
            }
            match &inner.kind {
                SocketKind::Datagram(Some(udp)) => udp
                    .try_clone()
                    .map(|copy| (copy, inner.timeout))
                    .map_err(io_error),
                SocketKind::Datagram(None) => Err(io_error(not_connected_io())),
                _ => Err(os_error("[Errno 95] Operation not supported")),
            }
        };
        let (udp, timeout) = match fallback {
            Ok(snapshot) => snapshot,
            Err(err) => return err,
        };
        if let Err(err) = prepare_udp(&udp, timeout, false) {
            return err;
        }
        let data = data.to_vec();
        let result = parked(timeout, || udp.send_to(&data, addr));
        return match result {
            Ok(written) => encode_int(written as i64),
            Err(error) => map_net_error(error, timeout),
        };
    };
    if let Err(err) = prepare_udp(&udp, timeout, false) {
        return err;
    }
    let data = data.to_vec();
    let result = parked(timeout, || udp.send_to(&data, addr));
    match result {
        Ok(written) => encode_int(written as i64),
        Err(error) => map_net_error(error, timeout),
    }
}

/// Receives one datagram into an uninitialized buffer without zeroing it.
#[cfg(unix)]
fn recv_from_uninit_udp(
    udp: &UdpSocket,
    size: usize,
    timeout: Option<Duration>,
) -> io::Result<(Vec<u8>, SocketAddr)> {
    let fd = raw_fd_udp(udp);
    let os_flags = if timeout == Some(Duration::ZERO) {
        libc::MSG_DONTWAIT
    } else {
        0
    };
    let mut buffer = Vec::with_capacity(size);
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let result = parked(timeout, || {
        let spare = buffer.spare_capacity_mut();
        // SAFETY: `spare` provides `size` writable uninitialized bytes,
        // `storage`/`length` are valid out-parameters and `fd` is open.
        let result = unsafe {
            libc::recvfrom(
                fd,
                spare.as_mut_ptr() as *mut libc::c_void,
                size,
                os_flags,
                &mut storage as *mut _ as *mut libc::sockaddr,
                &mut length,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        let read = result as usize;
        // SAFETY: the kernel initialized exactly `read` bytes.
        unsafe { buffer.set_len(read) };
        Ok(())
    });
    match result {
        Ok(()) => {
            let addr = decode_socket_addr(&storage, length)?;
            Ok((buffer, addr))
        }
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
fn recv_from_uninit_udp(
    udp: &UdpSocket,
    size: usize,
    timeout: Option<Duration>,
) -> io::Result<(Vec<u8>, SocketAddr)> {
    let mut buffer = vec![0u8; size];
    let result = parked(timeout, || udp.recv_from(&mut buffer));
    match result {
        Ok((read, addr)) => {
            buffer.truncate(read);
            Ok((buffer, addr))
        }
        Err(error) => Err(error),
    }
}

fn recv_from(state: &SocketState, args: &[i64]) -> i64 {
    let flags = match flags_value(args) {
        Ok(flags) => flags,
        Err(err) => return err,
    };
    if flags != 0 {
        return os_error("[Errno 95] recvfrom() flags are not supported");
    }
    let size = match int_argument(args[0], "buffersize") {
        Ok(size) => size,
        Err(err) => return err,
    };
    let size = match usize::try_from(size) {
        Ok(size) => size,
        Err(_) => return value_error("negative buffersize in recvfrom"),
    };
    #[cfg(unix)]
    {
        match fast_status(state, FastKinds::Datagram) {
            FastStatus::Closed => return descriptor_error(),
            FastStatus::Ready => match fast_recv_from(state, size) {
                FastResult::Slow => {}
                FastResult::Closed => return descriptor_error(),
                FastResult::Pending => return NONE,
                FastResult::Ok((buffer, addr)) => {
                    let data = value::bytes_new(buffer);
                    return value::tuple_new(vec![data, tuple_addr(addr)]);
                }
                FastResult::Err(error) => {
                    return map_net_error(error, Some(Duration::ZERO));
                }
            },
            FastStatus::Slow => {}
        }
    }
    let snapshot = {
        let inner = state.lock();
        if inner.closed {
            return descriptor_error();
        }
        match &inner.kind {
            SocketKind::Datagram(Some(udp)) => udp
                .try_clone()
                .map(|copy| (copy, inner.timeout))
                .map_err(io_error),
            SocketKind::Datagram(None) => Err(io_error(not_connected_io())),
            _ => Err(os_error("[Errno 95] Operation not supported")),
        }
    };
    let (udp, timeout) = match snapshot {
        Ok(snapshot) => snapshot,
        Err(err) => return err,
    };
    if let Err(err) = prepare_udp(&udp, timeout, true) {
        return err;
    }
    match recv_from_uninit_udp(&udp, size, timeout) {
        Ok((buffer, addr)) => {
            let data = value::bytes_new(buffer);
            value::tuple_new(vec![data, tuple_addr(addr)])
        }
        Err(error) => map_net_error(error, timeout),
    }
}

fn shutdown(state: &SocketState, how: i64) -> i64 {
    // `how` is a tagged Python integer, not a raw immediate; decode it before
    // matching the SHUT_* constants.
    let Some(how) = value::as_integer(how) else {
        return type_error("how must be an integer");
    };
    let mode = match how {
        SHUT_RD => std::net::Shutdown::Read,
        SHUT_WR => std::net::Shutdown::Write,
        SHUT_RDWR => std::net::Shutdown::Both,
        _ => return invalid_argument_error(),
    };
    // TLS sessions are moved out for the call, as with read/write.
    let tls = {
        let mut inner = state.lock();
        if inner.closed {
            return descriptor_error();
        }
        if matches!(&inner.kind, SocketKind::Tls(_)) {
            match std::mem::replace(&mut inner.kind, SocketKind::Busy) {
                SocketKind::Tls(Some(tls)) => Some((tls, inner.timeout)),
                other => {
                    inner.kind = other;
                    return os_error("[Errno 95] Operation not supported");
                }
            }
        } else {
            None
        }
    };
    if let Some((mut tls, timeout)) = tls {
        tls.conn.send_close_notify();
        let result = parked(timeout, || tls.flush());
        let _ = tls.tcp.shutdown(mode);
        restore_tls(state, tls);
        return match result {
            Ok(()) => NONE,
            Err(error) => io_error(error),
        };
    }
    let outcome = {
        let inner = state.lock();
        if inner.closed {
            Err(None)
        } else {
            match &inner.kind {
                SocketKind::Stream(stream) | SocketKind::Connecting(stream) => {
                    stream.shutdown(mode).map_err(Some)
                }
                SocketKind::Datagram(_) => Err(Some(io::Error::from_raw_os_error(95))),
                _ => Err(Some(not_connected_io())),
            }
        }
    };
    match outcome {
        Ok(()) => NONE,
        Err(None) => descriptor_error(),
        Err(Some(error)) => io_error(error),
    }
}

fn getsockname(state: &SocketState) -> i64 {
    let unix = {
        let inner = state.lock();
        inner.family == AF_UNIX
    };
    if unix {
        return getsockname_unix(state);
    }
    let result: Result<SocketAddr, Option<io::Error>> = {
        let inner = state.lock();
        if inner.closed {
            Err(None)
        } else {
            match &inner.kind {
                SocketKind::Unbound | SocketKind::Datagram(None) => {
                    if inner.family == AF_INET6 {
                        Ok(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)))
                    } else {
                        Ok(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
                    }
                }
                SocketKind::Listener(listener) | SocketKind::TlsListener(listener, _) => {
                    listener.local_addr().map_err(Some)
                }
                SocketKind::Stream(stream) | SocketKind::Connecting(stream) => {
                    stream.local_addr().map_err(Some)
                }
                SocketKind::Datagram(Some(udp)) => udp.local_addr().map_err(Some),
                SocketKind::Tls(Some(tls)) => tls.tcp.local_addr().map_err(Some),
                SocketKind::Tls(None) | SocketKind::Busy => Err(Some(not_connected_io())),
            }
        }
    };
    match result {
        Ok(addr) => tuple_addr(addr),
        Err(None) => descriptor_error(),
        Err(Some(error)) => io_error(error),
    }
}

/// `getsockname()` for an `AF_UNIX` socket: queries the live descriptor so
/// bound listeners and connected streams report their kernel-assigned name.
#[cfg(unix)]
fn getsockname_unix(state: &SocketState) -> i64 {
    let result: Result<Vec<u8>, Option<io::Error>> = {
        let inner = state.lock();
        if inner.closed {
            Err(None)
        } else if let Some(fd) = inner.fd() {
            unix_name_bytes(fd, false).map_err(Some)
        } else if matches!(&inner.kind, SocketKind::Unbound) {
            Ok(Vec::new())
        } else {
            Err(Some(not_connected_io()))
        }
    };
    match result {
        Ok(raw) => unix_name_value(raw),
        Err(None) => descriptor_error(),
        Err(Some(error)) => io_error(error),
    }
}

#[cfg(not(unix))]
fn getsockname_unix(_state: &SocketState) -> i64 {
    os_error("[Errno 95] Operation not supported")
}

/// `getpeername()` for an `AF_UNIX` socket: returns the peer path/abstract
/// name, or `ENOTCONN` when no peer is connected.
#[cfg(unix)]
fn getpeername_unix(state: &SocketState) -> i64 {
    let result: Result<Vec<u8>, Option<io::Error>> = {
        let inner = state.lock();
        if inner.closed {
            Err(None)
        } else if let Some(fd) = inner.fd() {
            unix_name_bytes(fd, true).map_err(Some)
        } else {
            Err(Some(not_connected_io()))
        }
    };
    match result {
        Ok(raw) => unix_name_value(raw),
        Err(None) => descriptor_error(),
        Err(Some(error)) => io_error(error),
    }
}

#[cfg(not(unix))]
fn getpeername_unix(_state: &SocketState) -> i64 {
    os_error("[Errno 95] Operation not supported")
}

fn getpeername(state: &SocketState) -> i64 {
    let unix = {
        let inner = state.lock();
        inner.family == AF_UNIX
    };
    if unix {
        return getpeername_unix(state);
    }
    let result: Result<SocketAddr, Option<io::Error>> = {
        let inner = state.lock();
        if inner.closed {
            Err(None)
        } else {
            match &inner.kind {
                SocketKind::Stream(stream) | SocketKind::Connecting(stream) => {
                    stream.peer_addr().map_err(Some)
                }
                SocketKind::Datagram(Some(udp)) => udp.peer_addr().map_err(Some),
                SocketKind::Tls(Some(tls)) => tls.tcp.peer_addr().map_err(Some),
                SocketKind::Tls(None) | SocketKind::Busy => Err(Some(not_connected_io())),
                _ => Err(Some(not_connected_io())),
            }
        }
    };
    match result {
        Ok(addr) => tuple_addr(addr),
        Err(None) => descriptor_error(),
        Err(Some(error)) => io_error(error),
    }
}

fn detach(state: &SocketState) -> i64 {
    let mut inner = state.lock();
    if inner.closed {
        return descriptor_error();
    }
    let kind = std::mem::replace(&mut inner.kind, SocketKind::Unbound);
    let fd = match kind {
        #[cfg(unix)]
        SocketKind::Listener(listener) | SocketKind::TlsListener(listener, _) => {
            use std::os::unix::io::IntoRawFd;
            listener.into_raw_fd()
        }
        #[cfg(not(unix))]
        SocketKind::Listener(_) | SocketKind::TlsListener(..) => -1,
        #[cfg(unix)]
        SocketKind::Stream(stream) | SocketKind::Connecting(stream) => {
            use std::os::unix::io::IntoRawFd;
            stream.into_raw_fd()
        }
        #[cfg(not(unix))]
        SocketKind::Stream(_) | SocketKind::Connecting(_) => -1,
        #[cfg(unix)]
        SocketKind::Datagram(Some(udp)) => {
            use std::os::unix::io::IntoRawFd;
            udp.into_raw_fd()
        }
        #[cfg(not(unix))]
        SocketKind::Datagram(Some(_)) => -1,
        // An unbound socket detaches the descriptor opened at construction.
        SocketKind::Datagram(None) | SocketKind::Unbound => {
            #[cfg(unix)]
            {
                inner.take_raw_fd().unwrap_or(-1)
            }
            #[cfg(not(unix))]
            {
                -1
            }
        }
        SocketKind::Tls(Some(tls)) => {
            #[cfg(unix)]
            {
                use std::os::unix::io::IntoRawFd;
                let TlsStream { tcp, .. } = *tls;
                tcp.into_raw_fd()
            }
            #[cfg(not(unix))]
            {
                let _ = tls;
                -1
            }
        }
        other @ (SocketKind::Tls(None) | SocketKind::Busy) => {
            inner.kind = other;
            return blocking_error();
        }
    };
    inner.closed = true;
    if fd < 0 {
        return descriptor_error();
    }
    encode_int(fd as i64)
}

fn duplicate(state: &SocketState) -> i64 {
    let snapshot = {
        let inner = state.lock();
        if inner.closed {
            return descriptor_error();
        }
        let kind = match &inner.kind {
            SocketKind::Unbound => SocketKind::Unbound,
            SocketKind::Listener(listener) => match listener.try_clone() {
                Ok(copy) => SocketKind::Listener(copy),
                Err(error) => return io_error(error),
            },
            SocketKind::TlsListener(listener, config) => match listener.try_clone() {
                Ok(copy) => SocketKind::TlsListener(copy, Arc::clone(config)),
                Err(error) => return io_error(error),
            },
            SocketKind::Stream(stream) => match stream.try_clone() {
                Ok(copy) => SocketKind::Stream(copy),
                Err(error) => return io_error(error),
            },
            SocketKind::Connecting(stream) => match stream.try_clone() {
                Ok(copy) => SocketKind::Connecting(copy),
                Err(error) => return io_error(error),
            },
            SocketKind::Datagram(Some(udp)) => match udp.try_clone() {
                Ok(copy) => SocketKind::Datagram(Some(copy)),
                Err(error) => return io_error(error),
            },
            SocketKind::Datagram(None) => SocketKind::Datagram(None),
            SocketKind::Tls(Some(_)) | SocketKind::Tls(None) => {
                return os_error("[Errno 95] Operation not supported for TLS sockets")
            }
            SocketKind::Busy => return blocking_error(),
        };
        // An unbound socket duplicates its eagerly opened descriptor; the
        // bound/connected kinds already cloned their own descriptor above.
        #[cfg(unix)]
        let raw = if matches!(&inner.kind, SocketKind::Unbound | SocketKind::Datagram(None)) {
            match &inner.raw {
                Some(fd) => match fd.try_clone() {
                    Ok(copy) => Some(copy),
                    Err(error) => return io_error(error),
                },
                None => None,
            }
        } else {
            None
        };
        #[cfg(not(unix))]
        let raw = ();
        (
            kind,
            inner.family,
            inner.sock_type,
            inner.timeout,
            inner.options.clone(),
            raw,
        )
    };
    let (kind, family, sock_type, timeout, options, raw) = snapshot;
    let copy = SocketInner {
        kind,
        family,
        sock_type,
        timeout,
        closed: false,
        options,
        raw,
    };
    allocate_socket(SocketState::from_inner(copy))
}

fn unwrap_tls(_obj: i64, state: &SocketState) -> i64 {
    let taken = {
        let mut inner = state.lock();
        if inner.closed {
            return descriptor_error();
        }
        let timeout = inner.timeout;
        match std::mem::replace(&mut inner.kind, SocketKind::Busy) {
            SocketKind::Tls(Some(tls)) => Some((tls, timeout)),
            other => {
                inner.kind = other;
                None
            }
        }
    };
    let Some((mut tls, timeout)) = taken else {
        return os_error("[Errno 95] Socket is not a TLS socket");
    };
    tls.conn.send_close_notify();
    let _ = parked(timeout, || tls.flush());
    let TlsStream { tcp, .. } = *tls;
    let mut inner = state.lock();
    if !inner.closed && matches!(&inner.kind, SocketKind::Busy) {
        inner.kind = SocketKind::Stream(tcp);
    }
    NONE
}

// -------------------------------------------------------------------------
// TLS (client side)
// -------------------------------------------------------------------------

/// A verifier used for `CERT_NONE`: it accepts any certificate but still
/// verifies handshake signatures, so `SOCK_STREAM` framing is authentic.
#[derive(Debug)]
struct NoCertificateVerification(Arc<CryptoProvider>);

impl ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn tls_io_error(error: rustls::Error) -> io::Error {
    if matches!(error, rustls::Error::InvalidCertificate(_)) {
        return io::Error::other(format!("[SSL: CERTIFICATE_VERIFY_FAILED] {error}"));
    }
    io::Error::other(format!("[SSL] {error}"))
}

impl TlsStream {
    /// Drives the handshake until rustls stops handshaking.
    fn handshake(&mut self) -> io::Result<()> {
        while self.conn.is_handshaking() {
            while self.conn.wants_write() {
                self.conn.write_tls(&mut self.tcp)?;
            }
            if self.conn.wants_read() {
                if self.conn.read_tls(&mut self.tcp)? == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "peer closed during the TLS handshake",
                    ));
                }
                if let Err(error) = self.conn.process_new_packets() {
                    // rustls queues a fatal alert on protocol/verification
                    // errors; send it before the caller closes the socket so
                    // the peer does not wait for a Finished that will never
                    // arrive.
                    let _ = self.flush();
                    return Err(tls_io_error(error));
                }
            }
        }
        self.flush()
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.tcp)?;
        }
        Ok(())
    }

    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // A previous `write` may have left records buffered; flush them before
        // waiting for the peer (ignoring a non-blocking stall is not possible:
        // the caller must retry, matching SSLWantWrite semantics).
        if self.conn.wants_write() {
            self.flush()?;
        }
        loop {
            match self.conn.reader().read(buffer) {
                Ok(0) => return Ok(0),
                Ok(read) => return Ok(read),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
            if self.conn.wants_read() {
                if self.conn.read_tls(&mut self.tcp)? == 0 {
                    // EOF: let `process_new_packets` update the reader state so
                    // the next `read` reports close_notify or unexpected EOF.
                    self.conn.process_new_packets().map_err(tls_io_error)?;
                } else {
                    self.conn.process_new_packets().map_err(tls_io_error)?;
                }
                continue;
            }
            return Ok(0);
        }
    }

    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        // Flush bytes buffered by an earlier call before accepting more, so a
        // non-blocking retry can never duplicate application data.
        self.flush()?;
        let written = self.conn.writer().write(data)?;
        match self.flush() {
            Ok(()) => Ok(written),
            // The record is already accepted into rustls' outbound buffer; the
            // next call flushes it. Reporting success avoids a retry that would
            // duplicate the plaintext.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(written)
            }
            Err(error) => Err(error),
        }
    }
}

/// The negotiated TLS protocol version, as CPython's `SSLSocket.version()`.
fn tls_version_name(version: rustls::ProtocolVersion) -> &'static str {
    match version {
        rustls::ProtocolVersion::TLSv1_3 => "TLSv1.3",
        rustls::ProtocolVersion::TLSv1_2 => "TLSv1.2",
        rustls::ProtocolVersion::TLSv1_1 => "TLSv1.1",
        rustls::ProtocolVersion::TLSv1_0 => "TLSv1",
        rustls::ProtocolVersion::SSLv3 => "SSLv3",
        _ => "TLSv1.3",
    }
}

fn tls_not_tls_socket() -> i64 {
    os_error("[Errno 95] Socket is not a TLS socket")
}

fn tls_peer_cert(state: &SocketState, binary: bool) -> i64 {
    let certificate = {
        let inner = state.lock();
        match &inner.kind {
            SocketKind::Tls(Some(tls)) => tls
                .conn
                .peer_certificates()
                .and_then(|certs| certs.first())
                .map(|certificate| certificate.as_ref().to_vec()),
            _ => return tls_not_tls_socket(),
        }
    };
    match certificate {
        Some(der) if binary => value::bytes_new(der),
        // The X.509 subject/issuer fields are not parsed by this runtime; the
        // DER form above is the portable accessor (CPython's dict form is a
        // decoded view of the same certificate).
        Some(_) => value::dict_new(Vec::new()),
        None => NONE,
    }
}

fn tls_version(state: &SocketState) -> i64 {
    let version = {
        let inner = state.lock();
        match &inner.kind {
            SocketKind::Tls(Some(tls)) => tls.conn.protocol_version(),
            _ => return tls_not_tls_socket(),
        }
    };
    match version {
        Some(version) => value::str_alloc(tls_version_name(version).to_string()),
        None => NONE,
    }
}

fn tls_cipher(state: &SocketState) -> i64 {
    let (name, version, bits) = {
        let inner = state.lock();
        match &inner.kind {
            SocketKind::Tls(Some(tls)) => {
                let Some(suite) = tls.conn.negotiated_cipher_suite() else {
                    return NONE;
                };
                let name = format!("{:?}", suite.suite());
                let version = tls
                    .conn
                    .protocol_version()
                    .map(tls_version_name)
                    .unwrap_or("TLSv1.3");
                let bits: i64 = if name.contains("256") || name.contains("CHACHA20") {
                    256
                } else {
                    128
                };
                (name, version, bits)
            }
            _ => return tls_not_tls_socket(),
        }
    };
    value::tuple_new(vec![
        value::str_alloc(name),
        value::str_alloc(version.to_string()),
        encode_int(bits),
    ])
}

fn tls_selected_alpn(state: &SocketState) -> i64 {
    let protocol = {
        let inner = state.lock();
        match &inner.kind {
            SocketKind::Tls(Some(tls)) => tls.conn.alpn_protocol().map(|bytes| bytes.to_vec()),
            _ => return tls_not_tls_socket(),
        }
    };
    match protocol {
        Some(bytes) => value::bytes_new(bytes),
        None => NONE,
    }
}

fn parse_pem_certificates(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut certificates: Vec<Vec<u8>> = CertificateDer::pem_slice_iter(bytes)
        .filter_map(Result::ok)
        .map(|certificate| certificate.as_ref().to_vec())
        .collect();
    // `ssl.load_verify_locations(cadata=...)` also accepts raw DER bytes.
    if certificates.is_empty()
        && !bytes.is_empty()
        && !bytes.windows(11).any(|w| w == &b"-----BEGIN "[..])
    {
        certificates.push(bytes.to_vec());
    }
    certificates
}

fn parse_certificate_file(path: &str) -> Result<Vec<Vec<u8>>, i64> {
    let bytes = std::fs::read(path).map_err(io_error)?;
    let certificates: Vec<Vec<u8>> = CertificateDer::pem_slice_iter(&bytes)
        .filter_map(Result::ok)
        .map(|certificate| certificate.as_ref().to_vec())
        .collect();
    if certificates.is_empty() {
        return Err(ssl_error(&format!("no certificates found in {path}")));
    }
    Ok(certificates)
}

fn context_attr(ctx: i64, name: &str) -> Option<i64> {
    value::instance_attr(ctx, name)
}

fn context_int(ctx: i64, name: &str, default: i64) -> i64 {
    context_attr(ctx, name)
        .and_then(value::as_integer)
        .unwrap_or(default)
}

fn context_bool(ctx: i64, name: &str, default: bool) -> bool {
    context_attr(ctx, name)
        .map(value::truthy)
        .unwrap_or(default)
}

fn set_context_attr(ctx: i64, name: &str, value: i64) {
    value::instance_setattr(ctx, name.to_string(), value);
}

/// Stored `verify_mode` (`CERT_*`) of a context instance.
fn context_verify_mode(ctx: i64) -> i64 {
    context_int(ctx, "_verify_mode", CERT_NONE)
}

/// Stored `check_hostname` flag of a context instance.
fn context_check_hostname(ctx: i64) -> bool {
    context_bool(ctx, "_check_hostname", false)
}

/// Stored `protocol` selector of a context instance.
fn context_protocol(ctx: i64) -> i64 {
    context_int(ctx, "_protocol", PROTOCOL_TLS)
}

/// ALPN protocol names configured through `set_alpn_protocols`.
fn context_alpn(ctx: i64) -> Vec<Vec<u8>> {
    let mut protocols = Vec::new();
    if let Some(items) = context_attr(ctx, "_alpn").and_then(value::as_list) {
        for &item in items {
            if let Some(bytes) = value::as_bytes(item) {
                protocols.push(bytes.to_vec());
            }
        }
    }
    protocols
}

/// Applies CPython's `verify_mode` rules: only `CERT_NONE`, `CERT_OPTIONAL`
/// and `CERT_REQUIRED` are accepted, and `CERT_NONE` is rejected while
/// host-name checking is enabled.
fn set_context_verify_mode(ctx: i64, mode: i64) -> Result<(), i64> {
    if !matches!(mode, CERT_NONE | CERT_OPTIONAL | CERT_REQUIRED) {
        return Err(value_error("invalid verify_mode"));
    }
    if mode == CERT_NONE && context_check_hostname(ctx) {
        return Err(value_error(
            "Cannot set verify_mode to CERT_NONE when check_hostname is enabled.",
        ));
    }
    set_context_attr(ctx, "_verify_mode", encode_int(mode));
    Ok(())
}

/// Applies CPython's `check_hostname` rules: enabling it while `verify_mode`
/// is `CERT_NONE` is rejected.
fn set_context_check_hostname(ctx: i64, enabled: bool) -> Result<(), i64> {
    if enabled && context_verify_mode(ctx) == CERT_NONE {
        return Err(value_error(
            "Cannot set check_hostname to True when verify_mode is CERT_NONE",
        ));
    }
    set_context_attr(ctx, "_check_hostname", value::bool_value(enabled));
    Ok(())
}

/// The purpose selector passed to `create_default_context()` /
/// `_create_stdlib_context()`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PurposeKind {
    ServerAuth,
    ClientAuth,
}

/// `ssl.Purpose`: the X.509 extended-key-usage selectors the stdlib passes
/// when it builds a context.
fn purpose_class() -> i64 {
    if let Some(class) = globals::registry_get("ssl.Purpose") {
        return class;
    }
    let class = value::class_new("Purpose".to_string(), NONE, Vec::new());
    globals::registry_set("ssl.Purpose", class);
    let server = purpose_member(class, PurposeKind::ServerAuth);
    let client = purpose_member(class, PurposeKind::ClientAuth);
    value::class_set_attr(class, "SERVER_AUTH".to_string(), server);
    value::class_set_attr(class, "CLIENT_AUTH".to_string(), client);
    class
}

fn purpose_member(class: i64, kind: PurposeKind) -> i64 {
    let key = match kind {
        PurposeKind::ServerAuth => "ssl.Purpose.SERVER_AUTH",
        PurposeKind::ClientAuth => "ssl.Purpose.CLIENT_AUTH",
    };
    if let Some(member) = globals::registry_get(key) {
        return member;
    }
    let (shortname, longname, oid) = match kind {
        PurposeKind::ServerAuth => (
            "serverAuth",
            "TLS Web Server Authentication",
            "1.3.6.1.5.5.7.3.1",
        ),
        PurposeKind::ClientAuth => (
            "clientAuth",
            "TLS Web Client Authentication",
            "1.3.6.1.5.5.7.3.2",
        ),
    };
    let member = value::instance_new(class);
    set_context_attr(member, "shortname", value::str_alloc(shortname.to_string()));
    set_context_attr(member, "longname", value::str_alloc(longname.to_string()));
    set_context_attr(member, "oid", value::str_alloc(oid.to_string()));
    globals::registry_set(key, member);
    member
}

/// Decodes a `purpose` argument: `None` means `Purpose.SERVER_AUTH`, and a
/// value that is not one of the two `Purpose` members is rejected like
/// CPython's `isinstance(purpose, _ASN1Object)` check.
fn purpose_argument(purpose: i64) -> Result<PurposeKind, i64> {
    if purpose == NONE {
        return Ok(PurposeKind::ServerAuth);
    }
    let class = purpose_class();
    if purpose == purpose_member(class, PurposeKind::ServerAuth) {
        return Ok(PurposeKind::ServerAuth);
    }
    if purpose == purpose_member(class, PurposeKind::ClientAuth) {
        return Ok(PurposeKind::ClientAuth);
    }
    Err(type_error(&format!(
        "purpose must be a Purpose member, not {}",
        value::type_name(purpose)
    )))
}

/// Wraps a native entry point as a class-method value.
fn ssl_method(entry: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
    value::function_new(entry as *const () as usize, arity, name.to_string())
}

/// Wraps a native entry point whose argument count is dynamic (the first
/// element of the argument buffer is the tagged count).
fn ssl_varargs_method(entry: extern "C" fn(*const i64) -> i64, name: &str) -> i64 {
    value::function_new_with_flags(
        entry as *const () as usize,
        1,
        name.to_string(),
        value::FUNCTION_FLAG_VARARGS,
    )
}

extern "C" fn verify_mode_get(argv: *const i64) -> i64 {
    // SAFETY: a bound method call passes `self` first.
    let ctx = unsafe { *argv };
    encode_int(context_verify_mode(ctx))
}

extern "C" fn verify_mode_set(argv: *const i64) -> i64 {
    // SAFETY: an assignment through a property passes `self` and the value.
    let ctx = unsafe { *argv };
    let new_value = unsafe { *argv.add(1) };
    let Some(mode) = value::as_integer(new_value) else {
        return type_error("verify_mode must be an integer");
    };
    match set_context_verify_mode(ctx, mode) {
        Ok(()) => NONE,
        Err(err) => err,
    }
}

extern "C" fn check_hostname_get(argv: *const i64) -> i64 {
    // SAFETY: a bound method call passes `self` first.
    let ctx = unsafe { *argv };
    value::bool_value(context_check_hostname(ctx))
}

extern "C" fn check_hostname_set(argv: *const i64) -> i64 {
    // SAFETY: an assignment through a property passes `self` and the value.
    let ctx = unsafe { *argv };
    let enabled = value::truthy(unsafe { *argv.add(1) });
    match set_context_check_hostname(ctx, enabled) {
        Ok(()) => NONE,
        Err(err) => err,
    }
}

/// `SSLContext.minimum_version`: the lowest accepted protocol as a
/// `TLSVersion` value. Hydro omits the `_ssl._SSLContext` defaults only when a
/// context was built by hand, so the stored attribute carries CPython's
/// default (`TLSv1_2`) from [`ssl_context`].
extern "C" fn minimum_version_get(argv: *const i64) -> i64 {
    // SAFETY: a bound method call passes `self` first.
    let ctx = unsafe { *argv };
    encode_int(context_int(ctx, "_minimum_version", 0x303))
}

extern "C" fn minimum_version_set(argv: *const i64) -> i64 {
    // SAFETY: an assignment through a property passes `self` and the value.
    let ctx = unsafe { *argv };
    let Some(version) = value::as_integer(unsafe { *argv.add(1) }) else {
        return type_error("minimum_version must be an integer");
    };
    set_context_attr(ctx, "_minimum_version", encode_int(version));
    NONE
}

/// `SSLContext.maximum_version`: the highest accepted protocol as a
/// `TLSVersion` value, defaulting to `MAXIMUM_SUPPORTED`.
extern "C" fn maximum_version_get(argv: *const i64) -> i64 {
    // SAFETY: a bound method call passes `self` first.
    let ctx = unsafe { *argv };
    encode_int(context_int(ctx, "_maximum_version", -1))
}

extern "C" fn maximum_version_set(argv: *const i64) -> i64 {
    // SAFETY: an assignment through a property passes `self` and the value.
    let ctx = unsafe { *argv };
    let Some(version) = value::as_integer(unsafe { *argv.add(1) }) else {
        return type_error("maximum_version must be an integer");
    };
    set_context_attr(ctx, "_maximum_version", encode_int(version));
    NONE
}

extern "C" fn post_handshake_auth_get(argv: *const i64) -> i64 {
    // SAFETY: a bound method call passes `self` first.
    let ctx = unsafe { *argv };
    value::bool_value(context_bool(ctx, "_post_handshake_auth", false))
}

extern "C" fn post_handshake_auth_set(argv: *const i64) -> i64 {
    // SAFETY: an assignment through a property passes `self` and the value.
    let ctx = unsafe { *argv };
    let enabled = value::truthy(unsafe { *argv.add(1) });
    set_context_attr(ctx, "_post_handshake_auth", value::bool_value(enabled));
    NONE
}

extern "C" fn protocol_get(argv: *const i64) -> i64 {
    // SAFETY: a bound method call passes `self` first.
    let ctx = unsafe { *argv };
    encode_int(context_protocol(ctx))
}

extern "C" fn options_get(argv: *const i64) -> i64 {
    // SAFETY: a bound method call passes `self` first.
    let ctx = unsafe { *argv };
    encode_int(context_int(ctx, "_options", OP_ALL))
}

extern "C" fn options_set(argv: *const i64) -> i64 {
    // SAFETY: an assignment through a property passes `self` and the value.
    let ctx = unsafe { *argv };
    let Some(options) = value::as_integer(unsafe { *argv.add(1) }) else {
        return type_error("options must be an integer");
    };
    set_context_attr(ctx, "_options", encode_int(options));
    NONE
}

/// `SSLContext.set_alpn_protocols(protocols)`: stores the names handed to
/// rustls for the client hello. CPython's Python-level wrapper accepts
/// ASCII strings, so both `str` and `bytes` items are accepted here.
extern "C" fn set_alpn_protocols(argv: *const i64) -> i64 {
    // SAFETY: a bound method call passes `self` then the sequence.
    let ctx = unsafe { *argv };
    let protocols = unsafe { *argv.add(1) };
    let items = value::as_list(protocols)
        .or_else(|| value::as_tuple(protocols))
        .map(|items| items.to_vec());
    let Some(items) = items else {
        return type_error(&format!(
            "set_alpn_protocols() argument must be a sequence, not {}",
            value::type_name(protocols)
        ));
    };
    let mut encoded: Vec<Vec<u8>> = Vec::with_capacity(items.len());
    for item in items {
        let bytes = if let Some(text) = value::as_str(item) {
            if !text.is_ascii() {
                return exc::raise_with_message(
                    UNICODE_ERROR,
                    "'ascii' codec can't encode non-ASCII ALPN protocol name",
                );
            }
            text.as_bytes().to_vec()
        } else if let Some(bytes) = value::as_bytes(item) {
            bytes.to_vec()
        } else {
            return type_error(&format!(
                "protocol name must be str or bytes, not {}",
                value::type_name(item)
            ));
        };
        if bytes.is_empty() || bytes.len() > ALPN_MAX_LENGTH {
            return ssl_error("ALPN protocols must be 1 to 255 in length");
        }
        encoded.push(bytes);
    }
    let stored: Vec<i64> = encoded.into_iter().map(value::bytes_new).collect();
    set_context_attr(ctx, "_alpn", value::list_new(stored));
    NONE
}

/// `SSLContext.load_default_certs(purpose=Purpose.SERVER_AUTH)`: marks the
/// Mozilla (webpki) trust anchors as enabled. rustls ships one trust store,
/// so the purpose only validates the selector.
extern "C" fn load_default_certs(argv: *const i64) -> i64 {
    // A dynamic (varargs) wrapper receives the tagged argument count first.
    // SAFETY: the caller supplies the count followed by the arguments.
    let count = value::as_integer(unsafe { *argv }).unwrap_or(1);
    if count > 2 {
        return type_error(&format!(
            "load_default_certs() takes at most 2 arguments ({count} given)"
        ));
    }
    let ctx = unsafe { *argv.add(1) };
    let purpose = if count > 1 {
        unsafe { *argv.add(2) }
    } else {
        NONE
    };
    match purpose_argument(purpose) {
        Ok(_) => {
            set_context_attr(ctx, "_default_roots", value::TRUE);
            NONE
        }
        Err(err) => err,
    }
}

/// The cached `ssl.SSLContext` class shared by every context instance.
pub(crate) fn ssl_context_class() -> i64 {
    if let Some(class) = globals::registry_get("ssl.SSLContext") {
        return class;
    }
    let methods = vec![
        (
            "wrap_socket".to_string(),
            value::native_function_new("ssl", "_ssl_context_wrap_socket", 4),
            MethodKind::Normal,
        ),
        (
            "load_verify_locations".to_string(),
            value::native_function_new("ssl", "_ssl_context_load_verify_locations", 4),
            MethodKind::Normal,
        ),
        (
            "load_cert_chain".to_string(),
            value::native_function_new("ssl", "_ssl_context_load_cert_chain", 4),
            MethodKind::Normal,
        ),
        (
            "set_ciphers".to_string(),
            value::native_function_new("ssl", "_ssl_context_set_ciphers", 2),
            MethodKind::Normal,
        ),
        (
            "load_default_certs".to_string(),
            ssl_varargs_method(load_default_certs, "load_default_certs"),
            MethodKind::Normal,
        ),
        (
            "set_alpn_protocols".to_string(),
            ssl_method(set_alpn_protocols, 2, "set_alpn_protocols"),
            MethodKind::Normal,
        ),
        (
            "wrap_bio".to_string(),
            ssl_varargs_method(wrap_bio_entry, "wrap_bio"),
            MethodKind::Normal,
        ),
    ];
    let mut attrs = vec![
        (
            "verify_mode".to_string(),
            value::property_new(
                ssl_method(verify_mode_get, 1, "verify_mode"),
                ssl_method(verify_mode_set, 2, "verify_mode"),
                NONE,
            ),
        ),
        (
            "check_hostname".to_string(),
            value::property_new(
                ssl_method(check_hostname_get, 1, "check_hostname"),
                ssl_method(check_hostname_set, 2, "check_hostname"),
                NONE,
            ),
        ),
        (
            "minimum_version".to_string(),
            value::property_new(
                ssl_method(minimum_version_get, 1, "minimum_version"),
                ssl_method(minimum_version_set, 2, "minimum_version"),
                NONE,
            ),
        ),
        (
            "maximum_version".to_string(),
            value::property_new(
                ssl_method(maximum_version_get, 1, "maximum_version"),
                ssl_method(maximum_version_set, 2, "maximum_version"),
                NONE,
            ),
        ),
        (
            "post_handshake_auth".to_string(),
            value::property_new(
                ssl_method(post_handshake_auth_get, 1, "post_handshake_auth"),
                ssl_method(post_handshake_auth_set, 2, "post_handshake_auth"),
                NONE,
            ),
        ),
        (
            "protocol".to_string(),
            value::property_new(ssl_method(protocol_get, 1, "protocol"), NONE, NONE),
        ),
        (
            "options".to_string(),
            value::property_new(
                ssl_method(options_get, 1, "options"),
                ssl_method(options_set, 2, "options"),
                NONE,
            ),
        ),
    ];
    attrs.push((value::NATIVE_SSLCONTEXT_CLASS_MARKER.to_string(), value::TRUE));
    let class = value::class_new_full("SSLContext".to_string(), NONE, methods, attrs);
    globals::registry_set("ssl.SSLContext", class);
    class
}

/// Whether `class` is a native socket class.
///
/// The native socket class carries a marker instead of matching on the
/// display name, so a user class named `socket` is never routed to the
/// socket factory while a sibling class minted by another thread's class
/// cache still is.
#[inline]
pub(crate) fn is_socket_class(class: i64) -> bool {
    value::is_native_socket_class(class)
}

/// The cached `ssl.SSLSocket` class. Hydro's TLS state lives inside the same
/// `socket` object (`wrap_socket` returns its argument), so this value exists
/// for the stdlib's `isinstance(conn, ssl.SSLSocket)` checks and as a
/// subclass of `socket.socket`; wrapped objects keep their `socket.socket`
/// class and never match it.
fn ssl_socket_class() -> i64 {
    if let Some(class) = globals::registry_get("ssl.SSLSocket") {
        return class;
    }
    let class = value::class_new("SSLSocket".to_string(), value::socket_class(), Vec::new());
    globals::registry_set("ssl.SSLSocket", class);
    class
}

fn context_roots(ctx: i64) -> Vec<Vec<u8>> {
    let mut roots = Vec::new();
    if let Some(items) = context_attr(ctx, "_roots").and_then(value::as_list) {
        for &item in items {
            if let Some(bytes) = value::as_bytes(item) {
                roots.push(bytes.to_vec());
            }
        }
    }
    roots
}

fn set_context_roots(ctx: i64, roots: Vec<Vec<u8>>) {
    let items: Vec<i64> = roots.into_iter().map(value::bytes_new).collect();
    set_context_attr(ctx, "_roots", value::list_new(items));
}

fn context_cert_chain(ctx: i64) -> Vec<Vec<u8>> {
    let mut chain = Vec::new();
    if let Some(items) = context_attr(ctx, "_cert_chain").and_then(value::as_list) {
        for &item in items {
            if let Some(bytes) = value::as_bytes(item) {
                chain.push(bytes.to_vec());
            }
        }
    }
    chain
}

fn build_client_config(ctx: i64) -> Result<Arc<ClientConfig>, i64> {
    let verify_mode = context_verify_mode(ctx);
    let default_roots = context_bool(ctx, "_default_roots", false);
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| ssl_error(&error.to_string()))?;
    let builder = if verify_mode == CERT_NONE {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification(provider)))
    } else {
        let mut store = RootCertStore::empty();
        if default_roots {
            store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        let roots = context_roots(ctx);
        let (added, ignored) =
            store.add_parsable_certificates(roots.iter().cloned().map(CertificateDer::from));
        if ignored > 0 {
            return Err(ssl_error("one or more CA certificates could not be parsed"));
        }
        if added == 0 && !default_roots {
            return Err(ssl_error("no trust anchors loaded"));
        }
        builder.with_root_certificates(store)
    };
    let chain = context_cert_chain(ctx);
    let key = context_attr(ctx, "_key").filter(|&key| key != NONE);
    let mut config = match key {
        Some(key) => {
            let Some(key_bytes) = value::as_bytes(key) else {
                return Err(ssl_error("invalid private key"));
            };
            let kind = context_int(ctx, "_key_kind", 2);
            let key = match kind {
                0 => PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(key_bytes.to_vec())),
                1 => PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(key_bytes.to_vec())),
                _ => PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_bytes.to_vec())),
            };
            let certificates: Vec<CertificateDer<'static>> =
                chain.into_iter().map(CertificateDer::from).collect();
            builder
                .with_client_auth_cert(certificates, key)
                .map_err(|error| ssl_error(&error.to_string()))?
        }
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = context_alpn(ctx);
    Ok(Arc::new(config))
}

fn build_server_config(ctx: i64) -> Result<Arc<ServerConfig>, i64> {
    let chain = context_cert_chain(ctx);
    if chain.is_empty() {
        return Err(ssl_error(
            "server context has no certificate chain; call load_cert_chain() first",
        ));
    }
    let Some(key_bytes) = context_attr(ctx, "_key")
        .filter(|&key| key != NONE)
        .and_then(value::as_bytes)
    else {
        return Err(ssl_error(
            "server context has no private key; call load_cert_chain() first",
        ));
    };
    let kind = context_int(ctx, "_key_kind", 2);
    let key = match kind {
        0 => PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(key_bytes.to_vec())),
        1 => PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(key_bytes.to_vec())),
        _ => PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_bytes.to_vec())),
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| ssl_error(&error.to_string()))?;
    let certificates: Vec<CertificateDer<'static>> =
        chain.into_iter().map(CertificateDer::from).collect();
    let mut config = builder
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .map_err(|error| ssl_error(&error.to_string()))?;
    config.alpn_protocols = context_alpn(ctx);
    Ok(Arc::new(config))
}

fn ssl_context(args: &[i64]) -> i64 {
    let protocol = match args.first() {
        Some(&v) if v != NONE => match int_argument(v, "protocol") {
            Ok(protocol) => protocol,
            Err(err) => return err,
        },
        _ => PROTOCOL_TLS,
    };
    if !matches!(
        protocol,
        PROTOCOL_TLS | PROTOCOL_TLS_CLIENT | PROTOCOL_TLS_SERVER | 5
    ) {
        return value_error(&format!("Unsupported protocol version 0x{protocol:x}"));
    }
    // `PROTOCOL_TLS_CLIENT` verifies the peer and its host name;
    // `PROTOCOL_TLS_SERVER` and the generic `PROTOCOL_TLS` verify nothing,
    // exactly like CPython's `_ssl._SSLContext`.
    let client = protocol == PROTOCOL_TLS_CLIENT;
    let context = value::instance_new(ssl_context_class());
    set_context_attr(
        context,
        "_verify_mode",
        encode_int(if client { CERT_REQUIRED } else { CERT_NONE }),
    );
    set_context_attr(context, "_check_hostname", value::bool_value(client));
    // Only `create_default_context()`/`load_default_certs()` pre-load the
    // Mozilla roots; a bare `SSLContext(...)` starts with an empty trust
    // store, like CPython.
    set_context_attr(context, "_default_roots", value::FALSE);
    set_context_attr(context, "_post_handshake_auth", value::FALSE);
    set_context_attr(context, "_roots", value::list_new(Vec::new()));
    set_context_attr(context, "_cert_chain", value::list_new(Vec::new()));
    set_context_attr(context, "_key", NONE);
    set_context_attr(context, "_key_kind", encode_int(2));
    set_context_attr(context, "_alpn", value::list_new(Vec::new()));
    set_context_attr(context, "_options", encode_int(OP_ALL));
    set_context_attr(
        context,
        "_server_side",
        value::bool_value(protocol == PROTOCOL_TLS_SERVER),
    );
    set_context_attr(context, "_protocol", encode_int(protocol));
    // CPython's `_ssl._SSLContext` starts every protocol with `TLSv1_2` as the
    // minimum and `MAXIMUM_SUPPORTED` as the maximum accepted version.
    set_context_attr(context, "_minimum_version", encode_int(0x303));
    set_context_attr(context, "_maximum_version", encode_int(-1));
    context
}

fn create_default_context(args: &[i64]) -> i64 {
    let purpose = match purpose_argument(args.first().copied().unwrap_or(NONE)) {
        Ok(purpose) => purpose,
        Err(err) => return err,
    };
    let protocol = match purpose {
        PurposeKind::ServerAuth => PROTOCOL_TLS_CLIENT,
        PurposeKind::ClientAuth => PROTOCOL_TLS_SERVER,
    };
    let context = ssl_context(&[encode_int(protocol)]);
    if exc::pending() {
        return context;
    }
    let cafile = args.get(1).copied().unwrap_or(NONE);
    let capath = args.get(2).copied().unwrap_or(NONE);
    let cadata = args.get(3).copied().unwrap_or(NONE);
    if cafile != NONE || capath != NONE || cadata != NONE {
        let result = context_load_verify_locations(&[context, cafile, capath, cadata]);
        if exc::pending() {
            return result;
        }
    } else if context_verify_mode(context) != CERT_NONE {
        set_context_attr(context, "_default_roots", value::TRUE);
    }
    context
}

/// `ssl._create_stdlib_context(...)`/`_create_unverified_context(...)`:
/// CPython's backward-compatible context factory used by `ftplib`,
/// `imaplib`, `poplib` and `smtplib`.
///
/// The defaults are CPython 3.14's (`cert_reqs=CERT_NONE`,
/// `check_hostname=False`, `purpose=Purpose.SERVER_AUTH`); an explicitly
/// supplied `None` keeps the protocol default, which is how the stdlib
/// modules build unverified contexts while still allowing callers to ask for
/// verification.
fn create_stdlib_context(args: &[i64]) -> i64 {
    let purpose = match purpose_argument(args.get(3).copied().unwrap_or(NONE)) {
        Ok(purpose) => purpose,
        Err(err) => return err,
    };
    let protocol = match args.first().copied().unwrap_or(NONE) {
        NONE => match purpose {
            PurposeKind::ServerAuth => PROTOCOL_TLS_CLIENT,
            PurposeKind::ClientAuth => PROTOCOL_TLS_SERVER,
        },
        v => match value::as_integer(v) {
            Some(protocol) => protocol,
            None => {
                return type_error(&format!(
                    "protocol must be an integer, not {}",
                    value::type_name(v)
                ))
            }
        },
    };
    let context = ssl_context(&[encode_int(protocol)]);
    if exc::pending() {
        return context;
    }
    // CPython assigns `check_hostname` first so a `CERT_NONE` context with
    // host-name checking fails with the intended `ValueError`.
    let check_hostname = args.get(2).copied().map(value::truthy).unwrap_or(false);
    if let Err(err) = set_context_check_hostname(context, check_hostname) {
        return err;
    }
    match args.get(1).copied() {
        // The keyword-only default is `cert_reqs=CERT_NONE`.
        None => {
            if let Err(err) = set_context_verify_mode(context, CERT_NONE) {
                return err;
            }
        }
        // An explicit `None` keeps the protocol default, like CPython.
        Some(NONE) => {}
        Some(v) => {
            let Some(mode) = value::as_integer(v) else {
                return type_error("cert_reqs must be an integer");
            };
            if let Err(err) = set_context_verify_mode(context, mode) {
                return err;
            }
        }
    }
    let certfile = args.get(4).copied().unwrap_or(NONE);
    let keyfile = args.get(5).copied().unwrap_or(NONE);
    if keyfile != NONE && certfile == NONE {
        return value_error("certfile must be specified");
    }
    if certfile != NONE || keyfile != NONE {
        let result = context_load_cert_chain(&[context, certfile, keyfile, NONE]);
        if exc::pending() {
            return result;
        }
    }
    let cafile = args.get(6).copied().unwrap_or(NONE);
    let capath = args.get(7).copied().unwrap_or(NONE);
    let cadata = args.get(8).copied().unwrap_or(NONE);
    if cafile != NONE || capath != NONE || cadata != NONE {
        let result = context_load_verify_locations(&[context, cafile, capath, cadata]);
        if exc::pending() {
            return result;
        }
    } else if context_verify_mode(context) != CERT_NONE {
        set_context_attr(context, "_default_roots", value::TRUE);
    }
    context
}

fn context_load_verify_locations(args: &[i64]) -> i64 {
    let ctx = args[0];
    let cafile = args.get(1).copied().unwrap_or(NONE);
    let capath = args.get(2).copied().unwrap_or(NONE);
    let cadata = args.get(3).copied().unwrap_or(NONE);
    if cafile == NONE && capath == NONE && cadata == NONE {
        return type_error("cafile, capath and cadata cannot be all omitted");
    }
    let mut loaded: Vec<Vec<u8>> = Vec::new();
    if cadata != NONE {
        if let Some(text) = value::as_str(cadata) {
            loaded.extend(parse_pem_certificates(text.as_bytes()));
        } else if let Some(bytes) = value::as_bytes(cadata) {
            loaded.extend(parse_pem_certificates(bytes));
        } else {
            return type_error("cadata should be a string or bytes");
        }
    }
    if cafile != NONE {
        let Some(path) = value::as_str(cafile) else {
            return type_error("cafile must be a string");
        };
        match parse_certificate_file(path) {
            Ok(certificates) => loaded.extend(certificates),
            Err(err) => return err,
        }
    }
    if capath != NONE {
        let Some(path) = value::as_str(capath) else {
            return type_error("capath must be a string");
        };
        match std::fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    if let Ok(bytes) = std::fs::read(entry.path()) {
                        loaded.extend(parse_pem_certificates(&bytes));
                    }
                }
            }
            Err(error) => return io_error(error),
        }
    }
    if loaded.is_empty() {
        return ssl_error("no certificates loaded");
    }
    let mut roots = context_roots(ctx);
    roots.extend(loaded);
    set_context_roots(ctx, roots);
    NONE
}

fn context_load_cert_chain(args: &[i64]) -> i64 {
    let ctx = args[0];
    let Some(certfile) = args.get(1).and_then(|&v| value::as_str(v)) else {
        return type_error("certfile must be a string");
    };
    let keyfile = match args.get(2) {
        Some(&v) if v != NONE => match value::as_str(v) {
            Some(path) => path.to_string(),
            None => return type_error("keyfile must be a string or None"),
        },
        _ => certfile.to_string(),
    };
    if let Some(&password) = args.get(3) {
        if password != NONE {
            return ssl_error("encrypted private keys are not supported");
        }
    }
    let certificates = match parse_certificate_file(certfile) {
        Ok(certificates) => certificates,
        Err(err) => return err,
    };
    let key_bytes = match std::fs::read(&keyfile) {
        Ok(bytes) => bytes,
        Err(error) => return io_error(error),
    };
    let key = match PrivateKeyDer::from_pem_slice(&key_bytes) {
        Ok(key) => key,
        Err(_) => return ssl_error("could not load the private key"),
    };
    let (kind, der) = match key {
        PrivateKeyDer::Pkcs1(key) => (0, key.secret_pkcs1_der().to_vec()),
        PrivateKeyDer::Sec1(key) => (1, key.secret_sec1_der().to_vec()),
        PrivateKeyDer::Pkcs8(key) => (2, key.secret_pkcs8_der().to_vec()),
        _ => return ssl_error("unsupported private key format"),
    };
    let cert_values: Vec<i64> = certificates.into_iter().map(value::bytes_new).collect();
    set_context_attr(ctx, "_cert_chain", value::list_new(cert_values));
    set_context_attr(ctx, "_key", value::bytes_new(der));
    set_context_attr(ctx, "_key_kind", encode_int(kind));
    NONE
}

/// Host text of a connected stream's peer, used when a verifying context is
/// wrapped without an explicit `server_hostname` (no SNI).
fn peer_host(state: &SocketState) -> Option<String> {
    let inner = state.lock();
    match &inner.kind {
        SocketKind::Stream(stream) => stream.peer_addr().ok().map(|addr| addr.ip().to_string()),
        _ => None,
    }
}

/// Runs a rustls handshake on an already-connected stream and returns the
/// established session. `TlsStream` drops the TCP stream on error, which
/// signals EOF to the peer just like CPython's `SSLSocket._create` closing
/// the socket after a failed handshake.
fn establish_tls(
    tcp: TcpStream,
    connection: TlsConn,
    timeout: Option<Duration>,
) -> io::Result<Box<TlsStream>> {
    let mut tls = Box::new(TlsStream {
        conn: connection,
        tcp,
    });
    parked(timeout, || tls.handshake()).map(|()| tls)
}

/// Wraps `sock` in a client TLS session, performing the handshake now.
fn wrap_tls(
    context: i64,
    sock: i64,
    server_hostname: i64,
    server_side: bool,
    do_handshake: bool,
) -> i64 {
    let Some(state) = value::as_socket(sock) else {
        return type_error("wrap_socket() argument 1 must be a socket");
    };
    let server_side = server_side || context_bool(context, "_server_side", false);
    let (client_config, mut server_config, server_name) = if server_side {
        match build_server_config(context) {
            Ok(config) => (None, Some(config), None),
            Err(err) => return err,
        }
    } else {
        let verify_mode = context_verify_mode(context);
        let check_hostname = context_check_hostname(context);
        let hostname = if server_hostname != NONE {
            match value::as_str(server_hostname) {
                Some(host) if !host.is_empty() => Some(host.to_string()),
                Some(_) => None,
                None => return type_error("server_hostname must be a string or None"),
            }
        } else {
            None
        };
        let hostname = match hostname {
            Some(host) => strip_brackets(&host).to_string(),
            None if check_hostname => {
                return value_error("check_hostname requires server_hostname")
            }
            // Without SNI CPython verifies against (and sends no name for) the
            // connected peer, so an explicit name is only needed for SNI.
            None if verify_mode != CERT_NONE => {
                peer_host(state).unwrap_or_else(|| "localhost".to_string())
            }
            None => "localhost".to_string(),
        };
        let config = match build_client_config(context) {
            Ok(config) => config,
            Err(err) => return err,
        };
        let server_name = match ServerName::try_from(hostname.clone()) {
            Ok(name) => name,
            Err(_) => return ssl_error("invalid server hostname"),
        };
        (Some(config), None, Some(server_name))
    };
    let (tcp, timeout) = {
        let mut inner = state.lock();
        if inner.closed {
            return descriptor_error();
        }
        let timeout = inner.timeout;
        match std::mem::replace(&mut inner.kind, SocketKind::Busy) {
            SocketKind::Stream(stream) => (stream, timeout),
            SocketKind::Listener(listener) if server_config.is_some() => {
                let Some(config) = server_config.take() else {
                    inner.kind = SocketKind::Listener(listener);
                    return ssl_error("TLS configuration is incomplete");
                };
                inner.kind = SocketKind::TlsListener(listener, config);
                return sock;
            }
            other => {
                inner.kind = other;
                return ssl_error("socket is not a connected stream");
            }
        }
    };
    if let Err(err) = prepare_both(&tcp, timeout) {
        let mut inner = state.lock();
        if !inner.closed && matches!(&inner.kind, SocketKind::Busy) {
            inner.kind = SocketKind::Stream(tcp);
        }
        return err;
    }
    let connection = if let Some(config) = server_config {
        match ServerConnection::new(config) {
            Ok(connection) => TlsConn::Server(connection),
            Err(error) => {
                let mut inner = state.lock();
                if !inner.closed && matches!(&inner.kind, SocketKind::Busy) {
                    inner.kind = SocketKind::Stream(tcp);
                }
                return ssl_error(&error.to_string());
            }
        }
    } else {
        // One of the two configs is always present.
        let (Some(config), Some(server_name)) = (client_config, server_name) else {
            let mut inner = state.lock();
            if !inner.closed && matches!(&inner.kind, SocketKind::Busy) {
                inner.kind = SocketKind::Stream(tcp);
            }
            return ssl_error("TLS configuration is incomplete");
        };
        match ClientConnection::new(config, server_name) {
            Ok(connection) => TlsConn::Client(connection),
            Err(error) => {
                let mut inner = state.lock();
                if !inner.closed && matches!(&inner.kind, SocketKind::Busy) {
                    inner.kind = SocketKind::Stream(tcp);
                }
                return ssl_error(&error.to_string());
            }
        }
    };
    if !do_handshake {
        // `do_handshake_on_connect=False`: keep the rustls session in its
        // handshaking state and let the caller drive `do_handshake()` (the
        // asyncore TLS helper does this from its non-blocking readiness loop).
        let tls = Box::new(TlsStream {
            conn: connection,
            tcp,
        });
        let mut inner = state.lock();
        if inner.closed {
            return descriptor_error();
        }
        inner.kind = SocketKind::Tls(Some(tls));
        return sock;
    }
    let tls = match establish_tls(tcp, connection, timeout) {
        Ok(tls) => tls,
        Err(error) => {
            // CPython closes the socket when the on-connect handshake fails.
            // Dropping the TLS stream closed the descriptor, so the peer sees
            // EOF instead of waiting on a connection whose wrapper failed.
            let mut inner = state.lock();
            if !inner.closed {
                inner.kind = SocketKind::Unbound;
                inner.closed = true;
            }
            return map_net_error(error, timeout);
        }
    };
    let mut inner = state.lock();
    if inner.closed {
        return descriptor_error();
    }
    inner.kind = SocketKind::Tls(Some(tls));
    sock
}

// -------------------------------------------------------------------------
// `ssl` exceptions, enums and in-memory BIOs
// -------------------------------------------------------------------------

/// CPython's `ssl` exception hierarchy:
///
/// ```text
/// SSLError(OSError)
///   SSLZeroReturnError, SSLWantReadError, SSLWantWriteError,
///   SSLSyscallError, SSLEOFError, SSLCertVerificationError(OSError, ValueError)
/// CertificateError = SSLCertVerificationError
/// ```
fn ssl_exception_class(name: &'static str) -> i64 {
    let key = format!("ssl.{name}.class");
    if let Some(class) = globals::registry_get(&key) {
        return class;
    }
    let class = match name {
        "SSLError" => {
            value::class_new(name.to_string(), exc::exception_class(OS_ERROR), Vec::new())
        }
        "SSLCertVerificationError" | "CertificateError" => {
            // CPython: `SSLCertVerificationError(SSLError, ValueError)`.
            let bases = vec![
                ssl_exception_class("SSLError"),
                exc::exception_class(VALUE_ERROR),
            ];
            value::class_new_multi(
                "SSLCertVerificationError".to_string(),
                bases,
                NONE,
                Vec::new(),
                Vec::new(),
            )
        }
        _ => value::class_new(
            name.to_string(),
            ssl_exception_class("SSLError"),
            Vec::new(),
        ),
    };
    let root = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(&key, class);
    if matches!(name, "SSLCertVerificationError" | "CertificateError") {
        globals::registry_set("ssl.SSLCertVerificationError.class", class);
        globals::registry_set("ssl.CertificateError.class", class);
    }
    heap::release_roots(root);
    class
}

/// Raises `class(message)` carrying the `OSError` handler tag.
fn raise_ssl_exception(class: i64, name: &'static str, message: &str) -> i64 {
    let argument = value::str_alloc(message.to_string());
    let root = heap::root_values(std::slice::from_ref(&argument));
    let rendered = value::repr(argument);
    let data = exc::ExcData {
        tag: OS_ERROR,
        name,
        msg: message.to_string(),
        file: exc::SharedString::default(),
        line: 0,
        frame: exc::SharedString::default(),
        cause: None,
        context: None,
        suppress_context: false,
        exit_code: None,
        args: vec![message.to_string()],
        arg_values: vec![argument].into(),
        arg_reprs: vec![rendered].into(),
        keywords: Default::default(),
        object: None,
        traceback_log: exc::TracebackLog::default(),
    };
    let instance = value::exc_instance_new(class, data);
    let result = exc::raise_value(instance);
    heap::release_roots(root);
    result
}

/// A certificate verification failure (`ssl.CertificateError`).
fn ssl_certificate_error(message: &str) -> i64 {
    raise_ssl_exception(
        ssl_exception_class("SSLCertVerificationError"),
        "SSLCertVerificationError",
        message,
    )
}

/// Builds an IntEnum-like class: an `int` subclass whose members carry
/// `name`/`value` attributes, the shape the stdlib reads from an enum.
fn ssl_enum_class(name: &'static str, members: &[(&'static str, i64)]) -> i64 {
    let key = format!("ssl.{name}.class");
    if let Some(class) = globals::registry_get(&key) {
        return class;
    }
    let class = value::class_new_full(
        name.to_string(),
        value::native_class("int"),
        Vec::new(),
        Vec::new(),
    );
    let class_root = heap::root_values(std::slice::from_ref(&class));
    for (member_name, number) in members {
        let number_value = encode_int(*number);
        let number_root = heap::root_values(std::slice::from_ref(&number_value));
        let member = crate::core::builtins::scalar_instance_new(
            class,
            1,
            std::slice::from_ref(&number_value).as_ptr(),
        )
        .unwrap_or(NONE);
        let member_root = heap::root_values(std::slice::from_ref(&member));
        value::instance_setattr(member, "name".to_string(), sock_text(member_name));
        value::instance_setattr(member, "value".to_string(), number_value);
        value::class_set_attr(class, member_name.to_string(), member);
        heap::release_roots(member_root);
        heap::release_roots(number_root);
    }
    globals::registry_set(&key, class);
    heap::release_roots(class_root);
    class
}

fn ssl_method_class() -> i64 {
    ssl_enum_class(
        "_SSLMethod",
        &[
            ("PROTOCOL_TLS", PROTOCOL_TLS),
            ("PROTOCOL_SSLv23", PROTOCOL_TLS),
            ("PROTOCOL_TLS_CLIENT", PROTOCOL_TLS_CLIENT),
            ("PROTOCOL_TLS_SERVER", PROTOCOL_TLS_SERVER),
            ("PROTOCOL_TLSv1", 3),
            ("PROTOCOL_TLSv1_1", 4),
            ("PROTOCOL_TLSv1_2", 5),
        ],
    )
}

fn ssl_tls_version_class() -> i64 {
    ssl_enum_class(
        "TLSVersion",
        &[
            ("MINIMUM_SUPPORTED", -2),
            ("SSLv3", 0x300),
            ("TLSv1", 0x301),
            ("TLSv1_1", 0x302),
            ("TLSv1_2", 0x303),
            ("TLSv1_3", 0x304),
            ("MAXIMUM_SUPPORTED", -1),
        ],
    )
}

fn ssl_verify_mode_class() -> i64 {
    ssl_enum_class(
        "VerifyMode",
        &[
            ("CERT_NONE", CERT_NONE),
            ("CERT_OPTIONAL", CERT_OPTIONAL),
            ("CERT_REQUIRED", CERT_REQUIRED),
        ],
    )
}

fn ssl_verify_flags_class() -> i64 {
    ssl_enum_class(
        "VerifyFlags",
        &[
            ("VERIFY_DEFAULT", 0),
            ("VERIFY_CRL_CHECK_LEAF", 4),
            ("VERIFY_CRL_CHECK_CHAIN", 12),
            ("VERIFY_X509_STRICT", 32),
            ("VERIFY_X509_TRUSTED_FIRST", 32768),
            ("VERIFY_X509_PARTIAL_CHAIN", 0x80000),
        ],
    )
}

fn ssl_options_class() -> i64 {
    ssl_enum_class(
        "Options",
        &[
            ("OP_ALL", OP_ALL),
            ("OP_NO_SSLv2", 0),
            ("OP_NO_SSLv3", 0x02000000),
            ("OP_NO_TLSv1", 0x04000000),
            ("OP_NO_TLSv1_1", 0x10000000),
            ("OP_NO_TLSv1_2", 0x08000000),
            ("OP_NO_TLSv1_3", 0x20000000),
            ("OP_CIPHER_SERVER_PREFERENCE", 0x400000),
            ("OP_SINGLE_DH_USE", 0x100000),
            ("OP_SINGLE_ECDH_USE", 0x080000),
            ("OP_NO_COMPRESSION", 0x20000),
        ],
    )
}

fn ssl_content_type_class() -> i64 {
    ssl_enum_class(
        "_TLSContentType",
        &[
            ("CHANGE_CIPHER_SPEC", 20),
            ("ALERT", 21),
            ("HANDSHAKE", 22),
            ("APPLICATION_DATA", 23),
            ("HEADER", 0x100),
            ("INNER_CONTENT_TYPE", 0x101),
        ],
    )
}

fn ssl_message_type_class() -> i64 {
    ssl_enum_class(
        "_TLSMessageType",
        &[
            ("HELLO_REQUEST", 0),
            ("CLIENT_HELLO", 1),
            ("SERVER_HELLO", 2),
            ("HELLO_VERIFY_REQUEST", 3),
            ("NEWSESSION_TICKET", 4),
            ("END_OF_EARLY_DATA", 5),
            ("HELLO_RETRY_REQUEST", 6),
            ("ENCRYPTED_EXTENSIONS", 8),
            ("CERTIFICATE", 11),
            ("SERVER_KEY_EXCHANGE", 12),
            ("CERTIFICATE_REQUEST", 13),
            ("SERVER_DONE", 14),
            ("CERTIFICATE_VERIFY", 15),
            ("CLIENT_KEY_EXCHANGE", 16),
            ("FINISHED", 20),
            ("CERTIFICATE_URL", 21),
            ("CERTIFICATE_STATUS", 22),
            ("SUPPLEMENTAL_DATA", 23),
            ("KEY_UPDATE", 24),
            ("NEXT_PROTO", 67),
            ("MESSAGE_HASH", 254),
            ("CHANGE_CIPHER_SPEC", 0x0101),
        ],
    )
}

fn ssl_alert_type_class() -> i64 {
    ssl_enum_class(
        "_TLSAlertType",
        &[
            ("CLOSE_NOTIFY", 0),
            ("UNEXPECTED_MESSAGE", 10),
            ("BAD_RECORD_MAC", 20),
            ("DECRYPTION_FAILED", 21),
            ("RECORD_OVERFLOW", 22),
            ("DECOMPRESSION_FAILURE", 30),
            ("HANDSHAKE_FAILURE", 40),
            ("NO_CERTIFICATE", 41),
            ("BAD_CERTIFICATE", 42),
            ("UNSUPPORTED_CERTIFICATE", 43),
            ("CERTIFICATE_REVOKED", 44),
            ("CERTIFICATE_EXPIRED", 45),
            ("CERTIFICATE_UNKNOWN", 46),
            ("ILLEGAL_PARAMETER", 47),
            ("UNKNOWN_CA", 48),
            ("ACCESS_DENIED", 49),
            ("DECODE_ERROR", 50),
            ("DECRYPT_ERROR", 51),
            ("EXPORT_RESTRICTION", 60),
            ("PROTOCOL_VERSION", 70),
            ("INSUFFICIENT_SECURITY", 71),
            ("INTERNAL_ERROR", 80),
            ("INAPPROPRIATE_FALLBACK", 86),
            ("USER_CANCELED", 90),
            ("NO_RENEGOTIATION", 100),
            ("MISSING_EXTENSION", 109),
            ("UNSUPPORTED_EXTENSION", 110),
            ("CERTIFICATE_UNOBTAINABLE", 111),
            ("UNRECOGNIZED_NAME", 112),
            ("BAD_CERTIFICATE_STATUS_RESPONSE", 113),
            ("BAD_CERTIFICATE_HASH_VALUE", 114),
            ("UNKNOWN_PSK_IDENTITY", 115),
            ("CERTIFICATE_REQUIRED", 116),
            ("NO_APPLICATION_PROTOCOL", 120),
        ],
    )
}

/// `ssl._PROTOCOL_NAMES`: the `_SSLMethod` members keyed by their value.
fn ssl_protocol_names() -> i64 {
    if let Some(cached) = globals::registry_get("ssl._PROTOCOL_NAMES") {
        return cached;
    }
    let pairs: Vec<(i64, i64)> = [
        (PROTOCOL_TLS, "PROTOCOL_TLS"),
        (PROTOCOL_TLS_CLIENT, "PROTOCOL_TLS_CLIENT"),
        (PROTOCOL_TLS_SERVER, "PROTOCOL_TLS_SERVER"),
        (3, "PROTOCOL_TLSv1"),
        (4, "PROTOCOL_TLSv1_1"),
        (5, "PROTOCOL_TLSv1_2"),
    ]
    .into_iter()
    .map(|(number, name)| (encode_int(number), sock_text(name)))
    .collect();
    let pairs_root =
        heap::root_values(&pairs.iter().flat_map(|(k, v)| [*k, *v]).collect::<Vec<_>>());
    let mapping = value::dict_new(pairs);
    let root = heap::root_values(std::slice::from_ref(&mapping));
    globals::registry_set("ssl._PROTOCOL_NAMES", mapping);
    heap::release_roots(root);
    heap::release_roots(pairs_root);
    mapping
}

/// The cached `ssl.MemoryBIO` class: an in-memory byte buffer with the
/// `write`/`read`/`pending`/`eof` surface `SSLObject` users drive.
fn memory_bio_class() -> i64 {
    if let Some(class) = globals::registry_get("ssl.MemoryBIO") {
        return class;
    }
    let self_only = || vec![sio_required("self")];
    let definitions: Vec<(
        &'static str,
        Vec<value::ParamMeta>,
        extern "C" fn(*const i64) -> i64,
    )> = vec![
        ("__init__", self_only(), bio_init_entry),
        (
            "write",
            vec![sio_required("self"), sio_required("b")],
            bio_write_entry,
        ),
        (
            "read",
            vec![sio_required("self"), sio_optional("n", encode_int(-1))],
            bio_read_entry,
        ),
        (
            "read_into",
            vec![sio_required("self"), sio_required("b")],
            bio_read_into_entry,
        ),
    ];
    let mut methods = Vec::new();
    let mut functions = Vec::new();
    for (name, params, entry) in definitions {
        let function = sio_method(name, entry, params);
        functions.push(function);
        methods.push((name.to_string(), function, MethodKind::Normal));
    }
    let pending = value::native_function_new("ssl", "MemoryBIO.pending", 1);
    value::function_set_signature(pending, self_only());
    value::function_set_full_entry(pending, bio_pending_get_entry as *const () as usize);
    functions.push(pending);
    let eof_get = value::native_function_new("ssl", "MemoryBIO.eof", 1);
    value::function_set_signature(eof_get, self_only());
    value::function_set_full_entry(eof_get, bio_eof_get_entry as *const () as usize);
    functions.push(eof_get);
    let eof_set = value::native_function_new("ssl", "MemoryBIO.eof", 2);
    value::function_set_signature(eof_set, vec![sio_required("self"), sio_required("value")]);
    value::function_set_full_entry(eof_set, bio_eof_set_entry as *const () as usize);
    functions.push(eof_set);
    methods.push((
        "pending".to_string(),
        value::property_new(pending, NONE, NONE),
        MethodKind::Normal,
    ));
    methods.push((
        "eof".to_string(),
        value::property_new(eof_get, eof_set, NONE),
        MethodKind::Normal,
    ));
    let root = heap::root_values(&functions);
    let class = value::class_new_full("MemoryBIO".to_string(), NONE, methods, Vec::new());
    if class != NONE {
        globals::registry_set("ssl.MemoryBIO", class);
    }
    heap::release_roots(root);
    class
}

extern "C" fn bio_init_entry(argv: *const i64) -> i64 {
    // SAFETY: one declared parameter slot (self).
    let instance = unsafe { *argv };
    sio_store_buffer(instance, "_buf", &[]);
    sio_set(instance, "_eof", value::FALSE);
    NONE
}

/// `ssl.MemoryBIO()`: a fresh, empty BIO.
fn memory_bio_new() -> i64 {
    let instance = value::instance_new(memory_bio_class());
    if instance != NONE {
        sio_store_buffer(instance, "_buf", &[]);
        sio_set(instance, "_eof", value::FALSE);
    }
    instance
}

extern "C" fn bio_write_entry(argv: *const i64) -> i64 {
    // SAFETY: two declared parameter slots (self, bytes).
    let instance = unsafe { *argv };
    let data = unsafe { *argv.add(1) };
    let Some(bytes) = value::as_bytes(data) else {
        return type_error(&format!(
            "a bytes-like object is required, not '{}'",
            value::type_name(data)
        ));
    };
    let root = heap::root_values(&[instance, data]);
    let mut buffer = sio_buffer(instance, "_buf");
    buffer.extend_from_slice(bytes);
    sio_store_buffer(instance, "_buf", &buffer);
    heap::release_roots(root);
    encode_int(bytes.len() as i64)
}

extern "C" fn bio_read_entry(argv: *const i64) -> i64 {
    // SAFETY: two declared parameter slots (self, n).
    let instance = unsafe { *argv };
    let n = value::as_integer(unsafe { *argv.add(1) }).unwrap_or(-1);
    let mut buffer = sio_buffer(instance, "_buf");
    let end = if n < 0 {
        buffer.len()
    } else {
        (n as usize).min(buffer.len())
    };
    let rest = buffer.split_off(end);
    sio_store_buffer(instance, "_buf", &rest);
    value::bytes_new(buffer)
}

extern "C" fn bio_read_into_entry(argv: *const i64) -> i64 {
    // SAFETY: two declared parameter slots (self, buffer).
    let instance = unsafe { *argv };
    let target = unsafe { *argv.add(1) };
    let Some(capacity) = sio_writable_len(target) else {
        return type_error(&format!(
            "read_into() argument must be read-write bytes-like object, not {}",
            value::type_name(target)
        ));
    };
    let mut buffer = sio_buffer(instance, "_buf");
    let end = capacity.min(buffer.len());
    let rest = buffer.split_off(end);
    sio_store_buffer(instance, "_buf", &rest);
    encode_int(sio_write_buffer(target, &buffer) as i64)
}

extern "C" fn bio_pending_get_entry(argv: *const i64) -> i64 {
    // SAFETY: one declared parameter slot (self).
    let instance = unsafe { *argv };
    encode_int(sio_buffer(instance, "_buf").len() as i64)
}

extern "C" fn bio_eof_get_entry(argv: *const i64) -> i64 {
    // SAFETY: one declared parameter slot (self).
    let instance = unsafe { *argv };
    value::bool_value(value::truthy(sio_attr(instance, "_eof")))
}

extern "C" fn bio_eof_set_entry(argv: *const i64) -> i64 {
    // SAFETY: two declared parameter slots (self, value).
    let instance = unsafe { *argv };
    let enabled = value::truthy(unsafe { *argv.add(1) });
    sio_set(instance, "_eof", value::bool_value(enabled));
    NONE
}

/// The cached `ssl.SSLObject` class.
///
/// CPython only produces these through `SSLContext.wrap_bio`; this runtime
/// implements TLS on connected sockets (`wrap_socket`), so a direct
/// constructor reports the same `TypeError` CPython's C type does and
/// `wrap_bio` reports the documented limitation instead of faking a handshake.
fn ssl_object_class() -> i64 {
    if let Some(class) = globals::registry_get("ssl.SSLObject") {
        return class;
    }
    let init = value::native_function_new("ssl", "SSLObject.__init__", 1);
    value::function_set_signature(init, vec![sio_required("self")]);
    value::function_set_full_entry(init, ssl_object_init_entry as *const () as usize);
    let methods = vec![("__init__".to_string(), init, MethodKind::Normal)];
    let root = heap::root_values(&[init]);
    let class = value::class_new_full("SSLObject".to_string(), NONE, methods, Vec::new());
    heap::release_roots(root);
    let root = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set("ssl.SSLObject", class);
    heap::release_roots(root);
    class
}

/// Direct `ssl.SSLObject()` construction, which CPython forbids.
extern "C" fn ssl_object_init_entry(_argv: *const i64) -> i64 {
    type_error("cannot create 'SSLObject' instances")
}

/// A `_ssl` type only the TLS library creates (`Certificate`, `SSLSession`).
///
/// The class value exists so reflection and `isinstance` checks can name it;
/// constructing it — through the class or through `__new__` — raises the
/// `TypeError` CPython raises for a type with
/// `Py_TPFLAGS_DISALLOW_INSTANTIATION`. Hydro's TLS layer does not hand out
/// these objects, so there is no other method surface to mirror.
fn ssl_sealed_class(name: &str, init_entry: usize, new_entry: usize) -> i64 {
    let key = format!("ssl.{name}.class");
    if let Some(class) = globals::registry_get(&key) {
        return class;
    }
    let init = value::native_function_new("ssl", "sealed__init__", 1);
    value::function_set_signature(init, vec![sio_required("self")]);
    value::function_set_full_entry(init, init_entry as *const () as usize);
    let new = value::native_function_new("ssl", "sealed__new__", 1);
    value::function_set_signature(new, vec![sio_required("cls")]);
    value::function_set_full_entry(new, new_entry as *const () as usize);
    let methods = vec![
        ("__init__".to_string(), init, MethodKind::Normal),
        ("__new__".to_string(), new, MethodKind::Staticmethod),
    ];
    let root = heap::root_values(&[init, new]);
    let class = value::class_new_full(name.to_string(), NONE, methods, Vec::new());
    heap::release_roots(root);
    let root = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(&key, class);
    heap::release_roots(root);
    class
}

/// `_ssl.Certificate()` / `Certificate.__new__()`: CPython forbids both.
extern "C" fn ssl_certificate_init_entry(_argv: *const i64) -> i64 {
    type_error("cannot create 'ssl.Certificate' instances")
}

extern "C" fn ssl_certificate_new_entry(_argv: *const i64) -> i64 {
    type_error("cannot create 'ssl.Certificate' instances")
}

/// `_ssl.SSLSession()` / `SSLSession.__new__()`: CPython forbids both.
extern "C" fn ssl_session_init_entry(_argv: *const i64) -> i64 {
    type_error("cannot create 'ssl.SSLSession' instances")
}

extern "C" fn ssl_session_new_entry(_argv: *const i64) -> i64 {
    type_error("cannot create 'ssl.SSLSession' instances")
}

/// `SSLContext.wrap_bio(...)`: report the runtime's documented limitation.
extern "C" fn wrap_bio_entry(_argv: *const i64) -> i64 {
    ssl_error("wrap_bio() is not supported: this runtime implements TLS on connected sockets")
}

/// `SSLContext.set_ciphers(cipherlist)`: rustls configures a fixed modern
/// suite, so a recognised OpenSSL cipher list is accepted and an unknown one
/// raises `SSLError`, matching the observable CPython outcome.
fn context_set_ciphers(args: &[i64]) -> i64 {
    let Some(text) = args.get(1).and_then(|value| value::as_str(*value)) else {
        return type_error("set_ciphers() argument must be str");
    };
    let recognised = ["AES", "CHACHA", "TLS_", "HIGH", "DEFAULT", "ALL", "!aNULL"]
        .iter()
        .any(|token| text.contains(token));
    if recognised && !text.trim().is_empty() {
        NONE
    } else {
        ssl_error("No cipher can be selected.")
    }
}

/// `ssl.get_default_verify_paths()`: the CA bundle search locations CPython
/// reports as a named tuple. Hydro's TLS stack uses the bundled Mozilla roots,
/// so the values are empty; the tuple shape (`_fields`) is what callers
/// inspect.
fn ssl_default_verify_paths() -> i64 {
    const KEY: &str = "ssl.DefaultVerifyPaths.class";
    let class = match globals::registry_get(KEY) {
        Some(class) => class,
        None => {
            let class = value::class_new("DefaultVerifyPaths".to_string(), NONE, Vec::new());
            crate::heap::add_thread_root(class);
            globals::registry_set(KEY, class);
            class
        }
    };
    const NAMES: [&str; 6] = [
        "cafile",
        "capath",
        "openssl_cafile_env",
        "openssl_cafile",
        "openssl_capath_env",
        "openssl_capath",
    ];
    let instance = value::instance_new(class);
    let roots = crate::heap::root_values(std::slice::from_ref(&instance));
    let fields: Vec<i64> = NAMES
        .iter()
        .map(|name| value::str_alloc((*name).to_string()))
        .collect();
    let fields = value::tuple_new(fields);
    value::instance_setattr(instance, "_fields".to_string(), fields);
    for name in NAMES {
        value::instance_setattr(instance, name.to_string(), NONE);
    }
    crate::heap::release_roots(roots);
    instance
}

/// `ssl.RAND_bytes(n)`: `n` random bytes from the OS entropy source.
fn ssl_rand_bytes(args: &[i64]) -> i64 {
    let Some(count) = args.first().and_then(|value| value::as_integer(*value)) else {
        return type_error("RAND_bytes() argument must be an integer");
    };
    let Ok(count) = usize::try_from(count) else {
        return value_error("num must be positive");
    };
    use std::io::Read;
    let mut bytes = vec![0u8; count];
    match std::fs::File::open("/dev/urandom") {
        Ok(mut file) => {
            if file.read_exact(&mut bytes).is_err() {
                return os_error("RAND_bytes: cannot read the random source");
            }
            value::bytes_new(bytes)
        }
        Err(error) => io_error(error),
    }
}

/// Module-level `ssl` dispatch.
pub(crate) fn ssl_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "SSLContext" => ssl_context(args),
        "create_default_context" | "_create_default_https_context" => create_default_context(args),
        "_create_stdlib_context" | "_create_unverified_context" => create_stdlib_context(args),
        "MemoryBIO" => memory_bio_new(),
        "SSLObject" => type_error("cannot create 'SSLObject' instances"),
        "_ssl_context_wrap_socket" => {
            let hostname = args.get(2).copied().unwrap_or(NONE);
            let server_side = args.get(3).copied().map(value::truthy).unwrap_or(false);
            let do_handshake = args.get(4).copied().map(value::truthy).unwrap_or(true);
            wrap_tls(args[0], args[1], hostname, server_side, do_handshake)
        }
        "_ssl_context_load_verify_locations" => context_load_verify_locations(args),
        "_ssl_context_load_cert_chain" => context_load_cert_chain(args),
        "_ssl_context_set_ciphers" => context_set_ciphers(args),
        "get_default_verify_paths" => ssl_default_verify_paths(),
        "RAND_bytes" => ssl_rand_bytes(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'ssl' has no attribute '{function}'"),
        ),
    }
}

/// Keyword binding for `ssl` module calls.
pub(crate) fn ssl_call_kw(function: &str, args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    let mut bound = args.to_vec();
    for (name, item) in keywords {
        let index = match (function, name.as_str()) {
            ("SSLContext", "protocol") => 0,
            ("create_default_context" | "_create_default_https_context", "purpose") => 0,
            ("create_default_context" | "_create_default_https_context", "cafile") => 1,
            ("create_default_context" | "_create_default_https_context", "capath") => 2,
            ("create_default_context" | "_create_default_https_context", "cadata") => 3,
            ("_create_stdlib_context" | "_create_unverified_context", "protocol") => 0,
            ("_create_stdlib_context" | "_create_unverified_context", "cert_reqs") => 1,
            ("_create_stdlib_context" | "_create_unverified_context", "check_hostname") => 2,
            ("_create_stdlib_context" | "_create_unverified_context", "purpose") => 3,
            ("_create_stdlib_context" | "_create_unverified_context", "certfile") => 4,
            ("_create_stdlib_context" | "_create_unverified_context", "keyfile") => 5,
            ("_create_stdlib_context" | "_create_unverified_context", "cafile") => 6,
            ("_create_stdlib_context" | "_create_unverified_context", "capath") => 7,
            ("_create_stdlib_context" | "_create_unverified_context", "cadata") => 8,
            _ => {
                return type_error(&format!(
                    "ssl.{function}() got an unexpected keyword argument '{name}'"
                ))
            }
        };
        while bound.len() <= index {
            bound.push(NONE);
        }
        if bound[index] != NONE {
            return type_error(&format!(
                "ssl.{function}() got multiple values for argument '{name}'"
            ));
        }
        bound[index] = item;
    }
    ssl_call(function, &bound)
}

/// Constants of the native `ssl` module.
pub(crate) fn ssl_constant(name: &str) -> i64 {
    match name {
        "CERT_NONE" => encode_int(CERT_NONE),
        "CERT_OPTIONAL" => encode_int(1),
        "CERT_REQUIRED" => encode_int(CERT_REQUIRED),
        "PROTOCOL_TLS" => encode_int(PROTOCOL_TLS),
        "PROTOCOL_TLS_CLIENT" => encode_int(PROTOCOL_TLS_CLIENT),
        "PROTOCOL_TLS_SERVER" => encode_int(PROTOCOL_TLS_SERVER),
        "PROTOCOL_TLSv1_2" => encode_int(5),
        "OP_ALL" => encode_int(OP_ALL),
        "HAS_SNI" => value::TRUE,
        "HAS_TLSv1_3" => value::TRUE,
        "Purpose" => purpose_class(),
        "SSLSocket" => ssl_socket_class(),
        // The class value behind `SSLContext(...)`; module attribute lookup
        // currently prefers the spec function, so `mod.rs` needs a
        // class-value hook to expose this (see the hand-off notes).
        "SSLContext" => ssl_context_class(),
        "SSLError" => ssl_exception_class("SSLError"),
        "SSLZeroReturnError" => ssl_exception_class("SSLZeroReturnError"),
        "SSLWantReadError" => ssl_exception_class("SSLWantReadError"),
        "SSLWantWriteError" => ssl_exception_class("SSLWantWriteError"),
        "SSLSyscallError" => ssl_exception_class("SSLSyscallError"),
        "SSLEOFError" => ssl_exception_class("SSLEOFError"),
        "SSLCertVerificationError" | "CertificateError" => {
            ssl_exception_class("SSLCertVerificationError")
        }
        "_SSLContext" => ssl_context_class(),
        "_SSLSocket" => ssl_socket_class(),
        "SSLObject" => ssl_object_class(),
        "MemoryBIO" => memory_bio_class(),
        "VerifyMode" => ssl_verify_mode_class(),
        "VerifyFlags" => ssl_verify_flags_class(),
        "Options" => ssl_options_class(),
        "TLSVersion" => ssl_tls_version_class(),
        "_SSLMethod" => ssl_method_class(),
        "_TLSContentType" => ssl_content_type_class(),
        "_TLSMessageType" => ssl_message_type_class(),
        "_TLSAlertType" => ssl_alert_type_class(),
        "_PROTOCOL_NAMES" => ssl_protocol_names(),
        // The `TLSVersion` numbers `ssl.py` builds its IntEnum from.
        "PROTO_MINIMUM_SUPPORTED" => encode_int(-2),
        "PROTO_SSLv3" => encode_int(0x300),
        "PROTO_TLSv1" => encode_int(0x301),
        "PROTO_TLSv1_1" => encode_int(0x302),
        "PROTO_TLSv1_2" => encode_int(0x303),
        "PROTO_TLSv1_3" => encode_int(0x304),
        "PROTO_MAXIMUM_SUPPORTED" => encode_int(-1),
        // `Certificate.public_bytes` encodings.
        "ENCODING_PEM" => encode_int(1),
        "ENCODING_DER" => encode_int(2),
        "Certificate" => ssl_sealed_class(
            "Certificate",
            ssl_certificate_init_entry as *const () as usize,
            ssl_certificate_new_entry as *const () as usize,
        ),
        "SSLSession" => ssl_sealed_class(
            "SSLSession",
            ssl_session_init_entry as *const () as usize,
            ssl_session_new_entry as *const () as usize,
        ),
        "PROTOCOL_SSLv23" => encode_int(PROTOCOL_TLS),
        "PROTOCOL_TLSv1" => encode_int(3),
        "PROTOCOL_TLSv1_1" => encode_int(4),
        "HAS_ECDH" => value::TRUE,
        "HAS_TLSv1_2" => value::TRUE,
        "HAS_PHA" => value::TRUE,
        "CHANNEL_BINDING_TYPES" => {
            value::list_new(vec![value::str_alloc("tls-unique".to_string())])
        }
        "OP_CIPHER_SERVER_PREFERENCE" => encode_int(0x400000),
        "OP_SINGLE_DH_USE" => encode_int(0x100000),
        "OP_SINGLE_ECDH_USE" => encode_int(0x080000),
        "OP_NO_COMPRESSION" => encode_int(0x20000),
        "OP_NO_SSLv2" => encode_int(0),
        "OP_NO_SSLv3" => encode_int(0x02000000),
        "OP_NO_TLSv1" => encode_int(0x04000000),
        "ALERT_DESCRIPTION_HANDSHAKE_FAILURE" => encode_int(40),
        "OP_NO_TLSv1_1" => encode_int(0x10000000),
        "OP_NO_TLSv1_2" => encode_int(0x08000000),
        "OP_NO_TLSv1_3" => encode_int(0x20000000),
        "OPENSSL_VERSION" => value::str_alloc("rustls 0.23".to_string()),
        "OPENSSL_VERSION_INFO" => value::tuple_new(vec![
            encode_int(0),
            encode_int(0),
            encode_int(0),
            encode_int(0),
            encode_int(0),
        ]),
        "OPENSSL_VERSION_NUMBER" => encode_int(0x3000_0000),
        "_OPENSSL_API_VERSION" => value::tuple_new(vec![
            encode_int(0),
            encode_int(0),
            encode_int(0),
            encode_int(0),
            encode_int(0),
        ]),
        "PEM_HEADER" => value::str_alloc("-----BEGIN CERTIFICATE-----".to_string()),
        "PEM_FOOTER" => value::str_alloc("-----END CERTIFICATE-----".to_string()),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'ssl' has no attribute '{name}'"),
        ),
    }
}

/// Positional dispatch for the four import spellings: `_ssl` reaches this
/// module as `ssl` through the alias table, and `ssl` keeps its own surface.
fn call_module(module: &str, function: &str, args: &[i64]) -> i64 {
    if module == "ssl" {
        ssl_call(function, args)
    } else {
        call(module, function, args)
    }
}

/// Keyword dispatch for the four import spellings.
fn call_kw_module(
    module: &str,
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if module == "ssl" {
        ssl_call_kw(function, args, keywords.to_vec())
    } else {
        call_kw(module, function, args, keywords.to_vec())
    }
}

/// Module-level constants: `socket`/`_socket` share [`constant`] (including
/// its `has_ipv6` build flag), while `ssl`/`_ssl` own [`ssl_constant`].
fn constant_module(module: &str, name: &str) -> Option<i64> {
    if module == "ssl" {
        return Some(ssl_constant(name));
    }
    if name == "has_ipv6" {
        return Some(value::bool_value(has_ipv6()));
    }
    Some(constant(module, name))
}

/// `socket.AddressFamily`/`socket.SocketKind`: identity-stable classes whose
/// members are the plain integer AF_*/SOCK_* values. CPython builds real
/// `IntEnum` classes here; downstream code (`anyio`) only reads the members
/// and compares them with integers, which these stand-ins satisfy.
fn socket_enum_class(name: &str) -> i64 {
    let key = format!("socket.{name}");
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    let members: &[(&str, i64)] = match name {
        "AddressFamily" => &[
            ("AF_UNSPEC", AF_UNSPEC),
            ("AF_UNIX", AF_UNIX),
            ("AF_INET", AF_INET),
            ("AF_INET6", AF_INET6),
            ("AF_ALG", 38),
            ("AF_CAN", 29),
            ("AF_RDS", 21),
            ("AF_TIPC", 30),
            ("AF_VSOCK", 40),
            ("AF_NETLINK", 16),
            ("AF_PACKET", 17),
            ("AF_BLUETOOTH", 31),
        ],
        _ => &[
            ("SOCK_STREAM", SOCK_STREAM),
            ("SOCK_DGRAM", SOCK_DGRAM),
            ("SOCK_RAW", 3),
            ("SOCK_RDM", 4),
            ("SOCK_SEQPACKET", 5),
            ("SOCK_NONBLOCK", 0o4000),
            ("SOCK_CLOEXEC", 0o2000000),
        ],
    };
    let class = value::class_new(name.to_string(), NONE, Vec::new());
    let module = value::str_alloc("socket".to_string());
    let roots = heap::root_values(&[class, module]);
    value::class_set_attr(class, "__module__".to_string(), module);
    for (member, number) in members {
        value::class_set_attr(class, (*member).to_string(), encode_int(*number));
    }
    globals::registry_set(&key, class);
    heap::release_roots(roots);
    class
}

/// `socket.gaierror`/`socket.herror`: real `OSError` subclasses so `raise`,
/// `except` and `__base__` see the class hierarchy. Each class is cached in
/// the registry so both the `socket` and `_socket` spellings return the same
/// class object, and rebuilt when the cached base belongs to an earlier
/// runtime initialisation.
fn socket_error_class(name: &str) -> i64 {
    // The class must derive from the thread's live `OSError` class: the
    // native exception class cache is rebuilt per runtime initialisation, so
    // a registry entry whose base belongs to an earlier generation is stale.
    let base = exc::exception_class(OS_ERROR);
    let key = format!("socket.{name}.class");
    if let Some(class) = globals::registry_get(&key) {
        if value::class_mro(class).get(1) == Some(&base) {
            return class;
        }
    }
    let class = value::class_new(name.to_string(), base, Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(&key, class);
    heap::release_roots(roots);
    class
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(call_module),
    call_kw_module: Some(call_kw_module),
    constant_module: Some(constant_module),
    getattr_module: Some(class_value),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

