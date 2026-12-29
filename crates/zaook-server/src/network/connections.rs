//! Linux 套接字表。先筛选连接，再只为结果中的非零 inode 查找进程。
use std::{
    collections::HashMap,
    fs, io,
    net::{IpAddr, Ipv6Addr},
    path::Path,
};

use serde::{Deserialize, Serialize};

use super::collect::{ipv4_le, read_table};

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    #[default]
    All,
    Listen,
    Established,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Protocol {
    #[default]
    All,
    Tcp,
    Udp,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Filter {
    pub state: State,
    pub protocol: Protocol,
}

impl Filter {
    fn protocols(&self) -> &'static [&'static str] {
        match self.protocol {
            Protocol::All => &["tcp", "tcp6", "udp", "udp6"],
            Protocol::Tcp => &["tcp", "tcp6"],
            Protocol::Udp => &["udp", "udp6"],
        }
    }

    fn accepts(&self, state: &str) -> bool {
        match self.state {
            State::All => true,
            State::Listen => listening(state),
            State::Established => state == "ESTABLISHED",
        }
    }
}

fn listening(state: &str) -> bool {
    matches!(state, "LISTEN" | "UNCONN")
}

#[derive(Serialize)]
pub(super) struct ConnectionView {
    pub protocol: &'static str,
    pub local_address: IpAddr,
    pub local_port: u16,
    pub remote_address: IpAddr,
    pub remote_port: u16,
    pub state: &'static str,
    pub inode: u64,
    pub pid: Option<u32>,
    pub process: Option<String>,
}

fn endpoint(raw: &str, v6: bool) -> Option<(IpAddr, u16)> {
    let (hex, port) = raw.split_once(':')?;
    let ip = if v6 {
        if hex.len() != 32 {
            return None;
        }
        let mut bytes = u128::from_str_radix(hex, 16).ok()?.to_be_bytes();
        for word in bytes.as_chunks_mut::<4>().0 {
            word.reverse();
        }
        IpAddr::V6(Ipv6Addr::from(bytes))
    } else {
        IpAddr::V4(ipv4_le(hex)?)
    };
    Some((ip, u16::from_str_radix(port, 16).ok()?))
}

fn tcp_state(code: u8) -> &'static str {
    match code {
        0x01 => "ESTABLISHED",
        0x02 => "SYN_SENT",
        0x03 => "SYN_RECV",
        0x04 => "FIN_WAIT1",
        0x05 => "FIN_WAIT2",
        0x06 => "TIME_WAIT",
        0x07 => "CLOSE",
        0x08 => "CLOSE_WAIT",
        0x09 => "LAST_ACK",
        0x0a => "LISTEN",
        0x0b => "CLOSING",
        0x0c => "NEW_SYN_RECV",
        _ => "UNKNOWN",
    }
}

pub(super) fn parse_connection(protocol: &'static str, line: &str) -> Option<ConnectionView> {
    let mut fields = line.split_ascii_whitespace();
    let v6 = protocol.ends_with('6');
    let (local_address, local_port) = endpoint(fields.nth(1)?, v6)?;
    let (remote_address, remote_port) = endpoint(fields.next()?, v6)?;
    let code = u8::from_str_radix(fields.next()?, 16).ok()?;
    let state = if protocol.starts_with("udp") {
        "UNCONN"
    } else {
        tcp_state(code)
    };
    Some(ConnectionView {
        protocol,
        local_address,
        local_port,
        remote_address,
        remote_port,
        state,
        inode: fields.nth(5)?.parse().ok()?,
        pid: None,
        process: None,
    })
}

#[derive(Default, Serialize)]
pub(super) struct Counts {
    pub listen: u32,
    pub established: u32,
    pub other: u32,
    pub total: u32,
}

impl Counts {
    fn add(&mut self, state: &str) {
        self.total += 1;
        match state {
            "ESTABLISHED" => self.established += 1,
            _ if listening(state) => self.listen += 1,
            _ => self.other += 1,
        }
    }
}

pub(super) fn scan(
    filter: Filter,
    read: impl Fn(&str) -> io::Result<String>,
    include_items: bool,
) -> io::Result<Connections> {
    let mut summary = Counts::default();
    let mut items = Vec::new();
    for &protocol in filter.protocols() {
        for line in read(protocol)?.lines() {
            if let Some(item) = parse_connection(protocol, line)
                && filter.accepts(item.state)
            {
                summary.add(item.state);
                if include_items {
                    items.push(item);
                }
            }
        }
    }
    items.sort_unstable_by_key(|item| (!listening(item.state), item.protocol, item.local_port));
    Ok(Connections { items, summary })
}

pub(super) fn counts(proc: &Path) -> io::Result<Counts> {
    let net = proc.join("net");
    Ok(scan(Filter::default(), |name| read_table(&net, name), false)?.summary)
}

fn socket_inode(link: &Path) -> Option<u64> {
    link.to_str()?
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

fn attach_owners(proc: &Path, items: &mut [ConnectionView]) {
    let mut pending: HashMap<_, _> = items
        .iter_mut()
        .filter(|item| item.inode != 0)
        .map(|item| (item.inode, item))
        .collect();
    if pending.is_empty() {
        return;
    }
    let Ok(entries) = fs::read_dir(proc) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.as_encoded_bytes().iter().all(u8::is_ascii_digit) {
            continue;
        }
        let Some(pid) = name.to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let path = entry.path();
        let Ok(fds) = fs::read_dir(path.join("fd")) else {
            continue;
        };
        let mut comm = None;
        for fd in fds.flatten() {
            if let Ok(link) = fs::read_link(fd.path())
                && let Some(inode) = socket_inode(&link)
                && let Some(item) = pending.remove(&inode)
            {
                item.pid = Some(pid);
                let process = comm.get_or_insert_with(|| {
                    fs::read_to_string(path.join("comm"))
                        .ok()
                        .map(|s| s.trim_end().to_owned())
                });
                item.process.clone_from(process);
                if pending.is_empty() {
                    return;
                }
            }
        }
    }
}

#[derive(Serialize)]
pub(super) struct Connections {
    pub items: Vec<ConnectionView>,
    pub summary: Counts,
}

pub(super) fn list(proc: &Path, filter: Filter) -> io::Result<Connections> {
    let net = proc.join("net");
    let mut data = scan(filter, |name| read_table(&net, name), true)?;
    attach_owners(proc, &mut data.items);
    Ok(data)
}
