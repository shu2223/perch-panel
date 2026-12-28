//! Periodic HTTP availability for administrator-listed services only.
//! A browser can select a service, never supply a port, path or destination.
use super::*;
use crate::notify::{Observation, Target};
use crate::ui::date;
use futures_util::{StreamExt, stream};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const ROUTE: &str = "/system/availability";
const STALE: &str = "检查设置已变化，请返回服务检查重新核对。";
const DENIED_CHECK: &str = "没有为此服务配置 HTTP 检查端口。";

fn id(scope: Scope, name: &str, port: u16) -> Target {
    Sha256::digest(format!("local-http-v1/{}/{name}/{port}", scope.key()).as_bytes()).into()
}
impl Policy {
    // Do not turn a read-only HTTP check into an authorization to control a unit.
    fn probes(&self) -> impl Iterator<Item = (Scope, &str, u16)> {
        self.allowed
            .iter()
            .filter_map(|((s, n), p)| p.map(|port| (*s, n.as_str(), port)))
            .chain(self.observed.iter().map(|((s, n), p)| (*s, n.as_str(), *p)))
    }
    pub(super) fn load_observers(mut self, spec: Option<&str>, port: u16) -> Self {
        // Bad optional probes cannot widen authorizations or prevent sign-in.
        if let Some(spec) = spec
            && let Ok(ok) = self.clone().with_observers(spec, port)
        {
            return ok;
        }
        self.observer_fault = true;
        self
    }
    pub(super) fn with_observers(mut self, spec: &str, port: u16) -> Result<Self> {
        let extra = Self::parse(spec, "", port)?;
        let invalid = "PERCH_HTTP_CHECKS 只接受带端口的独立服务名，每个服务只能设置一次，检查入口最多 32 个。";
        for (key, port) in extra.allowed {
            if self.allowed.contains_key(&key) {
                return Err(invalid);
            }
            self.observed.insert(key, port.ok_or(invalid)?);
        }
        if self.probes().count() > 32 {
            return Err(invalid);
        }
        Ok(self)
    }
    pub(super) fn check_port(&self, scope: Scope, name: &str) -> Option<u16> {
        self.probes()
            .find(|(s, n, _)| *s == scope && *n == name)
            .map(|(_, _, p)| p)
    }
}
impl Operations {
    pub(crate) fn check_config_error(&self) -> bool {
        self.policy.observer_fault
    }
    pub(crate) fn has_checks(&self) -> bool {
        self.policy.probes().next().is_some()
    }
    pub(crate) fn begin_checks(&self, app: &App) {
        let targets: BTreeMap<_, _> = self
            .policy
            .probes()
            .map(|(s, n, port)| (id(s, n, port), (s, n.to_owned(), port)))
            .collect();
        let ids: BTreeSet<_> = targets.keys().copied().collect();
        app.node.notices.retain_targets(&ids);
        if targets.is_empty() {
            return;
        }
        let interval = Duration::from_secs(if app.demo() { 5 } else { 30 });
        let node = app.node.clone();
        tokio::spawn(async move {
            loop {
                let notices = &node.notices;
                let due = notices.due(interval);
                stream::iter(due)
                    .for_each_concurrent(4, |(id, revision)| {
                        let bound = targets.get(&id);
                        let ops = &node.ops;
                        async move {
                            if let Some((scope, name, port)) = bound
                                && notices.current(id, revision)
                            {
                                let code = ops.probe(*scope, name, *port).await;
                                notices.observed(id, revision, code, unix_seconds());
                            }
                        }
                    })
                    .await;
                notices.wait_for_monitor(interval).await;
            }
        });
    }
    pub(super) async fn probe(&self, scope: Scope, name: &str, port: u16) -> Option<u16> {
        if let Some(preview) = &self.preview {
            return preview
                .lock()
                .unwrap()
                .units
                .iter()
                .any(|(s, u)| *s == scope && u.unit == name && u.active == "active")
                .then_some(200);
        }
        http_status(port).await
    }
}
pub(crate) fn reminder(app: &App) -> Markup {
    if !app.node.notices.http_issue() {
        return html! {};
    }
    html! {
        a.warn.service-alert.http-alert href=(ROUTE){
            (icon("alert")) b{"服务入口响应异常"}
            span{"本机 HTTP 检查未通过"} span.more{"查看检查结果"(icon("right"))}
        }
    }
}
fn state(status: Observation) -> Markup {
    let code = status
        .code
        .map_or_else(|| "没有有效响应".to_owned(), |v| format!("HTTP {v}"));
    let stale = status.stale(unix_seconds());
    let message = match (status.active, status.changed) {
        (true, true) => "已收到一次正常响应，等待再次核对",
        (true, false) => "连续两次检查失败，请查看服务详情与日志",
        (false, true) => "本次异常，等待下一次检查",
        (false, false) => "本机 HTTP 响应正常",
    };
    html! {
        @if status.at==0 {
            p.muted{(if status.active{"保留上次异常，正在重新检查。"}else{"等待首次检查。"})}
        }@else{
            p.muted{(date(status.at))" · "(code)}
            @if stale{p.warn{"最近读数已过期，请稍后刷新。"}}
            @else{p.warn[status.active || status.changed].muted[!status.active && !status.changed]{(message)}}
        }
    }
}
fn fields(scope: Scope, name: &str, rev: u64, enable: bool) -> Markup {
    html! {
        input type="hidden" name="scope" value=(scope.key());
        input type="hidden" name="unit" value=(name);
        input type="hidden" name="revision" value=(rev);
        input type="hidden" name="enable" value=(enable.to_string());
    }
}
fn unit_url(scope: Scope, name: &str) -> String {
    format!("/system/services/{}/{name}", scope.key())
}
pub(super) async fn index(State(app): State<App>) -> Response {
    let (revision, watching) = app.node.notices.monitoring();
    let policy = &app.node.ops.policy;
    let list: Vec<_> = policy.probes().collect();
    let interval = if app.demo() { 5 } else { 30 };
    crate::ui::layout(app.demo(),"server","服务检查",(!watching.is_empty()).then_some(interval),html!{
        div.row.title{h1{"服务检查"}div.buttons{
            a.control href="/system/services"{(icon("back"))"服务列表"}
            a.control href=(ROUTE){(icon("refresh"))"刷新"}
        }}
        section.panel.os-panel{
            div.row.os-head{
                h2{"本机 HTTP · 已开启 "(watching.len())" / "(list.len())}
                a.more href="/notifications"{"消息通知"(icon("right"))}
            }
            @if policy.observer_fault {
                p.warn{"PERCH_HTTP_CHECKS 未生效。请检查服务名、端口、重复项和 32 项上限。原有的服务授权保持不变。"}
            }
            @if list.is_empty(){
                p.muted{"还没有指定 HTTP 服务。管理员可用 PERCH_HTTP_CHECKS 设置只读检查入口，重启面板后生效。"}
            }@else{
                p{"每隔约 "(interval)" 秒读取一次本机根路径。HTTP 200–399 计为正常，连续两次异常后告警，连续两次正常后通知恢复。"}
                p.muted{"关闭页面后继续检查。只检查本机响应，不跟随跳转，也不会自动重启服务。计划停机前可先关闭对应检查。"}
                (app.node.records.http.note())
            }
        }
        @for (scope,name,port) in list {
            @let current=watching.get(&id(scope,name,port));
            section.panel.os-panel{
                div.row.os-head{
                    div.appname{h2{(name)}small{(scope.title())" · 127.0.0.1:"(port)" · "(if current.is_some(){"检查中"}else{"未开启"})}}
                    form method="post" action=(ROUTE){
                        (fields(scope,name,revision,current.is_none()))
                        button.control{(if current.is_some(){"关闭检查"}else{"开启检查"})}
                    }
                }
                @if let Some(value)=current{(state(*value))}
                div.buttons{
                    a.more href=(unit_url(scope,name)){"服务详情"(icon("right"))}
                    a.more href=(format!("/system/logs?scope={}&unit={name}",scope.key())){"查看日志"(icon("right"))}
                }
            }
        }
    }).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Setting {
    scope: Scope,
    unit: String,
    revision: u64,
    enable: bool,
    confirm: Option<String>,
}
pub(super) async fn change(State(app): State<App>, Form(data): Form<Setting>) -> Response {
    let ops = &app.node.ops;
    let fail = |status: StatusCode, msg: &'static str| {
        (status,page(app.demo(),"server","服务检查",false,html!{
        section.panel.narrow{h2{"未更改检查设置"}p.warn{(msg)}a.control href=(ROUTE){"返回服务检查"}}
    })).into_response()
    };
    let Some(port) = ops.policy.check_port(data.scope, &data.unit) else {
        return fail(StatusCode::FORBIDDEN, DENIED_CHECK);
    };
    let key = id(data.scope, &data.unit, port);
    let (rev, watched) = app.node.notices.monitoring();
    if rev != data.revision || watched.contains_key(&key) == data.enable {
        return fail(StatusCode::CONFLICT, STALE);
    }
    let label = if data.enable {
        "开启检查"
    } else {
        "关闭检查"
    };
    if data.confirm.as_deref() != Some("yes") {
        return view(
            &app,
            "services",
            "确认检查范围",
            html! {
                section.panel.narrow{
                    h2{"核对服务入口"}
                    dl{
                        (pair("服务",&data.unit))
                        (pair("范围",data.scope.title()))
                        (pair("本机入口",format!("http://127.0.0.1:{port}/")))
                    }
                    @if data.enable {
                        p{"请确认此路径适合定期 GET 请求。连续两次异常或恢复时发送通知，内容不含服务名和端口。"}
                        p.muted{"不会检查公网访问，也不会自动修改或重启服务。"}
                    }@else{
                        p{"停止定时请求并取消此入口等待中的投递。已发出的请求可能仍然完成。历史消息保留。"}
                    }
                    form.buttons method="post" action=(ROUTE) {
                        (fields(data.scope,&data.unit,rev,data.enable))
                        a.control href=(ROUTE){"取消"}
                        button.primary name="confirm" value="yes"{"确认"(label)}
                    }
                }
            },
        );
    }
    if !app.node.notices.set_target(rev, key, data.enable) {
        return fail(StatusCode::CONFLICT, STALE);
    }
    ops.record(format!("服务 · {label} · {}", data.unit), true);
    app.node.notices.flush(&app.node.records).await;
    Redirect::to(ROUTE).into_response()
}
