//! Network adapters (`GetAdaptersAddresses`) and interface byte counters (`GetIfTable2`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, NET_LUID_LH};
use windows::Win32::Networking::WinSock::{SOCKADDR, SOCKET_ADDRESS};

use crate::sys::from_pwstr;

/// Kind of adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    /// Wired Ethernet.
    Ethernet,
    /// Wi-Fi.
    WiFi,
    /// Mobile broadband.
    Cellular,
    /// Anything else (VPN, virtual, …).
    #[default]
    Other,
}

impl Kind {
    /// English label (translate with `tr`).
    pub fn label(self) -> &'static str {
        match self {
            Kind::Ethernet => "Ethernet",
            Kind::WiFi => "Wi-Fi",
            Kind::Cellular => "Mobile broadband",
            Kind::Other => "Other",
        }
    }
}

/// One adapter.
#[derive(Clone, Debug, Default)]
pub struct Adapter {
    /// Friendly name ("Wi-Fi", "Ethernet 2").
    pub name: String,
    /// Driver description ("Intel(R) Wi-Fi 6 AX201 160MHz").
    pub desc: String,
    /// Interface LUID (identifies the interface for DNS changes).
    pub luid: u64,
    /// IPv4 interface index.
    pub index: u32,
    /// Kind.
    pub kind: Kind,
    /// Operationally up.
    pub up: bool,
    /// Transmit link speed (bits/s).
    pub tx_speed: u64,
    /// Receive link speed (bits/s).
    pub rx_speed: u64,
    /// IPv4 addresses.
    pub ipv4: Vec<String>,
    /// IPv6 addresses (global ones first).
    pub ipv6: Vec<String>,
    /// Default gateways.
    pub gateways: Vec<String>,
    /// DNS servers in use.
    pub dns: Vec<String>,
    /// MAC address ("AA-BB-…").
    pub mac: String,
    /// IPv4 route metric (lower = preferred).
    pub metric: u32,
    /// Loopback / tunnel / software interface (hidden from pickers).
    pub virtual_: bool,
}

/// Socket address → IP (v4 / v6) from raw bytes (family at 0, v4 at 4, v6 at 8).
///
/// # Safety
/// `sa` must be null or point to a valid `SOCKADDR_IN` / `SOCKADDR_IN6`.
pub unsafe fn sockaddr_ip(sa: *const SOCKADDR) -> Option<IpAddr> {
    if sa.is_null() {
        return None;
    }
    let p = sa as *const u8;
    let family = std::ptr::read_unaligned(p as *const u16);
    match family {
        2 => {
            let mut b = [0u8; 4];
            std::ptr::copy_nonoverlapping(p.add(4), b.as_mut_ptr(), 4);
            Some(IpAddr::V4(Ipv4Addr::from(b)))
        }
        23 => {
            let mut b = [0u8; 16];
            std::ptr::copy_nonoverlapping(p.add(8), b.as_mut_ptr(), 16);
            Some(IpAddr::V6(Ipv6Addr::from(b)))
        }
        _ => None,
    }
}

unsafe fn sock_ip(a: &SOCKET_ADDRESS) -> Option<IpAddr> {
    sockaddr_ip(a.lpSockaddr)
}

/// Is this address worth showing (not link-local / unspecified)?
fn shown(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => !v.is_unspecified() && !v.is_link_local(),
        IpAddr::V6(v) => !v.is_unspecified() && (v.segments()[0] & 0xffc0) != 0xfe80,
    }
}

fn is_site_local_dns(ip: &IpAddr) -> bool {
    // fec0:0:0:ffff::1..3 are Windows' placeholder IPv6 DNS servers when none is configured.
    matches!(ip, IpAddr::V6(v) if v.segments()[0] == 0xfec0)
}

/// All adapters (blocking, a few ms).
pub fn list() -> Vec<Adapter> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u64> = Vec::new();
    let mut ok = false;
    for _ in 0..4 {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        let r = unsafe { GetAdaptersAddresses(0, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size) };
        if r == NO_ERROR.0 {
            ok = true;
            break;
        }
        if r != ERROR_BUFFER_OVERFLOW.0 {
            break;
        }
    }
    let mut out = Vec::new();
    if !ok {
        return out;
    }
    let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !p.is_null() {
        let a = unsafe { &*p };
        p = a.Next;
        let mut ad = Adapter {
            name: unsafe { from_pwstr(a.FriendlyName.0) },
            desc: unsafe { from_pwstr(a.Description.0) },
            luid: unsafe { a.Luid.Value },
            index: unsafe { a.Anonymous1.Anonymous.IfIndex },
            up: a.OperStatus == IfOperStatusUp,
            tx_speed: a.TransmitLinkSpeed,
            rx_speed: a.ReceiveLinkSpeed,
            metric: a.Ipv4Metric,
            ..Default::default()
        };
        ad.kind = match a.IfType {
            IF_TYPE_ETHERNET_CSMACD => Kind::Ethernet,
            IF_TYPE_IEEE80211 => Kind::WiFi,
            243 | 244 => Kind::Cellular, // WWANPP / WWANPP2
            _ => Kind::Other,
        };
        // 24 = software loopback, 131 = tunnel, 53 = PPP/virtual (VPN prop), plus Hyper-V / WSL virtual switches.
        let d = ad.desc.to_lowercase();
        ad.virtual_ = matches!(a.IfType, 24 | 131) || d.contains("hyper-v") || d.contains("virtual") || d.contains("loopback") || d.contains("wsl");
        let n = (a.PhysicalAddressLength as usize).min(8);
        ad.mac = a.PhysicalAddress[..n].iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join("-");
        unsafe {
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                if let Some(ip) = sock_ip(&(*u).Address).filter(shown) {
                    match ip {
                        IpAddr::V4(v) => ad.ipv4.push(v.to_string()),
                        IpAddr::V6(v) => ad.ipv6.push(v.to_string()),
                    }
                }
                u = (*u).Next;
            }
            let mut g = a.FirstGatewayAddress;
            while !g.is_null() {
                if let Some(ip) = sock_ip(&(*g).Address).filter(|ip| !ip.is_unspecified()) {
                    ad.gateways.push(ip.to_string());
                }
                g = (*g).Next;
            }
            let mut s = a.FirstDnsServerAddress;
            while !s.is_null() {
                if let Some(ip) = sock_ip(&(*s).Address).filter(|ip| !is_site_local_dns(ip)) {
                    ad.dns.push(ip.to_string());
                }
                s = (*s).Next;
            }
        }
        // Global IPv6 addresses first (temporary / privacy ones are global too).
        ad.ipv6.sort_by_key(|s| s.starts_with("fd") || s.starts_with("fc"));
        out.push(ad);
    }
    out
}

/// The adapter carrying the default route: up, has a gateway, lowest metric, physical first.
pub fn active(list: &[Adapter]) -> Option<usize> {
    list.iter()
        .enumerate()
        .filter(|(_, a)| a.up && !a.gateways.is_empty())
        .min_by_key(|(_, a)| (a.virtual_ || a.kind == Kind::Other, a.metric))
        .map(|(i, _)| i)
}

/// Adapters worth offering in pickers (up, not loopback / tunnel).
pub fn pickable(list: &[Adapter]) -> Vec<usize> {
    list.iter().enumerate().filter(|(_, a)| a.up && !a.desc.to_lowercase().contains("loopback")).map(|(i, _)| i).collect()
}

/// (bytes received, bytes sent) of interface `index` since boot (`GetIfTable2`).
pub fn counters(index: u32) -> Option<(u64, u64)> {
    unsafe {
        let mut t: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut t) != NO_ERROR || t.is_null() {
            return None;
        }
        let n = (*t).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*t).Table.as_ptr(), n);
        let r = rows.iter().find(|r| r.InterfaceIndex == index).map(|r| (r.InOctets, r.OutOctets));
        FreeMibTable(t as *const _);
        r
    }
}

/// LUID value → `NET_LUID_LH`.
pub fn luid(v: u64) -> NET_LUID_LH {
    NET_LUID_LH { Value: v }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_adapters_and_counters() {
        let l = list();
        assert!(!l.is_empty(), "at least the loopback adapter");
        if let Some(i) = active(&l) {
            let a = &l[i];
            assert!(a.up && !a.gateways.is_empty());
            assert!(counters(a.index).is_some());
        }
    }
}
