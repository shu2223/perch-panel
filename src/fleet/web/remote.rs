//! Parse untrusted Agent documents and rebuild a limited, target-bound workspace.
//! Never pass through raw HTML, response headers, script, CSS or external URLs.
use super::*;
use axum::{extract::Request, http::Method};
use scraper::{ElementRef, Selector};

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/nodes/{id}/", get(visit).post(visit))
        .route("/nodes/{id}/{*path}", get(visit).post(visit))
        .route("/fleet/send/{id}", post(visit))
        .layer(DefaultBodyLimit::max(40 * 1024 * 1024))
}

pub(super) fn scoped(prefix: &str, url: &str) -> Option<String> {
    if let Some(anchor) = url.strip_prefix('#') {
        return Some(format!("#node-{anchor}"));
    }
    let path = url.split('#').next()?;
    if url.chars().any(char::is_control) || path.starts_with("/@") {
        return None;
    }
    if path != "/system/checks" {
        Call::get(path).authorize(Level::Full).ok()?;
    }
    let anchor = url
        .split_once('#')
        .map_or_else(String::new, |(_, id)| format!("#node-{id}"));
    Some(format!("{prefix}{path}{anchor}"))
}
fn escape(out: &mut String, value: &str) {
    out.push_str(&html! {(value)}.into_string());
}
fn rebuild(
    el: ElementRef<'_>,
    prefix: &str,
    current: &str,
    out: &mut String,
    depth: usize,
    read_only: bool,
) -> Result<()> {
    ensure!(
        depth < 80 && out.len() < 32 * 1024 * 1024,
        "远程页面过大或嵌套过深"
    );
    let tag = el.value().name();
    let allowed = matches!(
        tag,
        "a" | "article"
            | "aside"
            | "b"
            | "br"
            | "button"
            | "code"
            | "dd"
            | "details"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "header"
            | "hr"
            | "i"
            | "input"
            | "kbd"
            | "label"
            | "legend"
            | "li"
            | "nav"
            | "ol"
            | "optgroup"
            | "option"
            | "output"
            | "p"
            | "pre"
            | "progress"
            | "section"
            | "select"
            | "small"
            | "span"
            | "strong"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "textarea"
            | "th"
            | "thead"
            | "time"
            | "tr"
            | "ul"
            | "svg"
            | "path"
            | "line"
            | "circle"
            | "rect"
            | "polyline"
            | "g"
            | "text"
            | "title"
            | "sub"
            | "sup"
            | "samp"
            | "mark"
            | "datalist"
    );
    if !allowed
        || (read_only
            && tag == "form"
            && el
                .attr("method")
                .is_some_and(|m| m.eq_ignore_ascii_case("post")))
    {
        return Ok(());
    }
    let mut attrs = String::new();
    if tag == "form" && el.attr("action").is_none_or(str::is_empty) {
        attrs.push_str(" action=\"");
        escape(
            &mut attrs,
            &scoped(prefix, current).context("表单地址无效")?,
        );
        attrs.push('"');
    }
    for (name, value) in el.value().attrs() {
        let v = match name {
            "href" if tag == "a" => {
                let Some(url) = scoped(prefix, value) else {
                    return Ok(());
                };
                url
            }
            "action" if tag == "form" && !value.is_empty() => {
                let Some(url) = scoped(prefix, value).filter(|v| v.starts_with(prefix)) else {
                    return Ok(());
                };
                url
            }
            "method" if matches!(value, "get" | "post") => value.into(),
            "enctype" if value == "multipart/form-data" => value.into(),
            "id" | "form" | "for" | "list" | "popovertarget" | "aria-describedby"
            | "aria-labelledby" => format!("node-{value}"),
            "width"
                if tag == "svg" && value.parse::<u16>().is_ok_and(|w| (1..=1200).contains(&w)) =>
            {
                value.into()
            }
            "class"
            | "title"
            | "aria-label"
            | "aria-hidden"
            | "aria-current"
            | "role"
            | "type"
            | "value"
            | "name"
            | "placeholder"
            | "rows"
            | "cols"
            | "required"
            | "readonly"
            | "disabled"
            | "selected"
            | "checked"
            | "multiple"
            | "min"
            | "max"
            | "step"
            | "maxlength"
            | "minlength"
            | "pattern"
            | "open"
            | "hidden"
            | "accept"
            | "colspan"
            | "rowspan"
            | "popover"
            | "viewBox"
            | "preserveAspectRatio"
            | "d"
            | "vector-effect"
            | "x"
            | "y"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "cx"
            | "cy"
            | "r"
            | "points"
            | "stroke-width" => value.into(),
            "fill" | "stroke" if matches!(value, "none" | "currentColor") => value.into(),
            _ => continue,
        };
        attrs.push(' ');
        attrs.push_str(name);
        attrs.push_str("=\"");
        escape(&mut attrs, &v);
        attrs.push('"');
    }
    out.push('<');
    out.push_str(tag);
    out.push_str(&attrs);
    out.push('>');
    if matches!(tag, "br" | "input" | "hr") {
        return Ok(());
    }
    for node in el.children() {
        if let Some(t) = node.value().as_text() {
            escape(out, t)
        } else if let Some(child) = ElementRef::wrap(node) {
            rebuild(child, prefix, current, out, depth + 1, read_only)?;
        }
    }
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
    Ok(())
}

fn document(
    bytes: &[u8],
    prefix: &str,
    current: &str,
    read_only: bool,
) -> Result<(Html, Option<u8>)> {
    let doc = scraper::Html::parse_document(std::str::from_utf8(bytes)?);
    let main = doc
        .select(&Selector::parse("main#workspace").unwrap())
        .next()
        .context("缺少主机正文")?;
    let mut out = String::new();
    for el in main.child_elements() {
        rebuild(el, prefix, current, &mut out, 0, read_only)?;
    }
    let refresh = doc
        .select(&Selector::parse("head meta[http-equiv=refresh]").unwrap())
        .next()
        .and_then(|m| m.attr("content")?.parse::<u8>().ok())
        .map(|secs| secs.clamp(3, 120));
    Ok((Html::from_already_escaped(out), refresh))
}

async fn visit(
    WebState(app): WebState<App>,
    Extension(f): Extension<Fleet>,
    req: Request,
) -> Response {
    handle(&app, &f, req).await.unwrap_or_else(error)
}
async fn handle(app: &App, f: &Fleet, req: Request) -> Result<Response> {
    let uri = req.uri().clone();
    let sending = uri.path().starts_with("/fleet/send/");
    let raw = uri
        .path()
        .strip_prefix(if sending { "/fleet/send/" } else { "/nodes/" })
        .context("未知入口")?;
    let slug = raw.split('/').next().context("缺少主机")?;
    let directory = process(app, &f.0, Op::List).await?;
    let n = rows(&directory["nodes"])
        .iter()
        .find(|n| n["pending"] == false && n["center"] == false && key(text(n, "id")) == slug)
        .context("主机未接入或已经撤销，未转到其他主机")?;
    let prefix = format!("/nodes/{slug}");
    let id = text(n, "id");
    let name = text(n, "name");
    let path = uri
        .path_and_query()
        .and_then(|p| p.as_str().strip_prefix(&prefix))
        .unwrap_or("/");
    let mut call = Call::get(path);
    if req.method() == Method::POST {
        let kind = req
            .headers()
            .get(header::CONTENT_TYPE)
            .context("缺少表单类型")?
            .to_str()?
            .to_string();
        let bytes = to_bytes(req.into_body(), if sending { 40 } else { 16 } * 1024 * 1024).await?;
        if sending {
            let body: Params = form_urlencoded::parse(&bytes).into_owned().collect();
            ensure!(
                body.get("confirm").is_some_and(|s| s == "yes"),
                "请先确认发送目标"
            );
            call = serde_json::from_slice(&B64.decode(body.get("payload").context("缺少操作")?)?)?;
            ensure!(call.writing(), "缺少操作参数");
        } else if let Some(boundary) = kind.strip_prefix("multipart/form-data; boundary=") {
            call.multipart = Some(B64.encode(bytes));
            call.boundary = Some(boundary.into());
        } else {
            ensure!(
                kind.starts_with("application/x-www-form-urlencoded"),
                "不支持的表单类型"
            );
            call.form = Some(String::from_utf8(bytes.to_vec())?);
        }
    }
    let active = n["online"] == true;
    let details = format!("{prefix}/system/checks");
    let heading = html! {div.live-target{
        strong{(name)" · Agent"}span{(grant(n))" · "(if active{"在线"}else{"离线"})}
        a.more href=(&details){"身份与监控"}a.more href="/fleet/servers"{"切换主机"}
    }};
    let path = call.path.clone();
    let mut status = StatusCode::OK;
    let mut refresh = None;
    let body = if !active || (path.split('?').next() == Some("/system/checks") && !call.writing()) {
        ensure!(!call.writing(), "主机已离线，操作未排队");
        let after = form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .find(|(k, _)| k == "after")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0);
        history_page(app, f, n, after).await?
    } else {
        call.authorize(serde_json::from_value(n["level"].clone())?)?;
        if call.writing() && !sending {
            html! {
                h1{"核对远程请求"}
                section.panel.live-panel{
                    h2{(name)" · "(grant(n))}code{(id)}
                    p{"目标路径 " code{(&path)}}
                    @if let Some(fields)=&call.form{
                        p{"表单字段 " (form_urlencoded::parse(fields.as_bytes()).map(|(k,_)|k).collect::<Vec<_>>().join("、"))}
                        @if path == crate::vpn::PATH {
                            @let values:Params = form_urlencoded::parse(fields.as_bytes()).into_owned().collect();
                            @match values.get("op").map(String::as_str) {
                                Some("deploy") if values.get("backend").map(String::as_str)==Some("native") => p.warn{"原生部署 AeroP 3.1 · " (values.get("host").map_or("",String::as_str)) ":" (values.get("port").map_or("",String::as_str)) " · " (values.get("mode").map_or("full",String::as_str)) " · 路由 " (values.get("routes").map_or("",String::as_str)) " · DNS " (values.get("dns").map_or("",String::as_str)) "。将按需通过 APT 安装 iproute2 和 nftables，创建 systemd 自启服务，监听 TCP 和 UDP，连接期间调整主机转发及 NAT。停用可断开连接，移除后依赖保留。请核对防火墙与云安全组。"},
                                Some("restart") => p{"重启节点会中断现有连接，保留密钥。"},
                                Some("deploy") => p{"部署 AeroP 3.1 VPN 网关，导入地址 " code{(values.get("host").map_or("",String::as_str))":"(values.get("port").map_or("",String::as_str))}"。客户端模式 "(values.get("mode").map_or("full",String::as_str))" · 网段 "(values.get("routes").map_or("",String::as_str))" · DNS "(values.get("dns").map_or("1.1.1.1",String::as_str))"。向全部 IPv4 网卡发布该端口的 TCP 和 UDP，容器需要 /dev/net/tun 和 NET_ADMIN，在容器内启用转发与 NAT。持有配置的人可使用该主机的出口。"},
                                Some("download") => p{"下载此主机的客户端配置 ZIP，包含客户端私钥。请仅在可信设备保存。"},
                                Some("reveal") => p{"显示此主机的导入二维码和链接，包含客户端私钥。请确保周围没有旁观者。"},
                                Some("start") => p{"重新启动节点，恢复 TCP 和 UDP 端口和原有密钥。"},
                                Some("stop") => p{"停用节点会断开现有连接，保留密钥。"},
                                _ => {}
                            }
                        }
                    }@else{p{"此请求包含上传内容。"}}
                    div.warn{"此请求会发送到上述主机，可能立即更改业务或数据。仅确认本人发起的操作。断线先查任务记录，不要重复提交。"}
                    form.buttons method="post" action=(format!("/fleet/send/{slug}")){
                        input type="hidden" name="payload" value=(B64.encode(serde_json::to_vec(&call)?));
                        button.primary name="confirm" value="yes"{"确认发送到此主机"}
                        a.control href=(host(n)){"取消"}
                    }
                }
            }
        } else {
            let v = process(
                app,
                &f.0,
                Op::Batch {
                    ids: vec![id.into()],
                    call: Some(call),
                    calls: Default::default(),
                    confirm: sending,
                    stop_on_error: true,
                },
            )
            .await?;
            let r = &v["outcomes"][0]["result"];
            if let Some(e) = r["error"].as_str() {
                bail!("{name} · {e}")
            }
            let code = u16::try_from(r["status"].as_u64().context("缺少响应码")?)?;
            status = StatusCode::from_u16(code)?;
            if status.is_redirection() {
                let link = scoped(&prefix, text(r, "location"))
                    .filter(|s| s.starts_with(&prefix))
                    .context("拦截了非目标主机的跳转，请复查结果")?;
                ensure!(
                    link.parse::<axum::http::HeaderValue>().is_ok(),
                    "目标地址无效"
                );
                return Ok(Redirect::to(&link).into_response());
            }
            let bytes = B64.decode(r["body64"].as_str().context("响应过大，请复查任务记录")?)?;
            let kind = text(r, "content_type");
            if r["attachment"] != true && kind.starts_with("text/html") {
                let (markup, interval) = document(&bytes, &prefix, &path, n["level"] == "read")?;
                if !sending && status.is_success() {
                    refresh = interval;
                }
                markup
            } else if (kind.starts_with("text/plain") && r["attachment"] != true)
                || !status.is_success()
            {
                html! {h1{"主机响应 · "(code)}pre{(String::from_utf8_lossy(&bytes))}}
            } else {
                return Ok((
                    status,
                    [
                        (header::CONTENT_TYPE, "application/octet-stream"),
                        (
                            header::CONTENT_DISPOSITION,
                            if path == crate::vpn::PATH && kind == "application/zip" {
                                "attachment; filename=perch-aerop31-client.zip"
                            } else {
                                "attachment; filename=perch-download"
                            },
                        ),
                    ],
                    bytes,
                )
                    .into_response());
            }
        }
    };
    let nav = crate::navigation::agent_tree(&prefix, &path);
    let content = html! {(heading)
    @if active && n["level"]=="read" && path.starts_with("/docker") {
        p.muted{"只读权限 · 可查看容器、资源统计和日志。管理容器需要目标机和中心都允许标准或更高权限。"}
    }
    div.remote-document{(body)}};
    Ok(SELECTED
        .scope((name.to_owned(), prefix), async move {
            (
                status,
                ui::shell(false, "agent", name, refresh, nav, content),
            )
                .into_response()
        })
        .await)
}
async fn history_page(app: &App, f: &Fleet, n: &Value, after: i64) -> Result<Html> {
    let id = text(n, "id");
    let data = process(
        app,
        &f.0,
        Op::History {
            id: id.into(),
            after,
        },
    )
    .await?;
    let list = rows(&data["samples"]);
    let info = &n["info"];
    let link = format!("{}system/checks", host(n));
    Ok(html! {
        @if n["online"]==true{
            nav.module-tabs aria-label="模块功能"{a aria-current="page" href=(&link){"Agent 状态"}a href=(format!("{}notifications",host(n))){"消息通知"}}
        }
        div.row.title{h1{"Agent 状态"}a.control href=(&link){"重新检查"}}
        @if n["online"]!=true{div.warn{"Agent 已离线，暂停远程操作。下方仅为历史记录。请检查目标主机、网络与 Agent 服务，恢复后核对任务结果。"}}
        section.panel.live-panel{
            h2{"主机公钥"}code{(id)}
            p{"中心上限 "(text(n,"policy"))" · 当前 "(grant(n))" · "(text(info,"hostname"))" "(text(info,"os"))" "(text(info,"version"))}
            p.warn{"标准权限可管理 Docker，可能取得整机控制权。完全权限持续以 root 运行。修改中心上限不会更改本机身份。"}
            (agent_access(n))
            @if !info["update"].is_null(){p{"更新状态"}pre{(info["update"].to_string())}}
            a.control href="/fleet/servers"{"权限与接入"}
        }
        h2{"监控历史"}
        p.muted{"按时间从早到晚，每页最多 1024 条。断线期间的记录在重连后补传，缺失样本不代表主机正常。"}
        div.history-row{span{"采样时间"}span{"CPU"}span{"内存"}span{"系统盘"}}
        @if list.is_empty(){p{"当前没有可用记录。"}}
        @for sample in list{
            div.history-row{span{(ui::date(sample["ts"].as_u64().unwrap_or(0)))}(metrics(&sample["data"],true))}
        }
        @if list.len()==1024{a.control href=(format!("{link}?after={}",list[1023]["ts"])){"下一页"}}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_page_retains_log_links_and_filters_but_omits_write_forms() {
        let page = br#"<main id="workspace"><a href="/docker/c/demo?tab=logs">logs</a>
            <form method="get"><button>filter</button></form>
            <form action="/docker/new" method="POST"><button>deploy</button></form></main>"#;
        let render = |read| {
            document(page, "/nodes/demo", "/docker", read)
                .unwrap()
                .0
                .into_string()
        };
        let reader = render(true);
        assert!(reader.contains("/nodes/demo/docker/c/demo?tab=logs") && reader.contains("filter"));
        assert!(!reader.contains("deploy") && render(false).contains("deploy"));
    }
}
