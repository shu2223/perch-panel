//! The supervisor is the only process allowed to commit a trial. It outlives
//! the web server and snapshots the management state after the old child exits.
use super::*;
use std::path::Path;

pub(super) fn stage(dir: &Path, r: &Release) -> Result<()> {
    let installed = root()?.join(format!("release-{}", r.serial));
    if installed.exists() {
        ensure!(
            verified(r.serial)? == installed.join("perch-panel.exe")
                && fs::read(installed.join("manifest.json"))?
                    == fs::read(dir.join("manifest.json"))?,
            "同序号已存在其他版本"
        );
        fs::remove_file(dir.join("manifest.json"))?;
        fs::remove_file(dir.join("perch-panel.exe"))?;
        fs::remove_dir(dir)?;
    } else {
        fs::rename(dir, &installed)?;
    }
    ensure!(
        table()?.execute(
            "UPDATE versions SET trial=?1,ready=0,result='staged' WHERE trial=0 AND current<?1",
            [r.serial]
        )? == 1,
        "已有更新或版本已变化"
    );
    Ok(())
}

pub(in crate::fleet) fn stage_center(r: &Release, v: &str, file: &Path) -> Result<()> {
    ensure!(
        r.platform == platform() && r.serial > feed::number(feed::VERSION)?,
        "目标版本不适用"
    );
    let dir = root()?.join(format!("stage-{}", random()));
    fs::create_dir(&dir)?;
    let result = (|| {
        let binary = dir.join("perch-panel.exe");
        fs::copy(file, &binary)?;
        r.check_file(&binary)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        }
        fs::File::options()
            .write(true)
            .open(&binary)?
            .sync_all()
            .context("同步待安装程序失败")?;
        fs::write(dir.join("manifest.json"), r.stable_call(v)?.form.unwrap())?;
        stage(&dir, r)
    })();
    if result.is_err() {
        let _ = fs::remove_file(dir.join("manifest.json"));
        let _ = fs::remove_file(dir.join("perch-panel.exe"));
        let _ = fs::remove_dir(dir);
    }
    result
}
pub(in crate::fleet) fn previous() -> Option<i64> {
    let n = feed::get("previous").ok()??.parse::<i64>().ok()?;
    (n >= 0 && status()["current"].as_i64()? > n).then_some(n)
}
pub(in crate::fleet) fn rollback(n: i64) -> Result<()> {
    ensure!(previous() == Some(n), "可回退版本已改变");
    verified(n)?;
    feed::put("schedule", "")?;
    // Zero means no trial, -1 means the original supervised program.
    ensure!(
        table()?.execute(
            "UPDATE versions SET trial=?,ready=0,result='staged' WHERE trial=0",
            [if n == 0 { -1 } else { n }]
        )? == 1,
        "正在切换"
    );
    Ok(())
}

pub(super) fn prepare(current: i64, trial: i64) -> Result<()> {
    let home = root()?;
    let dir = home.join(format!("backup-{}-{}", now(), random()));
    fs::create_dir(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    for name in ["login", "settings"] {
        let path = home.join(name);
        if path.try_exists()? {
            ensure!(path.symlink_metadata()?.is_file(), "配置不是普通文件");
            fs::copy(path, dir.join(name))?;
        }
    }
    for name in ["fleet.sqlite", "upgrade.sqlite"] {
        let db = rusqlite::Connection::open(home.join(name))?;
        db.execute(
            "VACUUM INTO ?",
            [dir.join(name).to_str().context("备份路径无效")?],
        )?;
    }
    rusqlite::Connection::open(dir.join("upgrade.sqlite"))?
        .execute("UPDATE versions SET trial=0,ready=0,result='backup'", [])?;
    fs::write(
        dir.join("snapshot.json"),
        json!({"current":current,"trial":trial}).to_string(),
    )?;
    feed::record(&format!(
        "管理配置和身份已备份 · {}",
        dir.file_name().unwrap().to_string_lossy()
    ))?;
    Ok(())
}

pub(super) fn validate_version() -> Result<()> {
    if let Ok(serial) = env::var("PERCH_FLEET_TRIAL") {
        let n = serial.parse::<i64>()?;
        if n > 0 {
            let r = Release::parse(&fs::read_to_string(
                root()?.join(format!("release-{n}/manifest.json")),
            )?)?;
            if let Some(v) = r.version {
                ensure!(v == feed::VERSION, "运行版本与清单不匹配");
            }
        }
    }
    Ok(())
}

pub(in crate::fleet) async fn probe(port: u16) {
    if env::var_os("PERCH_FLEET_TRIAL").is_none() {
        return;
    }
    let test = async {
        for _ in 0..2 {
            sleep(Duration::from_millis(450)).await;
            let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
            let host = env::var("PERCH_ORIGIN")
                .ok()
                .and_then(|s| s.strip_prefix("https://").map(str::to_owned))
                .unwrap_or_else(|| format!("127.0.0.1:{port}"));
            conn.write_all(
                format!("GET /login HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await?;
            let mut html = String::new();
            conn.take(256 * 1024).read_to_string(&mut html).await?;
            ensure!(
                html.starts_with("HTTP/1.1 200 ")
                    && (html.contains("name=\"token\"") || html.contains("name=\"username\"")),
                "登录页未就绪"
            );
        }
        healthy()
    };
    if !matches!(timeout(Duration::from_secs(15), test).await, Ok(Ok(()))) {
        eprintln!("管理中心试运行检查未通过，等待监督进程恢复");
    }
}
