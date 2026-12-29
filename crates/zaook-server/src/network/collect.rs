//! 网卡元数据来自 sysfs，地址来自 getifaddrs，路由和主机信息来自 procfs。
use std::{
    collections::HashMap,
    ffi::CStr,
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::Path,
};

use serde::Serialize;

use super::connections;

#[derive(Serialize)]
pub(super) struct Address {
    pub family: &'static str,
    pub address: String,
    pub prefix_len: u8,
}

impl Address {
    pub fn ipv4(addr: u32, mask: u32) -> Self {
        Self {
            family: "ipv4",
            address: Ipv4Addr::from(addr.to_ne_bytes()).to_string(),
            prefix_len: mask.count_ones() as u8,
        }
    }

    pub fn ipv6(name: &str, addr: [u8; 16], mask: [u8; 16], scope: u32) -> Self {
        let ip = Ipv6Addr::from(addr);
        Self {
            family: "ipv6",
            address: if scope == 0 {
                ip.to_string()
            } else {
                format!("{ip}%{name}")
            },
            prefix_len: u128::from_be_bytes(mask).count_ones() as u8,
        }
    }
}

type Addresses = HashMap<String, Vec<Address>>;

pub(super) fn addresses() -> io::Result<Addresses> {
    let mut head = std::ptr::null_mut();
    // SAFETY: getifaddrs 成功后，链表及其名称、地址在 freeifaddrs 前有效。
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut result = Addresses::new();
    let mut cursor = head;
    // SAFETY: 只访问链表内非空指针，按地址族读取对应的 sockaddr 和网络掩码。
    unsafe {
        while let Some(ifa) = cursor.as_ref() {
            cursor = ifa.ifa_next;
            let addr = ifa.ifa_addr;
            let mask = ifa.ifa_netmask;
            if addr.is_null() || mask.is_null() || ifa.ifa_name.is_null() {
                continue;
            }
            let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy();
            let address = match i32::from((*addr).sa_family) {
                libc::AF_INET => Address::ipv4(
                    (*addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr,
                    (*mask.cast::<libc::sockaddr_in>()).sin_addr.s_addr,
                ),
                libc::AF_INET6 => {
                    let addr = &*addr.cast::<libc::sockaddr_in6>();
                    Address::ipv6(
                        &name,
                        addr.sin6_addr.s6_addr,
                        (*mask.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr,
                        addr.sin6_scope_id,
                    )
                }
                _ => continue,
            };
            result.entry(name.into_owned()).or_default().push(address);
        }
        libc::freeifaddrs(head);
    }
    Ok(result)
}

#[derive(Serialize)]
pub(super) struct InterfaceView {
    name: String,
    mac: String,
    state: String,
    mtu: u32,
    is_loopback: bool,
    addresses: Vec<Address>,
    rx_bytes: u64,
    tx_bytes: u64,
    rx_packets: u64,
    tx_packets: u64,
}

fn text(path: &Path, file: &str) -> Option<String> {
    let mut value = fs::read_to_string(path.join(file)).ok()?;
    value.truncate(value.trim_end().len());
    Some(value)
}

pub(super) fn interfaces(net: &Path, mut addresses: Addresses) -> io::Result<Vec<InterfaceView>> {
    let mut items = Vec::new();
    for entry in fs::read_dir(net)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let read = |file| text(&path, file).unwrap_or_default();
        let count = |file| read(file).parse().unwrap_or_default();
        items.push(InterfaceView {
            mac: read("address"),
            state: read("operstate"),
            mtu: read("mtu").parse().unwrap_or_default(),
            is_loopback: read("type") == "772" || name == "lo",
            addresses: addresses.remove(&name).unwrap_or_default(),
            rx_bytes: count("statistics/rx_bytes"),
            tx_bytes: count("statistics/tx_bytes"),
            rx_packets: count("statistics/rx_packets"),
            tx_packets: count("statistics/tx_packets"),
            name,
        });
    }
    items.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}

#[derive(Serialize)]
pub(super) struct RouteView {
    pub destination: IpAddr,
    pub gateway: IpAddr,
    pub netmask: IpAddr,
    pub flags: String,
    pub metric: u32,
    pub refcnt: u32,
    pub use_count: u32,
    pub interface: String,
    pub is_default: bool,
}

#[derive(Serialize)]
pub(super) struct RouteTable {
    pub items: Vec<RouteView>,
    pub default_gateway: Option<IpAddr>,
    #[serde(skip)]
    pub default_interface: Option<String>,
}

pub(super) fn ipv4_le(hex: &str) -> Option<Ipv4Addr> {
    if hex.len() != 8 {
        return None;
    }
    Some(Ipv4Addr::from(
        u32::from_str_radix(hex, 16).ok()?.to_le_bytes(),
    ))
}

fn route_v4(line: &str) -> Option<RouteView> {
    let mut fields = line.split_ascii_whitespace();
    let interface = fields.next()?;
    let destination = ipv4_le(fields.next()?)?;
    let gateway = ipv4_le(fields.next()?)?;
    let flags = fields.next()?;
    let refcnt = fields.next()?.parse().ok()?;
    let use_count = fields.next()?.parse().ok()?;
    let metric = fields.next()?.parse().ok()?;
    let netmask = ipv4_le(fields.next()?)?;
    Some(RouteView {
        destination: destination.into(),
        gateway: gateway.into(),
        netmask: netmask.into(),
        flags: flags.into(),
        metric,
        refcnt,
        use_count,
        interface: interface.into(),
        is_default: destination.is_unspecified() && netmask.is_unspecified(),
    })
}

fn route_v6(line: &str) -> Option<RouteView> {
    // 与 tcp6 不同，ipv6_route 的十六进制地址已经是网络字节序。
    let ip = |s: &str| {
        if s.len() != 32 {
            return None;
        }
        u128::from_str_radix(s, 16).ok().map(Ipv6Addr::from)
    };
    let mut fields = line.split_ascii_whitespace();
    let destination = ip(fields.next()?)?;
    let prefix = u32::from_str_radix(fields.next()?, 16).ok()?;
    let shift = 128_u32.checked_sub(prefix)?;
    let gateway = ip(fields.nth(2)?)?;
    let metric = u32::from_str_radix(fields.next()?, 16).ok()?;
    let refcnt = u32::from_str_radix(fields.next()?, 16).ok()?;
    let use_count = u32::from_str_radix(fields.next()?, 16).ok()?;
    let flags = fields.next()?;
    // 内核常为 lo 生成 ::/0 的 RTF_REJECT 占位项，它不是可用的默认路由。
    let reject = u32::from_str_radix(flags, 16).ok()? & 0x200 != 0;
    Some(RouteView {
        destination: destination.into(),
        gateway: gateway.into(),
        netmask: Ipv6Addr::from(u128::MAX.unbounded_shl(shift)).into(),
        flags: flags.into(),
        metric,
        refcnt,
        use_count,
        interface: fields.next()?.into(),
        is_default: destination.is_unspecified() && prefix == 0 && !reject,
    })
}

pub(super) fn parse_routes(v4: &str, v6: &str) -> RouteTable {
    let mut items: Vec<_> = v4
        .lines()
        .filter_map(route_v4)
        .chain(v6.lines().filter_map(route_v6))
        .collect();
    items.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.interface.cmp(&b.interface))
    });
    let default = items
        .iter()
        .take_while(|r| r.is_default)
        .min_by_key(|r| (r.destination.is_ipv6(), r.metric));
    RouteTable {
        default_gateway: default.map(|r| r.gateway).filter(|ip| !ip.is_unspecified()),
        default_interface: default.map(|r| r.interface.clone()),
        items,
    }
}

// 内核可禁用某个协议族；缺少相应文件不影响其余表。
pub(super) fn read_table(net: &Path, name: &str) -> io::Result<String> {
    match fs::read_to_string(net.join(name)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

pub(super) fn routes(net: &Path) -> io::Result<RouteTable> {
    Ok(parse_routes(
        &read_table(net, "route")?,
        &read_table(net, "ipv6_route")?,
    ))
}

#[derive(Serialize)]
pub(super) struct HostSummary {
    hostname: String,
    kernel: Option<String>,
    default_gateway: Option<IpAddr>,
    default_interface: Option<String>,
    interface_count: u32,
    address_count: u32,
    listen_count: u32,
    established_count: u32,
}

pub(super) fn summary(proc: &Path, net: &Path, addresses: Addresses) -> io::Result<HostSummary> {
    let mut interface_count = 0;
    let mut address_count = 0;
    for entry in fs::read_dir(net)?.flatten() {
        interface_count += 1;
        if let Some(addrs) = addresses.get(entry.file_name().to_string_lossy().as_ref()) {
            address_count += addrs.len() as u32;
        }
    }
    let table = routes(&proc.join("net"))?;
    let counts = connections::counts(proc)?;
    Ok(HostSummary {
        hostname: text(proc, "sys/kernel/hostname").unwrap_or_default(),
        kernel: text(proc, "sys/kernel/osrelease"),
        default_gateway: table.default_gateway,
        default_interface: table.default_interface,
        interface_count,
        address_count,
        listen_count: counts.listen,
        established_count: counts.established,
    })
}
