use super::*;
use crate::ui::pair;

pub(super) fn disabled(error: Option<&str>) -> Markup {
    html! {
        div.row.title{h1{"网站管理"}a.control href="/docker"{(icon("box"))"Docker 管理"}}
        section.panel.os-panel{
            h2{"将域名指向本机应用"}
            @if let Some(msg)=error{p.warn{(msg)}}
            p{"使用独立的 Caddy 服务管理域名、反向代理和 HTTPS 证书。已有的代理不会自动接管。"}
            p.muted{"参照安装说明配置 PERCH_WEB_MODE、允许的本机端口和 perch-web 服务。建议先使用 local 模式检查网站。"}
        }
    }
}
fn step(op: Op, domain: &str, stamp: u64) -> Markup {
    html! {
        input type="hidden" name="op" value=(op.id());
        input type="hidden" name="stamp" value=(stamp);
        input type="hidden" name="domain" value=(domain);
    }
}
fn button(op: Op, domain: &str, stamp: u64) -> Markup {
    html! {form method="post" action="/sites"{
        (step(op,domain,stamp))
        button.control.stop[op==Op::Delete]{(op.label())}
    }}
}
fn ports(policy: &Policy, current: u16) -> Markup {
    html! {select id="upstream" name="port" aria-label="本机上游端口" required{
        @for p in &policy.ports{option value=(p) selected[*p==current]{"127.0.0.1:"(p)}}
    }}
}
fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Local => "仅本机 · 内部证书",
        Mode::Public => "对外服务 · 自动 HTTPS",
    }
}
fn scope(mode: Mode) -> Markup {
    html! {
        @if mode==Mode::Local{p.hint{(icon("lock"))"本机模式。使用 .localhost 域名，代理只监听回环地址。内部证书由网站服务签发。"}}
        @else{p.warn{"公网模式。请先将域名指向本服务器，核对访问规则并完成应用的首次管理员设置。"}}
    }
}
pub(super) fn index(mgr: &Manager) -> Markup {
    let history = mgr.history.read().unwrap();
    let doc = &history.current;
    html! {
        div.row.title{
            h1{"网站管理"}
            div.buttons{
                @if history.previous.is_some(){(button(Op::Undo,"",doc.version))}
                a.control href="/sites/certificates"{(icon("lock"))"证书检查"}
                a.primary href="/sites/new"{(icon("plus"))"绑定域名"}
            }
        }
        section.panel.os-panel{
            div.row.os-head{h2{"反向代理"}span.muted{(mode_label(doc.mode))}}
            @if doc.sites.is_empty(){p.muted{"还没有网站。绑定一个域名并选择本机应用端口即可开始。"}}
            @for (domain,site) in &doc.sites{
                a.item href=(format!("/sites/view/{domain}")){
                    div.emblem{(icon("web"))}
                    div.appname{b{(domain)}small{"127.0.0.1:"(site.port) @if !site.allow.is_empty(){" · 已限制来源"}}}
                    span.status.idle[!site.enabled]{i{}(if site.enabled{"已启用"}else{"已停用"})}
                    (icon("right"))
                }
            }
            p.muted{"共 "(doc.sites.len())" 个网站。启用状态表示已配置，进入网站详情可检查连接和证书。"}
        }
        (scope(doc.mode))
    }
}
fn sources(rules: &[String]) -> Markup {
    html! {
        label{"允许来源（可选）"
            input type="text" name="allow" value=(rules.join(", ")) maxlength="800" spellcheck="false" autocomplete="off" autocapitalize="none" placeholder="192.0.2.8, 2001:db8::/48";
        }
        p.muted{"用逗号分隔，最多 16 个 IP 或 CIDR 网段。留空允许所有能连接此入口的来源。"}
    }
}
pub(super) fn new_site(mgr: &Manager) -> Markup {
    let doc = &mgr.history.read().unwrap().current;
    html! {
        section.panel.narrow{
            h1{"绑定域名"}
            (scope(doc.mode))
            form.stack method="post" action="/sites"{
                input type="hidden" name="op" value="add";
                input type="hidden" name="stamp" value=(doc.version);
                label{"网站域名" input name="domain" maxlength="253" required autocapitalize="none" autocomplete="off" spellcheck="false" placeholder=(if doc.mode==Mode::Local{"app.localhost"}else{"app.example.com"});}
                p.muted{"只填完整域名，不含协议、路径或端口。国际化域名请先转为 ASCII。"}
                label for="upstream"{"转发到本机应用"}
                div.os-filter{(ports(&mgr.policy,0))}
                p.muted{"仅支持已授权的 HTTP 端口。启用后 HTTP 会跳转至 HTTPS。"}
                (sources(&[]))
                div.buttons{a.control href="/sites"{"取消"} button.primary{"预览配置"}}
            }
        }
    }
}
pub(super) fn detail(mgr: &Manager, domain: &str) -> Result<Markup> {
    let doc = &mgr.history.read().unwrap().current;
    let site = doc.sites.get(domain).ok_or("网站不存在或已经移除。")?;
    Ok(html! {
        div.row.title{h1{(domain)} a.control href="/sites"{(icon("back"))"全部网站"}}
        div.columns{
            section.panel.os-panel{
                h2{"访问设置"}
                dl{
                    (pair("状态",if site.enabled{"已启用"}else{"已停用"}))
                    (pair("访问范围",mode_label(doc.mode)))
                    (pair("网站地址",doc.mode.url(domain)))
                    (pair("上游地址",format!("http://127.0.0.1:{}",site.port)))
                }
                div.buttons.os-actions{
                    @if site.enabled{
                        a.primary href=(format!("/sites/view/{domain}/check")){"检查网站"}
                        a.control href="/sites/certificates"{"证书检查"}
                        (button(Op::Disable,domain,doc.version))
                    }@else{(button(Op::Enable,domain,doc.version))}
                    (button(Op::Delete,domain,doc.version))
                }
            }
            section.panel.os-panel{
                h2{"更换上游"}
                p.muted{"选择另一个本机服务端口。域名和启用状态保持不变。"}
                form.os-filter method="post" action="/sites"{
                    (step(Op::Update,domain,doc.version))
                    (ports(&mgr.policy,site.port))
                    button.control{"预览更改"}
                }
                p.muted{"停用或移除网站只会撤下代理规则，不会删除应用或数据。"}
                a.more href=(format!("/system/network?q={}",site.port)){(icon("network"))"核对监听端口"}
            }
        }
        section.panel.os-panel.access-panel{
            h2{"访问限制"}
            p{"HTTPS 入口按直接连接的来源 IP 判断。其他来源收到 HTTP 403。"}
            p.muted{"前置 CDN 或代理会改变来源地址。请同时检查上游端口是否可被绕过，此设置不会修改主机防火墙。"}
            form.stack method="post" action="/sites"{
                (step(Op::Access,domain,doc.version))
                (sources(&site.allow))
                div.buttons{button.control{"预览访问限制"}}
            }
        }
        (scope(doc.mode))
    })
}
fn summary(site: Option<&Site>) -> String {
    match site {
        Some(s) => format!(
            "127.0.0.1:{} · {} · {}",
            s.port,
            if s.enabled { "启用" } else { "停用" },
            if s.allow.is_empty() {
                "不限来源".to_string()
            } else {
                format!("仅允许 {}", s.allow.join("、"))
            }
        ),
        None => "未配置".into(),
    }
}
pub(super) fn preview(action: &Edit, old: &Document, new: &Document) -> Markup {
    let names = old
        .sites
        .keys()
        .chain(new.sites.keys())
        .collect::<BTreeSet<_>>();
    html! {
        section.panel.narrow{
            h1{"预览配置"}
            p.muted{(action.op.label())" · "(mode_label(new.mode))}
            @for name in names{
                @let before=old.sites.get(name);
                @let after=new.sites.get(name);
                @if before!=after{
                    @if before.is_some_and(|s|!s.allow.is_empty()) && after.is_some_and(|s|s.allow.is_empty()){
                        p.warn{"此网站将解除来源限制。"}
                    }
                    div.site-diff{
                        b{(name)}
                        dl{(pair("当前",summary(before)))(pair("更改后",summary(after)))}
                    }
                }
            }
            @if new.mode==Mode::Public{
                p.warn{"已启用的域名将转发到所选应用，Caddy 可向证书机构申请证书。提交前请确认你有权使用这些域名并希望对外提供访问。"}
            }@else{p.hint{"仅在服务器本机生效，不申请公网证书。"}}
            form.buttons method="post" action="/sites"{
                (step(action.op,&action.domain,action.stamp))
                input type="hidden" name="port" value=(action.port);
                @if matches!(action.op,Op::Access|Op::Add) {
                    @if let Some(site)=new.sites.get(&action.domain){
                        input type="hidden" name="allow" value=(site.allow.join(","));
                    }
                }
                a.control href="/sites"{"取消"}
                button.primary name="confirm" value="yes"{"确认"(action.op.label())}
            }
        }
    }
}
pub(super) fn report(domain: &str, r: &backend::Report, mode: Mode, restricted: bool) -> Markup {
    let ok = !restricted && r.https.is_some_and(|n| (200..400).contains(&n));
    let code = |v: Option<u16>| v.map_or_else(|| "未确认".to_string(), |n| format!("HTTP {n}"));
    html! {
        section.panel.narrow{
            h1{"网站检查"}
            p.appname{(domain)}
            span.status.caution[!ok]{i{}(if ok{"本机 HTTPS 访问正常"}else if restricted && r.https==Some(403){"已限制本机访问"}else{"需要检查"})}
            dl{
                (pair("域名解析",if r.addresses.is_empty(){"未获得地址".into()}else{r.addresses.join("、")}))
                (pair("上游响应",code(r.upstream)))
                (pair("HTTPS 入口",code(r.https)))
                (pair("证书校验",if r.https.is_some(){"通过"}else{"未确认"}))
                (pair("证书到期",r.expires.as_deref().unwrap_or("暂无信息")))
            }
            @if restricted && r.https == Some(403){
                p.hint{"当前规则未允许本机来源 127.0.0.1，收到 HTTP 403 符合预期。请从已允许的来源复查。"}
            }@else if restricted && r.https.is_some(){
                p.warn{"访问限制未得到预期的 HTTP 403。请核对正在运行的代理配置和实际来源地址。"}
            }@else if !ok{
                p.warn{(if r.upstream.is_none(){"请检查上游应用是否正在运行及监听所选端口。"}else{"请检查代理服务、域名与证书状态。新证书签发可能需要时间。"})}
            }
            p.muted{(mode_label(mode))"。本次检查从服务器本机发起，验证域名和证书链，不跟随重定向。无法据此确认外部网络可达。"}
            div.buttons{
                a.control href=(format!("/sites/view/{domain}")){"返回网站"}
                a.primary href=(format!("/sites/view/{domain}/check")){"重新检查"}
            }
        }
    }
}
