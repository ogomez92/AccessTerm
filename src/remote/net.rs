//! The computer's network adapters and their addresses, so remote access listens only on the
//! ones chosen: a VPN such as Tailscale by default, never every interface at once.

use std::net::{IpAddr, Ipv6Addr};

#[cfg(target_os = "macos")]
#[path = "../mac/adapters.rs"]
mod mac_adapters;
#[cfg(target_os = "macos")]
pub use mac_adapters::adapters;

#[cfg(windows)]
use std::net::Ipv4Addr;
#[cfg(windows)]
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
};
#[cfg(windows)]
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
#[cfg(windows)]
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};

#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    /// What Windows calls it in Network Connections ("Tailscale", "Wi-Fi"): the name stored in
    /// the settings.
    pub name: String,
    pub description: String,
    pub up: bool,
    /// Addresses it can be reached on. Link-local IPv6 addresses are left out: they need a
    /// zone to be dialled, and a browser cannot give one.
    pub addresses: Vec<IpAddr>,
}

impl Adapter {
    /// Tailscale, which only your own devices can reach: the one network chosen without
    /// asking. Told by its name together with its addresses -- 100.64.0.0/10 alone is also
    /// carrier-grade NAT, which some ISPs and hotspots hand out -- or by its own IPv6 prefix.
    pub fn is_tailscale(&self) -> bool {
        let text = format!("{} {}", self.name, self.description).to_lowercase();
        let v6 = self.addresses.iter().any(|a| a.is_ipv6() && is_tailscale_address(a));
        v6 || (text.contains("tailscale") && self.addresses.iter().any(is_tailscale_address))
    }

    /// Another VPN or overlay network: likely private, but who else can reach it (a whole
    /// company, on a corporate VPN) is for you to say, so choosing it is asked about.
    pub fn is_vpn(&self) -> bool {
        let text = format!("{} {}", self.name, self.description).to_lowercase();
        self.is_tailscale()
            || ["zerotier", "wireguard", "openvpn", "vpn", "tap-windows", "wintun", "netbird", "nebula", "headscale"].iter().any(|k| text.contains(k))
    }

    pub fn is_loopback(&self) -> bool {
        !self.addresses.is_empty() && self.addresses.iter().all(IpAddr::is_loopback)
    }

    /// How it is listed in Settings: "Tailscale (100.101.102.103), VPN".
    pub fn describe(&self) -> String {
        let addresses: Vec<String> = self.addresses.iter().map(IpAddr::to_string).collect();
        let mut text = self.name.clone();
        if !addresses.is_empty() {
            text.push_str(&format!(" ({})", addresses.join(", ")));
        }
        if self.is_loopback() {
            text.push_str(", this computer only");
        } else if self.is_tailscale() {
            text.push_str(", Tailscale");
        } else if self.is_vpn() {
            text.push_str(", VPN");
        }
        if !self.up {
            text.push_str(", not connected");
        }
        text
    }
}

pub fn is_tailscale_address(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 100 && (64..128).contains(&o[1])
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

#[cfg(windows)]
fn wide_to_string(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}

/// Every adapter Windows knows, connected or not.
#[cfg(windows)]
pub fn adapters() -> Vec<Adapter> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut buffer: Vec<u64> = Vec::new();
    for _ in 0..4 {
        buffer = vec![0u64; (size as usize).div_ceil(8)];
        let result = unsafe {
            GetAdaptersAddresses(AF_UNSPEC as u32, flags, std::ptr::null(), buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH, &mut size)
        };
        match result {
            0 => break,
            // ERROR_BUFFER_OVERFLOW: size now says how much is needed.
            111 => continue,
            _ => return Vec::new(),
        }
    }
    let mut out = Vec::new();
    let mut current = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    unsafe {
        while !current.is_null() {
            let adapter = &*current;
            let mut addresses = Vec::new();
            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let sockaddr = (*unicast).Address.lpSockaddr;
                // Only addresses fully in use: not one still being checked for a conflict, or
                // found to be a duplicate.
                let preferred = (*unicast).DadState == windows_sys::Win32::Networking::WinSock::IpDadStatePreferred;
                if !sockaddr.is_null() && preferred {
                    match (*sockaddr).sa_family {
                        AF_INET => {
                            let v4 = &*(sockaddr as *const SOCKADDR_IN);
                            let bytes = v4.sin_addr.S_un.S_addr.to_ne_bytes();
                            let address = Ipv4Addr::from(bytes);
                            // Never the "any" address: listening there is listening everywhere.
                            if !address.is_unspecified() && !address.is_multicast() && !address.is_broadcast() {
                                addresses.push(IpAddr::V4(address));
                            }
                        }
                        AF_INET6 => {
                            let v6 = &*(sockaddr as *const SOCKADDR_IN6);
                            let address = Ipv6Addr::from(v6.sin6_addr.u.Byte);
                            // Link-local (fe80::/10) needs a zone a browser cannot give.
                            if address.segments()[0] & 0xffc0 != 0xfe80 && !address.is_unspecified() && !address.is_multicast() {
                                addresses.push(IpAddr::V6(address));
                            }
                        }
                        _ => {}
                    }
                }
                unicast = (*unicast).Next;
            }
            out.push(Adapter {
                name: wide_to_string(adapter.FriendlyName),
                description: wide_to_string(adapter.Description),
                up: adapter.OperStatus == IfOperStatusUp,
                addresses,
            });
            current = adapter.Next;
        }
    }
    out
}

/// The adapters remote access is for, out of the box: Tailscale, and nothing else.
pub fn default_interfaces(adapters: &[Adapter]) -> Vec<String> {
    adapters.iter().filter(|a| a.is_tailscale()).map(|a| a.name.clone()).collect()
}

/// The unit an address is counted in for limits and lockouts: an IPv4 address, or an IPv6
/// /64, since one machine usually has a whole /64 to pick addresses from.
pub fn address_key(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(_) => address,
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
    }
}

/// A global IPv6 address (2000::/3): on an ordinary network adapter, one the whole internet
/// can reach, with only the firewall in the way.
pub fn is_global_ipv6(address: &IpAddr) -> bool {
    matches!(address, IpAddr::V6(v6) if v6.segments()[0] & 0xe000 == 0x2000)
}

/// The addresses of an adapter that remote access listens on: all of Tailscale's; on any
/// other, all but global IPv6 ones, so choosing the home Wi-Fi means the home network, not
/// the internet.
pub fn usable_addresses(adapter: &Adapter) -> Vec<IpAddr> {
    let tailscale = adapter.is_tailscale();
    adapter.addresses.iter().copied().filter(|a| tailscale || !is_global_ipv6(a)).collect()
}

/// The addresses to listen on: those of the chosen adapters that are connected now.
pub fn listen_addresses(chosen: &[String]) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for adapter in adapters() {
        if adapter.up && chosen.iter().any(|c| c.eq_ignore_ascii_case(&adapter.name)) {
            for address in usable_addresses(&adapter) {
                if !out.contains(&address) {
                    out.push(address);
                }
            }
        }
    }
    out
}

/// The addresses of the chosen adapters, connected or not: what a certificate is made for.
pub fn chosen_addresses(chosen: &[String]) -> Vec<IpAddr> {
    adapters()
        .iter()
        .filter(|a| chosen.iter().any(|c| c.eq_ignore_ascii_case(&a.name)))
        .flat_map(usable_addresses)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailscale_addresses() {
        assert!(is_tailscale_address(&"100.101.1.2".parse().unwrap()));
        assert!(!is_tailscale_address(&"100.128.1.2".parse().unwrap()));
        assert!(!is_tailscale_address(&"192.168.1.2".parse().unwrap()));
        assert!(is_tailscale_address(&"fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(is_global_ipv6(&"2a02:1::5".parse().unwrap()));
        assert!(!is_global_ipv6(&"fd00::5".parse().unwrap()));
        assert!(!is_global_ipv6(&"192.168.1.1".parse().unwrap()));
    }

    #[test]
    fn tailscale_is_told_apart_from_carrier_nat() {
        let adapter = |name: &str, addresses: &[&str]| Adapter {
            name: name.into(),
            description: String::new(),
            up: true,
            addresses: addresses.iter().map(|a| a.parse().unwrap()).collect(),
        };
        let tailscale = adapter("Tailscale", &["100.101.1.2", "fd7a:115c:a1e0::5", "2a02:1::5"]);
        assert!(tailscale.is_tailscale());
        assert_eq!(usable_addresses(&tailscale).len(), 3);
        // An ISP's carrier-grade NAT address on the Wi-Fi is not Tailscale.
        let cgnat = adapter("Wi-Fi", &["100.70.3.4", "2a02:1::9", "fd00::1"]);
        assert!(!cgnat.is_tailscale() && !cgnat.is_vpn());
        assert_eq!(usable_addresses(&cgnat), vec!["100.70.3.4".parse::<IpAddr>().unwrap(), "fd00::1".parse().unwrap()]);
        let corporate = adapter("Fortinet SSL VPN", &["10.1.2.3"]);
        assert!(corporate.is_vpn() && !corporate.is_tailscale());
        assert_eq!(default_interfaces(&[tailscale, cgnat, corporate]), vec!["Tailscale".to_string()]);
    }

    #[test]
    fn lists_adapters() {
        let all = adapters();
        assert!(all.iter().any(|a| a.is_loopback() || !a.addresses.is_empty()), "{all:?}");
    }
}
