//! The rules of the Windows firewall as the registry has them:
//! `v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol=6|LPort=47810|RA4=…|Name=…|`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use super::{Need, Windows, quote};
use crate::status::safe;

const TCP: &str = "6";

type Range = (IpAddr, IpAddr);

/// One that is for incoming TCP connections and is on.
#[derive(Debug)]
pub struct Rule {
    /// The name that PowerShell takes.
    pub id: String,
    /// The one that a person sees.
    pub name: String,
    pub allows: bool,
    /// It has no condition that is not known here.
    pub is_sure: bool,
    /// The kinds of network. Empty for all.
    profiles: Vec<String>,
    /// Empty for every program.
    app: Option<String>,
    /// Empty for every port.
    ports: Vec<(u16, u16)>,
    from: Option<Vec<Range>>,
    /// Also from the local subnet, whatever that is now, or from others that
    /// are not known here, for example `Internet`.
    from_others: bool,
}

impl Rule {
    /// `None` when it cannot be about the bridge.
    pub fn parse(id: &str, text: &str) -> Option<Self> {
        let mut rule = Self {
            id: id.to_owned(),
            name: id.to_owned(),
            allows: false,
            is_sure: true,
            profiles: Vec::new(),
            app: None,
            ports: Vec::new(),
            from: None,
            from_others: false,
        };
        let (mut is_active, mut is_in) = (false, false);
        let mut has_ports = false;
        for (key, value) in text.split('|').filter_map(|part| part.split_once('=')) {
            match key {
                "Action" => rule.allows = value.eq_ignore_ascii_case("Allow"),
                "Active" => is_active = value.eq_ignore_ascii_case("TRUE"),
                "Dir" => is_in = value.eq_ignore_ascii_case("In"),
                "Protocol" if value != TCP => return None,
                // For a service or an app of the store, and this is neither.
                "Svc" | "PFN" | "AppPkgId" => return None,
                "Profile" => rule.profiles.push(value.to_owned()),
                "App" => rule.app = Some(value.to_owned()),
                // The other values are ports that Windows itself chooses.
                "LPort" | "LPort2_10" => {
                    has_ports = true;
                    rule.ports.extend(ports(value));
                }
                "RA4" | "RA6" | "RA42" | "RA62" => {
                    let from = rule.from.get_or_insert_default();
                    if value.eq_ignore_ascii_case("LocalSubnet") {
                        rule.from_others = true;
                    } else if let Some(range) = addresses(value) {
                        from.push(range);
                    } else {
                        rule.from_others = true;
                        rule.is_sure = false;
                    }
                }
                "Name" if !value.starts_with('@') => rule.name = safe(value),
                "Protocol" | "Name" | "Desc" | "EmbedCtxt" | "Edge" | "Defer" => {}
                _ => rule.is_sure = false,
            }
        }
        (is_active && is_in && !(has_ports && rule.ports.is_empty())).then_some(rule)
    }

    /// It is for this port and this program.
    pub fn is_about(&self, port: u16, exe: Option<&Path>) -> bool {
        let is_port = self.ports.is_empty()
            || self
                .ports
                .iter()
                .any(|(first, last)| (*first..=*last).contains(&port));
        is_port && self.app.as_deref().is_none_or(|app| is_this(app, exe))
    }

    pub fn is_for(&self, profile: &str) -> bool {
        self.profiles.is_empty()
            || self
                .profiles
                .iter()
                .any(|p| p.eq_ignore_ascii_case(profile))
    }

    /// It is about every address of `one`.
    pub fn has(&self, one: Range) -> bool {
        match &self.from {
            None => true,
            Some(from) => from.iter().any(|all| is_in(one, *all)),
        }
    }

    /// It can be about some address of `one`.
    pub fn touches(&self, one: Range) -> bool {
        let Some(from) = &self.from else {
            return true;
        };
        let is_apart = |other: &Range| {
            one.0.is_ipv4() != other.0.is_ipv4() || one.1 < other.0 || other.1 < one.0
        };
        self.from_others || !self.is_sure || !from.iter().all(is_apart)
    }

    /// It lets in an address that is not in `listed`.
    pub fn is_wider(&self, listed: &[Range]) -> bool {
        let Some(from) = &self.from else {
            return true;
        };
        let is_listed =
            |one: &Range| one.0.is_loopback() || listed.iter().any(|all| is_in(*one, *all));
        self.from_others || !from.iter().all(is_listed)
    }

    /// Nothing but the bridge needs it. The rule is about the bridge, so its
    /// program can only be this one.
    pub fn is_ours(&self, port: u16) -> bool {
        self.app.is_some() || self.ports == [(port, port)]
    }

    /// How to end that it blocks the bridge.
    pub fn no_block(&self, need: &Need) -> String {
        let id = quote(&self.id);
        if self.is_ours(need.port) {
            format!(
                "in PowerShell as administrator: Disable-NetFirewallRule -Name {id}. Then run cq-bridge doctor again, which shows how to make a rule for the listed addresses if there is none"
            )
        } else {
            format!(
                "it is not for cq-bridge alone, so do not switch it off. Look at it: Get-NetFirewallRule -Name {id} in PowerShell. A rule that blocks goes before every rule that allows, so take TCP port {} from {} out of what it blocks. Then run cq-bridge doctor again",
                need.port,
                need.words.join(", ")
            )
        }
    }

    /// How to limit it to what is needed.
    pub fn narrower(&self, need: &Need, windows: &Windows) -> String {
        if self.is_ours(need.port) {
            format!(
                "in PowerShell as administrator: Set-NetFirewallRule -Name {} -RemoteAddress {} -Profile {}{}",
                quote(&self.id),
                need.words.join(","),
                windows.wanted_kind(),
                windows.network_too()
            )
        } else {
            format!(
                "it is not for cq-bridge alone, so look first at what needs it: Get-NetFirewallRule -Name {} in PowerShell. Limit it there to the ports and the addresses that it needs",
                quote(&self.id)
            )
        }
    }
}

fn is_in(one: Range, all: Range) -> bool {
    one.0.is_ipv4() == all.0.is_ipv4() && all.0 <= one.0 && one.1 <= all.1
}

fn ports(value: &str) -> Option<(u16, u16)> {
    let (first, last) = value.split_once('-').unwrap_or((value, value));
    Some((first.parse().ok()?, last.parse().ok()?))
}

/// One address, a subnet with a mask or a length, or a range.
fn addresses(value: &str) -> Option<Range> {
    if let Some((first, last)) = value.split_once('-') {
        let range: Range = (first.parse().ok()?, last.parse().ok()?);
        return (range.0.is_ipv4() == range.1.is_ipv4()).then_some(range);
    }
    let Some((net, len)) = value.split_once('/') else {
        let ip = value.parse().ok()?;
        return Some((ip, ip));
    };
    let net: IpAddr = net.parse().ok()?;
    let len = match (len.parse::<u8>(), len.parse::<Ipv4Addr>()) {
        (Ok(len), _) => len,
        (_, Ok(mask)) if mask.to_bits().leading_ones() == mask.to_bits().count_ones() => {
            u8::try_from(mask.to_bits().count_ones()).ok()?
        }
        _ => return None,
    };
    let most = if net.is_ipv4() { 32 } else { 128 };
    (len <= most).then(|| range(net, len))
}

/// From the first address to the last one.
pub fn range(net: IpAddr, len: u8) -> Range {
    match net {
        IpAddr::V4(ip) => {
            let rest = u32::MAX.checked_shr(len.into()).unwrap_or(0);
            let first = ip.to_bits() & !rest;
            (
                Ipv4Addr::from(first).into(),
                Ipv4Addr::from(first | rest).into(),
            )
        }
        IpAddr::V6(ip) => {
            let rest = u128::MAX.checked_shr(len.into()).unwrap_or(0);
            let first = ip.to_bits() & !rest;
            (
                Ipv6Addr::from(first).into(),
                Ipv6Addr::from(first | rest).into(),
            )
        }
    }
}

/// The path of a rule can start with a variable, for example `%SystemRoot%`.
fn is_this(app: &str, exe: Option<&Path>) -> bool {
    let Some(exe) = exe else {
        return false;
    };
    let full = match app.strip_prefix('%').and_then(|rest| rest.split_once('%')) {
        Some((name, rest)) => match std::env::var(name) {
            Ok(value) => value + rest,
            Err(_) => return false,
        },
        None => app.to_owned(),
    };
    full.to_lowercase() == exe.to_string_lossy().to_lowercase()
}

#[cfg(not(windows))]
pub fn read() -> super::Found {
    super::Found::Unknown("this is not Windows".to_owned())
}

#[cfg(windows)]
pub use registry::read;

#[cfg(windows)]
mod registry {
    use std::io;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_DWORD, REG_SZ, RegCloseKey,
        RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    };

    use super::super::{Found, Profile, Windows};
    use super::Rule;
    use crate::status::safe;

    const POLICY: &str =
        r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy";
    const GROUP_POLICY: &str = r"SOFTWARE\Policies\Microsoft\WindowsFirewall";
    /// What other makers have told Windows.
    const OTHERS: &str = r"SOFTWARE\Microsoft\Security Center\Provider\Fw";
    /// The kinds of network, with their keys. `StandardProfile` is the old
    /// name for private networks.
    const PROFILES: [(&str, &str); 3] = [
        ("Private", "StandardProfile"),
        ("Public", "PublicProfile"),
        ("Domain", "DomainProfile"),
    ];
    /// More than any real list has.
    const MAX_ITEMS: u32 = 100_000;

    enum Value {
        Text(String),
        Number(u32),
        Other,
    }

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: the key is open, and nobody uses it after this.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn result(code: u32) -> io::Result<()> {
        match code {
            ERROR_SUCCESS => Ok(()),
            code => Err(io::Error::from_raw_os_error(code.cast_signed())),
        }
    }

    impl Key {
        /// `None` when there is no such key.
        fn open(path: &str) -> io::Result<Option<Self>> {
            let path = wide(path);
            let mut key: HKEY = null_mut();
            // SAFETY: `path` ends with a zero and lives until after the call,
            // and `key` is a place for the result.
            let code = unsafe {
                RegOpenKeyExW(
                    HKEY_LOCAL_MACHINE,
                    path.as_ptr(),
                    0,
                    KEY_READ | KEY_WOW64_64KEY,
                    &raw mut key,
                )
            };
            if code == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            result(code).map(|()| Some(Self(key)))
        }

        fn values(&self) -> io::Result<Vec<(String, Value)>> {
            let mut out = Vec::new();
            // The longest name has 16,383 characters.
            let mut name = vec![0u16; 16_384];
            let mut data = vec![0u8; 64 * 1024];
            let mut index = 0;
            while index < MAX_ITEMS {
                let mut name_len = name.len() as u32;
                let mut data_len = data.len() as u32;
                let mut kind = 0;
                // SAFETY: each length is that of its buffer.
                let code = unsafe {
                    RegEnumValueW(
                        self.0,
                        index,
                        name.as_mut_ptr(),
                        &raw mut name_len,
                        null(),
                        &raw mut kind,
                        data.as_mut_ptr(),
                        &raw mut data_len,
                    )
                };
                match code {
                    ERROR_NO_MORE_ITEMS => break,
                    ERROR_MORE_DATA if data.len() < 16 * 1024 * 1024 => {
                        data.resize(data.len() * 2, 0);
                        continue;
                    }
                    code => result(code)?,
                }
                let bytes = &data[..data_len as usize];
                let value = match (kind, bytes) {
                    (REG_SZ, _) => {
                        let (pairs, _) = bytes.as_chunks();
                        let units: Vec<u16> =
                            pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
                        let text = String::from_utf16_lossy(&units);
                        Value::Text(text.trim_end_matches('\0').to_owned())
                    }
                    (REG_DWORD, &[a, b, c, d]) => Value::Number(u32::from_le_bytes([a, b, c, d])),
                    _ => Value::Other,
                };
                out.push((String::from_utf16_lossy(&name[..name_len as usize]), value));
                index += 1;
            }
            Ok(out)
        }

        fn keys(&self) -> io::Result<Vec<String>> {
            let mut out = Vec::new();
            for index in 0..MAX_ITEMS {
                // The longest name has 255 characters.
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                // SAFETY: `len` is the length of the buffer, and the system
                // takes null for what is not wanted.
                let code = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        index,
                        name.as_mut_ptr(),
                        &raw mut len,
                        null(),
                        null_mut(),
                        null_mut(),
                        null_mut(),
                    )
                };
                if code == ERROR_NO_MORE_ITEMS {
                    break;
                }
                result(code)?;
                out.push(String::from_utf16_lossy(&name[..len as usize]));
            }
            Ok(out)
        }
    }

    pub fn read() -> Found {
        match try_read() {
            Ok(windows) => Found::Windows(Box::new(windows)),
            Err(e) => Found::Unknown(e.to_string()),
        }
    }

    fn try_read() -> io::Result<Windows> {
        let open = |path: &str| -> io::Result<Key> {
            Key::open(path)?.ok_or_else(|| io::ErrorKind::NotFound.into())
        };
        let rules = open(&format!(r"{POLICY}\FirewallRules"))?;
        let rules = rules.values()?.into_iter();
        let rules = rules.filter_map(|(id, value)| match value {
            Value::Text(text) => Rule::parse(&id, &text),
            _ => None,
        });
        let mut profiles = Vec::new();
        for (name, key) in PROFILES {
            let values = open(&format!(r"{POLICY}\{key}"))?.values()?;
            let number = |wanted: &str| {
                values.iter().find_map(|(name, value)| match value {
                    Value::Number(n) if name.eq_ignore_ascii_case(wanted) => Some(*n),
                    _ => None,
                })
            };
            let is_on = number("EnableFirewall").ok_or(io::ErrorKind::NotFound)?;
            profiles.push(Profile {
                name,
                is_on: is_on != 0,
                blocks_all: number("DoNotAllowExceptions").unwrap_or(0) != 0,
                // Without a value, Windows blocks.
                lets_in: number("DefaultInboundAction") == Some(0),
            });
        }
        Ok(Windows {
            rules: rules.collect(),
            profiles,
            has_policy: has_content(GROUP_POLICY)? || has_content(&format!(r"{POLICY}\Mdm"))?,
            others: others()?,
            connected: super::connected::kinds(),
        })
    }

    /// There is a value somewhere in this key.
    fn has_content(path: &str) -> io::Result<bool> {
        let Some(key) = Key::open(path)? else {
            return Ok(false);
        };
        if !key.values()?.is_empty() {
            return Ok(true);
        }
        for name in key.keys()? {
            if has_content(&format!(r"{path}\{name}"))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn others() -> io::Result<Vec<String>> {
        let Some(key) = Key::open(OTHERS)? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for name in key.keys()? {
            let Some(key) = Key::open(&format!(r"{OTHERS}\{name}"))? else {
                continue;
            };
            let (mut shown, mut is_on) = (None, false);
            for (name, value) in key.values()? {
                match value {
                    Value::Text(text) if name.eq_ignore_ascii_case("DISPLAYNAME") => {
                        shown = Some(safe(&text));
                    }
                    // The third digit from the right of six says so.
                    Value::Number(n) if name.eq_ignore_ascii_case("STATE") => {
                        is_on = (n >> 12) & 0xF == 1;
                    }
                    _ => {}
                }
            }
            if let Some(shown) = shown.filter(|shown| is_on && !out.contains(shown)) {
                out.push(shown);
            }
        }
        Ok(out)
    }
}

/// The kinds of the networks that this computer is in. The registry has them
/// for administrators only, so this asks the firewall service itself.
#[cfg(windows)]
mod connected {
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows_sys::core::{GUID, HRESULT};

    /// The service answers at once, or hangs.
    const LIMIT: Duration = Duration::from_secs(5);

    /// `NetFwPolicy2` and `INetFwPolicy2` of `netfw.h`.
    const CLASS: GUID = GUID::from_u128(0xe2b3c97f_6ae1_41ac_817a_f6f92166d7dd);
    const INTERFACE: GUID = GUID::from_u128(0x98325047_c671_4174_8d81_defcd3f03186);
    /// The bits of `NET_FW_PROFILE_TYPE2`.
    const KINDS: [(i32, &str); 3] = [(1, "Domain"), (2, "Private"), (4, "Public")];

    /// The start of the table of `INetFwPolicy2`. The methods before the one
    /// that is wanted are those of `IUnknown` and `IDispatch`.
    #[repr(C)]
    struct Methods {
        _query: *const c_void,
        _add_ref: *const c_void,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        _dispatch: [*const c_void; 4],
        current_types: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    }

    /// Empty when there is no answer.
    pub fn kinds() -> Vec<&'static str> {
        let (tell, told) = mpsc::channel();
        // A thread of its own has no COM settings yet, and can be left alone.
        let asked = thread::Builder::new().spawn(move || {
            let _ = tell.send(types());
        });
        let types = asked.ok().and_then(|_| told.recv_timeout(LIMIT).ok());
        let types = types.flatten().unwrap_or(0);
        let is_set = |(bit, kind): &(i32, &'static str)| (types & bit != 0).then_some(*kind);
        KINDS.iter().filter_map(is_set).collect()
    }

    fn types() -> Option<i32> {
        // SAFETY: the reserved pointer is null. This thread is new, and it
        // gives COM back after the last use of it.
        unsafe {
            if CoInitializeEx(null_mut(), COINIT_MULTITHREADED as u32) < 0 {
                return None;
            }
            let types = ask();
            CoUninitialize();
            types
        }
    }

    /// # Safety
    ///
    /// COM works in this thread.
    unsafe fn ask() -> Option<i32> {
        let mut policy: *mut c_void = null_mut();
        // SAFETY: both names live until after the call, and `policy` is a
        // place for the result.
        let made = unsafe {
            CoCreateInstance(
                &CLASS,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &INTERFACE,
                &raw mut policy,
            )
        };
        if made < 0 || policy.is_null() {
            return None;
        }
        let mut types = 0;
        // SAFETY: an object of this interface starts with a pointer to its
        // table, which never changes. It is given back once, after its use.
        let asked = unsafe {
            let methods: *const Methods = *policy.cast();
            let asked = ((*methods).current_types)(policy, &raw mut types);
            ((*methods).release)(policy);
            asked
        };
        (asked >= 0).then_some(types)
    }
}
