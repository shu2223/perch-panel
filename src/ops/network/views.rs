use super::*;
use crate::ui::{size, uptime};

fn traffic(app: &App) -> Markup {
    let reading = app.node.reading.read().unwrap();
    let h = &reading.host;
    html! {
        section.panel.os-panel{
            div.row.os-head{h2{"分时流量"}span.muted{"更新时间 "(clock(reading.epoch))}}
            div.flow-grid{
                @for (title,c) in ["近 60 分钟","今天","近 7 天"].into_iter().zip(h.traffic) {
                    div.flow-period{
                        b{(title)}
                        @if c.elapsed.is_zero(){p.muted{"等待采样"}}
                        @else{
                            div{span{"收 " (size(c.rx))}span{"发 " (size(c.tx))}}
                            small{"已采集 "(uptime(c.elapsed.as_secs().max(1)))}
                        }
                    }
                }
            }
            p.muted{"按采样结束的 UTC 分钟累计，近 7 天含今天。停机期间的流量不计入。"}
            (app.node.records.metrics.note())
            details.net-more{
                summary{"查看网卡与累计计数"}
                @for nic in &h.interfaces{
                    div.net-line{
                        b{(&nic.name)}
                        span{"接收 "(size(nic.rx_total)) @if h.ready{" · "(size(nic.rx))"/s"}}
                        span{"发送 "(size(nic.tx_total)) @if h.ready{" · "(size(nic.tx))"/s"}}
                    }
                }
                @if h.interfaces.is_empty(){p.muted{"还未读取到网卡。"}}
                p.muted{"排除回环和常见 Docker 虚拟接口。最多列出 256 个网卡，累计值会随网卡重建或主机重启而重置。"}
            }
        }
    }
}
pub(super) fn page_content(app: &App, list: &Inventory, filter: &Filter) -> Markup {
    let mut items: Vec<_> = list
        .ports
        .iter()
        .filter(|(key, port)| filter.matches(**key, port))
        .collect();
    items.sort_unstable_by_key(|(key, _)| (key.addr.port(), key.protocol, key.addr.ip()));
    let (current, count, range) = window(filter.page, items.len());
    let base = format!(
        "/system/network?q={}&scope={}&protocol={}",
        encode(&filter.q),
        filter.scope,
        filter.protocol
    );
    let all = list.ports.keys().filter(|k| k.scope() == "any").count();
    html! {
        section.panel.os-panel{
            div.row.os-head{h2{"监听与端口映射"}a.control href=(&base){(icon("refresh"))"刷新"}}
            p.muted{"共 "(list.ports.len())" 个地址与端口组合，其中 "(all)" 个绑定全部地址。公网是否可达还取决于路由和防火墙。"}
            form.os-filter method="get" action="/system/network"{
                input type="search" name="q" value=(&filter.q) maxlength="64" placeholder="端口、地址、进程或容器" aria-label="搜索端口";
                select name="scope" aria-label="地址范围"{
                    @for (id,label) in [("","所有范围"),("local","仅本机"),("any","全部地址"),("specific","指定地址")]{
                        option value=(id) selected[id==filter.scope]{(label)}
                    }
                }
                select name="protocol" aria-label="传输协议"{
                    @for (id,label) in [("","所有协议"),("tcp","TCP"),("udp","UDP")]{
                        option value=(id) selected[id==filter.protocol]{(label)}
                    }
                }
                button.primary{"筛选"}
                @if items.len()!=list.ports.len() || !filter.q.is_empty() || !filter.scope.is_empty() || !filter.protocol.is_empty(){
                    a.control href="/system/network"{"清除"}
                }
            }
            @if list.tables<4{p.warn{"部分主机端口数据不可用，请检查 Linux 网络命名空间和 /proc 读取权限。"}}
            @if list.limited{p.warn{"读取达到时间或条数上限，部分端口和关联进程可能未显示。"}}
            @if !list.docker{p.muted{"未读到 Docker 信息。仍可查看主机监听。"}}
            @if items.is_empty(){p.muted{"当前没有匹配的端口。"}}
            @for (key,port) in &items[range]{
                div.net-line{
                    div{b{(key.addr)} small{(key.protocol.to_uppercase())" · "(if port.listens{if key.protocol=="tcp"{"监听"}else{"已绑定"}}else{"Docker 映射"})}}
                    span.net-scope.wide[key.scope()=="any"]{(key.label())}
                    div.net-owners{
                        @for (pid,name) in &port.owners{
                            a href=(format!("/system/processes/{pid}")){(name)" · PID "(pid)}
                        }
                        @for (id,name,internal) in &port.containers{
                            a href=(format!("/docker/c/{}",encode(id))){(name)" → "(internal)"/"(key.protocol)}
                        }
                        @if port.owners.is_empty() && port.containers.is_empty(){span.muted{"进程不可见"}}
                    }
                }
            }
            (pages(&base,current,count))
            p.muted{"显示 TCP 监听、未连接的 UDP 端口及运行中容器的映射。普通账户可能无法读取其他用户的进程。"}
            a.more href="/sites"{(icon("web"))"管理网站访问限制"}
        }
        (traffic(app))
    }
}
