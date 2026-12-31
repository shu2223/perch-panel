//! Local listener inventory. No connections to any of the listed ports.
mod linux;
mod views;

use super::*;
use crate::{engine::Engine, model::Service};
use axum::{
    extract::{Query, State},
    routing::get,
};
use serde::Deserialize;
use std::{collections::BTreeMap, net::SocketAddr};
use tokio::time::timeout;

pub(super) fn routes() -> Router<App> {
    Router::new().route("/system/network", get(index))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Endpoint {
    addr: SocketAddr,
    protocol: &'static str,
}
impl Endpoint {
    fn scope(self) -> &'static str {
        let ip = self.addr.ip().to_canonical();
        if ip.is_loopback() {
            "local"
        } else if ip.is_unspecified() {
            "any"
        } else {
            "specific"
        }
    }
    fn label(self) -> &'static str {
        match self.scope() {
            "local" => "仅本机",
            "any" => "全部地址",
            _ => "指定地址",
        }
    }
    // The Docker adapter and preview use the same canonical display format.
    fn binding(text: &str) -> Option<(Self, u16)> {
        let (public, private) = text.split_once(" → ")?;
        let (port, transport) = private.split_once('/')?;
        let protocol = match transport {
            "tcp" => "tcp",
            "udp" => "udp",
            _ => return None,
        };
        Some((
            Self {
                addr: public.parse().ok()?,
                protocol,
            },
            port.parse().ok()?,
        ))
    }
}
#[derive(Default)]
struct Port {
    listens: bool,
    owners: BTreeMap<u32, String>,
    containers: Vec<(String, String, u16)>,
}
#[derive(Default)]
struct Inventory {
    ports: BTreeMap<Endpoint, Port>,
    tables: usize,
    limited: bool,
    docker: bool,
}
impl Inventory {
    fn demo() -> Self {
        let mut v = Self {
            tables: 4,
            ..Default::default()
        };
        for (addr, protocol, pid, name) in [
            ("0.0.0.0:22", "tcp", 781, "sshd"),
            ("[::]:22", "tcp", 781, "sshd"),
            ("127.0.0.53:53", "udp", 0, ""),
            ("127.0.0.1:8787", "tcp", 0, ""),
            ("10.0.0.5:443", "tcp", 1892, "apache2"),
            ("[::1]:3306", "tcp", 1340, "mariadbd"),
        ] {
            let port = v
                .ports
                .entry(Endpoint {
                    addr: addr.parse().unwrap(),
                    protocol,
                })
                .or_default();
            port.listens = true;
            if pid != 0 {
                port.owners.insert(pid, name.into());
            }
        }
        v
    }
    fn include_docker(&mut self, services: &[Service]) {
        self.docker = true;
        for service in services.iter().filter(|s| s.state == "running") {
            for binding in &service.ports {
                if let Some((key, internal)) = Endpoint::binding(binding) {
                    if self.ports.len() >= 40_000 {
                        self.limited = true;
                        return;
                    }
                    let port = self.ports.entry(key).or_default();
                    if port.containers.len() < 8 {
                        port.containers
                            .push((service.id.clone(), service.name.clone(), internal));
                    } else {
                        self.limited = true;
                    }
                }
            }
        }
    }
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Filter {
    q: String,
    scope: String,
    protocol: String,
    page: Option<usize>,
}
impl Filter {
    fn valid(&self) -> bool {
        matches!(self.scope.as_str(), "" | "local" | "any" | "specific")
            && matches!(self.protocol.as_str(), "" | "tcp" | "udp")
            && self.q.chars().count() <= 64
    }
    fn matches(&self, key: Endpoint, port: &Port) -> bool {
        if (!self.scope.is_empty() && self.scope != key.scope())
            || (!self.protocol.is_empty() && self.protocol != key.protocol)
        {
            return false;
        }
        let q = self.q.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        if let Ok(n) = q.parse::<u16>() {
            return key.addr.port() == n;
        }
        key.addr.to_string().contains(&q)
            || port.owners.values().any(|v| v.to_lowercase().contains(&q))
            || port
                .containers
                .iter()
                .any(|(_, name, _)| name.to_lowercase().contains(&q))
    }
}
async fn index(State(app): State<App>, Query(filter): Query<Filter>) -> Response {
    if !filter.valid() {
        return error(
            &app,
            "network",
            "筛选条件无效，关键词最多 64 个字符。",
            StatusCode::BAD_REQUEST,
        );
    }
    let Some(inventory) = inventory(&app).await else {
        return error(
            &app,
            "network",
            "主机正在读取端口，请稍后刷新。",
            StatusCode::SERVICE_UNAVAILABLE,
        );
    };
    let body = views::page_content(&app, &inventory, &filter);
    view(&app, "network", "网络与端口", body)
}

pub(crate) async fn occupied_ports(app: &App) -> std::collections::BTreeSet<u16> {
    let mut ports = std::collections::BTreeSet::from([app.port]);
    if let Some(list) = inventory(app).await {
        ports.extend(list.ports.keys().map(|key| key.addr.port()));
    }
    ports
}

async fn inventory(app: &App) -> Option<Inventory> {
    Some(if let Some(demo) = &app.node.simulation {
        let mut inventory = Inventory::demo();
        inventory.include_docker(&demo.lock().unwrap().snapshot().services);
        inventory
    } else {
        let permit = app.node.ops.net_scan.clone().try_acquire_owned().ok()?;
        let job = tokio::task::spawn_blocking(move || {
            let _hold = permit;
            linux::collect()
        });
        let docker = timeout(Duration::from_secs(3), async {
            Engine::connect().await?.running().await
        });
        let (list, result) = tokio::join!(job, docker);
        let mut list = list.unwrap_or_default();
        if let Ok(Ok(services)) = result {
            list.include_docker(&services);
        }
        list
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn docker_and_kernel_share_only_exact_endpoints() {
        let mut list = Inventory::demo();
        let svc = Service {
            id: "a".repeat(64),
            name: "site".into(),
            state: "running".into(),
            ports: vec![
                "127.0.0.1:8787 → 80/tcp".into(),
                "[::]:8787 → 53/udp".into(),
            ],
            ..Default::default()
        };
        list.include_docker(&[svc]);
        let filter = Filter {
            scope: "local".into(),
            q: "site".into(),
            ..Default::default()
        };
        let matches = list
            .ports
            .iter()
            .filter(|(key, port)| filter.matches(**key, port))
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1);
        assert!(matches[0].1.listens);
        let key = Endpoint::binding("[::]:8787 → 53/udp").unwrap().0;
        assert_eq!(key.scope(), "any");
        assert!(!list.ports[&key].listens);
        assert!(Endpoint::binding("bad → 53/tcp").is_none());
    }
}
