//! The Mac's network adapters and their addresses, for remote access (see src/remote/net.rs).

use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{Adapter, is_tailscale_address};

/// Every adapter that has an address, connected or not.
pub fn adapters() -> Vec<Adapter> {
    let mut out: Vec<Adapter> = Vec::new();
    unsafe {
        let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut first) != 0 {
            return out;
        }
        let mut current = first;
        while let Some(entry) = current.as_ref() {
            current = entry.ifa_next;
            let Some(address) = entry.ifa_addr.as_ref() else { continue };
            let address = match address.sa_family as i32 {
                libc::AF_INET => {
                    let v4 = &*(entry.ifa_addr as *const libc::sockaddr_in);
                    IpAddr::V4(Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes()))
                }
                libc::AF_INET6 => {
                    let v6 = Ipv6Addr::from((*(entry.ifa_addr as *const libc::sockaddr_in6)).sin6_addr.s6_addr);
                    // Link-local (fe80::/10) needs a zone a browser cannot give.
                    if v6.segments()[0] & 0xffc0 == 0xfe80 {
                        continue;
                    }
                    IpAddr::V6(v6)
                }
                _ => continue,
            };
            // Never the "any" address: listening there is listening everywhere.
            if address.is_unspecified() || address.is_multicast() {
                continue;
            }
            let name = CStr::from_ptr(entry.ifa_name).to_string_lossy().into_owned();
            let running = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
            match out.iter_mut().find(|a| a.name == name) {
                Some(adapter) => adapter.addresses.push(address),
                None => out.push(Adapter {
                    // Every VPN on a Mac is a tunnel (utun4), and nothing says whose.
                    description: if name.starts_with("utun") { "VPN".into() } else { String::new() },
                    name,
                    up: entry.ifa_flags & running == running,
                    addresses: vec![address],
                }),
            }
        }
        libc::freeifaddrs(first);
    }
    // Tailscale's tunnel is told by its own addresses, and named for it: its number changes
    // from one connection to the next, and the name is what the settings remember.
    for adapter in &mut out {
        if adapter.addresses.iter().any(|a| a.is_ipv6() && is_tailscale_address(a)) {
            adapter.name = "Tailscale".into();
        }
    }
    out
}
