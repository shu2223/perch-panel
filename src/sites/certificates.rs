//! Local, opt-in certificate checks. Site names never enter persisted notices.
//! A browser can ask to check only the current list of enabled managed sites.
use super::*;
use crate::host::unix_seconds;
use crate::ui::{date, layout};
use futures_util::{StreamExt, stream};
use std::time::{Duration, Instant};

const INTERVAL: u64 = 1800;
const RETRY: u64 = 300;
const FRESH: u64 = 3600;
const URL: &str = "/sites/certificates";

fn threshold(mode: Mode) -> u64 {
    match mode {
        Mode::Local => 2 * 3600,
        Mode::Public => 14 * 86400,
    }
}
fn rule(mode: Mode) -> &'static str {
    match mode {
        Mode::Local => "内部证书剩余 2 小时以内时提醒。",
        Mode::Public => "公网证书剩余 14 天以内时提醒。",
    }
}
#[derive(Clone, Copy, Debug, Default)]
struct Reading {
    expires: Option<u64>,
    failures: u8,
}
impl Reading {
    fn new(expires: Option<u64>, before: Option<&Reading>) -> Self {
        Self {
            expires,
            failures: if expires.is_some() {
                0
            } else {
                before.map_or(1, |r| r.failures.saturating_add(1))
            },
        }
    }
    fn issue(self, mode: Mode, now: u64) -> bool {
        self.expires
            .is_none_or(|end| end.saturating_sub(now) <= threshold(mode))
    }
    fn text(self, now: u64) -> String {
        let Some(end) = self.expires else {
            return "未能核实".into();
        };
        let left = end.saturating_sub(now);
        match left {
            0 => "已到期".into(),
            1..60 => "不足 1 分钟".into(),
            60..3600 => format!("剩余 {} 分钟", left / 60),
            3600..86400 => format!("剩余 {} 小时 {} 分钟", left / 3600, (left / 60) % 60),
            _ => format!("剩余 {} 天 {} 小时", left / 86400, (left / 3600) % 24),
        }
    }
}
#[derive(Default)]
struct Cache {
    version: Option<u64>,
    revision: u64,
    at: u64,
    rows: BTreeMap<String, Reading>,
    requested: bool,
    running: bool,
    last: Option<Instant>,
}
impl Cache {
    fn fresh(&self, doc: &Document, now: u64) -> bool {
        self.version == Some(doc.version) && self.at <= now && now - self.at <= FRESH
    }
    fn interval(&self) -> u64 {
        if self.rows.values().any(|r| r.expires.is_none()) {
            RETRY
        } else {
            INTERVAL
        }
    }
    fn due(&self, doc: &Document, auto: bool, revision: u64, now: u64) -> bool {
        self.requested
            || (auto
                && (self.revision != revision
                    || !self.fresh(doc, now)
                    || now.saturating_sub(self.at) >= self.interval()))
    }
    fn update(
        &mut self,
        doc: &Document,
        revision: u64,
        samples: BTreeMap<String, Option<u64>>,
        now: u64,
    ) {
        let relevant = self.version == Some(doc.version) && self.revision == revision;
        self.rows = samples
            .into_iter()
            .map(|(name, expiry)| {
                let last = if relevant { self.rows.get(&name) } else { None };
                (name, Reading::new(expiry, last))
            })
            .collect();
        self.version = Some(doc.version);
        self.revision = revision;
        self.at = now;
        self.last = Some(Instant::now());
    }
    fn observe(&self, notices: &crate::notify::Notices, mode: Mode) {
        if self.rows.is_empty() {
            notices.certificate_result(self.revision, None);
        } else if self
            .rows
            .values()
            .any(|r| r.issue(mode, self.at) && (r.expires.is_some() || r.failures >= 2))
        {
            notices.certificate_result(self.revision, Some(true));
        } else if self.rows.values().all(|r| r.expires.is_some()) {
            notices.certificate_result(self.revision, Some(false));
        }
    }
}
#[derive(Default)]
pub(super) struct Monitor {
    cache: RwLock<Cache>,
    pub(super) wake: tokio::sync::Notify,
}

pub(crate) fn start(app: &App) {
    let Ok(mgr) = manager(app) else {
        return;
    };
    if mgr.backend.is_none() {
        return;
    }
    let node = app.node.clone();
    tokio::spawn(async move {
        let watch = &mgr.monitor;
        loop {
            let doc = mgr.history.read().unwrap().current.clone();
            let (enabled, revision) = node.notices.certificate_settings();
            let run = {
                let mut cache = watch.cache.write().unwrap();
                if cache.due(&doc, enabled, revision, unix_seconds()) {
                    cache.requested = false;
                    cache.running = true;
                    true
                } else {
                    false
                }
            };
            if run {
                // The configured names were validated by Policy. Repeat the
                // check here before scheduling local OpenSSL processes.
                let backend = mgr.backend.as_ref().unwrap();
                let domains: Vec<_> = doc
                    .sites
                    .iter()
                    .filter(|(d, s)| s.enabled && mgr.policy.validate(d, s.port).is_ok())
                    .map(|(d, _)| d.clone())
                    .collect();
                let report = stream::iter(domains)
                    .map(|name| async move {
                        let value = backend.certificate(doc.mode, &name).await;
                        (name, value)
                    })
                    .buffer_unordered(2)
                    .collect::<BTreeMap<_, _>>()
                    .await;
                let history = mgr.history.read().unwrap();
                let mut cache = watch.cache.write().unwrap();
                cache.running = false;
                if history.current.version == doc.version
                    && node.notices.certificate_settings().1 == revision
                {
                    cache.update(&doc, revision, report, unix_seconds());
                    if enabled {
                        cache.observe(&node.notices, doc.mode);
                    }
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(30), watch.wake.notified()).await;
        }
    });
}
impl Sites {
    pub(crate) fn configured(&self) -> bool {
        matches!(self.inner, Ok(Some(_)))
    }
    pub(crate) fn reminder(&self, automatic: bool) -> Markup {
        let Ok(Some(mgr)) = &self.inner else {
            return html! {};
        };
        let history = mgr.history.read().unwrap();
        let doc = &history.current;
        let cache = mgr.monitor.cache.read().unwrap();
        let now = unix_seconds();
        if !cache.fresh(doc, now) {
            if !automatic || cache.version != Some(doc.version) || cache.rows.is_empty() {
                return html! {};
            }
            return html! {div.warn{(icon("alert"))"网站证书检查结果已过期。" a.more href=(URL){"查看证书"(icon("right"))}}};
        }
        let count = cache
            .rows
            .values()
            .filter(|r| r.issue(doc.mode, now))
            .count();
        html! {
            @if count>0{
                div.warn{(icon("alert"))(count)" 个网站的证书临近到期或未能核实。"
                    a.more href=(URL){"查看证书"(icon("right"))}
                }
            }
        }
    }
}

pub(super) async fn index(State(app): State<App>) -> Response {
    let mgr = match manager(&app) {
        Ok(m) => m,
        Err(msg) => return problem(&app, msg),
    };
    let (automatic, revision) = app.node.notices.certificate_settings();
    let history = mgr.history.read().unwrap();
    let doc = &history.current;
    let cache = mgr.monitor.cache.read().unwrap();
    let fresh = cache.fresh(doc, unix_seconds());
    let busy = cache.running
        || cache.requested
        || (automatic
            && !app.demo()
            && (cache.version != Some(doc.version) || cache.revision != revision));
    let now = unix_seconds();
    let count = doc.sites.values().filter(|s| s.enabled).count();
    let mut rows: Vec<_> = doc
        .sites
        .iter()
        .filter(|(_, s)| s.enabled)
        .map(|(name, _)| {
            (
                name,
                if fresh {
                    cache.rows.get(name).copied()
                } else {
                    None
                },
            )
        })
        .collect();
    rows.sort_by_key(|(_, r)| r.and_then(|r| r.expires));
    let hidden = html! {
        input type="hidden" name="stamp" value=(doc.version);
        input type="hidden" name="revision" value=(revision);
    };
    let refresh = if busy {
        Some(3)
    } else if automatic {
        Some(60)
    } else {
        None
    };
    layout(app.demo(),"sites","证书检查",refresh,html!{
        div.row.title{h1{"证书检查"}div.buttons{
            a.control href="/sites"{(icon("back"))"网站管理"}
            @if count>0{
                form method="post" action=(URL){(hidden)
                    button.primary name="stage" value="check" disabled[busy]{(icon("refresh"))(if busy{"检查中"}else{"立即检查"})}
                }
            }
        }}
        section.panel.os-panel{
            div.row.os-head{h2{"已启用网站 · "(count)}
                @if fresh{span.muted{"最近检查 "(date(cache.at))}}
            }
            @if count==0{p.muted{"暂无已启用的网站。停用的网站不参加检查。"}}
            @else if busy{p.hint{"正在检查本机证书，完成后自动刷新。"}}
            @else if !fresh{
                @if cache.version==Some(doc.version){p.warn{"上次结果已过期，请重新检查。"}}
                @else{p.muted{"当前配置还没有检查结果。"}}
            }
            @for (name,reading) in rows{
                a.item href=(format!("/sites/view/{name}")){
                    div.appname{b{(name)}small{
                        @if let Some(end)=reading.and_then(|r|r.expires){"到期 "(date(end))}
                        @else if reading.is_some(){"请核对网站服务、证书、域名和 OpenSSL"}
                        @else{"等待检查"}
                    }}
                    @if let Some(r)=reading{
                        span.status.caution[r.issue(doc.mode,now)]{i{}(r.text(now))}
                    }
                    (icon("right"))
                }
            }
            p.muted{"仅连接服务器本机的 HTTPS 端口，检查域名、证书链和到期时间。不会向上游发出 HTTP 请求。外部访问和应用状态需另行确认。"}
        }
        section.panel.os-panel{
            div.row.os-head{h2{"定时检查与提醒"}span.status.idle[!automatic]{i{}(if automatic{"已开启"}else{"未开启"})}}
            p.muted{"开启后约每 30 分钟检查一次。"(rule(doc.mode))"未能核实的站点约 5 分钟后复查，连续两次失败时提醒。所有已启用网站恢复正常后发送恢复消息。"}
            p.muted{"通过消息通知汇总提醒，已配置的 Webhook 也会收到消息。通知不包含域名。仅手动检查时，结果在本机页面显示。"}
            (app.node.records.certificates.note())
            div.buttons{
                form method="post" action=(URL){(hidden)
                    button.control name="stage" value=(if automatic{"disable"}else{"enable"}){(if automatic{"关闭定时检查"}else{"开启定时检查"})}
                }
                a.more href="/notifications"{"消息通知"(icon("right"))}
            }
        }
    }).into_response()
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Check,
    Enable,
    Disable,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FormData {
    stamp: u64,
    revision: u64,
    stage: Action,
    confirm: Option<String>,
}
pub(super) async fn action(State(app): State<App>, Form(form): Form<FormData>) -> Response {
    let mgr = match manager(&app) {
        Ok(m) => m,
        Err(msg) => return problem(&app, msg),
    };
    let doc = mgr.history.read().unwrap().current.clone();
    let (automatic, revision) = app.node.notices.certificate_settings();
    if form.stamp != doc.version || form.revision != revision {
        return problem(&app, STALE);
    }
    let enabling = form.stage == Action::Enable;
    let manual = form.stage == Action::Check;
    if !manual && enabling == automatic {
        return problem(&app, STALE);
    }
    if !manual && form.confirm.as_deref() != Some("yes") {
        let title = if enabling {
            "开启定时检查"
        } else {
            "关闭定时检查"
        };
        return render(
            &app,
            title,
            html! {
                section.panel.narrow{
                    h1{(title)}
                    @if enabling{
                        p{"每 30 分钟检查当前和以后启用的网站。"(rule(doc.mode))"遇到无法核实的证书会复查，连续两次失败时提醒。"}
                        p.warn{"提醒会进入消息通知。若已配置 Webhook，提醒及恢复消息也会发到该渠道。消息不含域名。"}
                        @if !app.node.records.certificates.enabled(){p.muted{"当前仅在内存中生效，面板重启后自动关闭。"}}
                    }@else{
                        p{"停止后续定时检查和未发送的证书提醒。已发出的消息不会撤回，正在执行的检查可能继续完成。"}
                    }
                    form.buttons method="post" action=(URL){
                        input type="hidden" name="stamp" value=(doc.version);
                        input type="hidden" name="revision" value=(revision);
                        input type="hidden" name="stage" value=(if enabling{"enable"}else{"disable"});
                        a.control href=(URL){"取消"}
                        button.primary name="confirm" value="yes"{"确认"(title)}
                    }
                }
            },
        );
    }
    if manual && (!doc.sites.values().any(|s| s.enabled) || form.confirm.is_some()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let _guard = match mgr.write.try_lock() {
        Ok(g) => g,
        Err(_) => return problem(&app, BUSY),
    };
    if mgr.history.read().unwrap().current.version != doc.version
        || app.node.notices.certificate_settings().1 != revision
    {
        return problem(&app, STALE);
    }
    if !manual {
        if !app.node.notices.set_certificates(revision, enabling) {
            return problem(&app, STALE);
        }
        app.node.notices.flush(&app.node.records).await;
        let failed = matches!(
            app.node.records.certificates.status(),
            crate::panel::records::Status::Invalid
        );
        app.node.ops.record(
            if enabling {
                "网站 · 开启证书提醒".into()
            } else {
                "网站 · 关闭证书提醒".into()
            },
            !failed,
        );
        if failed {
            mgr.monitor.wake.notify_one();
            return problem(
                &app,
                "证书提醒设置已在本次运行生效，但未能保存。重启后可能恢复上次设置，请检查本机记录目录。",
            );
        }
    }
    if manual || enabling {
        let mut cache = mgr.monitor.cache.write().unwrap();
        if app.demo() {
            let now = unix_seconds();
            let rows = doc
                .sites
                .iter()
                .filter(|(_, site)| site.enabled)
                .map(|(domain, _)| (domain.clone(), Some(now + 8 * 3600)))
                .collect();
            cache.update(&doc, app.node.notices.certificate_settings().1, rows, now);
        } else if manual && !cache.running && !cache.requested {
            if cache.version == Some(doc.version)
                && cache
                    .last
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(10))
            {
                return problem(&app, "刚完成检查，请等待 10 秒再试。");
            }
            cache.requested = true;
        }
    }
    mgr.monitor.wake.notify_one();
    Redirect::to(URL).into_response()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SiteCheck {
    Disabled,
    Invalid,
    Configured {
        enabled: usize,
        local: bool,
        automatic: bool,
        running: bool,
        problems: Option<usize>,
    },
}
impl Sites {
    pub(crate) fn inspection(&self, settings: (bool, u64)) -> SiteCheck {
        let mgr = match &self.inner {
            Ok(None) => return SiteCheck::Disabled,
            Err(_) => return SiteCheck::Invalid,
            Ok(Some(mgr)) => mgr,
        };
        let doc = &mgr.history.read().unwrap().current;
        let cache = mgr.monitor.cache.read().unwrap();
        let now = unix_seconds();
        let enabled = doc.sites.values().filter(|s| s.enabled).count();
        let problems =
            (cache.fresh(doc, now) && cache.revision == settings.1 && cache.rows.len() == enabled)
                .then(|| {
                    cache
                        .rows
                        .values()
                        .filter(|r| r.issue(doc.mode, now))
                        .count()
                });
        SiteCheck::Configured {
            enabled,
            local: matches!(doc.mode, Mode::Local),
            automatic: settings.0,
            running: cache.running || cache.requested,
            problems,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn one(end: Option<u64>) -> BTreeMap<String, Option<u64>> {
        BTreeMap::from([("app.localhost".to_string(), end)])
    }
    #[test]
    fn reminders_use_the_mode_and_report_unavailable_time_honestly() {
        let now = 1000;
        let local = Reading::new(Some(now + 7200), None);
        assert!(local.issue(Mode::Local, now));
        assert!(!local.issue(Mode::Local, now - 1));
        let public = Reading::new(Some(now + 14 * 86400), None);
        assert!(public.issue(Mode::Public, now));
        assert!(!public.issue(Mode::Public, now - 1));
        assert!(!public.issue(Mode::Local, now));
        assert_eq!(Reading::default().text(now), "未能核实");
        assert_eq!(public.text(now), "剩余 14 天 0 小时");
        assert_eq!(local.text(now + 7190), "不足 1 分钟");
        assert_eq!(local.text(now + 7200), "已到期");
    }
    #[test]
    fn retries_require_the_same_site_revision_and_discard_stale_observations() {
        let mut cache = Cache::default();
        let mut doc = Document::new(Mode::Local);
        assert!(!cache.due(&doc, false, 0, 1));
        assert!(cache.due(&doc, true, 1, 1));
        cache.update(&doc, 1, one(None), 10);
        assert_eq!(cache.rows["app.localhost"].failures, 1);
        assert!(!cache.due(&doc, true, 1, 309));
        assert!(cache.due(&doc, true, 1, 310));
        cache.update(&doc, 1, one(None), 310);
        assert_eq!(cache.rows["app.localhost"].failures, 2);
        assert!(!cache.fresh(&doc, 309));
        assert!(!cache.fresh(&doc, 3911));
        doc.version = doc.version.wrapping_add(1);
        assert!(!cache.fresh(&doc, 310));
        cache.update(&doc, 1, one(None), 320);
        assert_eq!(cache.rows["app.localhost"].failures, 1);
        cache.update(&doc, 2, one(None), 330);
        assert_eq!(cache.rows["app.localhost"].failures, 1);
        cache.update(&doc, 2, one(Some(45000)), 340);
        assert_eq!(cache.rows["app.localhost"].failures, 0);
        assert!(!cache.due(&doc, true, 2, 2139));
        assert!(cache.due(&doc, true, 2, 2140));
        assert!(!cache.due(&doc, false, 3, 5000));
        cache.requested = true;
        assert!(cache.due(&doc, false, 3, 5000));
    }
}
