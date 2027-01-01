//! Linux gateway inside the Perch-managed bridge. Keep the external port
//! unchanged: AeroP 3.1 authenticates the port, but permits address translation.
use anyhow::{Context, Result, ensure};
use std::{
    net::{Ipv4Addr, UdpSocket},
    path::Path,
    process::Command,
};
use tokio::signal::unix::{SignalKind, signal};

pub(crate) async fn serve() -> Result<()> {
    ensure!(
        Path::new("/.dockerenv").exists() && std::env::current_exe()? == Path::new("/perch-node"),
        "requires managed Docker container"
    );
    let mut cfg = aerop3::Config::read(Path::new("/perch-server/p3.toml"))?;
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
        std::fs::read_to_string("/proc/sys/net/ipv4/ip_forward")?.trim() == "1",
        "IPv4 forwarding disabled"
    );
    ensure!(
        Command::new("nft")
            .args(["list", "tables"])
            .output()?
            .status
            .success(),
        "nftables unavailable, check NET_ADMIN"
    );
    // Resolve the local Docker interface by route lookup, without sending traffic.
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    probe
        .connect((Ipv4Addr::new(1, 1, 1, 1), 53))
        .context("missing IPv4 uplink")?;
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
