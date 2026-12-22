//! Host-mode helpers: this machine's LAN addresses (`lanIpv4Addresses` in
//! upstream `src/shared/config.js`).

/// `VIRTUAL_NAME_PATTERNS` (prefix and substring forms, case-insensitive).
const VIRTUAL_PREFIXES: [&str; 9] = ["vmnet", "docker", "veth", "wsl", "utun", "bridge", "vboxnet", "virbr", "br-"];
const VIRTUAL_PARTS: [&str; 6] = ["vethernet", "vmware", "virtualbox", "hyper-v", "wsl", "loopback pseudo"];

/// One advertised address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanAddress {
    pub address: String,
    pub interface: String,
}

fn is_virtual_interface_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    VIRTUAL_PREFIXES.iter().any(|p| lower.starts_with(p)) || VIRTUAL_PARTS.iter().any(|p| lower.contains(p))
}

/// `isReservedIpv4`: network (.0) and broadcast (.255) addresses.
fn is_reserved_ipv4(address: &str) -> bool {
    matches!(address.rsplit('.').next(), Some("0" | "255"))
}

/// `lanIpv4Addresses()`: external IPv4 addresses of physical interfaces.
pub fn lan_ipv4_addresses() -> Vec<LanAddress> {
    let mut out: Vec<LanAddress> = Vec::new();
    for (name, ip) in interfaces() {
        if is_virtual_interface_name(&name) || ip.is_loopback() {
            continue;
        }
        let address = ip.to_string();
        if is_reserved_ipv4(&address) || out.iter().any(|a| a.address == address) {
            continue;
        }
        out.push(LanAddress { address, interface: name });
    }
    out
}

/// `physical`: the network card other devices most likely share leads.
pub fn order_addresses(addresses: &[LanAddress]) -> Vec<LanAddress> {
    let physical = |a: &LanAddress| {
        let lower = a.interface.to_lowercase();
        ["en", "eth", "wl", "wifi", "wi-fi", "ethernet"].iter().any(|p| lower.starts_with(p))
    };
    addresses.iter().filter(|a| physical(a)).chain(addresses.iter().filter(|a| !physical(a))).cloned().collect()
}

#[cfg(unix)]
fn interfaces() -> Vec<(String, std::net::Ipv4Addr)> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list freed by freeifaddrs; every
    // pointer is checked before it is read.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cursor = head;
        while !cursor.is_null() {
            let entry = &*cursor;
            cursor = entry.ifa_next;
            if entry.ifa_addr.is_null() || i32::from((*entry.ifa_addr).sa_family) != libc::AF_INET {
                continue;
            }
            if entry.ifa_flags & (libc::IFF_UP as u32) == 0 {
                continue;
            }
            let sin = &*(entry.ifa_addr as *const libc::sockaddr_in);
            let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            let name = std::ffi::CStr::from_ptr(entry.ifa_name).to_string_lossy().into_owned();
            out.push((name, ip));
        }
        libc::freeifaddrs(head);
    }
    out
}

#[cfg(not(unix))]
fn interfaces() -> Vec<(String, std::net::Ipv4Addr)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn filters_and_orders() {
        assert!(is_virtual_interface_name("utun3"));
        assert!(is_virtual_interface_name("vEthernet (WSL)"));
        assert!(!is_virtual_interface_name("en0"));
        assert!(is_reserved_ipv4("10.0.0.255"));
        let list = vec![
            LanAddress { address: "100.64.0.2".into(), interface: "tailscale0".into() },
            LanAddress { address: "192.168.1.5".into(), interface: "en0".into() },
        ];
        assert_eq!(order_addresses(&list)[0].interface, "en0");
        assert!(lan_ipv4_addresses().iter().all(|a| !a.address.starts_with("127.")));
    }
}
