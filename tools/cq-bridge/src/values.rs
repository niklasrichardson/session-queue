//! Addresses, subnets and fingerprints as `bridge.toml` writes them
//! (`docs/BRIDGE.md`, sections 4.2 and 5.1).

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

use sha2::{Digest, Sha256};

/// The networks whose addresses are accepted, without `fe80::/10`, which
/// needs an interface too.
const NETWORKS: [(IpAddr, u8); 7] = [
    (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)), 8),
    (IpAddr::V4(Ipv4Addr::new(172, 16, 0, 0)), 12),
    (IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0)), 16),
    (IpAddr::V4(Ipv4Addr::new(100, 64, 0, 0)), 10),
    (IpAddr::V4(Ipv4Addr::LOCALHOST), 8),
    (IpAddr::V6(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0)), 7),
    (IpAddr::V6(Ipv6Addr::LOCALHOST), 128),
];
const LINK_LOCAL: IpAddr = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0));
const LINK_LOCAL_LEN: u8 = 10;

const PRIVATE_ONLY: &str = "only private, VPN and loopback addresses are accepted";

/// Both are of one family, and their first `len` bits (at least 1) are the
/// same.
fn same_start(a: IpAddr, b: IpAddr, len: u8) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (a.to_bits() ^ b.to_bits()) >> (32 - len) == 0,
        (IpAddr::V6(a), IpAddr::V6(b)) => (a.to_bits() ^ b.to_bits()) >> (128 - len) == 0,
        _ => false,
    }
}

fn is_accepted(ip: IpAddr) -> bool {
    NETWORKS.iter().any(|&(net, len)| same_start(ip, net, len))
}

/// One address of a computer. A link-local one has its interface, which is
/// part of the comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    ip: IpAddr,
    interface: Option<String>,
}

impl Address {
    /// `windows` is about this computer: Windows gives an interface a number,
    /// the others give it a name.
    pub fn parse(s: &str, windows: bool) -> Result<Self, String> {
        let (ip, interface) = match s.split_once('%') {
            Some((ip, interface)) => (ip, Some(interface)),
            None => (s, None),
        };
        let ip: IpAddr = ip
            .parse()
            .map_err(|_| "must be an IP address, not a host name".to_owned())?;
        if same_start(ip, LINK_LOCAL, LINK_LOCAL_LEN) {
            let form = if windows { "%12" } else { "%en0" };
            return match interface {
                Some(i) if is_interface(i, windows) => Ok(Self {
                    ip,
                    interface: Some(i.to_owned()),
                }),
                _ => Err(format!(
                    "a link-local address needs its interface, for example fe80::1{form}"
                )),
            };
        }
        if interface.is_some() {
            return Err("only a link-local address (fe80::) has an interface".to_owned());
        }
        if !is_accepted(ip) {
            return Err(PRIVATE_ONLY.to_owned());
        }
        Ok(Self {
            ip,
            interface: None,
        })
    }

    pub fn is_loopback(&self) -> bool {
        self.ip.is_loopback()
    }

    /// Without the interface.
    pub fn ip(&self) -> IpAddr {
        self.ip
    }

    /// For a socket with this `port`. An error when the system does not know
    /// the interface now. The resolver of the system is not asked, so nothing
    /// is looked up on the network.
    pub fn socket(&self, port: u16) -> io::Result<SocketAddr> {
        match (self.ip, &self.interface) {
            (IpAddr::V6(ip), Some(interface)) => {
                let number = interface_number(interface).ok_or(io::ErrorKind::AddrNotAvailable)?;
                Ok(SocketAddrV6::new(ip, port, 0, number).into())
            }
            (ip, _) => Ok(SocketAddr::new(ip, port)),
        }
    }

    /// `other`, the end of a connection, has this address. Its port does not
    /// matter.
    pub fn is_of(&self, other: SocketAddr) -> bool {
        other.ip() == self.ip && self.socket(other.port()).is_ok_and(|own| own == other)
    }

    /// `other` can have had this address, but the system does not know the
    /// interface now.
    pub fn is_gone_from(&self, other: SocketAddr) -> bool {
        other.ip() == self.ip && self.socket(other.port()).is_err()
    }
}

/// Windows writes the number itself. Whether there is such an interface shows
/// when the address is used.
#[cfg(windows)]
fn interface_number(interface: &str) -> Option<u32> {
    interface.parse().ok()
}

/// The system has a list of its interfaces.
#[cfg(unix)]
fn interface_number(interface: &str) -> Option<u32> {
    let name = std::ffi::CString::new(interface).ok()?;
    // SAFETY: `name` ends with a zero byte and lives until after the call.
    let number = unsafe { libc::if_nametoindex(name.as_ptr()) };
    (number != 0).then_some(number)
}

fn is_interface(s: &str, windows: bool) -> bool {
    if windows {
        !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit()) && s.parse::<u32>().is_ok()
    } else {
        (1..=15).contains(&s.len())
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.ip)?;
        match &self.interface {
            Some(i) => write!(f, "%{i}"),
            None => Ok(()),
        }
    }
}

/// A small network that connections may come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subnet {
    net: IpAddr,
    len: u8,
}

impl Subnet {
    pub fn parse(s: &str) -> Result<Self, String> {
        let form = || "must be a subnet, for example 192.168.1.0/28".to_owned();
        let (net, len) = s.split_once('/').ok_or_else(form)?;
        let net: IpAddr = net.parse().map_err(|_| form())?;
        if len.starts_with('0') || !len.bytes().all(|c| c.is_ascii_digit()) {
            return Err(form());
        }
        let len: u8 = len.parse().map_err(|_| form())?;
        let (smallest, largest) = match net {
            IpAddr::V4(_) => (24, 32),
            IpAddr::V6(_) => (64, 128),
        };
        if !(smallest..=largest).contains(&len) {
            return Err(format!("must be /{smallest} or smaller, up to /{largest}"));
        }
        let rest = match net {
            IpAddr::V4(ip) => u128::from(ip.to_bits()) & ((1 << (32 - len)) - 1),
            IpAddr::V6(ip) => ip.to_bits() & ((1 << (128 - len)) - 1),
        };
        if rest != 0 {
            return Err(format!("must start at the first address of its /{len}"));
        }
        if !is_accepted(net) {
            return Err(PRIVATE_ONLY.to_owned());
        }
        Ok(Self { net, len })
    }

    /// Every address of `other` is in this one.
    pub fn contains(&self, other: &Subnet) -> bool {
        self.len <= other.len && same_start(self.net, other.net, self.len)
    }

    pub fn has(&self, ip: IpAddr) -> bool {
        same_start(self.net, ip, self.len)
    }

    pub fn is_loopback(&self) -> bool {
        self.net.is_loopback()
    }

    /// Its first address, and how many bits of it count.
    pub fn parts(&self) -> (IpAddr, u8) {
        (self.net, self.len)
    }
}

impl fmt::Display for Subnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.net, self.len)
    }
}

/// The SHA-256 of a certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// Of a certificate in DER form.
    pub fn of(certificate: &[u8]) -> Self {
        Self(Sha256::digest(certificate).into())
    }

    /// On two lines, to compare by eye. The second one starts below the
    /// first group.
    pub fn on_two_lines(&self) -> String {
        const HALF: usize = "SHA256:".len() + 8 * 5;
        let text = self.to_string();
        let (first, second) = text.split_at(HALF);
        format!("{first}\n       {second}")
    }

    /// Lowercase and no hyphens are fine, a short form is not.
    pub fn parse(s: &str) -> Result<Self, String> {
        let form = || {
            "must be SHA256: and 64 hex digits, in 16 groups of 4 with a hyphen between them"
                .to_owned()
        };
        let hex = s.strip_prefix("SHA256:").ok_or_else(form)?;
        let digits = if hex.contains('-') {
            let groups: Vec<&str> = hex.split('-').collect();
            if groups.len() != 16 || groups.iter().any(|g| g.len() != 4) {
                return Err(form());
            }
            groups.concat()
        } else {
            hex.to_owned()
        };
        if digits.len() != 64 || !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(form());
        }
        let mut bytes = [0; 32];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|_| form())?;
        }
        Ok(Self(bytes))
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SHA256:")?;
        for (i, pair) in self.0.chunks(2).enumerate() {
            let hyphen = if i == 0 { "" } else { "-" };
            write!(f, "{hyphen}{:02X}{:02X}", pair[0], pair[1])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_vpn_and_loopback_addresses_are_accepted() {
        for s in [
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.10",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "::1",
            "fc00::1",
            "fd12:3456::1",
        ] {
            for windows in [true, false] {
                assert_eq!(Address::parse(s, windows).unwrap().to_string(), s);
            }
        }
    }

    #[test]
    fn every_other_address_is_refused() {
        for s in [
            "",
            "0.0.0.0",
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.1.1",
            "192.169.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "169.254.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "010.0.0.1",
            "10.0.0",
            " 10.0.0.1",
            "10.0.0.1:47810",
            "10.0.0.0/24",
            "::",
            "::2",
            "2001:db8::1",
            "::ffff:192.168.1.10",
            "::ffff:127.0.0.1",
            "fbff::1",
            "fe00::1",
            "fec0::1",
            "ff02::1",
            "[fd00::1]",
            "mac.local",
            "localhost",
        ] {
            assert!(Address::parse(s, true).is_err(), "{s}");
            assert!(Address::parse(s, false).is_err(), "{s}");
        }
    }

    #[test]
    fn a_link_local_address_needs_the_interface_form_of_the_system() {
        assert!(Address::parse("fe80::1", true).is_err());
        assert!(Address::parse("fe80::1", false).is_err());
        assert!(Address::parse("febf::1%12", true).is_ok());
        for bad in ["", "en0", "0", "012", "-1", "+1", "4294967296", "1%2"] {
            assert!(Address::parse(&format!("fe80::1%{bad}"), true).is_err());
        }
        assert!(Address::parse("fe80::1%en0", false).is_ok());
        for bad in ["", "en 0", "a/b", "sixteen-letters-", "é"] {
            assert!(Address::parse(&format!("fe80::1%{bad}"), false).is_err());
        }
        // Only a link-local one has it.
        for windows in [true, false] {
            assert!(Address::parse("fd00::1%12", windows).is_err());
            assert!(Address::parse("10.0.0.1%12", windows).is_err());
        }
    }

    #[test]
    fn the_interface_is_part_of_the_comparison() {
        let a = |s| Address::parse(s, true).unwrap();
        assert_ne!(a("fe80::1%12"), a("fe80::1%13"));
        assert_eq!(a("fe80::1%12"), a("fe80:0::1%12"));
        assert_eq!(a("fe80::1%12").to_string(), "fe80::1%12");
    }

    #[test]
    fn a_subnet_is_small_private_and_starts_at_its_first_address() {
        for s in [
            "192.168.1.0/24",
            "192.168.1.16/28",
            "10.0.0.7/32",
            "127.0.0.0/24",
            "fd00:1::/64",
            "fd00::1/128",
            "::1/128",
        ] {
            assert_eq!(Subnet::parse(s).unwrap().to_string(), s);
        }
        for s in [
            "192.168.1.0",
            "192.168.1.0/",
            "192.168.1.0/+24",
            "192.168.1.0/024",
            "192.168.0.0/23",
            "192.168.1.0/33",
            "192.168.1.1/24",
            "192.168.1.0/0",
            "8.8.8.0/24",
            "0.0.0.0/32",
            "fd00::/63",
            "fd00::/129",
            "fd00::1/64",
            "2001:db8::/64",
            "::/64",
            "::ffff:192.168.1.0/120",
            "fe80::/64",
            "fe80::1%12/128",
            "mac/24",
        ] {
            assert!(Subnet::parse(s).is_err(), "{s}");
        }
    }

    #[test]
    fn a_subnet_contains_itself_and_the_smaller_ones_in_it() {
        let n = |s| Subnet::parse(s).unwrap();
        assert!(n("192.168.1.0/24").contains(&n("192.168.1.0/24")));
        assert!(n("192.168.1.0/24").contains(&n("192.168.1.128/25")));
        assert!(!n("192.168.1.128/25").contains(&n("192.168.1.0/24")));
        assert!(!n("192.168.1.0/24").contains(&n("192.168.2.0/25")));
        assert!(n("fd00::/64").contains(&n("fd00::5/128")));
        assert!(!n("fd00::/64").contains(&n("192.168.1.0/32")));
    }

    #[test]
    fn a_subnet_has_the_addresses_with_its_start() {
        let n = Subnet::parse("192.168.1.16/28").unwrap();
        for (ip, is_in) in [
            ("192.168.1.15", false),
            ("192.168.1.16", true),
            ("192.168.1.31", true),
            ("192.168.1.32", false),
            ("::ffff:192.168.1.16", false),
        ] {
            assert_eq!(n.has(ip.parse().unwrap()), is_in, "{ip}");
        }
    }

    #[test]
    fn an_address_is_compared_with_the_end_of_a_connection() {
        let a = Address::parse("192.168.1.20", true).unwrap();
        assert_eq!(a.socket(7).unwrap(), "192.168.1.20:7".parse().unwrap());
        assert!(a.is_of("192.168.1.20:1".parse().unwrap()));
        assert!(!a.is_of("192.168.1.21:1".parse().unwrap()));
        // Interface 1 is the one for loopback on each system.
        let loopback = match std::env::consts::OS {
            "windows" => "1",
            "macos" => "lo0",
            _ => "lo",
        };
        let on_loopback = format!("fe80::1%{loopback}");
        let a = Address::parse(&on_loopback, cfg!(windows)).unwrap();
        let on = |scope| SocketAddrV6::new("fe80::1".parse().unwrap(), 7, 0, scope);
        assert_eq!(a.socket(7).unwrap(), on(1).into());
        assert!(a.is_of(on(1).into()));
        assert!(!a.is_of(on(2).into()));
    }

    /// A number on a system with names is the same: no such interface, and no
    /// other source is asked.
    #[test]
    fn an_interface_that_the_system_does_not_know_gives_no_address() {
        let a = Address::parse("fe80::1%no-such-one", false).unwrap();
        let error = a.socket(7).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrNotAvailable);
        assert!(!a.is_of("[fe80::1]:7".parse().unwrap()));
    }

    #[test]
    fn a_fingerprint_is_read_in_three_forms_and_written_in_one() {
        let full = "SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-3069-4973-7177-B54F-BF93-27D0-0349-DE2F";
        let bare = full.replacen("SHA256:", "", 1).replace('-', "");
        for s in [
            full.to_owned(),
            format!("SHA256:{bare}"),
            format!("SHA256:{}", bare.to_lowercase()),
        ] {
            assert_eq!(Fingerprint::parse(&s).unwrap().to_string(), full);
        }
        for s in [
            bare.clone(),
            format!("sha256:{bare}"),
            format!("SHA256:{}", &bare[..62]),
            format!("SHA256:{bare}00"),
            format!("SHA256: {bare}"),
            format!("SHA256:{}g", &bare[..63]),
            format!("SHA256:{}-{}", &bare[..32], &bare[32..]),
            format!("{full}-"),
            format!("SHA256:+{}", &bare[..63]),
            format!("SHA256:é{}", &bare[..62]),
        ] {
            assert!(Fingerprint::parse(&s).is_err(), "{s}");
        }
    }
}
