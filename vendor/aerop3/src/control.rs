use super::{Cipher, MAX_MTU, Mode};
use anyhow::{Context, Result, ensure};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName},
};
use std::{
    fs,
    net::{Ipv4Addr, Ipv6Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use zeroize::Zeroizing;
const ALPN: &[u8] = b"aerop/3";
const LABEL: &[u8] = b"EXPORTER-AeroP-3-traffic-v1";

#[derive(serde::Deserialize, serde::Serialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub server: bool,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub routes: Vec<ipnet::IpNet>,
    #[serde(default)]
    pub dns: Vec<std::net::IpAddr>,
    pub identity: PathBuf,
    pub local: SocketAddrV4,
    pub peer: SocketAddrV4,
    pub local4: Ipv4Addr,
    pub peer4: Ipv4Addr,
    pub local6: Ipv6Addr,
    pub peer6: Ipv6Addr,
    pub interface: String,
    pub mtu: u16,
    pub cipher: Cipher,
    pub renew_seconds: u32,
    pub kernel: bool,
    /// Optional local egress budget, including tunnel overhead.
    pub bandwidth_mbps: Option<u32>,
    pub wintun: Option<PathBuf>,
}
fn read_small(path: &Path, max: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let f = fs::File::open(path)?;
    ensure!(f.metadata()?.is_file(), "regular file required");
    let mut data = Vec::new();
    f.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "file exceeds size limit");
    Ok(data)
}
impl Config {
    pub fn read(p: &Path) -> Result<Self> {
        let s = String::from_utf8(read_small(p, 16384)?)
            .map_err(|_| anyhow::anyhow!("invalid config encoding"))?;
        let mut cfg: Self =
            toml::from_str(&s).map_err(|_| anyhow::anyhow!("invalid P3 configuration"))?;
        cfg.identity = p.parent().unwrap_or(Path::new(".")).join(cfg.identity);
        cfg.validate()?;
        Ok(cfg)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.bandwidth_mbps
                .is_none_or(|v| (1..=100_000).contains(&v)),
            "invalid bandwidth"
        );
        if self.kernel {
            ensure!(cfg!(target_os = "linux"), "kernel mode requires Linux");
        }
        ensure!(
            (1280..=MAX_MTU as u16).contains(&self.mtu) && (5..=1500).contains(&self.renew_seconds),
            "MTU or lifetime"
        );
        ensure!(
            self.local != self.peer
                && (self.mode != Mode::Pair || (self.local.port() != 0 && self.peer.port() != 0)),
            "endpoints"
        );
        ensure!(
            self.local4 != self.peer4
                && self.local6 != self.peer6
                && u32::from(self.local4) ^ u32::from(self.peer4) == 1
                && u128::from(self.local6) ^ u128::from(self.peer6) == 1,
            "use one /31 and one /127"
        );
        self.validate_vpn()?;
        let mut addresses = vec![self.local4, self.peer4];
        if self.server || self.mode == Mode::Pair {
            addresses.push(*self.local.ip());
        }
        if !self.server || self.mode == Mode::Pair {
            addresses.push(*self.peer.ip());
        }
        for a in addresses {
            ensure!(
                !a.is_unspecified() && !a.is_multicast() && !a.is_broadcast(),
                "invalid IPv4"
            );
        }
        for a in [self.local6, self.peer6] {
            ensure!(
                !a.is_unspecified() && !a.is_multicast() && !a.is_loopback(),
                "invalid IPv6"
            );
        }
        for a in [self.local4, self.peer4] {
            ensure!(
                !a.is_loopback() && a != *self.local.ip() && a != *self.peer.ip(),
                "recursive route"
            );
        }
        ensure!(
            (1..16).contains(&self.interface.len())
                && self
                    .interface
                    .bytes()
                    .all(|x| x.is_ascii_alphanumeric() || x == b'_'),
            "interface"
        );
        Ok(())
    }
    pub(crate) fn prefix(&self, reverse: bool, epoch: u32) -> Vec<u8> {
        let (a, b, x, y, u, v) = if reverse {
            (
                self.peer,
                self.local,
                self.peer4,
                self.local4,
                self.peer6,
                self.local6,
            )
        } else {
            (
                self.local,
                self.peer,
                self.local4,
                self.peer4,
                self.local6,
                self.peer6,
            )
        };
        let mut p = vec![65, 80, 3, self.cipher as u8];
        p.extend(epoch.to_be_bytes());
        p.extend(a.ip().octets());
        p.extend(b.ip().octets());
        p.extend(a.port().to_be_bytes());
        p.extend(b.port().to_be_bytes());
        p.extend(x.octets());
        p.extend(y.octets());
        p.extend(u.octets());
        p.extend(v.octets());
        p
    }
    fn context(&self, epoch: u32) -> Vec<u8> {
        let mut v = self.prefix(self.server, epoch);
        if self.mode != Mode::Pair {
            // Bind the VPN profile to the handshake. The client's NAT mapping
            // is unknown and is authenticated separately for each session.
            v[1] = b'V';
            v[8..16].fill(0);
            v[16..18].fill(0);
        }
        v.extend(self.mtu.to_be_bytes());
        v.extend(self.renew_seconds.to_be_bytes());
        v
    }
}
fn mkdir(p: &Path) -> Result<()> {
    let d = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        d.mode(0o700);
    }
    d.create(p)?;
    Ok(())
}
/// Create a fresh, single-pair CA. Only the two leaf private keys are retained.
pub fn init(dir: &Path, client: SocketAddrV4, server: SocketAddrV4, cipher: Cipher) -> Result<()> {
    generate(dir, client, server, cipher, None)
}
type Policy = (Vec<ipnet::IpNet>, Vec<std::net::IpAddr>);
pub fn init_vpn(
    dir: &Path,
    server: SocketAddrV4,
    cipher: Cipher,
    routes: Vec<ipnet::IpNet>,
    dns: Vec<std::net::IpAddr>,
) -> Result<()> {
    generate(
        dir,
        SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
        server,
        cipher,
        Some((routes, dns)),
    )
}
fn generate(
    dir: &Path,
    client: SocketAddrV4,
    server: SocketAddrV4,
    cipher: Cipher,
    policy: Option<Policy>,
) -> Result<()> {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose as Usage, IsCa,
        Issuer, KeyPair,
    };
    ensure!(
        client != server && (policy.is_some() || client.port() != 0) && server.port() != 0,
        "invalid endpoints"
    );
    let config = |srv: bool| {
        let i = srv as u8;
        let (routes, dns) = policy.clone().filter(|_| !srv).unwrap_or_default();
        let mode = if policy.is_none() {
            Mode::Pair
        } else if srv {
            Mode::Gateway
        } else if routes.is_empty() {
            Mode::Full
        } else {
            Mode::Split
        };
        Config {
            server: srv,
            mode,
            routes,
            dns,
            identity: ".".into(),
            local: if srv { server } else { client },
            peer: if srv { client } else { server },
            local4: Ipv4Addr::new(10, 83, 0, i),
            peer4: Ipv4Addr::new(10, 83, 0, 1 - i),
            local6: Ipv6Addr::new(0xfd83, 0, 0, 0, 0, 0, 0, i.into()),
            peer6: Ipv6Addr::new(0xfd83, 0, 0, 0, 0, 0, 0, (1 - i).into()),
            mtu: 1400,
            cipher,
            interface: format!("ap3{i}"),
            renew_seconds: 600,
            kernel: false,
            bandwidth_mbps: None,
            wintun: None,
        }
    };
    config(true).validate()?;
    config(false).validate()?;
    mkdir(dir)?;
    let mut ca = CertificateParams::new(vec![])?;
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.distinguished_name
        .push(DnType::CommonName, "AeroP/3 disposable pair");
    let key = KeyPair::generate()?;
    let root = ca.self_signed(&key)?.der().to_vec();
    let issuer = Issuer::new(ca, key);
    for (srv, name, usage) in [
        (true, "server", Usage::ServerAuth),
        (false, "client", Usage::ClientAuth),
    ] {
        let path = dir.join(name);
        mkdir(&path)?;
        let mut p = CertificateParams::new(vec![format!("{name}.aerop.invalid")])?;
        p.distinguished_name.push(DnType::CommonName, name);
        p.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        p.extended_key_usages = vec![usage];
        let k = KeyPair::generate()?;
        fs::write(path.join("ca.der"), &root)?;
        fs::write(path.join("cert.der"), p.signed_by(&k, &issuer)?.der())?;
        let mut file = fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        std::io::Write::write_all(
            &mut file.open(path.join("secret.key"))?,
            Zeroizing::new(k.serialize_der()).as_slice(),
        )?;
        let cfg = config(srv);
        fs::write(path.join("p3.toml"), toml::to_string_pretty(&cfg)?)?;
    }
    Ok(())
}
pub(crate) type Stream = TlsStream<TcpStream>;
pub(crate) async fn handshake(c: &mut Config, ceiling: u16) -> Result<(Stream, u16)> {
    c.validate()?;
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(read_small(
        &c.identity.join("ca.der"),
        65536,
    )?))?;
    let cert = vec![CertificateDer::from(read_small(
        &c.identity.join("cert.der"),
        65536,
    )?)];
    let key = PrivatePkcs8KeyDer::from(read_small(&c.identity.join("secret.key"), 16384)?).into();
    #[allow(deprecated)] // Explicit classical ring provider. No PQ handshake advertised.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let versions = &[&rustls::version::TLS13];
    let mut stream: Stream = if c.server {
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            provider.clone(),
        )
        .build()?;
        let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(cert, key)?;
        cfg.alpn_protocols = vec![ALPN.to_vec()];
        cfg.send_tls13_tickets = 0;
        let accept = TlsAcceptor::from(Arc::new(cfg));
        let listener = TcpListener::bind(c.local).await?;
        loop {
            let (sock, addr) = listener.accept().await?;
            if c.mode == Mode::Pair && addr.ip() != *c.peer.ip() {
                continue;
            }
            sock.set_nodelay(true)?;
            if let Ok(Ok(s)) = timeout(Duration::from_secs(8), accept.accept(sock)).await {
                if c.mode == Mode::Gateway {
                    let std::net::SocketAddr::V4(observed) = addr else {
                        continue;
                    };
                    c.peer = observed;
                }
                break s.into();
            }
        }
    } else {
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)?
            .with_root_certificates(roots)
            .with_client_auth_cert(cert, key)?;
        cfg.alpn_protocols = vec![ALPN.to_vec()];
        cfg.resumption = rustls::client::Resumption::disabled();
        let socket = TcpSocket::new_v4()?;
        socket.bind((*c.local.ip(), 0).into())?;
        let s = socket.connect(c.peer.into()).await?;
        s.set_nodelay(true)?;
        TlsConnector::from(Arc::new(cfg))
            .connect(ServerName::try_from("server.aerop.invalid")?, s)
            .await?
            .into()
    };
    ensure!(
        stream.get_ref().1.alpn_protocol() == Some(ALPN),
        "ALPN mismatch"
    );
    let cap = timeout(Duration::from_secs(8), async {
        let hello = c.context(1);
        stream.write_all(&hello).await?;
        stream.flush().await?;
        let mut their = vec![0; hello.len()];
        stream.read_exact(&mut their).await?;
        ensure!(their == hello, "P3 parameters disagree");
        let cap = route_cap(c)?;
        stream.write_u16(cap.min(ceiling)).await?;
        stream.flush().await?;
        let peer = stream.read_u16().await?;
        ensure!((1280..=c.mtu).contains(&peer), "invalid peer MTU");
        c.mtu = cap.min(peer).min(ceiling);
        Ok::<_, anyhow::Error>(cap)
    })
    .await
    .context("parameter negotiation timed out")??;
    Ok((stream, cap))
}
pub(crate) fn export(c: &Config, s: &Stream, epoch: u32) -> Result<Zeroizing<[u8; 72]>> {
    let mut out = Zeroizing::new([0u8; 72]);
    let ctx = c.context(epoch);
    match s {
        Stream::Client(t) => t
            .get_ref()
            .1
            .export_keying_material(&mut out[..], LABEL, Some(&ctx)),
        Stream::Server(t) => t
            .get_ref()
            .1
            .export_keying_material(&mut out[..], LABEL, Some(&ctx)),
    }
    .context("TLS exporter")?;
    if c.server {
        out.rotate_left(36)
    }
    Ok(out)
}

pub(crate) fn route_cap(c: &Config) -> Result<u16> {
    #[cfg(target_os = "linux")]
    {
        let sock = std::net::UdpSocket::bind((*c.local.ip(), 0))?;
        sock.connect(c.peer)?;
        let mtu = rustix::net::sockopt::ip_mtu(&sock).map_err(std::io::Error::from)?;
        if mtu < 1340 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NetworkUnreachable,
                "IPv4 route MTU below 1340",
            )
            .into());
        }
        Ok((mtu - 60).min(c.mtu.into()) as u16)
    }
    #[cfg(not(target_os = "linux"))]
    Ok(c.mtu)
}
