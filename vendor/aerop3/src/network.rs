//! The client guard outlives every reconnect. Link settings belong to the TUN.
use crate::{Config, Mode};
use anyhow::{Result, ensure};
use std::process::Command;

pub(crate) struct Network<'a> {
    config: &'a Config,
    phase: &'static str,
}
impl<'a> Network<'a> {
    pub fn guard(c: &'a Config) -> Result<Option<Self>> {
        if !matches!(c.mode, Mode::Full | Mode::Split) {
            return Ok(None);
        }
        c.validate()?;
        Self::install(c, "guard")
    }
    pub fn link(c: &'a Config) -> Result<Option<Self>> {
        if c.mode == Mode::Pair {
            return Ok(None);
        }
        Self::install(c, "link")
    }
    fn install(config: &'a Config, phase: &'static str) -> Result<Option<Self>> {
        let net = Self { config, phase };
        // The setup script owns rollback until it reports success.
        let net = std::mem::ManuallyDrop::new(net);
        net.apply("up")?;
        Ok(Some(std::mem::ManuallyDrop::into_inner(net)))
    }
    fn apply(&self, action: &str) -> Result<()> {
        let c = self.config;
        let mode = match c.mode {
            Mode::Full => "full",
            Mode::Split => "split",
            Mode::Gateway => "gateway",
            Mode::Pair => unreachable!(),
        };
        let dns = c
            .dns
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        let routes = ipnet::IpNet::aggregate(
            &c.routes
                .iter()
                .copied()
                .chain(c.dns.iter().copied().map(ipnet::IpNet::from))
                .collect::<Vec<_>>(),
        );
        let routes = routes
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        #[cfg(target_os = "linux")]
        let mut cmd = {
            use std::os::unix::process::CommandExt;
            let mut cmd = Command::new("/bin/sh");
            cmd.process_group(0);
            cmd.args([
                "-c",
                &include_str!("network.sh").replace("\r\n", "\n"),
                "aerop3",
            ]);
            cmd.env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/sbin");
            cmd
        };
        #[cfg(windows)]
        let mut cmd = {
            ensure!(!c.server, "VPN gateway requires Linux");
            let system = std::env::var_os("SystemRoot")
                .ok_or_else(|| anyhow::anyhow!("missing SystemRoot"))?;
            use std::os::windows::process::CommandExt;
            if self.phase == "guard" && action == "up" {
                let dll = c
                    .wintun
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("specify wintun"))?;
                ensure!(dll.is_absolute() && dll.is_file(), "absolute Wintun path");
            }
            let mut cmd = Command::new(
                std::path::PathBuf::from(system)
                    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            );
            // Create no console so Ctrl+C cannot interrupt the rollback script.
            cmd.creation_flags(0x08000000);
            let outside = outside_addresses(c.local4, Some(c.local6));
            let protect = outside_addresses(*c.peer.ip(), None);
            cmd.env("P3_OUTSIDE", outside).env("P3_PROTECT", protect);
            cmd.args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("network.ps1"),
            ]);
            cmd
        };
        #[cfg(not(any(windows, target_os = "linux")))]
        let mut cmd = Command::new("false");
        let result = cmd
            .env("P3_ACTION", action)
            .env("P3_PHASE", self.phase)
            .env("P3_MODE", mode)
            .env("P3_DEV", &c.interface)
            .env("P3_PID", std::process::id().to_string())
            .env("P3_PEER", c.peer.ip().to_string())
            .env("P3_PORT", c.peer.port().to_string())
            .env("P3_CLIENT4", c.peer4.to_string())
            .env("P3_CLIENT6", c.peer6.to_string())
            .env("P3_DNS", dns)
            .env("P3_ROUTES", routes)
            .output()?;
        ensure!(
            result.status.success(),
            "VPN {} {} failed: {}",
            self.phase,
            action,
            String::from_utf8_lossy(&result.stderr).trim()
        );
        Ok(())
    }
}
impl Drop for Network<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.apply("down") {
            eprintln!("P3 cleanup needs attention: {e}");
        }
    }
}

// A block scoped to every local unicast address except the TUN addresses
// continues to apply to newly attached network interfaces during reconnects.
#[cfg(windows)]
fn outside_addresses(except: std::net::Ipv4Addr, local6: Option<std::net::Ipv6Addr>) -> String {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let mut result = Vec::new();
    let ip = u32::from(except);
    for (first, last) in [(1, 0x7effffff), (0x80000000, 0xdfffffff)] {
        if ip >= first && ip <= last {
            if first < ip {
                result.push(format!(
                    "{}-{}",
                    Ipv4Addr::from(first),
                    Ipv4Addr::from(ip - 1)
                ));
            }
            if ip < last {
                result.push(format!(
                    "{}-{}",
                    Ipv4Addr::from(ip + 1),
                    Ipv4Addr::from(last)
                ));
            }
        } else {
            result.push(format!(
                "{}-{}",
                Ipv4Addr::from(first),
                Ipv4Addr::from(last)
            ));
        }
    }
    if let Some(addr) = local6 {
        let a = u128::from(addr);
        result.push(format!("::2-{}", Ipv6Addr::from(a - 1)));
        result.push(format!(
            "{}-feff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            Ipv6Addr::from(a + 1)
        ));
    } else {
        result.push("2000::/3".into());
        result.push("64:ff9b::/96".into());
    }
    result.join(" ")
}
