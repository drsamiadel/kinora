//! Connection tables with owner process (`GetExtendedTcpTable` / `GetExtendedUdpTable`),
//! process names and lazy, cached reverse DNS.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;

use parking_lot::Mutex;
use windows::Win32::Foundation::{CloseHandle, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::Networking::WinSock::{socklen_t, GetNameInfoW, WSAStartup, NI_MAXHOST, NI_NAMEREQD, SOCKADDR, WSADATA};
use windows::Win32::System::Diagnostics::ToolHelp::*;

use crate::sys::{self, from_wide};
use crate::SIGNAL;

/// Transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Proto {
    /// TCP.
    Tcp,
    /// UDP (no remote address in the table).
    Udp,
}

/// One table row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conn {
    /// Transport.
    pub proto: Proto,
    /// Local endpoint.
    pub local: SocketAddr,
    /// Remote endpoint (TCP only, None while listening).
    pub remote: Option<SocketAddr>,
    /// `MIB_TCP_STATE` value (0 for UDP).
    pub state: u32,
    /// Owner process id.
    pub pid: u32,
}

/// `MIB_TCP_STATE_ESTAB`.
pub const ESTABLISHED: u32 = 5;
/// `MIB_TCP_STATE_LISTEN`.
pub const LISTEN: u32 = 2;

/// English name of a TCP state (translate with `tr`).
pub fn state_name(s: u32) -> &'static str {
    match s {
        1 => "Closed",
        2 => "Listening",
        3 => "Connecting",
        4 => "Connecting",
        5 => "Connected",
        6..=10 => "Closing",
        11 => "Time wait",
        _ => "",
    }
}

fn port(p: u32) -> u16 {
    u16::from_be(p as u16)
}

fn v4(a: u32) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(a.to_ne_bytes()))
}

fn table(f: impl Fn(Option<*mut core::ffi::c_void>, &mut u32) -> u32) -> Option<Vec<u64>> {
    let mut size: u32 = 0;
    for _ in 0..5 {
        let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
        let r = f(Some(buf.as_mut_ptr() as *mut _), &mut size);
        if r == NO_ERROR.0 {
            return Some(buf);
        }
        if r != 122 {
            // not ERROR_INSUFFICIENT_BUFFER
            return None;
        }
        size += 4096;
    }
    None
}

/// All TCP connections (IPv4 + IPv6) with owner pid.
pub fn tcp() -> Vec<Conn> {
    let mut out = Vec::new();
    unsafe {
        if let Some(buf) = table(|p, n| GetExtendedTcpTable(p, n, false, 2, TCP_TABLE_OWNER_PID_ALL, 0)) {
            let t = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
            for r in std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) {
                let listen = r.dwState == LISTEN;
                out.push(Conn {
                    proto: Proto::Tcp,
                    local: SocketAddr::new(v4(r.dwLocalAddr), port(r.dwLocalPort)),
                    remote: (!listen).then(|| SocketAddr::new(v4(r.dwRemoteAddr), port(r.dwRemotePort))),
                    state: r.dwState,
                    pid: r.dwOwningPid,
                });
            }
        }
        if let Some(buf) = table(|p, n| GetExtendedTcpTable(p, n, false, 23, TCP_TABLE_OWNER_PID_ALL, 0)) {
            let t = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
            for r in std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) {
                let listen = r.dwState == LISTEN;
                out.push(Conn {
                    proto: Proto::Tcp,
                    local: SocketAddr::new(IpAddr::V6(Ipv6Addr::from(r.ucLocalAddr)), port(r.dwLocalPort)),
                    remote: (!listen).then(|| SocketAddr::new(IpAddr::V6(Ipv6Addr::from(r.ucRemoteAddr)), port(r.dwRemotePort))),
                    state: r.dwState,
                    pid: r.dwOwningPid,
                });
            }
        }
    }
    out
}

/// All UDP endpoints (IPv4 + IPv6) with owner pid. Windows keeps no remote address for UDP.
pub fn udp() -> Vec<Conn> {
    let mut out = Vec::new();
    unsafe {
        if let Some(buf) = table(|p, n| GetExtendedUdpTable(p, n, false, 2, UDP_TABLE_OWNER_PID, 0)) {
            let t = &*(buf.as_ptr() as *const MIB_UDPTABLE_OWNER_PID);
            for r in std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) {
                out.push(Conn { proto: Proto::Udp, local: SocketAddr::new(v4(r.dwLocalAddr), port(r.dwLocalPort)), remote: None, state: 0, pid: r.dwOwningPid });
            }
        }
        if let Some(buf) = table(|p, n| GetExtendedUdpTable(p, n, false, 23, UDP_TABLE_OWNER_PID, 0)) {
            let t = &*(buf.as_ptr() as *const MIB_UDP6TABLE_OWNER_PID);
            for r in std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) {
                out.push(Conn {
                    proto: Proto::Udp,
                    local: SocketAddr::new(IpAddr::V6(Ipv6Addr::from(r.ucLocalAddr)), port(r.dwLocalPort)),
                    remote: None,
                    state: 0,
                    pid: r.dwOwningPid,
                });
            }
        }
    }
    out
}

/// Is this a public (internet) address?
pub fn is_public(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => !(v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified() || v.is_broadcast() || v.is_multicast() || (v.octets()[0] == 100 && (v.octets()[1] & 0xc0) == 64)),
        IpAddr::V6(v) => {
            let s0 = v.segments()[0];
            !(v.is_loopback() || v.is_unspecified() || v.is_multicast() || (s0 & 0xfe00) == 0xfc00 || (s0 & 0xffc0) == 0xfe80)
                && v.to_ipv4_mapped().map(|m| is_public(&IpAddr::V4(m))).unwrap_or(true)
        }
    }
}

/// Is this a loopback address (also IPv4-mapped)?
pub fn is_loopback(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_loopback(),
        IpAddr::V6(v) => v.is_loopback() || v.to_ipv4_mapped().map(|m| m.is_loopback()).unwrap_or(false),
    }
}

// ---- processes ----------------------------------------------------------------------------

/// pid → exe file name (`"chrome.exe"`) for every process (Toolhelp snapshot, no access rights needed).
pub fn process_names() -> HashMap<u32, String> {
    let mut m = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return m };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                m.insert(e.th32ProcessID, from_wide(&e.szExeFile));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    m.insert(0, "System Idle Process".into());
    m.entry(4).or_insert_with(|| "System".into());
    m
}

static FRIENDLY: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Friendly name of an exe path ("Google Chrome"), cached. Blocking (shell call) the first time.
pub fn friendly_name(exe: &str, fallback: &str) -> String {
    if exe.is_empty() {
        return fallback.trim_end_matches(".exe").trim_end_matches(".EXE").to_owned();
    }
    if let Some(n) = FRIENDLY.lock().get(exe) {
        return n.clone();
    }
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let mut n = kinora_shell_core::shell::display_name_for(exe);
    if n.trim().is_empty() {
        n = fallback.trim_end_matches(".exe").to_owned();
    }
    FRIENDLY.lock().insert(exe.to_owned(), n.clone());
    n
}

// ---- reverse DNS ----------------------------------------------------------------------------

#[derive(Default)]
struct Rdns {
    done: HashMap<IpAddr, Option<String>>,
    queue: VecDeque<IpAddr>,
}

static RDNS: LazyLock<Mutex<Rdns>> = LazyLock::new(|| Mutex::new(Rdns::default()));
static RDNS_RUNNING: AtomicBool = AtomicBool::new(false);

/// Host name of `ip` if already resolved; otherwise queues a lookup (public addresses only;
/// one background worker, the view is re-signalled when names arrive) and returns None.
pub fn host_name(ip: IpAddr) -> Option<String> {
    let ip = match ip {
        IpAddr::V6(v) => v.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        _ => ip,
    };
    {
        let mut r = RDNS.lock();
        if let Some(n) = r.done.get(&ip) {
            return n.clone();
        }
        if !is_public(&ip) {
            return None;
        }
        if !r.queue.contains(&ip) && r.queue.len() < 512 {
            r.queue.push_back(ip);
        }
    }
    if !RDNS_RUNNING.swap(true, Ordering::SeqCst) {
        let ok = sys::worker("kinora-net-rdns", || loop {
            let next = {
                let mut r = RDNS.lock();
                let n = r.queue.pop_front();
                if n.is_none() {
                    RDNS_RUNNING.store(false, Ordering::SeqCst);
                }
                n
            };
            let Some(ip) = next else { break };
            let name = reverse(ip);
            {
                let mut r = RDNS.lock();
                if r.done.len() > 4096 {
                    r.done.clear();
                }
                r.done.insert(ip, name);
            }
            SIGNAL.bump();
        });
        if !ok {
            RDNS_RUNNING.store(false, Ordering::SeqCst);
        }
    }
    None
}

fn wsa() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let mut d = WSADATA::default();
        let _ = WSAStartup(0x0202, &mut d);
    });
}

/// Blocking PTR lookup (`GetNameInfoW` with `NI_NAMEREQD`).
pub fn reverse(ip: IpAddr) -> Option<String> {
    wsa();
    let mut sa = [0u8; 28];
    let len = match ip {
        IpAddr::V4(v) => {
            sa[0..2].copy_from_slice(&2u16.to_ne_bytes());
            sa[4..8].copy_from_slice(&v.octets());
            16
        }
        IpAddr::V6(v) => {
            sa[0..2].copy_from_slice(&23u16.to_ne_bytes());
            sa[8..24].copy_from_slice(&v.octets());
            28
        }
    };
    let mut host = vec![0u16; NI_MAXHOST as usize];
    let r = unsafe { GetNameInfoW(sa.as_ptr() as *const SOCKADDR, socklen_t(len), Some(&mut host), None, NI_NAMEREQD as i32) };
    (r == 0).then(|| from_wide(&host)).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_read() {
        let t = tcp();
        let u = udp();
        // Any Windows box has some listening TCP / bound UDP sockets.
        assert!(!t.is_empty() || !u.is_empty());
        assert!(t.iter().all(|c| c.proto == Proto::Tcp));
        let names = process_names();
        assert!(names.len() > 3);
    }

    #[test]
    fn public_ranges() {
        assert!(is_public(&"1.1.1.1".parse().unwrap()));
        assert!(!is_public(&"192.168.1.4".parse().unwrap()));
        assert!(!is_public(&"100.64.0.1".parse().unwrap()));
        assert!(!is_public(&"fe80::1".parse().unwrap()));
        assert!(!is_public(&"::ffff:10.0.0.1".parse().unwrap()));
        assert!(is_public(&"2606:4700:4700::1111".parse().unwrap()));
        assert!(is_loopback(&"::ffff:127.0.0.1".parse().unwrap()));
    }

    #[test]
    fn states() {
        assert_eq!(state_name(ESTABLISHED), "Connected");
        assert_eq!(state_name(LISTEN), "Listening");
    }
}
