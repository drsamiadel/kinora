//! Which local network to share on: IPv4 adapters that are up, ranked (real Wi-Fi / Ethernet with
//! a gateway first; virtual switches, VPNs and WSL last), with the Windows network category
//! (Public / Private / Domain) so the app can warn before serving on a public network.

use std::net::Ipv4Addr;

/// Windows network profile of an adapter's network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// Public network (café, airport): Windows is strict, sharing is risky.
    Public,
    /// Private (home) network.
    Private,
    /// Domain (work) network.
    Domain,
}

/// One usable adapter address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lan {
    /// IPv4 address of this PC on that network.
    pub ip: Ipv4Addr,
    /// On-link prefix length (24 for 255.255.255.0).
    pub prefix: u8,
    /// Adapter name as Windows shows it ("Wi-Fi", "Ethernet").
    pub name: String,
    /// Adapter GUID (lower case, no braces).
    pub guid: String,
    /// Has a default gateway (a real network, not a host-only switch).
    pub gateway: bool,
    /// `IF_TYPE_*` (6 Ethernet, 71 Wi-Fi).
    pub if_type: u32,
    /// Network category, when Windows knows it.
    pub category: Option<Category>,
}

impl Lan {
    /// Ranking score (higher = better choice).
    pub fn score(&self) -> i32 {
        score(&self.name, self.if_type, self.gateway, self.ip)
    }
    /// On a public network?
    pub fn is_public(&self) -> bool {
        self.category == Some(Category::Public)
    }
    /// The Windows Settings page of this kind of connection (where "Network profile type"
    /// Public / Private is switched): Wi-Fi or Ethernet.
    pub fn settings_uri(&self) -> &'static str {
        settings_uri(self.if_type, &self.name)
    }
}

/// Settings page for an adapter type: `ms-settings:network-wifi` for Wi-Fi (IF_TYPE 71 or a
/// "Wi-Fi" / "WLAN" name), `ms-settings:network-ethernet` otherwise.
pub fn settings_uri(if_type: u32, name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    if if_type == 71 || n.contains("wi-fi") || n.contains("wifi") || n.contains("wlan") || n.contains("wireless") {
        "ms-settings:network-wifi"
    } else {
        "ms-settings:network-ethernet"
    }
}

/// Private (RFC 1918), CGNAT-free LAN address or link-local?
pub fn is_lan_ip(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

/// Are `a` and `b` in the same `/prefix` network?
pub fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, prefix: u8) -> bool {
    if prefix == 0 {
        return is_lan_ip(a) && is_lan_ip(b);
    }
    let p = prefix.min(32) as u32;
    let mask = if p == 32 { u32::MAX } else { !(u32::MAX >> p) };
    (u32::from(a) & mask) == (u32::from(b) & mask)
}

/// Rank an adapter: physical Wi-Fi / Ethernet with a gateway and a private address first.
pub fn score(name: &str, if_type: u32, gateway: bool, ip: Ipv4Addr) -> i32 {
    let n = name.to_ascii_lowercase();
    let mut s = 0;
    if gateway {
        s += 100;
    }
    if is_lan_ip(ip) {
        s += 50;
    }
    if ip.is_link_local() {
        s -= 40;
    }
    match if_type {
        71 => s += 30, // Wi-Fi
        6 => s += 25,  // Ethernet
        _ => {}
    }
    const VIRTUAL: [&str; 12] = ["vethernet", "virtualbox", "vmware", "hyper-v", "wsl", "loopback", "tailscale", "zerotier", "vpn", "tap-", "docker", "bluetooth"];
    if VIRTUAL.iter().any(|v| n.contains(v)) {
        s -= 120;
    }
    s
}

#[cfg(windows)]
pub use win::{adapters, set_private};

/// macOS / other systems: the address the system would use to reach the internet (a UDP
/// "connect" sends nothing), on its /24. Wi-Fi or Ethernet with a gateway in practice.
#[cfg(not(windows))]
pub fn adapters() -> Vec<Lan> {
    let probe = || -> Option<Ipv4Addr> {
        let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        // Any routable address works; nothing is sent.
        s.connect("192.0.2.1:9").ok()?;
        match s.local_addr().ok()?.ip() {
            std::net::IpAddr::V4(ip) if is_lan_ip(ip) => Some(ip),
            _ => None,
        }
    };
    probe()
        .map(|ip| vec![Lan { ip, prefix: 24, name: "Wi-Fi".into(), guid: String::new(), gateway: true, if_type: 71, category: None }])
        .unwrap_or_default()
}

/// Switching the network category is a Windows concept.
#[cfg(not(windows))]
pub fn set_private(_guid: &str) -> Result<(), String> {
    Err("Not available on this system".into())
}

/// The best adapter to share on.
pub fn best() -> Option<Lan> {
    adapters().into_iter().next()
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::collections::HashMap;
    use windows::Win32::NetworkManagement::IpHelper::{GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH};
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::NetworkListManager::{INetworkConnection, INetworkListManager, NetworkListManager, NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED, NLM_NETWORK_CATEGORY_PRIVATE};
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

    fn norm_guid(s: &str) -> String {
        s.trim_matches(|c| c == '{' || c == '}').to_ascii_lowercase()
    }

    /// Network category per adapter GUID (Network List Manager).
    fn categories() -> HashMap<String, Category> {
        let mut out = HashMap::new();
        // SAFETY: COM balanced; interfaces released on drop.
        unsafe {
            let ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            if let Ok(nlm) = CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_ALL) {
                if let Ok(en) = nlm.GetNetworkConnections() {
                    loop {
                        let mut slot: [Option<INetworkConnection>; 1] = [None];
                        let mut fetched = 0u32;
                        if en.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
                            break;
                        }
                        let Some(c) = slot[0].take() else { break };
                        let (Ok(id), Ok(net)) = (c.GetAdapterId(), c.GetNetwork()) else { continue };
                        let cat = match net.GetCategory() {
                            Ok(x) if x == NLM_NETWORK_CATEGORY_PRIVATE => Category::Private,
                            Ok(x) if x == NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED => Category::Domain,
                            Ok(_) => Category::Public,
                            Err(_) => continue,
                        };
                        out.insert(norm_guid(&format!("{id:?}")), cat);
                    }
                }
            }
            if ok {
                CoUninitialize();
            }
        }
        out
    }

    /// Set the network of the adapter `guid` (from [`Lan::guid`]) to **Private** (Network List
    /// Manager). Needs administrator rights: run through `firewall::request_private`.
    pub fn set_private(guid: &str) -> Result<(), String> {
        use windows::Win32::Networking::NetworkListManager::NLM_NETWORK_CATEGORY_PRIVATE;
        let want = norm_guid(guid);
        if want.is_empty() {
            return Err("No network adapter given.".into());
        }
        let mut result = Err("This network was not found.".to_owned());
        // SAFETY: COM balanced; interfaces released on drop.
        unsafe {
            let ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            if let Ok(nlm) = CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_ALL) {
                if let Ok(en) = nlm.GetNetworkConnections() {
                    loop {
                        let mut slot: [Option<INetworkConnection>; 1] = [None];
                        let mut fetched = 0u32;
                        if en.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
                            break;
                        }
                        let Some(c) = slot[0].take() else { break };
                        let (Ok(id), Ok(net)) = (c.GetAdapterId(), c.GetNetwork()) else { continue };
                        if norm_guid(&format!("{id:?}")) != want {
                            continue;
                        }
                        result = net.SetCategory(NLM_NETWORK_CATEGORY_PRIVATE).map_err(|e| e.message().to_string());
                        break;
                    }
                }
            }
            if ok {
                CoUninitialize();
            }
        }
        result
    }

    /// Usable IPv4 addresses, best first.
    pub fn adapters() -> Vec<Lan> {
        let mut size = 16 * 1024u32;
        let mut buf: Vec<u64> = Vec::new();
        let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut rc = 0u32;
        for _ in 0..4 {
            buf = vec![0u64; (size as usize).div_ceil(8)];
            // SAFETY: buffer sized as requested (u64 storage keeps the alignment).
            rc = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size) };
            if rc != 111 {
                // 111 = ERROR_BUFFER_OVERFLOW: retry with the size Windows asked for.
                break;
            }
        }
        if rc != 0 {
            return vec![];
        }
        let cats = categories();
        let mut out = Vec::new();
        // SAFETY: walking the linked list Windows wrote into `buf` (alive for the loop).
        unsafe {
            let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while !p.is_null() {
                let a = &*p;
                p = a.Next;
                if a.OperStatus != IfOperStatusUp || a.IfType == 24 {
                    continue;
                }
                let name = a.FriendlyName.to_string().unwrap_or_default();
                let guid = norm_guid(&a.AdapterName.to_string().unwrap_or_default());
                let gateway = !a.FirstGatewayAddress.is_null();
                let mut u = a.FirstUnicastAddress;
                while !u.is_null() {
                    let ua = &*u;
                    u = ua.Next;
                    let sa = ua.Address.lpSockaddr;
                    if sa.is_null() || (*sa).sa_family != AF_INET {
                        continue;
                    }
                    let sin = &*(sa as *const SOCKADDR_IN);
                    let ip = Ipv4Addr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes());
                    if ip.is_loopback() || ip.is_unspecified() {
                        continue;
                    }
                    out.push(Lan { ip, prefix: ua.OnLinkPrefixLength, name: name.clone(), guid: guid.clone(), gateway, if_type: a.IfType, category: cats.get(&guid).copied() });
                }
            }
        }
        out.sort_by_key(|l| -l.score());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets() {
        let a = Ipv4Addr::new(192, 168, 1, 20);
        assert!(same_subnet(a, Ipv4Addr::new(192, 168, 1, 99), 24));
        assert!(!same_subnet(a, Ipv4Addr::new(192, 168, 2, 99), 24));
        assert!(same_subnet(a, Ipv4Addr::new(192, 168, 2, 99), 16));
        assert!(same_subnet(a, a, 32));
        assert!(same_subnet(a, Ipv4Addr::new(10, 0, 0, 1), 0));
        assert!(!same_subnet(a, Ipv4Addr::new(8, 8, 8, 8), 0));
        assert!(is_lan_ip(Ipv4Addr::new(169, 254, 1, 1)) && !is_lan_ip(Ipv4Addr::new(100, 64, 0, 1)));
    }

    #[test]
    fn ranking() {
        let wifi = score("Wi-Fi", 71, true, Ipv4Addr::new(192, 168, 1, 5));
        let eth = score("Ethernet", 6, true, Ipv4Addr::new(192, 168, 1, 6));
        let wsl = score("vEthernet (WSL)", 6, false, Ipv4Addr::new(172, 20, 0, 1));
        let vpn = score("Tailscale", 53, false, Ipv4Addr::new(100, 90, 1, 1));
        assert!(wifi > eth && eth > wsl && eth > vpn);
        let lan = Lan { ip: Ipv4Addr::new(192, 168, 1, 5), prefix: 24, name: "Wi-Fi".into(), guid: String::new(), gateway: true, if_type: 71, category: Some(Category::Public) };
        assert!(lan.is_public());
        assert_eq!(lan.score(), wifi);
        assert_eq!(lan.settings_uri(), "ms-settings:network-wifi");
        assert_eq!(settings_uri(6, "Ethernet"), "ms-settings:network-ethernet");
        assert_eq!(settings_uri(6, "WLAN 2"), "ms-settings:network-wifi");
    }
}
