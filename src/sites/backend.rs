use super::*;
use std::{
    fs,
    io::{Read, Write},
    path::{Path as FilePath, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

const DIRECTORY: &str =
    "网站管理需要 Linux 普通用户与私有的 ~/.perch-sites 目录。请检查目录路径、权限和所有者。";
const FILE: &str = "无法写入网站配置，请检查空间与目录权限。";
const FOREIGN: &str =
    "检测到网站配置与已知版本不一致，已停止自动写入。请保留配置并检查 Caddyfile 和站点设置。";
const COMMAND: &str = "未能执行 Caddy。请检查 /usr/bin/caddy 和网站服务配置。";
const TIMEOUT: &str = "Caddy 命令超时，请检查独立网站服务和日志。";
const PREFIX: &str = "# Perch sites v1\n# ";
#[derive(Clone)]
pub(super) struct Backend {
    pub(super) dir: PathBuf,
}
pub(super) struct Report {
    pub upstream: Option<u16>,
    pub https: Option<u16>,
    pub expires: Option<String>,
    pub addresses: Vec<String>,
}

impl Backend {
    pub(super) fn open(policy: &Policy) -> Result<(Self, History)> {
        let dir = private_dir()?;
        let backend = Backend { dir };
        let current = match backend.read("Caddyfile")? {
            Some(contents) => backend.parse(policy, &contents)?,
            None => {
                let doc = Document::new(policy.mode);
                let path = backend.dir.join("Caddyfile");
                create(&path, &backend.render(&doc)?)?;
                doc
            }
        };
        let previous = backend
            .read("Caddyfile.previous")?
            .and_then(|s| backend.parse(policy, &s).ok())
            .filter(|p| p.sites != current.sites);
        Ok((backend, History { current, previous }))
    }
    fn address(&self) -> Result<String> {
        let text = format!("{}/admin.sock", self.dir.to_str().ok_or(DIRECTORY)?);
        if !text.starts_with('/')
            || text.len() > 100
            || !text
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c))
        {
            return Err(DIRECTORY);
        }
        Ok(format!("unix/{text}"))
    }
    fn read(&self, name: &str) -> Result<Option<String>> {
        let path = self.dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() <= 256 * 1024 => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            _ => return Err(FOREIGN),
        }
        let mut text = String::new();
        fs::File::open(path)
            .map_err(|_| FOREIGN)?
            .take(256 * 1024 + 1)
            .read_to_string(&mut text)
            .map_err(|_| FOREIGN)?;
        Ok(Some(text))
    }
    fn parse(&self, policy: &Policy, contents: &str) -> Result<Document> {
        let line = contents
            .strip_prefix(PREFIX)
            .and_then(|s| s.lines().next())
            .ok_or(FOREIGN)?;
        let doc: Document = serde_json::from_str(line).map_err(|_| FOREIGN)?;
        policy.check(&doc)?;
        if self.render(&doc)? != contents {
            return Err(FOREIGN);
        }
        Ok(doc)
    }
    fn render(&self, doc: &Document) -> Result<String> {
        let json = serde_json::to_string(doc).map_err(|_| FILE)?;
        let http = doc.mode.plain();
        let https = doc.mode.tls();
        let socket = self.address()?;
        let mut out = format!(
            "{PREFIX}{json}\n{{\n\tadmin {socket}\n\tauto_https disable_redirects\n\tskip_install_trust\n\thttp_port {http}\n\thttps_port {https}\n}}\n"
        );
        let bind = if doc.mode == Mode::Local {
            "\tbind 127.0.0.1\n"
        } else {
            ""
        };
        let tls = if doc.mode == Mode::Local {
            "\ttls internal\n"
        } else {
            ""
        };
        for (domain, site) in doc.sites.iter().filter(|(_, v)| v.enabled) {
            let url = doc.mode.url(domain);
            let base = url.trim_end_matches('/');
            let guard = if site.allow.is_empty() {
                String::new()
            } else {
                format!(
                    "\t@denied not remote_ip {}\n\trespond @denied 403\n",
                    site.allow.join(" ")
                )
            };
            out.push_str(&format!("\nhttp://{domain}:{http} {{\n{bind}\tredir {base}{{uri}} 308\n}}\n\n{base} {{\n{bind}{tls}{guard}\treverse_proxy 127.0.0.1:{}\n}}\n",site.port));
        }
        if out.len() > 256 * 1024 {
            return Err("网站配置超过容量上限。");
        }
        Ok(out)
    }
    pub(super) fn command(&self, exe: &str) -> Command {
        let mut cmd = Command::new(exe);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.dir)
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("LANG", "C")
            .current_dir(&self.dir)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }
    async fn caddy(&self, step: &str, path: &FilePath) -> Result<()> {
        let mut cmd = self.command("/usr/bin/caddy");
        cmd.arg(step)
            .arg("--config")
            .arg(path)
            .args(["--adapter", "caddyfile"]);
        if step == "reload" {
            cmd.arg("--address").arg(self.address()?);
        }
        let output = timeout(Duration::from_secs(20), cmd.stderr(Stdio::piped()).output())
            .await
            .map_err(|_| TIMEOUT)?
            .map_err(|_| COMMAND)?;
        if output.status.success() {
            Ok(())
        } else if String::from_utf8_lossy(&output.stderr).contains("invalid Host header") {
            Err(
                "当前 Caddy 版本无法通过私有套接字加载配置。请安装 Ubuntu 更新源中的修订版，再重启独立的网站服务。",
            )
        } else if step == "validate" {
            Err("Caddy 拒绝了新配置，已保留原网站配置。")
        } else {
            Err("Caddy 未接受更新，请确认独立的 perch-web 服务正在运行，管理套接字可访问。")
        }
    }
    pub(super) async fn publish(&self, old: &Document, next: &Document) -> Result<()> {
        let active = self.dir.join("Caddyfile");
        let prior = self.dir.join("Caddyfile.previous");
        let old_text = self.render(old)?;
        if self.read("Caddyfile")?.as_deref() != Some(&old_text) {
            return Err(FOREIGN);
        }
        let text = self.render(next)?;
        let new = Temp::new(&self.dir, text).await?;
        self.caddy("validate", &new.0).await?;
        let copy = Temp::new(&self.dir, old_text.clone()).await?;
        if self.read("Caddyfile")?.as_deref() != Some(&old_text) {
            return Err(FOREIGN);
        }
        // Keep the last known configuration on disk until the running server acknowledges the replacement.
        if let Err(msg) = self.caddy("reload", &new.0).await {
            if msg == TIMEOUT && self.caddy("reload", &copy.0).await.is_err() {
                return Err(
                    "重新加载超时，无法确认运行中的配置。请检查网站并重启独立的 perch-web 服务。",
                );
            }
            return Err(msg);
        }
        let saved = self.read("Caddyfile").ok().flatten().as_deref() == Some(&old_text)
            && fs::rename(&copy.0, &prior).is_ok();
        if !saved || fs::rename(&new.0, &active).is_err() {
            // Restore only the known-good generated document, never a manually replaced live file.
            let restore = if saved { &prior } else { &copy.0 };
            return if self.caddy("reload", restore).await.is_ok() {
                Err("保存网站配置失败，已恢复原运行配置，请核对磁盘文件。")
            } else {
                Err("保存网站配置失败且无法复原，请核对磁盘文件与正在运行的站点。")
            };
        }
        Ok(())
    }
    pub(super) async fn probe(&self, mode: Mode, domain: &str, port: u16) -> Report {
        let addresses = async {
            if mode == Mode::Local {
                return vec!["127.0.0.1".to_string()];
            }
            let lookup = timeout(
                Duration::from_secs(4),
                tokio::net::lookup_host((domain, 443)),
            )
            .await;
            if let Ok(Ok(iter)) = lookup {
                iter.take(8)
                    .map(|s| s.ip().to_string())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            }
        };
        let tls = async {
            // Exercise SNI, the certificate chain and the host route locally, never an arbitrary URL.
            let mut cmd = self.command("/usr/bin/curl");
            cmd.args([
                "-q",
                "--silent",
                "--noproxy",
                "*",
                "--proto",
                "=https",
                "--max-time",
                "6",
                "--output",
                "/dev/null",
                "--write-out",
                "%{http_code} %{ssl_verify_result}\n%{certs}",
                "--resolve",
            ])
            .arg(format!("{domain}:{}:127.0.0.1", mode.tls()));
            if mode == Mode::Local {
                cmd.arg("--cacert")
                    .arg(self.dir.join("data/caddy/pki/authorities/local/root.crt"));
            }
            cmd.arg(mode.url(domain)).stdout(Stdio::piped());
            let out = timeout(Duration::from_secs(8), cmd.output())
                .await
                .ok()?
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines();
            let code = lines
                .next()?
                .strip_suffix(" 0")?
                .parse::<u16>()
                .ok()
                .filter(|n| (100..600).contains(n))?;
            let expiry = lines
                .find_map(|s| s.strip_prefix("Expire date:"))
                .map(|s| s.trim().chars().take(64).collect::<String>());
            Some((code, expiry))
        };
        let (upstream, result, addresses) =
            tokio::join!(crate::ops::http_status(port), tls, addresses);
        let (https, expires) = result.map_or((None, None), |(n, t)| (Some(n), t));
        Report {
            addresses,
            upstream,
            https,
            expires,
        }
    }
}

struct Temp(PathBuf);
impl Temp {
    async fn new(dir: &FilePath, contents: String) -> Result<Self> {
        let path = dir.join(format!(".candidate-{:016x}", rand::random::<u64>()));
        tokio::task::spawn_blocking(move || {
            create(&path, &contents)?;
            Ok(Self(path))
        })
        .await
        .map_err(|_| FILE)?
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn create(path: &FilePath, contents: &str) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(path).map_err(|_| FILE)?;
    if f.write_all(contents.as_bytes())
        .and_then(|_| f.sync_all())
        .is_err()
    {
        let _ = fs::remove_file(path);
        return Err(FILE);
    }
    Ok(())
}
#[cfg(target_os = "linux")]
fn private_dir() -> Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let uid = rustix::process::geteuid();
    let home = PathBuf::from(std::env::var_os("HOME").ok_or(DIRECTORY)?);
    if uid.is_root() || !home.is_absolute() || home == FilePath::new("/") {
        return Err(DIRECTORY);
    }
    let meta = fs::symlink_metadata(&home).map_err(|_| DIRECTORY)?;
    if !meta.is_dir() || meta.uid() != uid.as_raw() || meta.mode() & 0o022 != 0 {
        return Err(DIRECTORY);
    }
    let root = home.join(".perch-sites");
    if !root.exists() {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(|_| DIRECTORY)?
    }
    let meta = fs::symlink_metadata(&root).map_err(|_| DIRECTORY)?;
    if !meta.is_dir() || meta.uid() != uid.as_raw() || meta.mode() & 0o077 != 0 {
        return Err(DIRECTORY);
    }
    if root.canonicalize().map_err(|_| DIRECTORY)? != root {
        return Err(DIRECTORY);
    }
    Ok(root)
}
#[cfg(not(target_os = "linux"))]
fn private_dir() -> Result<PathBuf> {
    Err(DIRECTORY)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_is_canonical_and_only_enabled_names_reach_the_proxy() {
        let backend = Backend {
            dir: "/home/panel/.perch-sites".into(),
        };
        let policy = Policy::new(Mode::Local, "8081,8082", 8787, None).unwrap();
        let mut doc = Document::new(Mode::Local);
        doc.sites.insert(
            "blog.localhost".into(),
            Site {
                allow: vec![],
                port: 8081,
                enabled: true,
            },
        );
        doc.sites.insert(
            "other.localhost".into(),
            Site {
                allow: vec![],
                port: 8082,
                enabled: false,
            },
        );
        let rendered = backend.render(&doc).unwrap();
        assert!(rendered.contains("admin unix//home/panel/.perch-sites/admin.sock"));
        assert!(rendered.contains("reverse_proxy 127.0.0.1:8081"));
        assert!(rendered.contains("bind 127.0.0.1") && rendered.contains("tls internal"));
        assert!(!rendered.contains("127.0.0.1:8082"));
        assert!(!rendered.contains("allow") && !rendered.contains("@denied"));
        assert_eq!(backend.parse(&policy, &rendered), Ok(doc.clone()));
        doc.sites.get_mut("blog.localhost").unwrap().allow = vec!["192.0.2.0/24".into()];
        let restricted = backend.render(&doc).unwrap();
        assert!(restricted.contains("@denied not remote_ip 192.0.2.0/24"));
        assert!(restricted.contains("respond @denied 403"));
        assert_eq!(backend.parse(&policy, &restricted), Ok(doc.clone()));
        doc.sites.get_mut("blog.localhost").unwrap().allow = vec!["\nrespond 200".into()];
        assert!(policy.check(&doc).is_err());
        assert!(
            backend
                .parse(&policy, &(rendered + "\nexternal change\n"))
                .is_err()
        );
    }
    #[test]
    fn public_proxy_does_not_use_test_certificates_or_route_the_admin_domain() {
        let policy = Policy::new(
            Mode::Public,
            "8081",
            8787,
            Some("https://Panel.example.org:443"),
        )
        .unwrap();
        for invalid in [
            "panel.example.org",
            "::1",
            "127.0.0.1",
            "*.example.org",
            "one..test.org",
            "app.localhost",
            "bad\\x.org",
            "site:8443",
            "a.org\n{",
            "-a.org",
            "a-.org",
            "a.org/admin",
        ] {
            assert!(policy.validate(invalid, 8081).is_err(), "{invalid}");
        }
        assert!(policy.validate("site.example.net", 9999).is_err());
        assert!(Policy::new(Mode::Public, "8787", 8787, None).is_err());
        let b = Backend {
            dir: "/home/panel/.perch-sites".into(),
        };
        let mut doc = Document::new(Mode::Public);
        doc.sites.insert(
            "app.example.org".into(),
            Site {
                allow: vec![],
                port: 8081,
                enabled: true,
            },
        );
        policy.check(&doc).unwrap();
        let text = b.render(&doc).unwrap();
        assert!(text.contains("redir https://app.example.org{uri} 308"));
        assert!(!text.contains("tls internal") && !text.contains("bind 127"));
    }
}
