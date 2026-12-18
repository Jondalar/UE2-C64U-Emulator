//! [`UserNet`]: libslirp user-mode networking (feature `slirp`). The poll of libslirp's sockets is `poll(2)` on Unix
//! and `WSAPoll` on Windows ([`sys`], docs/specs/S22-windows.md §4).

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::ptr::{self, NonNull};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use ue2_core::host::NetBackend;

use crate::{ffi, web_proxy, HostFwd, DNS, GUEST, HOST, NETMASK, NETWORK};

/// A libslirp timer handed out by `timer_new_opaque`; the handle given to libslirp is its index + 1.
struct Timer {
    id: ffi::SlirpTimerId,
    cb_opaque: *mut c_void,
    expire_ms: Option<i64>,
}

/// Callback state behind libslirp's `opaque` pointer.
struct State {
    epoch: Instant,
    /// Frames libslirp sent towards the guest since the last poll.
    to_guest: Vec<Vec<u8>>,
    timers: Vec<Option<Timer>>,
}

impl State {
    fn clock_ms(&self) -> i64 {
        self.epoch.elapsed().as_millis() as i64
    }
}

/// How long [`UserNet::hold_ends`] keeps a connection's end from libslirp while the guest takes none of its data.
const HOLD_STALL: Duration = Duration::from_secs(10);

/// A socket whose end [`UserNet::hold_ends`] keeps from libslirp.
struct Held {
    /// Bytes libslirp still holds for the guest.
    queued: usize,
    /// When `queued` last fell.
    since: Instant,
}

/// libslirp instance with its port forwards. Dropping it closes every socket.
pub struct UserNet {
    slirp: NonNull<ffi::Slirp>,
    /// Owned; freed in `Drop` after `slirp_cleanup`, which still calls back into it.
    state: *mut State,
    /// Rebuilt by every poll.
    pollfds: Vec<sys::PollFd>,
    /// Rebuilt by every poll.
    held: HashMap<ffi::Socket, Held>,
    /// [`HOLD_STALL`]; tests shorten it.
    hold_stall: Duration,
    /// Stops accepting when the instance goes.
    web_proxy: Option<web_proxy::WebProxy>,
}

fn in_addr_of(ip: Ipv4Addr) -> ffi::InAddr {
    ffi::InAddr { s_addr: u32::from_ne_bytes(ip.octets()) }
}

const IN6_ANY: ffi::In6Addr = ffi::In6Addr { s6_addr: [0; 16] };

impl UserNet {
    /// Start the virtual network and listen on every forward. Fails when a host port cannot be bound.
    pub fn new(forwards: &[HostFwd]) -> Result<Self> {
        let cfg = ffi::SlirpConfig {
            version: ffi::SLIRP_CONFIG_VERSION,
            restricted: 0,
            in_enabled: true,
            vnetwork: in_addr_of(NETWORK),
            vnetmask: in_addr_of(NETMASK),
            vhost: in_addr_of(HOST),
            in6_enabled: false,
            vprefix_addr6: IN6_ANY,
            vprefix_len: 0,
            vhost6: IN6_ANY,
            vhostname: ptr::null(),
            tftp_server_name: ptr::null(),
            tftp_path: ptr::null(),
            bootfile: ptr::null(),
            vdhcp_start: in_addr_of(GUEST),
            vnameserver: in_addr_of(DNS),
            vnameserver6: IN6_ANY,
            vdnssearch: ptr::null(),
            vdomainname: ptr::null(),
            if_mtu: 0,
            if_mru: 0,
            disable_host_loopback: false,
            enable_emu: false,
            outbound_addr: ptr::null_mut(),
            outbound_addr6: ptr::null_mut(),
            disable_dns: false,
            disable_dhcp: false,
            #[cfg(windows)]
            mfr_id: 0,
            #[cfg(windows)]
            oob_eth_addr: [0; 6],
        };
        sys::init()?;
        let state = Box::into_raw(Box::new(State { epoch: Instant::now(), to_guest: Vec::new(), timers: Vec::new() }));
        // SAFETY: `cfg` is read during the call only; `CALLBACKS` is static and `state` lives until `Drop`.
        let Some(slirp) = NonNull::new(unsafe { ffi::slirp_new(&cfg, &CALLBACKS, state.cast()) }) else {
            // SAFETY: libslirp did not keep `state`.
            drop(unsafe { Box::from_raw(state) });
            bail!("libslirp: slirp_new failed");
        };
        let mut net = UserNet {
            slirp,
            state,
            pollfds: Vec::new(),
            held: HashMap::new(),
            hold_stall: HOLD_STALL,
            web_proxy: None,
        };
        for fwd in forwards {
            net.add_hostfwd(fwd)?;
        }
        Ok(net)
    }

    /// Listen on one more forward. Fails when the host port cannot be bound.
    pub fn add_hostfwd(&mut self, fwd: &HostFwd) -> Result<()> {
        // SAFETY: valid instance; plain values.
        let rc = unsafe {
            ffi::slirp_add_hostfwd(
                self.slirp.as_ptr(),
                c_int::from(fwd.udp),
                in_addr_of(fwd.host_addr),
                c_int::from(fwd.host_port),
                in_addr_of(GUEST),
                c_int::from(fwd.guest_port),
            )
        };
        if rc < 0 {
            bail!("hostfwd {fwd}: cannot listen on {}:{} (port in use?)", fwd.host_addr, fwd.host_port);
        }
        Ok(())
    }

    /// Forward a free TCP port on 127.0.0.1 to `guest_port` and return it. The OS picks the port; one taken again
    /// before libslirp binds it is replaced by the next.
    pub fn add_loopback_forward(&mut self, guest_port: u16) -> Result<u16> {
        for _ in 0..8 {
            let host_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
            let fwd = HostFwd { udp: false, host_addr: Ipv4Addr::LOCALHOST, host_port, guest_port };
            if self.add_hostfwd(&fwd).is_ok() {
                return Ok(host_port);
            }
        }
        bail!("no free loopback port for a forward to guest port {guest_port}")
    }

    /// Serve the web UI proxy on `listener` (docs/status/network.md, "Web UI proxy"): it connects through a new
    /// loopback forward to the firmware web server on guest port 80. Returns the proxy address and the forward's
    /// host port. The proxy runs on its own threads and stops accepting when this instance is dropped.
    pub fn start_web_proxy(&mut self, listener: TcpListener) -> Result<(SocketAddr, u16)> {
        let via = self.add_loopback_forward(web_proxy::WEB_GUEST_PORT)?;
        let proxy = web_proxy::WebProxy::start(listener, SocketAddr::from((Ipv4Addr::LOCALHOST, via)))?;
        let addr = proxy.local_addr();
        self.web_proxy = Some(proxy);
        Ok((addr, via))
    }

    /// libslirp version string, e.g. "4.9.4".
    pub fn version() -> String {
        // SAFETY: returns a static NUL-terminated string.
        unsafe { CStr::from_ptr(ffi::slirp_version_string()) }.to_string_lossy().into_owned()
    }

    /// Run the libslirp timers that are due.
    fn fire_timers(&mut self) {
        let due: Vec<(ffi::SlirpTimerId, *mut c_void)> = {
            // SAFETY: no libslirp call is active, so no callback holds the state.
            let state = unsafe { &mut *self.state };
            let now = state.clock_ms();
            state
                .timers
                .iter_mut()
                .flatten()
                .filter(|t| t.expire_ms.is_some_and(|at| at <= now))
                .map(|t| {
                    t.expire_ms = None;
                    (t.id, t.cb_opaque)
                })
                .collect()
        };
        for (id, cb_opaque) in due {
            // SAFETY: id and cb_opaque come from `timer_new_opaque` of this instance.
            unsafe { ffi::slirp_handle_timer(self.slirp.as_ptr(), id, cb_opaque) };
        }
    }

    /// The host side closed or reset a TCP connection while libslirp still holds data for the guest: hide the
    /// socket's poll results from libslirp until the guest has acknowledged that data, or has taken none of it for
    /// `hold_stall`. Seeing a reset earlier, libslirp resets the guest's connection at once and drops the data
    /// (`soread` → `tcp_drop`), which on a real network reaches the guest before the reset.
    fn hold_ends(&mut self) {
        if !self.pollfds.iter().any(|p| p.revents & sys::ENDED != 0) {
            self.held.clear();
            return;
        }
        let queued = send_queues(self.slirp);
        let now = Instant::now();
        let mut held = HashMap::new();
        for p in self.pollfds.iter_mut().filter(|p| p.revents & sys::ENDED != 0) {
            let Some(&bytes) = queued.get(&p.fd) else { continue };
            if !sys::at_end(p.fd) {
                continue;
            }
            // Progress, or a new connection on a reused socket, restarts the clock.
            let since = match self.held.get(&p.fd) {
                Some(h) if h.queued == bytes => h.since,
                _ => now,
            };
            if now.duration_since(since) < self.hold_stall {
                p.revents = 0;
            }
            held.insert(p.fd, Held { queued: bytes, since });
        }
        self.held = held;
    }
}

/// Bytes libslirp holds for the guest per TCP socket, sent or not but unacknowledged. Sockets with none are left out.
fn send_queues(slirp: NonNull<ffi::Slirp>) -> HashMap<ffi::Socket, usize> {
    // SAFETY: a valid instance; no libslirp call is active.
    let text = unsafe { ffi::slirp_connection_info(slirp.as_ptr()) };
    if text.is_null() {
        return HashMap::new();
    }
    // SAFETY: a NUL-terminated string that is ours. It comes from `g_malloc`, which is the C library's `malloc` since
    // GLib 2.46, so the C library's `free` releases it.
    let table = unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned();
    unsafe { sys::free(text.cast()) };
    parse_send_queues(&table)
}

/// The TCP rows of `slirp_connection_info`'s table, `TCP[state] socket source-address port destination-address port
/// RecvQ SendQ`, as socket → SendQ where that is not 0. SendQ is libslirp's buffer towards the guest (`so_snd`).
fn parse_send_queues(table: &str) -> HashMap<ffi::Socket, usize> {
    table
        .lines()
        .filter_map(|line| match line.split_whitespace().collect::<Vec<_>>()[..] {
            [proto, socket, _, _, _, _, _, send_q] if proto.starts_with("TCP[") => {
                Some((sys::parse_socket(socket)?, send_q.parse().ok()?))
            }
            _ => None,
        })
        .filter(|&(_, bytes)| bytes > 0)
        .collect()
}

impl NetBackend for UserNet {
    fn send(&mut self, frame: &[u8]) {
        let Ok(len) = c_int::try_from(frame.len()) else { return };
        // SAFETY: libslirp copies what it keeps; callbacks only touch `state`.
        unsafe { ffi::slirp_input(self.slirp.as_ptr(), frame.as_ptr(), len) };
    }

    /// One non-blocking round: collect libslirp's sockets, `poll` them with a zero timeout, hold back the end of
    /// connections whose data the guest has not taken yet (`hold_ends`), let libslirp process the results and its
    /// TCP timers, fire due timers, then hand over the frames for the guest.
    fn poll(&mut self, deliver: &mut dyn FnMut(&[u8])) {
        self.pollfds.clear();
        let fds: *mut Vec<sys::PollFd> = &mut self.pollfds;
        let mut timeout = 0;
        // SAFETY: `add_poll` only pushes onto `self.pollfds`, which nothing else touches during the call.
        unsafe { ffi::pollfds_fill(self.slirp.as_ptr(), &mut timeout, add_poll, fds.cast()) };
        let ready = sys::poll(&mut self.pollfds);
        self.hold_ends();
        // SAFETY: as above; `get_revents` only reads `self.pollfds`.
        unsafe { ffi::slirp_pollfds_poll(self.slirp.as_ptr(), c_int::from(ready < 0), get_revents, fds.cast()) };
        self.fire_timers();
        // SAFETY: no libslirp call is active.
        let frames = std::mem::take(unsafe { &mut (*self.state).to_guest });
        for frame in &frames {
            deliver(frame);
        }
    }
}

impl Drop for UserNet {
    fn drop(&mut self) {
        // SAFETY: the instance is valid and never used again; cleanup may still call `timer_free`, so the state
        // goes last.
        unsafe {
            ffi::slirp_cleanup(self.slirp.as_ptr());
            drop(Box::from_raw(self.state));
        }
    }
}

static CALLBACKS: ffi::SlirpCb = ffi::SlirpCb {
    send_packet,
    guest_error,
    clock_get_ns,
    timer_new: None,
    timer_free,
    timer_mod,
    register_poll_fd: ignore_fd,
    unregister_poll_fd: ignore_fd,
    notify,
    init_completed: None,
    timer_new_opaque,
    #[cfg(windows)]
    register_poll_socket: ignore_socket,
    #[cfg(windows)]
    unregister_poll_socket: ignore_socket,
};

/// # Safety
/// `opaque` is the `State` given to `slirp_new`, not otherwise borrowed while libslirp runs.
unsafe fn state<'a>(opaque: *mut c_void) -> &'a mut State {
    &mut *opaque.cast::<State>()
}

unsafe extern "C" fn send_packet(buf: *const c_void, len: usize, opaque: *mut c_void) -> isize {
    let frame = std::slice::from_raw_parts(buf.cast::<u8>(), len);
    state(opaque).to_guest.push(frame.to_vec());
    len as isize
}

unsafe extern "C" fn guest_error(msg: *const c_char, _opaque: *mut c_void) {
    eprintln!("net: libslirp: guest error: {}", CStr::from_ptr(msg).to_string_lossy());
}

unsafe extern "C" fn clock_get_ns(opaque: *mut c_void) -> i64 {
    state(opaque).epoch.elapsed().as_nanos() as i64
}

unsafe extern "C" fn timer_new_opaque(
    id: ffi::SlirpTimerId,
    cb_opaque: *mut c_void,
    opaque: *mut c_void,
) -> *mut c_void {
    let timers = &mut state(opaque).timers;
    timers.push(Some(Timer { id, cb_opaque, expire_ms: None }));
    timers.len() as *mut c_void
}

/// The `Timer` slot of a handle from `timer_new_opaque`.
unsafe fn timer<'a>(handle: *mut c_void, opaque: *mut c_void) -> &'a mut Option<Timer> {
    &mut state(opaque).timers[handle as usize - 1]
}

unsafe extern "C" fn timer_free(handle: *mut c_void, opaque: *mut c_void) {
    *timer(handle, opaque) = None;
}

unsafe extern "C" fn timer_mod(handle: *mut c_void, expire_ms: i64, opaque: *mut c_void) {
    if let Some(t) = timer(handle, opaque) {
        t.expire_ms = Some(expire_ms);
    }
}

/// Sockets are collected afresh by every `slirp_pollfds_fill`, so registration needs no bookkeeping.
unsafe extern "C" fn ignore_fd(_fd: c_int, _opaque: *mut c_void) {}

#[cfg(windows)]
unsafe extern "C" fn ignore_socket(_socket: ffi::Socket, _opaque: *mut c_void) {}

/// Nothing sleeps on libslirp: the emulation thread polls it after every slice.
unsafe extern "C" fn notify(_opaque: *mut c_void) {}

unsafe extern "C" fn add_poll(fd: ffi::Socket, events: c_int, opaque: *mut c_void) -> c_int {
    let fds = &mut *opaque.cast::<Vec<sys::PollFd>>();
    let events = sys::REQUEST.iter().filter(|(s, _)| events & s != 0).fold(0, |acc, (_, p)| acc | p);
    fds.push(sys::poll_fd(fd, events));
    fds.len() as c_int - 1
}

unsafe extern "C" fn get_revents(idx: c_int, opaque: *mut c_void) -> c_int {
    let fds = &*opaque.cast::<Vec<sys::PollFd>>();
    let Some(fd) = usize::try_from(idx).ok().and_then(|i| fds.get(i)) else { return 0 };
    sys::RESULT.iter().filter(|(_, p)| fd.revents & p != 0).fold(0, |acc, (s, _)| acc | s)
}

/// `poll(2)` over libslirp's sockets.
#[cfg(unix)]
mod sys {
    use std::ffi::c_int;

    use crate::ffi;

    pub type PollFd = libc::pollfd;

    /// libslirp's poll flags and the `poll(2)` events they request.
    pub const REQUEST: [(c_int, libc::c_short); 5] = [
        (ffi::SLIRP_POLL_IN, libc::POLLIN),
        (ffi::SLIRP_POLL_OUT, libc::POLLOUT),
        (ffi::SLIRP_POLL_PRI, libc::POLLPRI),
        (ffi::SLIRP_POLL_ERR, libc::POLLERR),
        (ffi::SLIRP_POLL_HUP, libc::POLLHUP),
    ];
    /// The returned events libslirp is told about.
    pub const RESULT: [(c_int, libc::c_short); 5] = REQUEST;
    /// Results of a socket whose peer closed or reset it, or that failed.
    pub const ENDED: libc::c_short = libc::POLLHUP | libc::POLLERR;

    pub use libc::free;

    pub fn poll_fd(fd: ffi::Socket, events: libc::c_short) -> PollFd {
        libc::pollfd { fd, events, revents: 0 }
    }

    /// `slirp_connection_info` prints a socket in decimal.
    pub fn parse_socket(text: &str) -> Option<ffi::Socket> {
        text.parse().ok()
    }

    /// Nothing is left to read from the socket: its peer closed or reset it. The peek leaves the data in place, and a
    /// pending error too, except on Linux, where libslirp then ends the connection on the read of 0 instead.
    pub fn at_end(fd: ffi::Socket) -> bool {
        let mut byte = 0u8;
        // SAFETY: a one-byte buffer; MSG_PEEK takes nothing out of the socket, MSG_DONTWAIT never blocks.
        let n = unsafe { libc::recv(fd, std::ptr::from_mut(&mut byte).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
        n == 0
            || (n < 0
                && !matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN | libc::EINTR)))
    }

    pub fn init() -> anyhow::Result<()> {
        Ok(())
    }

    /// Zero timeout; < 0 on error.
    pub fn poll(fds: &mut [PollFd]) -> c_int {
        // SAFETY: the slice holds `len` initialised entries.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 0) }
    }
}

/// `WSAPoll` over libslirp's sockets (docs/specs/S22-windows.md §4). It fails with WSAEINVAL when asked for
/// `POLLPRI` or with no socket, and `POLLERR`/`POLLHUP` are results only.
#[cfg(windows)]
mod sys {
    use std::ffi::{c_int, c_void};
    use std::sync::OnceLock;

    use windows_sys::Win32::Networking::WinSock::{
        recv, WSAGetLastError, WSAPoll, WSAStartup, MSG_PEEK, POLLERR, POLLHUP, POLLRDBAND, POLLRDNORM, POLLWRNORM,
        SOCKET_ERROR, WSADATA, WSAEWOULDBLOCK, WSAPOLLFD,
    };

    use crate::ffi;

    pub type PollFd = WSAPOLLFD;

    pub const REQUEST: [(c_int, i16); 2] = [(ffi::SLIRP_POLL_IN, POLLRDNORM), (ffi::SLIRP_POLL_OUT, POLLWRNORM)];
    pub const RESULT: [(c_int, i16); 5] = [
        (ffi::SLIRP_POLL_IN, POLLRDNORM),
        (ffi::SLIRP_POLL_OUT, POLLWRNORM),
        (ffi::SLIRP_POLL_PRI, POLLRDBAND),
        (ffi::SLIRP_POLL_ERR, POLLERR),
        (ffi::SLIRP_POLL_HUP, POLLHUP),
    ];
    /// Results of a socket whose peer closed or reset it, or that failed.
    pub const ENDED: i16 = POLLHUP | POLLERR;

    extern "C" {
        /// The C runtime's `free`, the one vcpkg's GLib allocates from (both use the dynamic UCRT).
        pub fn free(ptr: *mut c_void);
    }

    pub fn poll_fd(fd: ffi::Socket, events: i16) -> PollFd {
        WSAPOLLFD { fd, events, revents: 0 }
    }

    /// `slirp_connection_info` prints a `SOCKET` in hex on Win64.
    pub fn parse_socket(text: &str) -> Option<ffi::Socket> {
        usize::from_str_radix(text, 16).ok()
    }

    /// Nothing is left to read from the socket: its peer closed or reset it. The peek leaves data and error in place.
    /// libslirp's sockets are non-blocking.
    pub fn at_end(fd: ffi::Socket) -> bool {
        let mut byte = 0u8;
        // SAFETY: a one-byte buffer; MSG_PEEK takes nothing out of the socket.
        let n = unsafe { recv(fd, &mut byte, 1, MSG_PEEK) };
        // SAFETY: plain call on this thread.
        n == 0 || (n == SOCKET_ERROR && unsafe { WSAGetLastError() } != WSAEWOULDBLOCK)
    }

    /// Winsock for libslirp's sockets: std starts it only with its own first socket.
    pub fn init() -> anyhow::Result<()> {
        static STARTED: OnceLock<i32> = OnceLock::new();
        let rc = *STARTED.get_or_init(|| {
            // SAFETY: WSADATA is plain data the call fills in.
            let mut data: WSADATA = unsafe { std::mem::zeroed() };
            // SAFETY: version 2.2 into a valid WSADATA; never paired with WSACleanup, as std does not either.
            unsafe { WSAStartup(0x0202, &mut data) }
        });
        anyhow::ensure!(rc == 0, "WSAStartup failed ({rc})");
        Ok(())
    }

    /// Zero timeout; < 0 on error. No socket: nothing to wait for.
    pub fn poll(fds: &mut [PollFd]) -> c_int {
        if fds.is_empty() {
            return 0;
        }
        // SAFETY: the slice holds `len` initialised entries.
        unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, 0) }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread::{sleep, JoinHandle};
    use std::time::Duration;

    use super::*;

    const GUEST_MAC: [u8; 6] = [0x02, 0x15, 0x41, 0x01, 0x02, 0x03];

    /// Poll until a frame satisfying `want` arrives, or one second passes.
    fn wait_for(net: &mut UserNet, want: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            let mut found = None;
            net.poll(&mut |f| {
                if found.is_none() && want(f) {
                    found = Some(f.to_vec());
                }
            });
            if found.is_some() {
                return found;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    /// Minimal DHCPDISCOVER from `GUEST_MAC` (RFC 2131). UDP checksum 0 means none; slirp checks the IP header's.
    fn dhcp_discover() -> Vec<u8> {
        let mut bootp = vec![0u8; 240];
        bootp[..4].copy_from_slice(&[1, 1, 6, 0]);
        bootp[4..8].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        bootp[28..34].copy_from_slice(&GUEST_MAC);
        bootp[236..240].copy_from_slice(&[99, 130, 83, 99]);
        bootp.extend_from_slice(&[53, 1, 1, 255]);
        let udp_len = 8 + bootp.len() as u16;
        let mut f = [0xFF; 6].to_vec();
        f.extend_from_slice(&GUEST_MAC);
        f.extend_from_slice(&[0x08, 0x00, 0x45, 0x00]);
        f.extend_from_slice(&(20 + udp_len).to_be_bytes());
        f.extend_from_slice(&[0, 0, 0, 0, 64, 17, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 0, 68, 0, 67]);
        f.extend_from_slice(&udp_len.to_be_bytes());
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&bootp);
        let sum = checksum(&f[14..34]);
        f[24..26].copy_from_slice(&sum.to_be_bytes());
        f
    }

    /// Internet checksum (RFC 1071).
    fn checksum(data: &[u8]) -> u16 {
        let mut sum = data
            .chunks(2)
            .fold(0u32, |acc, w| acc + u32::from(u16::from_be_bytes([w[0], w.get(1).copied().unwrap_or(0)])));
        while sum > 0xFFFF {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
        !(sum as u16)
    }

    /// ARP request from the guest for the gateway; libslirp learns the guest's MAC from it.
    fn arp_request() -> Vec<u8> {
        let mut f = [0xFF; 6].to_vec();
        f.extend_from_slice(&GUEST_MAC);
        f.extend_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0x00, 6, 4, 0, 1]);
        f.extend_from_slice(&GUEST_MAC);
        f.extend_from_slice(&GUEST.octets());
        f.extend_from_slice(&[0; 6]);
        f.extend_from_slice(&HOST.octets());
        f
    }

    const FIN: u8 = 0x01;
    const SYN: u8 = 0x02;
    const RST: u8 = 0x04;
    const ACK: u8 = 0x10;
    const GUEST_PORT: u16 = 40000;
    /// The guest's receive window: libslirp sends no more unacknowledged.
    const WINDOW: u16 = 512;
    /// What the host server sends, many windows.
    const SENT: usize = 8192;

    /// TCP segment from the guest's `GUEST_PORT` to `port` on the gateway, which libslirp maps to the host's loopback.
    fn tcp_frame(port: u16, seq: u32, ack: u32, flags: u8) -> Vec<u8> {
        let mut tcp = GUEST_PORT.to_be_bytes().to_vec();
        tcp.extend_from_slice(&port.to_be_bytes());
        tcp.extend_from_slice(&seq.to_be_bytes());
        tcp.extend_from_slice(&ack.to_be_bytes());
        tcp.extend_from_slice(&[0x50, flags]);
        tcp.extend_from_slice(&WINDOW.to_be_bytes());
        tcp.extend_from_slice(&[0; 4]);
        let mut pseudo = [GUEST.octets(), HOST.octets()].concat();
        pseudo.extend_from_slice(&[0, 6, 0, tcp.len() as u8]);
        pseudo.extend_from_slice(&tcp);
        let sum = checksum(&pseudo);
        tcp[16..18].copy_from_slice(&sum.to_be_bytes());
        let mut ip = vec![0x45, 0, 0, 20 + tcp.len() as u8, 0, 0, 0x40, 0, 64, 6, 0, 0];
        ip.extend_from_slice(&GUEST.octets());
        ip.extend_from_slice(&HOST.octets());
        let sum = checksum(&ip);
        ip[10..12].copy_from_slice(&sum.to_be_bytes());
        let mut f = [0xFF; 6].to_vec();
        f.extend_from_slice(&GUEST_MAC);
        f.extend_from_slice(&[0x08, 0x00]);
        f.extend_from_slice(&ip);
        f.extend_from_slice(&tcp);
        f
    }

    /// A TCP segment libslirp sent the guest: flags, sequence number, payload.
    fn tcp_segment(f: &[u8]) -> Option<(u8, u32, &[u8])> {
        if f.len() < 34 || f[12..14] != [0x08, 0x00] || f[23] != 6 {
            return None;
        }
        let ihl = usize::from(f[14] & 0x0F) * 4;
        let tcp = f.get(14 + ihl..14 + usize::from(u16::from_be_bytes([f[16], f[17]])))?;
        let seq = u32::from_be_bytes(tcp.get(4..8)?.try_into().ok()?);
        Some((*tcp.get(13)?, seq, tcp.get(usize::from(tcp[12] >> 4) * 4..)?))
    }

    /// The guest's end of a TCP connection to a host port, as raw frames.
    struct GuestTcp {
        port: u16,
        /// The guest's next sequence number.
        seq: u32,
        /// The host's next sequence number, what the guest acknowledges.
        next: u32,
        /// What the guest acknowledged last.
        acked: u32,
        received: usize,
        reset: bool,
    }

    impl GuestTcp {
        /// ARP for the gateway, then the handshake.
        fn connect(net: &mut UserNet, port: u16) -> Self {
            net.send(&arp_request());
            wait_for(net, |f| f.len() >= 42 && f[12..14] == [0x08, 0x06]).expect("ARP reply");
            net.send(&tcp_frame(port, 1000, 0, SYN));
            let is_syn_ack = |f: &[u8]| tcp_segment(f).is_some_and(|(flags, ..)| flags & (SYN | ACK) == SYN | ACK);
            let syn_ack = wait_for(net, is_syn_ack).expect("SYN-ACK");
            let next = tcp_segment(&syn_ack).unwrap().1.wrapping_add(1);
            net.send(&tcp_frame(port, 1001, next, ACK));
            GuestTcp { port, seq: 1001, next, acked: next, received: 0, reset: false }
        }

        /// One poll: take the data that comes in order, note a reset, acknowledge what came when `ack`.
        fn poll(&mut self, net: &mut UserNet, ack: bool) {
            let mut frames = Vec::new();
            net.poll(&mut |f| frames.push(f.to_vec()));
            for (flags, seq, payload) in frames.iter().filter_map(|f| tcp_segment(f)) {
                assert_eq!(flags & FIN, 0, "a reset, not a close");
                self.reset |= flags & RST != 0;
                if seq == self.next && !payload.is_empty() {
                    self.next = self.next.wrapping_add(payload.len() as u32);
                    self.received += payload.len();
                }
            }
            if ack && self.acked != self.next {
                net.send(&tcp_frame(self.port, self.seq, self.next, ACK));
                self.acked = self.next;
            }
        }

        /// Poll until `done`; two seconds at most.
        fn poll_until(&mut self, net: &mut UserNet, ack: bool, done: impl Fn(&Self) -> bool) {
            let start = Instant::now();
            while !done(self) {
                assert!(start.elapsed() < Duration::from_secs(2), "timed out");
                self.poll(net, ack);
                sleep(Duration::from_millis(1));
            }
        }
    }

    /// SO_LINGER 0: closing `s` resets the connection.
    fn linger_zero(s: &TcpStream) {
        #[cfg(unix)]
        let rc = {
            use std::os::fd::AsRawFd;
            let l = libc::linger { l_onoff: 1, l_linger: 0 };
            let len = std::mem::size_of::<libc::linger>() as libc::socklen_t;
            // SAFETY: a valid socket and option value.
            unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, ptr::from_ref(&l).cast(), len) }
        };
        #[cfg(windows)]
        let rc = {
            use std::os::windows::io::AsRawSocket;
            use windows_sys::Win32::Networking::WinSock::{setsockopt, LINGER, SOL_SOCKET, SO_LINGER};
            let l = LINGER { l_onoff: 1, l_linger: 0 };
            let len = std::mem::size_of::<LINGER>() as i32;
            // SAFETY: a valid socket and option value.
            unsafe { setsockopt(s.as_raw_socket() as usize, SOL_SOCKET, SO_LINGER, ptr::from_ref(&l).cast(), len) }
        };
        assert_eq!(rc, 0, "SO_LINGER");
    }

    /// A host server on loopback that sends `SENT` bytes, then resets the connection when told.
    fn resetting_server() -> (u16, mpsc::Sender<()>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (reset, told) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(&[0x5A; SENT]).unwrap();
            told.recv().unwrap();
            linger_zero(&s);
        });
        (port, reset, server)
    }

    /// Connect the guest to a `resetting_server`, take one window while libslirp reads all `SENT` bytes, then let the
    /// server reset the connection. Returns once libslirp's socket has the reset.
    fn reset_with_data_queued(net: &mut UserNet) -> GuestTcp {
        let (port, reset, server) = resetting_server();
        let mut guest = GuestTcp::connect(net, port);
        let start = Instant::now();
        let fd = loop {
            guest.poll(net, false);
            if let Some((&fd, _)) = send_queues(net.slirp).iter().find(|&(_, &bytes)| bytes == SENT) {
                break fd;
            }
            assert!(start.elapsed() < Duration::from_secs(2), "libslirp did not read all the server sent");
            sleep(Duration::from_millis(1));
        };
        reset.send(()).unwrap();
        server.join().unwrap();
        while !sys::at_end(fd) {
            assert!(start.elapsed() < Duration::from_secs(4), "no reset on libslirp's socket");
            guest.poll(net, false);
            sleep(Duration::from_millis(1));
        }
        assert!(guest.received <= usize::from(WINDOW), "one window at most, unacknowledged");
        guest
    }

    #[test]
    fn send_queues_come_from_the_tcp_rows() {
        let fd = sys::parse_socket("17").unwrap();
        let table = "  Protocol[State]    FD  Source Address  Port   Dest. Address  Port RecvQ SendQ\n  \
             TCP[ESTABLISHED]    17       10.0.2.15 40000    140.82.121.4   443     0 60840\n  \
             TCP[ESTABLISHED]    18       10.0.2.15 40001    140.82.121.4   443     0     0\n  \
             TCP[HOST_FORWARD]    5       127.0.0.1 47123       10.0.2.15    23     0     0\n  \
             UDP[34 sec]         19       10.0.2.15 51000        10.0.2.3    53     0    12\n";
        assert_eq!(parse_send_queues(table), HashMap::from([(fd, 60840)]));
        #[cfg(windows)]
        assert_eq!(sys::parse_socket("1a4"), Some(0x1A4), "hex on Win64");
    }

    #[test]
    fn a_host_reset_reaches_the_guest_after_the_data() {
        let mut net = UserNet::new(&[]).unwrap();
        let mut guest = reset_with_data_queued(&mut net);
        for _ in 0..50 {
            guest.poll(&mut net, false);
            sleep(Duration::from_millis(2));
        }
        assert!(!guest.reset, "held while the guest has not taken the data");
        guest.poll_until(&mut net, true, |g| g.reset);
        assert_eq!(guest.received, SENT, "every byte before the reset");
    }

    #[test]
    fn a_host_reset_reaches_a_stalled_guest_after_the_stall_time() {
        let mut net = UserNet::new(&[]).unwrap();
        net.hold_stall = Duration::from_millis(200);
        let mut guest = reset_with_data_queued(&mut net);
        let start = Instant::now();
        guest.poll_until(&mut net, false, |g| g.reset);
        assert!(start.elapsed() >= Duration::from_millis(100), "held for about the stall time");
        assert!(guest.received <= usize::from(WINDOW));
    }

    #[test]
    fn dhcp_offers_the_guest_address() {
        let mut net = UserNet::new(&[]).unwrap();
        assert!(UserNet::version().starts_with('4'));
        net.send(&dhcp_discover());
        let is_offer = |f: &[u8]| f.len() > 58 && f[23] == 17 && f[34..38] == [0, 67, 0, 68];
        let offer = wait_for(&mut net, is_offer).expect("DHCPOFFER");
        assert_eq!(offer[0..6], [0xFF; 6], "broadcast: the client has no address yet");
        assert_eq!(offer[42 + 16..42 + 20], GUEST.octets(), "yiaddr");
    }

    #[test]
    fn hostfwd_connection_reaches_the_guest_segment() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let fwd = HostFwd { udp: false, host_addr: Ipv4Addr::LOCALHOST, host_port: port, guest_port: 80 };
        let mut net = UserNet::new(&[fwd]).unwrap();
        assert!(UserNet::new(&[fwd]).is_err(), "port already taken by the first instance");
        let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        // slirp accepts, then resolves the guest: an ARP request for 10.0.2.15 goes onto the segment.
        let arp = wait_for(&mut net, |f| f.len() >= 42 && f[12..14] == [0x08, 0x06]).expect("ARP request");
        assert_eq!((arp[0..6] == [0xFF; 6], &arp[38..42]), (true, &GUEST.octets()[..]));
    }

    #[test]
    fn web_proxy_connects_through_a_loopback_forward() {
        let mut net = UserNet::new(&[]).unwrap();
        let (addr, via) = net.start_web_proxy(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
        assert_ne!(addr.port(), via);
        assert!(TcpListener::bind(("127.0.0.1", via)).is_err(), "libslirp listens on the forward");
        let _client = TcpStream::connect(addr).unwrap();
        // The proxy connects on to libslirp, which resolves the guest for port 80.
        let arp = wait_for(&mut net, |f| f.len() >= 42 && f[12..14] == [0x08, 0x06]).expect("ARP request");
        assert_eq!(&arp[38..42], &GUEST.octets()[..]);
    }
}
