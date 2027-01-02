//! Linux gateway under systemd or Docker. Keep the external port
//! unchanged: AeroP 3.1 authenticates the port, but permits address translation.
use anyhow::{Context, Result, ensure};
use std::{
    net::{Ipv4Addr, UdpSocket},
    path::Path,
    process::Command,
};
use tokio::signal::unix::{SignalKind, signal};

pub(crate) async fn serve(native: bool) -> Result<()> {
    let config = if native {
        ensure!(
            crate::access::root()
                && std::env::current_exe()? == Path::new("/var/lib/perch-aerop31/gateway"),
            "requires managed service"
        );
        "/var/lib/perch-aerop31/p3.toml"
    } else {
        ensure!(
            Path::new("/.dockerenv").exists()
                && std::env::current_exe()? == Path::new("/perch-node"),
            "requires managed Docker container"
        );
        "/perch-server/p3.toml"
    };
    let mut cfg = aerop3::Config::read(Path::new(config))?;
    ensure!(
        cfg.mode == aerop3::Mode::Gateway && !cfg.kernel && cfg.interface == "ap31",
        "expected a P3.1 gateway"
    );
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/net/tun")
        .context("open /dev/net/tun")?;
    ensure!(
        native || std::fs::read_to_string("/proc/sys/net/ipv4/ip_forward")?.trim() == "1",
        "IPv4 forwarding disabled"
    );
    let tables = Command::new("nft").args(["list", "tables"]).output()?;
    ensure!(
        tables.status.success(),
        "nftables unavailable, check NET_ADMIN"
    );
    if native {
        ensure!(
            !Path::new("/run/aerop3_link_ap31").exists()
                && !Path::new("/sys/class/net/ap31").exists()
                && !String::from_utf8_lossy(&tables.stdout).contains("table inet aerop3_link_ap31"),
            "check leftover ap31 interface, nftables and /run/aerop3_link_ap31 before restart"
        );
        ensure!(
            std::fs::read_to_string("/proc/sys/net/ipv6/conf/default/disable_ipv6")?.trim() == "0",
            "IPv6 disabled for new interfaces"
        );
    }
    // Resolve the local egress interface by route lookup, without sending traffic.
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // On boot the default route can appear after network.target. Retry the
    // local lookup without waiting for unrelated interfaces or sending packets.
    let mut retries = if native { 30 } else { 0 };
    while let Err(err) = probe.connect((Ipv4Addr::new(1, 1, 1, 1), 53)) {
        if retries == 0 {
            return Err(err).context("missing IPv4 uplink");
        }
        retries -= 1;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    let std::net::SocketAddr::V4(local) = probe.local_addr()? else {
        anyhow::bail!("missing IPv4 address")
    };
    cfg.local.set_ip(*local.ip());
    cfg.validate()?;
    let mut stop = signal(SignalKind::terminate())?;
    tokio::select! {
        result=aerop3::supervise(&cfg)=>result,
        _=stop.recv()=>Ok(()),
        _=tokio::signal::ctrl_c()=>Ok(()),
    }
}
