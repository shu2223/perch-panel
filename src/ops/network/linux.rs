//! Read the panel's network namespace and match socket inodes to visible processes.
use super::{Endpoint, Inventory};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

fn address(text: &str) -> Option<SocketAddr> {
    let (hex, port) = text.split_once(':')?;
    if !hex.is_ascii() || port.len() != 4 {
        return None;
    }
    let port = u16::from_str_radix(port, 16).ok().filter(|p| *p != 0)?;
    // /proc/net/tcp6 prints four native-endian 32-bit words.
    let word = |s: &str| u32::from_str_radix(s, 16).ok().map(u32::to_ne_bytes);
    let ip = match hex.len() {
        8 => IpAddr::from(word(hex)?),
        32 => {
            let mut data = [0u8; 16];
            for (i, chunk) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                chunk.copy_from_slice(&word(&hex[i * 8..i * 8 + 8])?);
            }
            IpAddr::from(data)
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}
fn entry(line: &str, protocol: &'static str) -> Option<(Endpoint, u64)> {
    let mut fields = line.split_ascii_whitespace();
    let local = fields.nth(1)?;
    let state = fields.nth(1)?;
    if !matches!((protocol, state), ("tcp", "0A") | ("udp", "07")) {
        return None;
    }
    let inode = fields.nth(5)?.parse::<u64>().ok()?;
    Some((
        Endpoint {
            addr: address(local)?,
            protocol,
        },
        inode,
    ))
}

pub(super) fn collect() -> Inventory {
    if !cfg!(target_os = "linux") {
        return Inventory::default();
    }
    let mut list = Inventory::default();
    let mut sockets = HashMap::new();
    let stop = Instant::now() + Duration::from_millis(1500);
    for (file, proto) in [
        ("tcp", "tcp"),
        ("tcp6", "tcp"),
        ("udp", "udp"),
        ("udp6", "udp"),
    ] {
        let Ok(table) = fs::File::open(format!("/proc/net/{file}")) else {
            continue;
        };
        let mut complete = true;
        for (n, line) in BufReader::new(table).lines().skip(1).enumerate() {
            if n >= 10_000 || Instant::now() >= stop {
                complete = false;
                break;
            }
            let Ok(line) = line else {
                complete = false;
                break;
            };
            if let Some((key, inode)) = entry(&line, proto) {
                list.ports.entry(key).or_default().listens = true;
                if inode != 0 {
                    sockets.insert(inode, key);
                }
            }
        }
        if complete {
            list.tables += 1;
        }
    }
    if sockets.is_empty() {
        return list;
    }
    let Ok(pids) = fs::read_dir("/proc") else {
        list.limited = true;
        return list;
    };
    let mut budget = 24_000;
    'outer: for (index, dir) in pids.flatten().enumerate() {
        if index >= 8192 || Instant::now() >= stop {
            list.limited = true;
            break;
        }
        let Ok(pid) = dir.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(files) = fs::read_dir(dir.path().join("fd")) else {
            continue;
        };
        for descriptor in files.flatten() {
            if budget == 0 || Instant::now() >= stop {
                list.limited = true;
                break 'outer;
            }
            budget -= 1;
            let Ok(path) = fs::read_link(descriptor.path()) else {
                continue;
            };
            let Some(inode) = path
                .to_str()
                .and_then(|s| s.strip_prefix("socket:["))
                .and_then(|s| s.strip_suffix(']'))
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            let Some(port) = sockets.get(&inode).and_then(|key| list.ports.get_mut(key)) else {
                continue;
            };
            if port.owners.len() >= 8 {
                list.limited = true;
                continue;
            }
            port.owners.entry(pid).or_insert_with(|| {
                fs::read_to_string(dir.path().join("comm"))
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(32)
                    .collect()
            });
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_endian = "little")]
    #[test]
    fn kernel_ipv4_ipv6_socket_states_and_inodes() {
        let tcp = "0: 0100007F:2253 00000000:0000 0A 0:0 0:0 0 1000 0 34824 1";
        let v6 = "3: 00000000000000000000000001000000:0035 0000:0000 07 0:0 0:0 0 0 0 678";
        let (ep, ino) = entry(tcp, "tcp").unwrap();
        assert_eq!(ep.addr.to_string(), "127.0.0.1:8787");
        assert_eq!(ino, 34824);
        assert_eq!(entry(v6, "udp").unwrap().0.addr.to_string(), "[::1]:53");
        assert!(entry(v6, "tcp").is_none());
        assert!(entry(&tcp.replace(" 0A ", " 01 "), "tcp").is_none());
        assert!(entry("invalid", "udp").is_none());
        assert!(address("00000000:0000").is_none());
    }
}
