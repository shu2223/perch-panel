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
        ui::page(app.demo(), "network", "Shadowrocket 节点", false, content),
    )
        .into_response()
}
pub(super) fn failure(app: &App, status: StatusCode, msg: &str) -> Response {
    page(
        app,
        status,
        html! {
            h1{"Shadowrocket 节点"}
            p.warn role="alert"{(msg)}
            div.buttons{a.control href=(PATH){"重新检查"}a.control href="/docker"{"应用管理"}a.control href="/system/network"{"检查端口"}}
        },
    )
}
fn details() -> Markup {
    html! {
        details.explain {
            summary{"查看部署参数与恢复方法"}
            p{"容器 " code{(NAME)}" · UID 65534 · 丢弃全部 Linux capabilities。密码保存在容器内，Docker 管理员可读取。出站 ACL 限制访问常见内网、回环和链路本地地址。"}
            p{"Shadowsocks · "(METHOD)" · 容器内 8388/TCP + UDP · 随 Docker 重启，手动停用后保持关闭。"}
            p{"镜像 ghcr.io/shadowsocks/ssserver-rust v1.25.0 " code{(docker::DIGEST)}}
            p{"临时停用可保留配置。换端口或密码需停用、移除再部署，旧配置随之失效。云安全组规则需自行收回。"}
        }
    }
}

pub(super) fn setup(app: &App, host: &str, port: Option<u16>) -> Response {
    page(
        app,
        StatusCode::OK,
        html! {
            h1{"Shadowrocket 节点"}
            p{"通过 Docker 在这台 VPS 部署 Shadowsocks，自动生成密码，手机扫码即可导入。"}
            (app.node.jobs.summary())
            form.stack method="post" action=(PATH){
                div.vpn-fields{
                    label{"公网 IPv4 或直连域名" input required name="host" value=(host) placeholder="例如 ss.example.com" maxlength="253";}
                    label{"端口" input required name="port" type="number" min="1024" max="65535" value=[port];}
                }
                p.field-note{
                    @if !app.demo() {
                        @if host.is_empty(){"未识别到唯一公网 IPv4，请核对服务商分配的地址。"}
                        @else{"已从本机网卡预填，请核对公网入口。"}
                    }
                    @if port == Some(8388) {"默认端口 8388，可改用其他空闲端口。"}
                    @else if let Some(p)=port {"8388 已占用，预填未发现占用的 "(p)"，以启动结果为准。"}
                    @else {"未找到可用端口，请检查现有监听。"}
                    a.more href="/system/network"{"查端口"}
                }
                div.warn{span{"将向全部 IPv4 网卡发布该端口的 TCP 和 UDP，可能直接对公网开放。持有配置的人都能使用你的流量。请核对云安全组，面板不会修改它。"}}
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
            h1{"Shadowrocket 节点"}
            div.row{
                strong{(&n.host)":"(n.port)}
                span.status.caution[!n.ready()]{i{}(if n.ready(){"运行中"}else if n.stopped(){"已停止"}else{"需要检查"})}
            }
            p.muted{"Docker · "(n.state)" · 0.0.0.0:"(n.port)" · TCP + UDP"}
            @if n.ready(){
                p{"已核对容器和端口映射。公网连通性待验证，请确认安全组允许该端口的 TCP 和 UDP。"}
                form.stack method="post" action=(PATH){
                    (hidden(n))
                    details.explain{
                        summary{"公网地址变了？"}
                        label{"仅更改本次导入地址" input required name="host" value=(&n.host) maxlength="253";}
                    }
                    p.field-note{"二维码和链接含密码，请在私密环境中查看。"}
                    div.buttons{
                        button.primary name="op" value="reveal"{"显示导入二维码"}
                        a.control href=(PATH){"刷新状态"}
                    }
                }
            } @else if !n.stopped(){
                p.warn{"尚未核实容器运行和双协议映射，已暂停导出。请核对日志及端口冲突。"}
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
                    p.warn{"移除后无法恢复原密码。重新部署需重新扫码。镜像和云安全组规则会保留。远程移除需要完全管理授权。"}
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
                    span.muted{"会中断连接，保留密码和端口设置。"}
                }
            }
            @if !n.ready(){p{a.control href=(PATH){"刷新状态"}}}
            (details())
        },
    )
}
pub(super) fn import(app: &App, uri: &str) -> Response {
    page(
        app,
        StatusCode::OK,
        html! {
            h1{"导入 Shadowrocket"}
            p{"在手机上打开 Shadowrocket 扫码。二维码和链接都含密码，请勿转发。"}
            @if let Some(code)=qr::render(uri){(code)}
            @else {p.warn{"地址较长，请复制下方链接导入。"}}
            label{"也可以复制整条链接导入" textarea readonly rows="4" aria-label="Shadowrocket 导入链接"{(uri)}}
            p.muted{"选中节点，用移动网络连接并访问网页，核对出口 IP。若超时，请检查公网地址、安全组和端口映射。"}
            div.buttons{a.primary href=(PATH){"隐藏并返回节点"}}
        },
    )
}
