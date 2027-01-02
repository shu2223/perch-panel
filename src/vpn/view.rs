use super::*;
use crate::{navigation::hostname, ui};
use maud::{Html as Markup, html};

fn page(app: &App, status: StatusCode, body: Markup) -> Response {
    let content = html! {
        section.panel.narrow.vpn{
            div.row {span.muted{(hostname())} @if app.demo(){span.lost{"演示配置 · 不能联网"}}}
            (body)
        }
    };
    (
        status,
        ui::page(app.demo(), "network", "AeroP 3.1 节点", false, content),
    )
        .into_response()
}
pub(super) fn failure(app: &App, status: StatusCode, msg: &str) -> Response {
    page(
        app,
        status,
        html! {
            h1{"AeroP 3.1 节点"}
            p.warn role="alert"{(msg)}
            div.buttons{a.control href=(PATH){"重新检查"}a.control href="/docker"{"应用管理"}a.control href="/system/network"{"检查端口"}}
        },
    )
}
fn details() -> Markup {
    html! {
        details.explain {
            summary{"查看部署参数与恢复方法"}
            p{"原生模式使用 systemd 管理服务。身份保存在 /var/lib/perch-aerop31。停用会关闭自启，重新启动节点会恢复自启。"}
            p{"Docker 模式使用容器 " code{(NAME)}" · Docker 桥接网络 · 默认重启策略 unless-stopped。网关只在客户端认证后启用隧道与 nftables 转发。"}
            p{"P3.1 用户态 · 双向 TLS 1.3 · MTU 上限 1400 · 自动换钥。请避开 10.83.0.0/31 和 fd83::/127 的网段冲突。"}
            p{"Docker 网络工具镜像 "(docker::REPO)" " code{(docker::DIGEST)}}
            p{"临时停用可保留配置。换端口或密钥需停用、移除再部署，旧配置随之失效。云安全组规则需自行收回。"}
        }
    }
}

pub(super) fn setup(
    app: &App,
    host: &str,
    port: Option<u16>,
    check: &Result<String, String>,
    docker_error: Option<&str>,
) -> Response {
    page(
        app,
        StatusCode::OK,
        html! {
            h1{"AeroP 3.1 节点"}
            p{"将当前 VPS 设为一台设备的 VPN 出口。部署后即可下载 AeroP 3.1 客户端配置，也可显示配对二维码。"}
            p.field-note{"每台主机一个网关，只允许一对身份。Aero 手机客户端尚未适配此二维码。"}
            (app.node.jobs.summary())
            form.stack method="post" action=(PATH){
                fieldset.vpn-policy{
                    legend{"部署方式"}
                    label.tick{input type="radio" name="backend" value="native" checked[check.is_ok()] disabled[check.is_err()]; "原生部署 · systemd" @if check.is_ok(){"（推荐）"}}
                    @match check { Ok(msg)=>p.field-note{(msg)}, Err(msg)=>p.warn{(msg)} }
                    label.tick{input type="radio" name="backend" value="docker" checked[check.is_err() && docker_error.is_none()] disabled[docker_error.is_some()]; "Docker 容器"}
                    @if let Some(error)=docker_error {
                        p.field-note{ @if error==crate::engine::MISSING {"未检测到 Docker。原生部署无需安装 Docker。"} @else {(error)} }
                    } @else { p.field-note{"通过桥接网络映射端口。容器需要 TUN、NET_ADMIN，Docker 管理员能读取节点私钥。"} }
                }
                div.vpn-fields{
                    label{"网关公网 IPv4" input required name="host" value=(host) placeholder="服务器公网地址" maxlength="15";}
                    label{"端口" input required name="port" type="number" min="1024" max="65535" value=[port];}
                }
                p.field-note{
                    @if !app.demo() {
                        @if host.is_empty(){"未识别到唯一公网 IPv4，请核对服务商分配的地址。"}
                        @else{"已从本机网卡预填，请核对公网入口。"}
                    }
                    @if port == Some(42000) {"默认端口 42000，可改用其他空闲端口。"}
                    @else if let Some(p)=port {"42000 已占用，预填未发现占用的 "(p)"，以启动结果为准。"}
                    @else {"未找到可用端口，请检查现有监听。"}
                    a.more href="/system/network"{"查端口"}
                }
                fieldset.vpn-policy{
                    legend{"客户端流量"}
                    label.tick{input type="radio" name="mode" value="full" checked; "全局 VPN（默认）"}
                    p.field-note{"公网流量走这台 VPS。网关没有 IPv6 出口时，受保护的 IPv6 流量将无法联网。"}
                    label.tick{input type="radio" name="mode" value="split"; "按目标网段分流"}
                    label{"分流网段（CIDR）" textarea name="routes" rows="2" maxlength="2600" placeholder="例如 8.8.8.0/24，全局模式留空"{}}
                    p.field-note{"分流只接管指定的公网网段和 DNS，其余流量走原网络。用空格或逗号分隔，不可包含网关地址。"}
                    label{"DNS 服务器" input required name="dns" value="1.1.1.1" maxlength="170";}
                    p.field-note{"沿用 AeroP 默认 DNS，可改为 1–4 个公网 IP。客户端 TCP 和 UDP 需从同一公网 IPv4 接入。"}
                }
                div.warn{span{"请放行所选端口的 TCP 和 UDP。Docker 会发布到全部 IPv4 网卡。原生模式以 root 在默认出口地址监听，公网地址用于客户端连接。原生部署会按需安装依赖、启用开机自启，并在连接期间调整主机转发和 NAT。与其他 VPN、容器或防火墙共用主机可能互相影响。请核对云安全组，持有客户端配置的人可使用你的出口。"}}
                div.buttons{button.primary name="op" value="deploy" disabled[check.is_err() && docker_error.is_some()]{"一键部署节点"}a.control href="/system/network"{"取消"}}
            }
            (details())
        },
    )
}
fn hidden(n: &NodeInfo) -> Markup {
    html! {input type="hidden" name="id" value=(&n.id);}
}
pub(super) fn status(app: &App, n: &NodeInfo) -> Response {
    page(
        app,
        StatusCode::OK,
        html! {
            h1{"AeroP 3.1 节点"}
            div.row{
                strong{(&n.host)":"(n.port)}
                span.status.caution[!n.ready()]{i{}(if n.failed{"服务失败"}else if n.stopped(){"已停止"}else if !n.ready(){"需要检查"}else if n.connected{"已检测到客户端隧道"}else{"等待客户端连接"})}
            }
            @if n.native {
                p.muted{"原生部署 · systemd · perch-aerop31.service · " (if n.ready(){"网关已就绪"}else{"网关未就绪"})}
                p.field-note{"开机自启 · " (if n.restart_expected{"已启用"}else{"已关闭"})}
                @if n.stopped() && n.restart_expected {
                    p.warn{"当前未运行，重启主机后仍可能自动启动。"}
                    form.buttons method="post" action=(PATH){(hidden(n))button.control name="op" value="stop"{"停用并关闭自启"}}
                }
                @if !n.stopped() && !n.restart_expected {p.warn{"开机自启未启用，请检查 systemd 服务。"}}
                @if !n.ready() && (!n.stopped() || n.failed){p{"检查日志 " code{"journalctl -u perch-aerop31.service -n 40"} "。请先处理端口、设备或转发冲突，再启动。"}}
            } @else {
            p.muted{"Docker · "(n.state)" · 0.0.0.0:"(n.port)" · TCP + UDP 映射 "(if n.published && !n.stopped(){"正常"}else{"未确认"})}
            @if !n.restart_expected {
                p.warn{"重启策略与默认值不符，请在 Docker 中核对。停用后仍需复查节点是否自动重启。"}
            }
            }
            p.field-note{"客户端联网 · 未验证。连接后在客户端检查域名解析、HTTPS 和出口 IPv4。全局模式应与 VPS 出口一致，分流请分别测试命中和未命中的地址。"}
            @if n.ready(){
                details.explain{
                    summary{"在客户端验证实际出口"}
                    p{"全局模式连接后，在客户端 PowerShell 中运行以下检查。它会向 ipify 查询公网 IPv4，不会上传节点配置。"}
                    code{("$exitIP = (curl.exe -4 -fsS --noproxy '*' --max-time 12 https://api.ipify.org); ") ("if ($LASTEXITCODE -ne 0) { 'DNS 或 HTTPS 检查失败' } elseif ($exitIP -eq '") (&n.host) ("') { '出口匹配' } else { \"出口为 $exitIP，请与 VPS 出口核对\" }")}
                    p{"入口与出口不同或启用分流时，单次地址查询不能证明全部流量走向。检查结果仅显示在客户端。"}
                }
                @if app.demo(){p{"仅模拟运行。配置用于演示，不能联网。"}}
                @else if n.connected{p{"最近一次检查发现隧道设备和转发规则，双向通信仍需客户端确认。请复查 DNS 和公网出口 IP。"}}
                @else{p{"网关已启动。认证成功后才会创建隧道。请先下载配置，核对安全组已放行 TCP 和 UDP。"}}
                form.stack method="post" action=(PATH){
                    (hidden(n))
                    details.explain{
                        summary{"公网地址变了？"}
                        label{"仅更改本次导入地址" input required name="host" value=(&n.host) maxlength="15";}
                    }
                    p.field-note{"二维码与 ZIP 包含客户端私钥，请在私密环境中查看。"}
                    div.buttons{
                        button.primary name="op" value="reveal"{"显示 P3.1 二维码"}
                        button.control name="op" value="download"{"下载客户端配置 ZIP"}
                        a.control href=(PATH){"刷新状态"}
                    }
                }
            } @else if !n.stopped(){
                p.warn{"网关或监听端口未就绪，已暂停导出。刚启动请稍后刷新，仍失败请核查 TUN、nftables、日志及端口冲突。"}
            }
            @if !app.demo() && !n.native{
                p{a.back href=(format!("/docker/c/{}",n.id)){"查看容器与日志"(ui::icon("right"))}}
            }
            @if n.stopped(){
                @if matches!(n.state,Status::EXITED|Status::STOPPED){
                    p{"启动后将重新监听上述端口，原有配置继续有效。原生服务会启用开机自启，Docker 会发布到全部 IPv4 网卡。"}
                    form.buttons method="post" action=(PATH){(hidden(n))button.primary name="op" value="start"{"启动节点"}}
                }
                details.explain{
                    summary{"移除节点并作废配置"}
                    p.warn{"移除后无法恢复原密钥。重新部署需重新配对。已安装的依赖、镜像和云安全组规则会保留。远程移除需要完全管理授权。"}
                    form.stack method="post" action=(DELETE){
                        (hidden(n))
                        label.tick{input type="checkbox" required name="confirm" value="yes";"确认移除这台主机的节点"}
                        button.control{"永久移除"}
                    }
                }
            } @else if matches!(n.state,Status::RUNNING|Status::RESTARTING){
                form.buttons method="post" action=(PATH){
                    (hidden(n))
                    button.control name="op" value="restart"{"重启节点"}
                    button.control name="op" value="stop"{"停用节点"}
                    span.muted{"会中断连接，保留密钥和端口设置。原生网关重启失败时可能保持停用。"}
                }
            }
            @if !n.ready(){p{a.control href=(PATH){"刷新状态"}}}
            (details())
        },
    )
}
pub(super) fn import(app: &App, id: &str, bundle: &Bundle) -> Response {
    let cfg = &bundle.cfg;
    let tag = if app.demo() {
        "Perch-Demo".to_owned()
    } else {
        format!("Perch-{}", &id[..6])
    };
    let uri = bundle.link(&tag);
    page(
        app,
        StatusCode::OK,
        html! {
            h1{"AeroP 3.1 配对"}
            p{strong{(cfg.peer)}" · "(if cfg.routes.is_empty(){"全局 VPN"}else{"按网段分流"})}
            @if !cfg.routes.is_empty(){p.muted{"网段 "(cfg.routes.iter().map(ToString::to_string).collect::<Vec<_>>().join("、"))}}
            p.muted{"DNS "(cfg.dns.iter().map(ToString::to_string).collect::<Vec<_>>().join("、"))}
            p.warn{"二维码、链接和 ZIP 都含客户端私钥。请勿转发、截图分享或上传到在线解码服务。"}
            @if let Some(code)=qr::render(&uri){(code)}
            @else {p.warn{"配置超过单个二维码容量，请下载 ZIP。"}}
            p{"此二维码供后续 Aero 对接。现在可下载配置包，解压后用 AeroP 3.1 客户端打开 p3.toml。"}
            form.buttons method="post" action=(PATH){
                input type="hidden" name="id" value=(id);
                input type="hidden" name="host" value=(cfg.peer.ip());
                button.primary name="op" value="download"{"下载客户端配置 ZIP"}
                a.control href=(PATH){"隐藏并返回节点"}
            }
            details.explain{
                summary{"查看配对链接和连接方法"}
                label{"配对链接" textarea readonly rows="4" aria-label="AeroP 3.1 导入链接"{(&uri)}}
                p{"仅在可信设备上使用。Windows 先填写可信 Wintun DLL 绝对路径。使用管理员权限在解压目录限时试连，确认不会切断当前远程管理。"}
                code{"aerop3 run p3.toml --duration 60"}
                p{"核对 DNS 与公网出口地址，分流时分别测试命中和未命中的目标。退出后验证网络恢复。"}
            }
        },
    )
}
