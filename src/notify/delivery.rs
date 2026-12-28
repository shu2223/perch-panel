//! Only an operator-provisioned destination, no user-controlled URLs or message content.
use std::{io::Read, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

pub(super) enum Channel {
    Local,
    Invalid,
    Demo,
    Webhook(String),
}
fn endpoint(url: &str) -> bool {
    if url.len() > 2048
        || !url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"\"\\#{}".contains(&b))
    {
        return false;
    }
    let Ok(uri) = url.parse::<axum::http::Uri>() else {
        return false;
    };
    let Some(auth) = uri.authority() else {
        return false;
    };
    if auth.as_str().contains('@') || auth.host().is_empty() {
        return false;
    }
    match uri.scheme_str() {
        Some("https") => true,
        Some("http") => {
            auth.host() == "127.0.0.1" && auth.port_u16().is_some_and(|port| port >= 1024)
        }
        _ => false,
    }
}

impl Channel {
    pub(super) fn new(demo: bool) -> Self {
        if demo {
            return Self::Demo;
        }
        let Some(path) = std::env::var_os("PERCH_NOTIFY_FILE") else {
            return Self::Local;
        };
        let read = || -> Option<String> {
            let file = std::path::PathBuf::from(path);
            if !file.is_absolute() || file.canonicalize().ok()? != file {
                return None;
            }
            for var in ["PERCH_FILES_ROOT", "PERCH_BACKUP_ROOT"] {
                if let Some(root) = std::env::var_os(var)
                    && file.starts_with(std::fs::canonicalize(root).ok()?)
                {
                    return None;
                }
            }
            if !std::fs::symlink_metadata(&file).ok()?.is_file() {
                return None;
            }
            let input = std::fs::File::open(file).ok()?;
            let meta = input.metadata().ok()?;
            if !meta.is_file() || meta.len() > 2050 {
                return None;
            }
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.uid() != rustix::process::geteuid().as_raw()
                    || meta.mode() & 0o077 != 0
                    || meta.nlink() != 1
                {
                    return None;
                }
            }
            let mut target = String::new();
            input.take(2051).read_to_string(&mut target).ok()?;
            let target = target.trim();
            (cfg!(target_os = "linux") && endpoint(target)).then(|| target.into())
        };
        read().map_or(Self::Invalid, Self::Webhook)
    }
    pub(super) async fn send(&self, body: String, id: u64) -> bool {
        let Self::Webhook(url) = self else {
            return matches!(self, Self::Demo);
        };
        // Send the secret destination on stdin, never via arguments or inherited environment.
        let proto = if url.starts_with("http://") {
            "=http"
        } else {
            "=https"
        };
        let mut cmd = Command::new("/usr/bin/curl");
        cmd.env_clear()
            .current_dir("/")
            .kill_on_drop(true)
            .args([
                "-q",
                "--silent",
                "--globoff",
                "--noproxy",
                "*",
                "--proto",
                proto,
                "--connect-timeout",
                "3",
                "--max-time",
                "6",
                "--header",
                "Content-Type: application/json",
                "--header",
                &format!("X-Perch-Event-Id: {id:016x}"),
                "--output",
                "/dev/null",
                "--write-out",
                "%{http_code}",
                "--data-binary",
                &body,
                "--config",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let request = async {
            let mut child = cmd.spawn().ok()?;
            let mut input = child.stdin.take()?;
            input
                .write_all(format!("url = \"{url}\"\n").as_bytes())
                .await
                .ok()?;
            drop(input);
            let out = child.wait_with_output().await.ok()?;
            let status = std::str::from_utf8(&out.stdout).ok()?.parse::<u16>().ok()?;
            Some(out.status.success() && (200..300).contains(&status))
        };
        matches!(
            timeout(Duration::from_secs(8), request).await,
            Ok(Some(true))
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn destination_is_fixed_and_unambiguous() {
        for v in [
            "https://hooks.example.org/path?k=1",
            "http://127.0.0.1:8123/receive",
        ] {
            assert!(endpoint(v))
        }
        for v in [
            "http://example.org/",
            "http://localhost:8000/",
            "http://127.0.0.1:80/",
            "/a",
            "ftp://example.org/",
            "https://u@ex.net/",
            "https://ex.net/\nnext",
            "https://ex.net/\"test",
            "https://ex.net/\\next",
            "http://127.0.0.1:3000@host/",
        ] {
            assert!(!endpoint(v), "{v}")
        }
    }
}
