use crate::{
    Config, LIMIT, MAX_MTU, Mode, OVERHEAD, Receiver, Sender,
    control::{self, Stream},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    time::{sleep, timeout},
};

struct Epoch {
    n: u32,
    tx: Sender,
    rx: Receiver,
    until: Instant,
}
impl Epoch {
    fn new(c: &Config, id: u32, k: &[u8; 72]) -> Result<Self> {
        Ok(Self {
            n: id,
            tx: Sender::new(c.cipher, id, (&k[..36]).try_into()?)?,
            rx: Receiver::new(c.cipher, id, (&k[36..]).try_into()?)?,
            until: Instant::now() + Duration::from_secs(1800),
        })
    }
}
struct Keys {
    current: Epoch,
    alternate: Option<Epoch>,
}
impl Keys {
    fn open<'a>(&mut self, b: &'a mut [u8]) -> Result<&'a mut [u8]> {
        ensure!(b.len() > OVERHEAD, "short frame");
        let id = u32::from_be_bytes(b[4..8].try_into()?);
        let key = if id == self.current.n {
            &mut self.current
        } else {
            self.alternate.as_mut().context("unknown epoch")?
        };
        ensure!(id == key.n && Instant::now() < key.until, "expired");
        key.rx.open(b)
    }
}
trait Plane {
    fn stage(&self, c: &Config, id: u32, k: &[u8; 72]) -> Result<()>;
    fn switch(&self, id: u32) -> Result<()>;
    fn count(&self) -> Result<u64>;
}
/// Connected UDP channel. Enforces the configured inner IP policy in both directions.
pub struct Channel {
    cfg: Config,
    socket: UdpSocket,
    sent: AtomicU64,
    received: AtomicU64,
    authenticated: AtomicU64,
    keys: Mutex<Keys>,
    pacing: Option<(u32, tokio::sync::Mutex<tokio::time::Instant>)>,
}
impl Plane for Channel {
    fn stage(&self, c: &Config, id: u32, k: &[u8; 72]) -> Result<()> {
        self.keys.lock().unwrap().alternate = Some(Epoch::new(c, id, k)?);
        Ok(())
    }
    fn switch(&self, id: u32) -> Result<()> {
        let mut keys = self.keys.lock().unwrap();
        let e = keys.alternate.take().context("no staged epoch")?;
        ensure!(e.n == id, "wrong epoch");
        let mut old = std::mem::replace(&mut keys.current, e);
        old.until = old.until.min(Instant::now() + Duration::from_secs(3));
        keys.alternate = Some(old);
        Ok(())
    }
    fn count(&self) -> Result<u64> {
        Ok(self.keys.lock().unwrap().current.tx.count())
    }
}

fn allowed(c: &Config, b: &[u8], out: bool) -> bool {
    if b.len() < 20 || b.len() > c.mtu as usize {
        return false;
    }
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let v4 = |i| IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&b[i..i + 4]).unwrap()));
    let v6 = |i| IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&b[i..i + 16]).unwrap()));
    let len = |i| u16::from_be_bytes([b[i], b[i + 1]]) as usize;
    match b[0] >> 4 {
        4 => {
            (b[0] & 15) >= 5
                && usize::from(b[0] & 15) * 4 <= b.len()
                && len(2) == b.len()
                && c.permits(v4(12), v4(16), out)
        }
        6 => b.len() >= 40 && len(4) + 40 == b.len() && c.permits(v6(8), v6(24), out),
        _ => false,
    }
}

impl Channel {
    /// Inner IP bytes sent and received in this session, excluding keepalives.
    pub fn traffic(&self) -> (u64, u64) {
        (self.sent.load(Relaxed), self.received.load(Relaxed))
    }
    async fn heartbeat(&self, watch_rx: bool) -> Result<()> {
        if self.cfg.mode == Mode::Pair {
            return std::future::pending().await;
        }
        let mut last = 0;
        let mut misses = 0u64;
        loop {
            sleep(Duration::from_secs(10)).await;
            let now = self.authenticated.load(Relaxed);
            if now == last {
                misses += 1;
            } else {
                misses = 0;
            }
            if watch_rx && misses >= 4 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "VPN UDP path unavailable",
                )
                .into());
            }
            last = now;
            self.transmit(&mut [0; OVERHEAD + 1]).await?;
            let (tx, rx) = self.traffic();
            eprintln!("P3 VPN tx_bytes={tx} rx_bytes={rx} epoch={}", self.epoch());
        }
    }
    pub fn mtu(&self) -> u16 {
        self.cfg.mtu
    }
    pub fn epoch(&self) -> u32 {
        self.keys.lock().unwrap().current.n
    }
    async fn new(c: &Config, stream: &mut Stream, sdk: bool) -> Result<Self> {
        let k = control::export(c, stream, 1)?;
        let socket = crate::vpn::bind(c, stream).await?;
        Ok(Self {
            cfg: c.clone(),
            socket,
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            authenticated: AtomicU64::new(0),
            pacing: c
                .bandwidth_mbps
                .filter(|_| sdk || cfg!(windows))
                .map(|v| (v, tokio::sync::Mutex::new(tokio::time::Instant::now()))),
            keys: Mutex::new(Keys {
                current: Epoch::new(c, 1, &k)?,
                alternate: None,
            }),
        })
    }
    async fn transmit(&self, buf: &mut [u8]) -> Result<()> {
        if let Some((rate, clock)) = &self.pacing {
            let mut available = clock.lock().await;
            let now = tokio::time::Instant::now();
            let cost =
                Duration::from_nanos(((buf.len() as u64 + 28) * 8000).div_ceil(*rate as u64));
            *available = (*available).max(now - Duration::from_millis(1)) + cost;
            if *available > now {
                tokio::time::sleep_until(*available).await;
            }
        }
        {
            let mut keys = self.keys.lock().unwrap();
            keys.current.tx.seal(buf)?;
        }
        ensure!(self.socket.send(buf).await? == buf.len(), "short UDP write");
        if buf.len() > OVERHEAD + 1 {
            self.sent.fetch_add((buf.len() - OVERHEAD) as u64, Relaxed);
        }
        Ok(())
    }
    pub async fn send(&self, ip: &[u8]) -> Result<()> {
        ensure!(allowed(&self.cfg, ip, true), "IP policy");
        let mut b = [0; MAX_MTU + OVERHEAD];
        b[16..16 + ip.len()].copy_from_slice(ip);
        self.transmit(&mut b[..ip.len() + OVERHEAD]).await
    }
    /// Supply at least MAX_MTU + OVERHEAD + 1 bytes. The returned slice borrows the buffer.
    pub async fn recv<'a>(&self, b: &'a mut [u8]) -> Result<&'a [u8]> {
        ensure!(b.len() > MAX_MTU + OVERHEAD, "receive capacity");
        loop {
            let n = match self.socket.recv(b).await {
                Ok(n) => n,
                #[cfg(windows)]
                Err(e) if e.raw_os_error() == Some(10040) => continue,
                Err(e) => return Err(e.into()),
            };
            if n <= OVERHEAD || n > self.cfg.mtu as usize + OVERHEAD {
                continue;
            }
            if self.keys.lock().unwrap().open(&mut b[..n]).is_ok() {
                self.authenticated.fetch_add(1, Relaxed);
                if allowed(&self.cfg, &b[16..n - 16], false) {
                    self.received.fetch_add((n - OVERHEAD) as u64, Relaxed);
                    return Ok(&b[16..n - 16]);
                }
            }
        }
    }
    async fn pump(&self, d: &tun_rs::AsyncDevice) -> Result<()> {
        let mut rx = [0; MAX_MTU + OVERHEAD + 1];
        let mut tx = [0; MAX_MTU + OVERHEAD];
        let outbound = async {
            let mut drops = 0u64;
            loop {
                let n = d.recv(&mut tx[16..16 + MAX_MTU]).await?;
                if !allowed(&self.cfg, &tx[16..16 + n], true) {
                    continue;
                }
                if let Err(error) = self.transmit(&mut tx[..n + OVERHEAD]).await {
                    let code = error
                        .downcast_ref::<std::io::Error>()
                        .and_then(|e| e.raw_os_error());
                    if matches!(code, Some(105 | 10055)) {
                        drops += 1;
                        if drops.is_power_of_two() {
                            eprintln!("P3 send queue full, dropped {drops}");
                        }
                        sleep(Duration::from_millis(1)).await;
                        continue;
                    }
                    if matches!(code, Some(90 | 10040)) {
                        if n <= 1280 {
                            bail!("path cannot carry minimum MTU");
                        }
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::ConnectionAborted,
                            SmallerPath,
                        )
                        .into());
                    }
                    return Err::<(), _>(error);
                }
            }
        };
        let inbound = async {
            loop {
                let packet = self.recv(&mut rx).await?;
                if d.send(packet).await? != packet.len() {
                    return Err::<(), _>(anyhow::anyhow!("short TUN write"));
                }
            }
        };
        tokio::try_join!(outbound, inbound)?;
        Ok(())
    }
}

async fn manage(c: &Config, mut s: Stream, p: &impl Plane) -> Result<()> {
    let mut epoch = 1u32;
    let mut start = Instant::now();
    let mut peer = 0;
    loop {
        timeout(Duration::from_secs(12), async {
            let id = if c.server {
                let next = if start.elapsed().as_secs() >= c.renew_seconds.into()
                    || peer >= LIMIT / 2
                    || p.count()? >= LIMIT / 2
                {
                    epoch.checked_add(1).context("epoch exhausted")?
                } else {
                    epoch
                };
                if next != epoch {
                    p.stage(c, next, &*control::export(c, &s, next)?)?
                }
                s.write_u32(next).await?;
                s.flush().await?;
                ensure!(s.read_u32().await? == next, "epoch ack");
                peer = s.read_u64().await?;
                if next != epoch {
                    p.switch(next)?
                }
                next
            } else {
                let next = s.read_u32().await?;
                if next != epoch {
                    ensure!(epoch.checked_add(1) == Some(next), "unexpected epoch");
                    p.stage(c, next, &*control::export(c, &s, next)?)?;
                    p.switch(next)?;
                }
                s.write_u32(next).await?;
                s.write_u64(p.count()?).await?;
                s.flush().await?;
                next
            };
            if id != epoch {
                start = Instant::now();
                epoch = id;
                eprintln!("P3 epoch {id}");
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("control timeout")??;
        if c.server {
            sleep(Duration::from_millis(500)).await
        }
    }
}

// Measure the local route independently of the smaller negotiated MTU.
async fn monitored(
    original: &Config,
    first: u16,
    negotiated: &Config,
    s: Stream,
    p: &impl Plane,
) -> Result<()> {
    let mut route = original.clone();
    if original.mode == Mode::Gateway {
        route.peer = negotiated.peer;
    }
    let watch = async {
        loop {
            sleep(Duration::from_secs(2)).await;
            let cap = control::route_cap(&route)?;
            if cap != first {
                // Do not rebuild on a transient rise. A drop may black-hole full-size packets.
                if cap > first {
                    sleep(Duration::from_secs(2)).await;
                    if control::route_cap(&route)? != cap {
                        continue;
                    }
                }
                return Err::<(), anyhow::Error>(
                    std::io::Error::new(std::io::ErrorKind::ConnectionAborted, "route MTU changed")
                        .into(),
                );
            }
        }
    };
    tokio::select! {r=manage(negotiated,s,p)=>r,r=watch=>r}
}

#[derive(Debug)]
struct SmallerPath;
impl std::fmt::Display for SmallerPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("datagram too large, falling back to 1280")
    }
}
impl std::error::Error for SmallerPath {}
/// Maintain a CLI link. A new session always uses a fresh TLS handshake and packet keys.
pub async fn supervise(c: &Config) -> Result<()> {
    use std::io::ErrorKind::*;
    let _guard = crate::network::Network::guard(c)?;
    let mut ceiling = c.mtu;
    let mut delay = Duration::from_millis(250);
    loop {
        let started = Instant::now();
        let err = match run_capped(c, ceiling).await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        let retry = err.is::<tokio::time::error::Elapsed>()
            || err.downcast_ref::<std::io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    ConnectionReset
                        | ConnectionRefused
                        | UnexpectedEof
                        | BrokenPipe
                        | ConnectionAborted
                        | TimedOut
                        | NetworkUnreachable
                        | HostUnreachable
                        | NetworkDown
                        | NotConnected
                        | AddrNotAvailable
                )
            });
        if err
            .downcast_ref::<std::io::Error>()
            .and_then(|e| e.get_ref())
            .is_some_and(|e| e.is::<SmallerPath>())
        {
            ceiling = 1280;
        }
        if !retry {
            if _guard.is_some() {
                eprintln!(
                    "VPN stopped: {err:#}. Traffic remains blocked. Press Ctrl+C to restore the network."
                );
                return std::future::pending().await;
            }
            return Err(err);
        }
        if started.elapsed() > Duration::from_secs(12) {
            delay = Duration::from_millis(250);
        }
        eprintln!("P3 link interrupted ({err}), retry in {delay:?}");
        sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(8));
    }
}

async fn ready(s: &mut Stream) -> Result<()> {
    s.write_all(b"UP").await?;
    s.flush().await?;
    let mut b = [0; 2];
    s.read_exact(&mut b).await?;
    ensure!(&b == b"UP", "peer unavailable");
    Ok(())
}
async fn connect(c: &mut Config, ceiling: u16) -> Result<(Stream, u16)> {
    if c.server {
        return control::handshake(c, ceiling).await;
    }
    timeout(Duration::from_secs(45), control::handshake(c, ceiling))
        .await
        .context("connection timeout")?
}
/// Runs a callback for one authenticated session. Control failure cancels the callback.
pub async fn with_channel<T, F>(c: &Config, f: F) -> Result<T>
where
    F: AsyncFnOnce(&Channel) -> Result<T>,
{
    ensure!(!c.kernel, "SDK channel requires userspace");
    let mut cfg = c.clone();
    let (mut s, initial_cap) = connect(&mut cfg, c.mtu).await?;
    let offered = c;
    let c = &cfg;
    let ch = Channel::new(c, &mut s, true).await?;
    timeout(Duration::from_secs(15), ready(&mut s)).await??;
    tokio::select! {
    r=monitored(offered,initial_cap,c,s,&ch)=>{r?;bail!("control ended")},
    r=ch.heartbeat(false)=>{r?;bail!("heartbeat ended")},
    result=f(&ch)=>result
    }
}
#[cfg(target_os = "linux")]
fn addresses(c: &Config) -> Result<()> {
    use std::process::Command;
    let dev = &c.interface;
    for args in [
        vec!["addr", "add", &format!("{}/31", c.local4), "dev", dev],
        vec![
            "-6",
            "addr",
            "add",
            &format!("{}/127", c.local6),
            "dev",
            dev,
            "nodad",
        ],
        vec!["link", "set", "dev", dev, "up"],
    ] {
        ensure!(
            Command::new("ip").args(args).status()?.success(),
            "ip configuration failed"
        )
    }
    if let Some(rate) = c.bandwidth_mbps {
        let speed = format!("{rate}mbit");
        ensure!(
            Command::new("tc")
                .args([
                    "qdisc",
                    "replace",
                    "dev",
                    dev,
                    "root",
                    "cake",
                    "bandwidth",
                    &speed,
                    "besteffort",
                    "flows",
                    "overhead",
                    "60",
                    "split-gso"
                ])
                .status()?
                .success(),
            "failed to install CAKE for the requested rate"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{
        fs::{File, OpenOptions},
        io::{Read, Write},
    };
    pub struct Kernel(File);
    impl Kernel {
        pub fn open() -> Result<Self> {
            Ok(Self(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open("/dev/aerop3")?,
            ))
        }
    }
    impl Plane for Kernel {
        fn stage(&self, c: &Config, id: u32, k: &[u8; 72]) -> Result<()> {
            let mut cfg = zeroize::Zeroizing::new(c.prefix(false, id));
            cfg.extend(c.interface.as_bytes());
            cfg.resize(76, 0);
            cfg.extend(c.mtu.to_be_bytes());
            cfg.extend(k);
            ensure!(
                cfg.len() == 150 && (&self.0).write(&cfg)? == 150,
                "kernel install"
            );
            Ok(())
        }
        fn switch(&self, id: u32) -> Result<()> {
            ensure!((&self.0).write(&id.to_be_bytes())? == 4, "activate");
            Ok(())
        }
        fn count(&self) -> Result<u64> {
            let mut b = [0; 8];
            (&self.0).read_exact(&mut b)?;
            Ok(u64::from_be_bytes(b))
        }
    }
    fn check_isolation() -> Result<()> {
        ensure!(
            std::fs::read_link("/proc/self/ns/net")? != std::fs::read_link("/proc/1/ns/net")?,
            "kernel mode requires a dedicated netns"
        );
        for family in ["-4", "-6"] {
            let routes = std::process::Command::new("ip")
                .args([family, "route", "show", "table", "all", "default"])
                .output()?;
            ensure!(
                routes.status.success() && routes.stdout.is_empty(),
                "kernel mode requires an isolated netns without default routes"
            );
        }
        Ok(())
    }
    pub async fn run(c: &Config) -> Result<()> {
        check_isolation()?;
        let mut cfg = c.clone();
        let (mut s, initial_cap) = connect(&mut cfg, c.mtu).await?;
        let offered = c;
        let c = &cfg;
        check_isolation()?;
        let p = Kernel::open()?;
        p.stage(c, 1, &*control::export(c, &s, 1)?)?;
        addresses(c)?;
        timeout(Duration::from_secs(15), ready(&mut s)).await??;
        eprintln!("P3 kernel ready {} mtu {}", c.interface, c.mtu);
        monitored(offered, initial_cap, c, s, &p).await
    }
}
pub async fn run(c: &Config) -> Result<()> {
    let _guard = crate::network::Network::guard(c)?;
    run_capped(c, c.mtu).await
}
async fn run_capped(c: &Config, ceiling: u16) -> Result<()> {
    c.validate()?;
    #[cfg(target_os = "linux")]
    {
        ensure!(
            !std::path::Path::new("/sys/class/net")
                .join(&c.interface)
                .exists(),
            "interface exists"
        );
        if c.kernel {
            return linux::run(c).await;
        }
    }
    ensure!(!c.kernel, "kernel mode requires Linux");
    let mut cfg = c.clone();
    let (mut s, initial_cap) = connect(&mut cfg, ceiling).await?;
    let offered = c;
    let c = &cfg;
    let ch = Channel::new(c, &mut s, false).await?;
    let builder = tun_rs::DeviceBuilder::new()
        .name(c.interface.clone())
        .mtu(c.mtu);
    #[cfg(windows)]
    let builder = {
        let dll = c.wintun.as_ref().context("specify wintun")?;
        ensure!(dll.is_absolute() && dll.is_file(), "absolute Wintun path");
        builder
            .wintun_file(dll.to_string_lossy().into_owned())
            .ipv4(c.local4, 31, None)
            .ipv6(c.local6, 127)
    };
    let dev = builder.build_async()?;
    #[cfg(target_os = "linux")]
    addresses(c)?;
    let _link = crate::network::Network::link(c)?;
    timeout(Duration::from_secs(30), ready(&mut s)).await??;
    eprintln!("P3 userspace ready {} mtu {}", c.interface, c.mtu);
    tokio::select! {result=monitored(offered,initial_cap,c,s,&ch)=>result,result=ch.pump(&dev)=>result,result=ch.heartbeat(true)=>result}
}
