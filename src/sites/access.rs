//! Allow rules for the direct peer at the managed HTTPS entrance.
use super::Result;
use std::{collections::BTreeSet, net::IpAddr};

const INVALID: &str =
    "请填写有效的 IPv4、IPv6 地址或 CIDR 网段。网段须从网络地址开始，前缀长度须大于 0。";
const LIMIT: &str = "每个网站最多允许 16 个来源地址或网段。";

fn decode(text: &str) -> Result<(IpAddr, u32)> {
    let (ip, prefix) = match text.split_once('/') {
        Some((ip, len)) if len.bytes().all(|c| c.is_ascii_digit()) => {
            (ip, Some(len.parse::<u32>().map_err(|_| INVALID)?))
        }
        Some(_) => return Err(INVALID),
        None => (text, None),
    };
    let ip = ip.parse::<IpAddr>().map_err(|_| INVALID)?;
    let (value, width) = match ip {
        IpAddr::V4(a) => (u128::from(a.to_bits()), 32),
        IpAddr::V6(a) if a.to_ipv4_mapped().is_none() => (a.to_bits(), 128),
        _ => return Err(INVALID),
    };
    let len = prefix.unwrap_or(width);
    if !(1..=width).contains(&len) || value & ((1u128 << (width - len)) - 1) != 0 {
        return Err(INVALID);
    }
    Ok((ip, len))
}

pub(super) fn parse(raw: &str) -> Result<Vec<String>> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut entries = BTreeSet::new();
    for text in raw.split([',', '，']).map(str::trim) {
        let (ip, len) = decode(text)?;
        let rule = match (ip, len) {
            (IpAddr::V4(_), 32) | (IpAddr::V6(_), 128) => ip.to_string(),
            _ => format!("{ip}/{len}"),
        };
        entries.insert(rule);
        if entries.len() > 16 {
            return Err(LIMIT);
        }
    }
    Ok(entries.into_iter().collect())
}

pub(super) fn accepts_local(rules: &[String]) -> bool {
    rules.is_empty() || rules.iter().any(|rule| {
        matches!(decode(rule),Ok((IpAddr::V4(ip), n)) if ip.to_bits() >> (32-n) == std::net::Ipv4Addr::LOCALHOST.to_bits() >> (32-n))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn networks_are_canonical_and_cannot_contain_caddy_directives() {
        assert_eq!(
            parse("127.0.0.1/32， 127.0.0.1,2001:0db8::/32,::1/128").unwrap(),
            ["127.0.0.1", "2001:db8::/32", "::1"]
        );
        assert!(accepts_local(&parse("127.0.0.0/8").unwrap()));
        assert!(!accepts_local(&parse("127.0.0.2, ::1").unwrap()));
        for invalid in [
            "*",
            "127.0.0.0/0",
            "::/0",
            "1.2.3.4/33",
            "::/129",
            "::ffff:127.0.0.1",
            "10.0.0.1/8",
            "2001:db8::1/64",
            "1.1.1.1,,2.2.2.2",
            "1.2.3.4\nrespond 200",
            "example.org",
            "1.2.3.4/1/2",
            "fe80::2%eth0",
            "1.2.3.4/",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
        let rules = (0..17)
            .map(|i| format!("192.0.2.{i}"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse(&rules).is_err());
    }
}
