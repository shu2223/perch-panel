//! Issue with the same implementation as aerop3 init-vpn. Only the client
//! directory can be serialized for enrollment.
use aerop3::{Cipher, Config, Mode};
use anyhow::{Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ipnet::IpNet;
use std::{
    fs,
    io::{Cursor, Write},
    net::{IpAddr, SocketAddrV4},
    path::Path,
};
use zip::{ZipWriter, write::SimpleFileOptions};

pub(super) const FILES: [&str; 4] = ["p3.toml", "ca.der", "cert.der", "secret.key"];
pub(super) struct Policy {
    routes: Vec<IpNet>,
    dns: Vec<IpAddr>,
}
fn list<T: std::str::FromStr>(s: &str) -> Result<Vec<T>, T::Err> {
    s.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，'))
        .filter(|s| !s.is_empty())
        .map(str::parse)
        .collect()
}
impl Policy {
    pub fn parse(mode: &str, routes: &str, dns: &str) -> Result<Self, &'static str> {
        let routes = list(routes).map_err(|_| "分流目标须为 CIDR 网段，例如 8.8.8.0/24。")?;
        let dns = list(dns).map_err(|_| "DNS 须填写公网 IP 地址。")?;
        match mode {
            "full" if routes.is_empty() => {}
            "split" if (1..=128).contains(&routes.len()) => {}
            _ => return Err("全局模式请留空网段。分流模式须填写 1–128 个公网 CIDR。"),
        }
        if !(1..=4).contains(&dns.len()) {
            return Err("请填写 1–4 个公网 DNS 地址。");
        }
        Ok(Self { routes, dns })
    }
}

pub(super) struct Pair {
    pub server: [Vec<u8>; 4],
    pub client: Client,
}
#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Client([Vec<u8>; 4]);

fn read(dir: &Path) -> Result<[Vec<u8>; 4]> {
    let [toml, ca, cert, key] = FILES;
    Ok([
        fs::read(dir.join(toml))?,
        fs::read(dir.join(ca))?,
        fs::read(dir.join(cert))?,
        fs::read(dir.join(key))?,
    ])
}
impl Pair {
    pub fn generate(endpoint: SocketAddrV4, policy: Policy) -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("pair");
        aerop3::init_vpn(&root, endpoint, Cipher::Aes, policy.routes, policy.dns)?;
        let server = read(&root.join("server"))?;
        let client = Client(read(&root.join("client"))?);
        tmp.close()?;
        Ok(Self { server, client })
    }
}
impl Client {
    pub fn export(
        &self,
        original: SocketAddrV4,
        host: Option<std::net::Ipv4Addr>,
    ) -> Result<Bundle> {
        let mut cfg: Config = toml::from_str(std::str::from_utf8(&self.0[0])?)?;
        ensure!(
            !cfg.server
                && matches!(cfg.mode, Mode::Full | Mode::Split)
                && cfg.peer == original
                && cfg.identity == Path::new("."),
            "wrong client"
        );
        if let Some(ip) = host {
            cfg.peer.set_ip(ip);
        }
        cfg.validate()?;
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o600)
            .compression_method(zip::CompressionMethod::Deflated);
        let config = toml::to_string_pretty(&cfg)?;
        for (i, name) in FILES.iter().enumerate() {
            zip.start_file(*name, options)?;
            zip.write_all(if i == 0 {
                config.as_bytes()
            } else {
                &self.0[i]
            })?;
        }
        Ok(Bundle {
            zip: zip.finish()?.into_inner(),
            cfg,
        })
    }
}
pub(super) struct Bundle {
    pub zip: Vec<u8>,
    pub cfg: Config,
}
impl Bundle {
    pub fn link(&self, tag: &str) -> String {
        format!("aerop://3.1/{}#{tag}", B64.encode(&self.zip))
    }
}

#[cfg(test)]
#[tokio::test]
async fn exported_split_client_exchanges_ip_packets_with_gateway() -> Result<()> {
    use std::{
        net::{Ipv4Addr, TcpListener, UdpSocket},
        time::Duration,
    };
    use tokio::time::{sleep, timeout};
    let tcp = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = SocketAddrV4::new(Ipv4Addr::LOCALHOST, tcp.local_addr()?.port());
    let udp = UdpSocket::bind(endpoint)?;
    let policy = Policy::parse("split", "8.8.8.0/24", "9.9.9.9").unwrap();
    let pair = Pair::generate(endpoint, policy)?;
    let gateway = tempfile::tempdir()?;
    for (name, data) in FILES.iter().zip(&pair.server) {
        fs::write(gateway.path().join(name), data)?;
    }
    let client = tempfile::tempdir()?;
    let bundle = pair.client.export(endpoint, None)?;
    zip::ZipArchive::new(Cursor::new(bundle.zip))?.extract(client.path())?;
    let c = Config::read(&client.path().join("p3.toml"))?;
    let s = Config::read(&gateway.path().join("p3.toml"))?;
    assert_eq!((c.mode, s.mode), (Mode::Split, Mode::Gateway));
    assert!(fs::read(client.path().join("secret.key"))? != pair.server[3]);
    assert!(
        pair.client
            .export(endpoint, Some("8.8.8.1".parse()?))
            .is_err()
    );
    let packet = |src: [u8; 4], dst: [u8; 4]| {
        let mut ip = [0u8; 20];
        ip[0] = 0x45;
        ip[3] = 20;
        ip[12..16].copy_from_slice(&src);
        ip[16..20].copy_from_slice(&dst);
        ip
    };
    let request = packet(c.local4.octets(), [8; 4]);
    let response = packet([8; 4], c.local4.octets());
    drop((tcp, udp));
    let server = aerop3::with_channel(&s, async |ch| {
        let mut data = [0; aerop3::MAX_MTU + aerop3::OVERHEAD + 1];
        ensure!(ch.recv(&mut data).await? == request);
        ch.send(&response).await?;
        std::future::pending::<Result<()>>().await
    });
    let connect = async {
        sleep(Duration::from_millis(80)).await;
        aerop3::with_channel(&c, async |ch| {
            let mut data = [0; aerop3::MAX_MTU + aerop3::OVERHEAD + 1];
            ensure!(ch.send(&packet(c.local4.octets(), [1; 4])).await.is_err());
            ch.send(&request).await?;
            ensure!(ch.recv(&mut data).await? == response);
            Ok(())
        })
        .await
    };
    timeout(Duration::from_secs(10), async {
        tokio::select! { result=server=>result, result=connect=>result }
    })
    .await?
}
