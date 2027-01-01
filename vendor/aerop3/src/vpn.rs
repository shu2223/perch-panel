use crate::{Config, control::Stream};
use anyhow::{Result, ensure};
use std::{
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    time::timeout,
};

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Pair,
    Full,
    Split,
    Gateway,
}

// Do not grant a VPN client access to infrastructure on the gateway LAN,
// cloud metadata, link-local, multicast or local service addresses.
fn internet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            a > 0
                && a < 224
                && !matches!(a, 10 | 127)
                && !matches!(
                    (a, b),
                    (100, 64..=127) | (169, 254) | (172, 16..=31) | (192, 168) | (198, 18..=19)
                )
                && !matches!((a, b, c), (192, 0, 0) | (192, 88, 99))
        }
        IpAddr::V6(v) => {
            (v.segments()[0] & 0xe000) == 0x2000
                && v.segments()[0] != 0x2002
                && v.segments()[..2] != [0x2001, 0]
        }
    }
}

impl Config {
    pub(crate) fn validate_vpn(&self) -> Result<()> {
        if self.mode == Mode::Pair {
            ensure!(
                self.routes.is_empty() && self.dns.is_empty(),
                "pair cannot install routes or DNS"
            );
            return Ok(());
        }
        ensure!(!self.kernel, "VPN requires the userspace TUN backend");
        ensure!(
            self.server == (self.mode == Mode::Gateway),
            "VPN role mismatch"
        );
        ensure!(
            self.local4.is_private()
                && self.peer4.is_private()
                && self.local6.is_unique_local()
                && self.peer6.is_unique_local(),
            "use private tunnel addresses"
        );
        let server = if self.server { self.local } else { self.peer };
        ensure!(
            !matches!(server.port(), 53 | 853),
            "VPN endpoint conflicts with protected DNS ports"
        );
        if self.server {
            ensure!(
                self.local.port() > 0
                    && self.peer == std::net::SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)
                    && self.routes.is_empty()
                    && self.dns.is_empty(),
                "gateway requires peer 0.0.0.0:0 and no client policy"
            );
        } else {
            ensure!(
                self.peer.port() > 0
                    && !self.local.ip().is_multicast()
                    && !self.local.ip().is_broadcast(),
                "invalid VPN endpoint"
            );
            ensure!(
                (1..=4).contains(&self.dns.len())
                    && self
                        .dns
                        .iter()
                        .all(|a| internet(*a) && *a != IpAddr::V4(*self.peer.ip())),
                "specify public DNS servers distinct from gateway"
            );
            ensure!(
                self.routes.is_empty() == (self.mode == Mode::Full) && self.routes.len() <= 128,
                "use routes only for split mode (1..128)"
            );
            for net in &self.routes {
                ensure!(
                    (!net.contains(&IpAddr::V4(*self.peer.ip())))
                        && net.addr() == net.network()
                        && net.prefix_len() > 0
                        && internet(net.network())
                        && internet(net.broadcast())
                        && ![
                            "10.0.0.0",
                            "100.64.0.0",
                            "127.0.0.0",
                            "169.254.0.0",
                            "172.16.0.0",
                            "192.0.0.0",
                            "192.88.99.0",
                            "192.168.0.0",
                            "198.18.0.0",
                            "2001::",
                            "2002::"
                        ]
                        .iter()
                        .any(|v| net.contains(&v.parse::<IpAddr>().unwrap())),
                    "use canonical public CIDRs in split mode"
                );
            }
        }
        Ok(())
    }
    pub(crate) fn permits(&self, src: IpAddr, dst: IpAddr, out: bool) -> bool {
        let (near, far) = if out { (src, dst) } else { (dst, src) };
        let (local, peer) = if src.is_ipv4() {
            (self.local4.into(), self.peer4.into())
        } else {
            (IpAddr::V6(self.local6), IpAddr::V6(self.peer6))
        };
        if near == local && far == peer {
            return true;
        }
        match self.mode {
            Mode::Pair => false,
            Mode::Gateway => far == peer && internet(near) && near != IpAddr::V4(*self.local.ip()),
            Mode::Full | Mode::Split => {
                near == local
                    && internet(far)
                    && far != IpAddr::V4(*self.peer.ip())
                    && (self.mode == Mode::Full
                        || self.dns.contains(&far)
                        || self.routes.iter().any(|r| r.contains(&far)))
            }
        }
    }
}

/// Bind a fresh UDP mapping to the authenticated control session. The random
/// token is single-use, independent of traffic keys and never used for data.
pub(crate) async fn bind(c: &Config, s: &mut Stream) -> Result<UdpSocket> {
    let socket = UdpSocket::bind(c.local).await?;
    if c.mode == Mode::Pair {
        socket.connect(c.peer).await?;
        return Ok(socket);
    }
    timeout(Duration::from_secs(12), async {
        let mut token = [0u8; 32];
        if c.server {
            use ring::rand::{SecureRandom, SystemRandom};
            SystemRandom::new()
                .fill(&mut token)
                .map_err(|_| anyhow::anyhow!("random token"))?;
            s.write_all(&token).await?;
            s.flush().await?;
            let mut buf = [0u8; 33];
            loop {
                let (n, addr) = socket.recv_from(&mut buf).await?;
                if addr.ip() == IpAddr::V4(*c.peer.ip()) && n == 32 && buf[..32] == token {
                    socket.connect(addr).await?;
                    s.write_u8(1).await?;
                    s.flush().await?;
                    break;
                }
            }
        } else {
            socket.connect(c.peer).await?;
            s.read_exact(&mut token).await?;
            loop {
                socket.send(&token).await?;
                if let Ok(ack) = timeout(Duration::from_millis(400), s.read_u8()).await {
                    ensure!(ack? == 1, "invalid UDP acknowledgement");
                    break;
                }
            }
        }
        Ok::<_, anyhow::Error>(socket)
    })
    .await?
}
