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
            p{"容器 " code{(NAME)}" · Docker 桥接网络 · 默认重启策略 unless-stopped。网关只在客户端认证后启用隧道与 nftables 转发。"}
            p{"P3.1 用户态 · 双向 TLS 1.3 · MTU 上限 1400 · 自动换钥。请避开 10.83.0.0/31 和 fd83::/127 的网段冲突。"}
            p{"网络工具镜像 "(docker::REPO)" " code{(docker::DIGEST)}}
            p{"临时停用可保留配置。换端口或密钥需停用、移除再部署，旧配置随之失效。云安全组规则需自行收回。"}
        }
    }
}

pub(super) fn setup(app: &App, host: &str, port: Option<u16>) -> Response {
    page(
        app,
        StatusCode::OK,
        html! {
            h1{"AeroP 3.1 节点"}
            p{"将当前 VPS 设为一台设备的 VPN 出口。部署后即可下载 AeroP 3.1 客户端配置，也可显示配对二维码。"}
            p.field-note{"每台主机一个网关，只允许一对身份。Aero 手机客户端尚未适配此二维码。"}
            (app.node.jobs.summary())
            form.stack method="post" action=(PATH){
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
                div.warn{span{"所有 IPv4 网卡将公开所选 TCP 和 UDP 端口。容器使用 TUN 和 NET_ADMIN，在独立网络中配置转发和 NAT。Docker 管理员能读取两端私钥。请核对云安全组，持有客户端配置的人可使用你的出口。"}}
                div.buttons{button.primary name="op" value="deploy"{"一键部署节点"}a.control href="/system/network"{"取消"}}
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
                span.status.caution[!n.ready()]{i{}(if n.stopped(){"已停止"}else if !n.ready(){"需要检查"}else if n.connected{"隧道已建立"}else{"等待客户端连接"})}
            }
            p.muted{"Docker · "(n.state)" · 0.0.0.0:"(n.port)" · TCP + UDP 映射 "(if n.published && !n.stopped(){"正常"}else{"未确认"})}
            @if !n.restart_expected {
                p.warn{"重启策略与默认值不符，请在 Docker 中核对。停用后仍需复查节点是否自动重启。"}
            }
            @if n.ready(){
                @if app.demo(){p{"仅模拟运行。配置用于演示，不能联网。"}}
                @else if n.connected{p{"最近一次检查已发现隧道设备和转发规则。请在客户端复查 DNS 和公网出口 IP。"}}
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
                p.warn{"网关或端口映射未就绪，已暂停导出。刚启动请稍后刷新，仍失败请核查 TUN、nftables、日志及端口冲突。"}
            }
            @if !app.demo(){
                p{a.back href=(format!("/docker/c/{}",n.id)){"查看容器与日志"(ui::icon("right"))}}
            }
            @if n.stopped(){
                @if matches!(n.state,Status::EXITED|Status::STOPPED){
                    p{"启动后将重新向全部 IPv4 网卡发布上述端口，原有配置继续有效。"}
                    form.buttons method="post" action=(PATH){(hidden(n))button.primary name="op" value="start"{"启动节点"}}
                }
                details.explain{
                    summary{"移除节点并作废配置"}
                    p.warn{"移除后无法恢复原密钥。重新部署需重新配对。镜像和云安全组规则会保留。远程移除需要完全管理授权。"}
                    form.stack method="post" action=(DELETE){
                        (hidden(n))
                        label.tick{input type="checkbox" required name="confirm" value="yes";"确认移除这台主机的节点"}
                        button.control{"永久移除"}
                    }
                }
            } @else if matches!(n.state,Status::RUNNING|Status::RESTARTING){
                form.buttons method="post" action=(PATH){
                    (hidden(n))
                    button.control name="op" value="stop"{"停用节点"}
                    span.muted{"会中断连接，保留密钥和端口设置。"}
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
