use super::*;
use sha2::{Digest, Sha256};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

pub(super) async fn show(Extension(f): Extension<Fleet>) -> Response {
    let db = f.0.lock().unwrap();
    page(1, form(&db.state.leader.address, Some(&db.state.cert)))
}

pub(super) async fn submit(
    WebState(app): WebState<App>,
    Extension(f): Extension<Fleet>,
    axum::Form(input): axum::Form<Params>,
) -> axum::Json<Value> {
    axum::Json(
        handle(app, f, input)
            .await
            .unwrap_or_else(|e| json!({"error":e.to_string()})),
    )
}

fn issue(f: &Fleet, name: String, level: Level) -> Result<(String, String)> {
    ensure!(api::valid(&name), "请填写主机名称（最多 128 字节）");
    let mut db = f.0.lock().unwrap();
    let job = random();
    let code = random();
    let payload = B64.encode(serde_json::to_vec(&json!({
        "address":db.state.leader.address,
        "pin":format!("{:x}",Sha256::digest(B64.decode(&db.state.cert)?)),
        "code":code
    }))?);
    let event = json!({"op":"install","stage":"install","name":name,"level":level,"source":"web"});
    db.change_logged(Some(event), |s| {
        ensure!(s.primary(), "管理权已移交");
        s.permits.retain(|_, p| p.until >= now());
        ensure!(s.permits.len() < 64, "待使用的邀请过多，请稍后再试");
        s.permits.insert(
            digest(&code),
            Permit {
                name,
                level,
                until: now() + 600,
                installation: Some(job.clone()),
                claimed: false,
            },
        );
        Ok(())
    })?;
    Ok((job, payload))
}

fn status(db: &Store, job: &str) -> Value {
    if let Some((_, message)) = db.installs.get(job) {
        if let Some(error) = message {
            return json!({"state":"failed","message":error,"paired":db.state.directory.members.values().any(|m|m.installation.as_deref()==Some(job))});
        }
        let connecting = db
            .state
            .permits
            .values()
            .any(|p| p.installation.as_deref() == Some(job) && !p.claimed);
        return json!({"state":if !connecting {"installing"} else if tunnel::exists(job) {"tunneling"} else {"connecting"}});
    }
    if let Some((id, m)) = db
        .state
        .directory
        .members
        .iter()
        .find(|(_, m)| m.installation.as_deref() == Some(job))
    {
        if db.active(id)
            && db.online[id].info["ready"] == true
            && db.online[id].info["mem_total"].as_u64().unwrap_or(0) > 0
        {
            return json!({"state":"ready","name":m.name,"hostname":db.online[id].info["hostname"]});
        }
        return json!({"state":"sampling","online":db.active(id)});
    }
    if let Some(p) = db
        .state
        .permits
        .values()
        .find(|p| p.installation.as_deref() == Some(job) && p.until >= now())
    {
        return json!({"state":if p.claimed{"installing"}else{"waiting"},"seconds":p.until.saturating_sub(now())});
    }
    json!({"state":"expired"})
}

fn launcher() -> String {
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;
    let mut z = ZlibEncoder::new(Vec::new(), Compression::best());
    z.write_all(include_bytes!("../../../deploy/enroll.py"))
        .unwrap();
    format!(
        "/usr/bin/python3 -I -c 'import base64,zlib;exec(zlib.decompress(base64.b64decode(\"{}\")))'",
        B64.encode(z.finish().unwrap())
    )
}

async fn handle(app: App, f: Fleet, input: Params) -> Result<Value> {
    let field = |k: &str| input.get(k).map_or("", String::as_str);
    let op = field("op");
    ensure!(
        !app.node.ops.access.read_only(),
        "管理中心处于只读模式，无法添加主机"
    );
    if op == "status" || op == "cancel" {
        let mut db = f.0.lock().unwrap();
        let job = field("job");
        if op == "cancel" {
            db.change(|s| {
                s.permits
                    .retain(|_, p| p.installation.as_deref() != Some(job));
                Ok(())
            })?;
        }
        return Ok(status(&db, job));
    }
    let level = || serde_json::from_value::<Level>(json!(field("level"))).context("请核对权限档位");
    if op == "command" {
        let (job, payload) = issue(&f, field("name").trim().to_owned(), level()?)?;
        let command = format!(
            " (set --; if [ \"$(id -u)\" != 0 ]; then set -- sudo --; fi; \"$@\" {}) <<<'{}'",
            launcher(),
            payload
        );
        return Ok(json!({"command":command,"job":job}));
    }
    ensure!(matches!(op, "scan" | "install"), "未知操作");
    let ip = field("host")
        .parse::<std::net::IpAddr>()
        .context("请填写新服务器的 IP 地址")?;
    ensure!(
        !ip.is_unspecified() && !ip.is_multicast() && !ip.is_loopback(),
        "请填写另一台服务器的 IP 地址"
    );
    let port = field("port")
        .parse::<std::num::NonZeroU16>()
        .context("SSH 端口应为 1–65535")?;
    ensure!(cfg!(target_os = "linux"), "全自动安装需要 Linux 管理中心");
    let mut data = json!({"host":ip.to_string(),"port":port.to_string(),"op":op});
    if op == "scan" {
        let keys: Value =
            serde_json::from_str(&ssh(&data).await?).context("无法读取 SSH 主机密钥列表")?;
        return Ok(json!({"keys":keys}));
    }
    let user = field("user");
    ensure!(
        !user.is_empty()
            && user.len() <= 64
            && !user.starts_with('-')
            && user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
        "请检查 SSH 用户名"
    );
    let secret = field("secret");
    ensure!(
        matches!(field("auth"), "key" | "password")
            && !secret.is_empty()
            && !secret.contains('\0')
            && (field("auth") == "key" || !secret.contains(['\r', '\n'])),
        "请检查登录密码或私钥"
    );
    ensure!(
        field("fingerprint")
            .strip_prefix("SHA256:")
            .is_some_and(|fp| base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(fp)
                .is_ok_and(|b| b.len() == 32)),
        "请先核对 SSH 指纹"
    );
    let name = field("name").trim();
    let barrier =
        f.1.clone()
            .try_acquire_owned()
            .context("管理中心忙，请稍后重试")?;
    let (job, payload) = issue(
        &f,
        if name.is_empty() {
            ip.to_string()
        } else {
            name.into()
        },
        level()?,
    )?;
    data["job"] = json!(job);
    data["tunnel"] = json!(update::root()?.join("tunnels"));
    data["provision"] = json!(include_str!("../../../deploy/enroll-tunnel.py").replace(
        "\"__HOLD__\"",
        &serde_json::to_string(include_str!("../../../deploy/tunnel-hold.py"))?
    ));
    data["payload"] = json!(payload);
    data["launcher"] = json!(launcher());
    for k in ["user", "auth", "secret", "fingerprint"] {
        data[k] = json!(field(k));
    }
    {
        let mut db = f.0.lock().unwrap();
        db.installs
            .retain(|_, (t, _)| t.elapsed() < Duration::from_secs(900));
        db.installs.insert(job.clone(), (Instant::now(), None));
    }
    let id = job.clone();
    tokio::spawn(async move {
        let _barrier = barrier;
        let result = match app.node.control.activity() {
            Some(_guard) => ssh(&data).await,
            None => Err(anyhow::anyhow!("中心正在切换版本，请稍后重试")),
        };
        drop(data);
        let mut db = f.0.lock().unwrap();
        match result {
            Ok(_) => {
                db.installs.remove(&id);
            }
            Err(e) => {
                let revoked = db.change(|s| {
                    s.permits
                        .retain(|_, p| p.installation.as_ref() != Some(&id));
                    Ok(())
                });
                let mut msg = e.to_string();
                if revoked.is_err() {
                    msg.push_str("。未能确认授权作废，请检查中心存储");
                }
                db.installs.insert(id.clone(), (Instant::now(), Some(msg)));
            }
        }
        let _ =
            db.audit(json!({"op":"ssh_install_finished","exit_ok":!db.installs.contains_key(&id)}));
    });
    Ok(json!({"job":job}))
}

async fn ssh(data: &Value) -> Result<String> {
    static LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let _permit = LIMIT
        .try_acquire()
        .context("正在连接其他服务器，请稍后再试")?;
    let mut child = tokio::process::Command::new("/usr/bin/python3")
        .args(["-I", "-c", include_str!("../../../deploy/enroll-ssh.py")])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("中心需要 Python 3 和 OpenSSH 客户端")?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(data)?)
        .await
        .context("连接助手启动失败")?;
    let out = timeout(Duration::from_secs(400), child.wait_with_output())
        .await
        .context("安装超时，请先检查远端服务")??;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8(out.stdout)?.trim().to_string()),
        Some(10) => bail!(
            "未获取 SSH 主机指纹。请检查 IP、端口、防火墙、sshd 和可用的 Ed25519、ECDSA 或 RSA 主机密钥"
        ),
        Some(11) => bail!("SSH 主机指纹变化，未登录。请通过服务商控制台重新核对"),
        Some(15) => bail!("读取 SSH 主机指纹超时，未登录。请检查中心到新服务器的网络和 SSH 端口"),
        Some(16) => bail!(
            "未发现可用的安全主机密钥。请检查 Ed25519、ECDSA 或至少 2048 位且支持 SHA-2 的 RSA 密钥"
        ),
        Some(17) => bail!(
            "无法协商安全的 SSH 算法。请检查所选主机密钥和服务端配置，RSA 必须支持 SHA-2 签名"
        ),
        Some(18) => bail!("SSH 认证失败。请核对用户名、密码或无口令私钥，并检查该账号的登录策略"),
        Some(19) => bail!(
            "SSH 已登录，但 sudo 未能执行安装。请核对该账号的免密 sudo 权限，或改用一条命令安装"
        ),
        Some(255) => bail!("SSH 连接失败或中断。请检查端口、sshd 日志和远端服务状态"),
        Some(13) => bail!("连接超时，请先检查目标机的 perch-agent 服务，避免重复安装"),
        Some(14) => bail!("中心需要 Linux、Python 3 和 openssh-client"),
        Some(31) => {
            bail!("无法创建受限隧道账号，请检查系统权限及 /var/lib/perch-tunnel，未覆盖原有配置")
        }
        Some(32) => bail!(
            "SSH 未允许安全的回环转发，请核对 AllowStreamLocalForwarding 和 DisableForwarding。未更改 SSH 策略"
        ),
        Some(33) => bail!("目标已存在专用隧道密钥，请先检查原中心和 Agent 状态。未覆盖现有密钥"),
        Some(34) => {
            bail!("直连失败，私密隧道未接通。请检查 SSH 公钥登录、转发限制和中心服务，再重试")
        }
        Some(35) => bail!(
            "隧道建立中断，无法核实目标机的公钥清理结果。请先检查 perch-agent 和 /var/lib/perch-tunnel/.ssh/authorized_keys 再重试"
        ),
        Some(26) => bail!(
            "新服务器无法连接中心或建立 TLS，未发送配对授权。请从新服务器检查中心地址、端口和私密隧道"
        ),
        Some(27) => bail!("中心证书不匹配，未发送配对授权。请核实中心身份和隧道转发目标"),
        Some(28) => {
            bail!("未收到有效的配对响应。请检查中心连接及一次性授权是否已过期、被使用或作废")
        }
        Some(127) => bail!("无法启动安装程序。请检查新服务器的 /usr/bin/python3 和 sudo"),
        Some(22) => bail!("目标需要 Ubuntu、systemd 和 x86_64 或 ARM64 架构"),
        Some(23) => bail!("检测到已有 Perch 服务或数据，未覆盖。请检查原服务和迁移说明"),
        Some(24) => bail!(
            "安装包传输或校验失败。请检查中心连接、隧道和新服务器磁盘空间。跨架构安装还需检查 GitHub 和对应版本的发行包"
        ),
        Some(25) => bail!(
            "服务安装或自检失败。请检查 systemctl status perch-agent 及 /var/lib/perch-agent 中保留的目录"
        ),
        _ => bail!("请检查目标机 Python 3、root 或免密 sudo 权限及已有服务"),
    }
}
pub(crate) fn form(address: &str, certificate: Option<&str>) -> Html {
    let demo = certificate.is_none();
    let local = address.rsplit_once(':').is_some_and(|(host, _)| {
        host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback())
    });
    html! {
        div.row.title{h1{"添加主机"}a.control href="/fleet/servers"{"返回服务器"}}
        @if demo{div.warn{"演示预览 · 不要输入真实凭据。不会连接服务器或生成命令。"}}
        p{"新主机需运行 Ubuntu、Python 3 和 systemd，无需 Docker。中心接入地址 " code{(address)}}
        p id="automatic-route"{"优先直连。无法连接时，中心会在目标机创建受限账号 perch-tunnel，用独立密钥维护 SSH 私密隧道。仅监听目标机本地端口，随中心启动和重连。撤销接入时清理中心密钥。"}
        @if local{
            p.muted{"此地址指向新服务器自己。全自动安装会检查并按需建隧道。选择一条命令安装时，需要自行保持隧道连接。"}
            details{summary{"一条命令安装 · 建立和验证私密隧道"}p{"在新服务器另一个终端运行，替换中心的 SSH 用户名和 IP，通过可信控制台核对中心 SSH 指纹。保持窗口打开，无需开放公网接入端口。"}
                pre{("ssh -NT -o ExitOnForwardFailure=yes -L ".to_owned()+address+":"+address+" 用户名@中心IP")}
                @if let Some(cert) = certificate.and_then(|value| B64.decode(value).ok()) {
                    p{"在新服务器另一个终端检查隧道。输出首列应与下方中心 TLS 证书的 SHA256 一致。没有输出或不一致时请停止，检查转发目标。"}
                    pre{(format!("openssl s_client -connect {address} </dev/null 2>/dev/null | openssl x509 -outform DER | sha256sum"))}
                    code{(format!("{:x}",Sha256::digest(cert)))}
                }
            }
        }
        p.muted{"安装程序会从新服务器连接中心并核验中心证书。连接或核验失败会在安装 Agent 前停止。"}
        section.panel.live-panel.add-host{
            div.buttons{
                button.primary type="button" id="auto" aria-pressed="true"{"全自动安装"}
                button.control type="button" id="manual" aria-pressed="false"{"一条命令安装"}
            }
            form.stack id="enroll" autocomplete="off" method="post" action="/fleet/add" data-demo=(demo){
                label{"主机名称" input name="name" maxlength="128" placeholder="选填，默认使用 IP 地址";}
                div id="ssh"{
                    p{"使用 root 或免密 sudo 账号。填写地址和端口后自动读取 SSH 指纹。登录凭据仅用于本次安装，不会保存。"}
                    div.stack{
                        label{"新服务器 IP" input name="host" required placeholder="例如 10.0.0.8";}
                        label{"SSH 端口" input name="port" type="number" min="1" max="65535" required value="22";}
                        label{"用户名" input name="user" required value="root" maxlength="64";}
                        label{"登录方式" select name="auth"{option value="password"{"密码"}option value="key"{"SSH 私钥（无口令）"}}}
                        label id="pwd"{"登录密码" input type="password" autocomplete="new-password" required disabled[demo];}
                        label id="key" hidden{"SSH 私钥" textarea rows="5" spellcheck="false" disabled{}}
                    }
                }
                label{"Agent 运行权限与中心授权上限" (levels("read"))}
                p.muted{"只读可查看状态和日志，日志可能含敏感信息。标准可管理 Docker，可能取得整机控制权。完全权限持续以 root 运行。"}
                p{"安装时需要 root 或 sudo 执行此中心提供的程序，请确认信任该中心。安装后 Agent 按所选权限运行、开机自启并自动配对。"}
                div id="verify" hidden{
                    p.warn{"请通过服务商控制台独立核对所选主机密钥的完整 SHA256 指纹。不同请停止。确认前不会发送登录凭据。"}
                    label{"SSH 主机密钥" select id="host-key"{}}
                    code id="fingerprint"{}
                    details{summary{"如何核对？"}p{"在新服务器的服务商控制台执行下方命令。若密钥存放位置不同，请核实 sshd 实际使用的公钥路径。"}pre id="key-check"{}}
                }
                div.buttons{button.primary id="start" disabled[demo]{"读取 SSH 指纹"}}
            }
            div id="copy-box" hidden{
                p.warn{"仅在新服务器的 Bash 终端粘贴。命令含 10 分钟内有效的一次性授权，持有者可接入。请勿分享，使用后清空剪贴板并检查终端历史。"}
                textarea id="command" aria-label="专属安装命令" readonly rows="3" spellcheck="false"{}
                div.buttons{button.primary id="copy"{"复制命令"}}
            }
            button.control hidden id="cancel"{"作废授权（不会停止安装或卸载服务）"}
            p id="progress" role="status" aria-live="polite"{}
            a.more id="result" hidden href="/fleet/servers"{"查看服务器状态"}
            noscript{"此页需要启用 JavaScript。也可返回服务器列表使用手动配对。"}
        }
        script{(Html::from_already_escaped_const(include_str!("add.js")))}
    }
}
