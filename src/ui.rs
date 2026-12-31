use crate::{
    Options, Reading, charts,
    history::History,
    host::{Host, Point},
};
use axum::response::Html;
use maud::{DOCTYPE, Html as Markup, html};

pub fn icon(key: &str) -> Markup {
    let path = match key {
        "folder" => "M3 5h7l2 2h9v13H3zM3 10h18",
        "file" => "M5 3h9l5 5v13H5zM14 3v6h5M9 13h6M9 17h4",
        "search" => "M17 10A7 7 0 1 1 3 10a7 7 0 0 1 14 0Zm-2 5 6 6",
        "close" => "m5 5 14 14M5 19 19 5",
        "monitor" => "M4 3h16a2 2 0 0 1 2 2v11H2V5a2 2 0 0 1 2-2Zm8 13v5m-5 0h10",
        "sun" => {
            "M17 12a5 5 0 1 1-10 0 5 5 0 0 1 10 0ZM12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5"
        }
        "moon" => "M20.7 14A9 9 0 0 1 10 3.3 9 9 0 1 0 20.7 14ZM18 2v6m-3-3h6",
        "chevron" => "m5 9 7 7 7-7",
        "one" => "M3 3h18v7H3zM3 14h18v7H3z",
        "kernel" => "M6 4h12v16H6zM9 8h6m-6 4h6m-6 4h3M3 7h3m-3 5h3m-3 5h3M18 7h3m-3 5h3m-3 5h3",
        "history" => "M3 10A9 9 0 1 1 4 16M3 4v6h6M12 7v5l3 2",
        "home" => "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z",
        "box" => "m12 2 9 5v10l-9 5-9-5V7zM3 7l9 5 9-5M12 12v10M7.5 4.5l9 5",
        "k8s" => {
            "M12 2 20 6 22 14 16.5 21H7.5L2 14 4 6Z M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0ZM12 9V5m2.4 5.1 3-2.4m-2.5 5 3.7.8m-5.3 1.2 1.7 3.5m-4.3-3.5L9 18.2m.1-5.5-3.7.8m4.2-3.4-3-2.4"
        }
        "server" => {
            "M4 3h16a1 1 0 0 1 1 1v6H3V4a1 1 0 0 1 1-1ZM3 14h18v6a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1ZM6 6.5h1m-1 11h1"
        }
        "cpu" => "M5 5h14v14H5zM9 9h6v6H9zM9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3m14-6h3m-3 6h3",
        "memory" => "M2 6h20v12H2zM6 10v3m4-3v3m4-3v3m4-3v3M6 18v2m4-2v2m4-2v2m4-2v2",
        "disk" => "M2 13l3.2-9h13.6l3.2 9v7H2zM2 13h20m-16 3.5h.2m3.8 0h.2",
        "network" => "M3 12h4l3-9 4 18 3-9h4",
        "web" => {
            "M21.5 12A9.5 9.5 0 1 1 2.5 12a9.5 9.5 0 1 1 19 0M3 12h18M12 2.5q-8 9.5 0 19 8-9.5 0-19"
        }
        "rss" => "M4 4a16 16 0 0 1 16 16M4 10a10 10 0 0 1 10 10M6 18a1 1 0 1 1-2 0 1 1 0 1 1 2 0",
        "refresh" => "M20 10a8 8 0 0 0-14-4L3 9m0-5v5h5m-4 5a8 8 0 0 0 14 4l3-3m0 5v-5h-5",
        "check" => "m4 12 5 5L20 6",
        "clock" => "M21.5 12A9.5 9.5 0 1 1 2.5 12a9.5 9.5 0 1 1 19 0M12 7v5l3 2",
        "pause" => "M8 5v14m8-14v14",
        "play" => "M6 4l13 8-13 8z",
        "down" => "M12 4v16m-7-7 7 7 7-7",
        "up" => "M12 20V4m-7 7 7-7 7 7",
        "right" => "m9 5 7 7-7 7",
        "back" => "M20 12H4m7-7-7 7 7 7",
        "list" => "M3 5h3v3H3zM3 12h3v3H3zM3 19h3m4-12.5h11M10 13.5h11M10 19h11",
        "exit" => "M10 4H4v16h6m-1-8h12m-5-5 5 5-5 5",
        "plus" => "M4 12h16M12 4v16",
        "lock" => "M5 10h14v11H5zM8 10V7a4 4 0 0 1 8 0v3m-4 5v2",
        _ => "M12 9v4m0 3h.01M2 21 12 3l10 18z",
    };
    html! {svg class="icon" aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"{path d=(path){}}}
}

fn brand() -> Markup {
    html! {a.brand href="/" aria-label="Perch 主机概览"{"Perch"}}
}
fn light() -> bool {
    crate::auth::LIGHT.try_with(|v| *v).unwrap_or(false)
}
fn doc(title: &str, refresh: Option<u8>, body: Markup) -> Html<String> {
    Html(
        html! {
            (DOCTYPE)
            html.light[light()] lang="zh-CN"{
                head{
                    meta charset="utf-8";
                    meta name="viewport" content="width=device-width,initial-scale=1";
                    @if let Some(seconds)=refresh {meta http-equiv="refresh" content=(seconds);}
                    title {(title)" · Perch"}
                    link rel="icon" href="data:,";
                    link rel="stylesheet" href=(concat!("/style.css?v=",env!("CARGO_PKG_VERSION"),"-nav4"));
                }
                body {(body)}
            }
        }
        .into_string(),
    )
}

pub fn page(demo: bool, section: &str, title: &str, live: bool, content: Markup) -> Html<String> {
    layout(demo, section, title, live.then_some(30), content)
}
pub(crate) fn layout(
    demo: bool,
    section: &str,
    title: &str,
    refresh: Option<u8>,
    content: Markup,
) -> Html<String> {
    let query = crate::navigation::term();
    let content = crate::fleet_demo::scoped(html! {
        @if section!="search" && let Some(q)=&query{
            a.return-link href=(format!("/search?q={}",crate::ops::encode(q))){"← 返回搜索结果"}
        }
        (crate::navigation::secondary())
        (crate::navigation::risk_note())
        (content)
    });
    shell(
        demo,
        section,
        title,
        refresh,
        crate::fleet_demo::scoped(crate::navigation::tree()),
        content,
    )
}

pub(crate) fn fleet_page(title: &str, tree: Markup, content: Markup) -> Html<String> {
    shell(true, "fleet", title, None, tree, content)
}

pub(crate) fn shell(
    demo: bool,
    section: &str,
    title: &str,
    refresh: Option<u8>,
    tree: Markup,
    content: Markup,
) -> Html<String> {
    let theme = if light() {
        "切换深色"
    } else {
        "切换浅色"
    };
    let query = crate::navigation::term();
    let target = crate::fleet_demo::target();
    let global = section == "fleet";
    let managed = crate::fleet::managed();
    let many = global || target.is_some() || managed;
    let host = crate::fleet::remote_name().unwrap_or_else(crate::navigation::hostname);
    let identity = html! {span.host-name{(&host)}@if crate::fleet::remote_name().is_none() && crate::fleet_demo::center(){span.role-tag{"管理中心"}}@else{span.agent-role{"Agent"}}};
    doc(
        title,
        refresh,
        html! {
            a.skip href="#workspace"{"跳至正文"}
            header.mast{
                a.brand href=(if many{"/fleet"}else{"/"}) aria-label="Perch 首页"{"Perch"}
                button.open-tree popovertarget="panel-tree"{"目录"}
                @if !global{
                    @if target.is_some(){
                        button.host-identity popovertarget="host-picker" title="切换服务器"{(identity)(icon("chevron"))}
                        (crate::fleet_demo::switcher())
                    }@else{div.host-identity{(identity)}}
                    (crate::access::mast())
                }
                @if global && title!="服务器" {
                    form.global-search action="/fleet/servers" method="get" role="search"{
                        input type="search" name="q" placeholder="搜索服务器、分组或连接状态" aria-label="查找服务器" maxlength="64";
                        button aria-label="搜索"{(icon("search"))}
                    }
                }@else if section!="search" && !global{
                    form.global-search action=(crate::fleet::search_url()) method="get" role="search"{
                        input name="q" type="search" value=(query.as_deref().unwrap_or("")) placeholder="搜索功能、进程或容器" aria-label="搜索功能、指标、进程或容器" maxlength="64";
                        button aria-label="搜索"{(icon("search"))}
                    }
                }
                div.mast-actions{
                    @if demo{
                        span.preview-label title="演示模式 · 不连接真实主机、Docker 或 Kubernetes"{"模拟数据"}
                        form method="post" action=(if many{"/scenario/single"}else{"/scenario/multi"}){
                            button.scenario{(if many{"切到单机演示"}else{"切到多机演示"}) (icon("right"))}
                        }
                    }
                    form method="post" action="/theme"{button title=(theme) aria-label=(theme){(icon(if light(){"moon"}else{"sun"}))}}
                    @if !demo {form method="post" action="/logout"{button{"退出登录"}}}
                }
            }
            @let nav=html!{
                @if !global && (managed || target.is_some()){a.fleet-back href="/fleet"{(icon("back"))"群集概览"}}
                (tree)
            };
            div id="panel-tree" popover="auto" aria-label="管理目录"{
                div.row{h2{"目录"}button popovertarget="panel-tree" popovertargetaction="hide" autofocus{"关闭"}}
                (&nav)
            }
            div.workspace{
                aside.rail{(nav)}
                main id="workspace" tabindex="-1"{(content)}
            }
        },
    )
}

pub fn login(error: &str, account: bool) -> Html<String> {
    doc(
        "登录",
        None,
        html! {main.login{
            section.panel{
                (brand())
                h1{"登录服务器"}
                @if account{
                    p.muted{"请使用面板管理员账号。忘记密码请在服务器上离线恢复。"}
                }@else{
                    p.muted{"使用访问密钥登录后，前往「登录与安全」设置管理员账号密码。"}
                }
                form method="post" action="/login"{
                    @if account{
                        label for="username" {"用户名"}
                        input id="username" name="username" autocomplete="username" required maxlength="32";
                        label for="password" {"密码"}
                        input id="password" type="password" name="password" autocomplete="current-password" required;
                    }@else{
                    label for="token" {"访问密钥"}
                    input id="token" type="password" autocomplete="current-password" required name="token" maxlength="128";
                    }
                    @if !error.is_empty(){p.warn{(error)}}
                    button.primary{(icon("lock")) "登录"}
                }
            }
        }},
    )
}

fn units(n: u64) -> (f64, &'static str) {
    let mut v = n as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if v < 1024.0 {
            return (v, unit);
        }
        v /= 1024.0;
    }
    (v, "PiB")
}
pub fn size(n: u64) -> String {
    let (value, suffix) = units(n);
    if value >= 100.0 || value.fract() == 0.0 {
        format!("{value:.0} {suffix}")
    } else {
        format!("{value:.1} {suffix}")
    }
}
pub(crate) fn uptime(t: u64) -> String {
    match t {
        0 => "暂不可用".into(),
        1..=59 => format!("{t} 秒"),
        60..=3599 => format!("{} 分钟", t / 60),
        3600..=86399 => format!("{} 小时 {} 分钟", t / 3600, t % 3600 / 60),
        _ => format!("{} 天 {} 小时", t / 86400, t % 86400 / 3600),
    }
}
pub(crate) fn date(epoch: u64) -> String {
    i64::try_from(epoch)
        .ok()
        .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t).ok())
        .map(|dt| {
            format!(
                "{} {:02}:{:02}:{:02} UTC",
                dt.date(),
                dt.hour(),
                dt.minute(),
                dt.second()
            )
        })
        .unwrap_or_else(|| "时间未知".into())
}
pub fn clock(sec: u64) -> String {
    format!(
        "{:02}:{:02}:{:02} UTC",
        sec / 3600 % 24,
        sec / 60 % 60,
        sec % 60
    )
}
fn percent(used: u64, total: u64) -> Option<f32> {
    (total != 0).then(|| 100. * used as f32 / total as f32)
}
#[derive(Debug, PartialEq)]
pub(crate) struct Warning {
    pub(crate) text: String,
    pub(crate) link: &'static str,
    label: &'static str,
}
pub(crate) fn warning(h: &Host, limits: crate::notify::Limits) -> Option<Warning> {
    if percent(h.disk_used, h.disk_total).is_some_and(|p| p >= f32::from(limits.disk)) {
        return Some(Warning {
            text: format!(
                "系统盘使用率达到 {}%，剩余 {}。请检查日志、备份和未使用的文件。",
                limits.disk,
                size(h.disk_total.saturating_sub(h.disk_used))
            ),
            link: "/system/storage",
            label: "分析磁盘",
        });
    }
    let sustained = |metric: fn(&Point) -> f32, limit: u8| {
        h.history.len() >= 11
            && h.history
                .iter()
                .rev()
                .take(11)
                .all(|p| !p.previous && metric(p) >= f32::from(limit))
            && h.history[h.history.len() - 11..]
                .windows(2)
                .all(|w| w[1].epoch.saturating_sub(w[0].epoch) <= 10)
    };
    if sustained(|p| p.memory, limits.memory) {
        return Some(Warning {
            text: format!(
                "内存占用连续 30 秒达到 {}% 以上，请检查占用较高的进程。",
                limits.memory
            ),
            link: "/system/processes?sort=memory",
            label: "查看进程",
        });
    }
    if sustained(|p| p.cpu, limits.cpu) {
        return Some(Warning {
            text: format!("CPU 占用连续 30 秒达到 {}% 以上。", limits.cpu),
            link: "/system/processes",
            label: "查看进程",
        });
    }
    None
}

impl Options {
    pub fn minutes(&self) -> usize {
        self.span
            .filter(|n| matches!(n, 1 | 3 | 5 | 15 | 30 | 60))
            .unwrap_or(60)
    }
    pub fn single(&self) -> bool {
        self.cols == Some(1)
    }
    fn paused(&self) -> bool {
        self.pause == Some(1)
    }
    pub fn term(&self) -> &str {
        self.filter.as_deref().unwrap_or_default().trim()
    }
    pub fn fields(&self) -> Markup {
        html! {
            input type="hidden" name="span" value=(self.minutes());
            input type="hidden" name="pause" value=(u8::from(self.paused()));
            input type="hidden" name="cols" value=(if self.single(){1}else{2});
        }
    }
    fn href(&self, minutes: usize, single: bool, paused: bool, include_filter: bool) -> String {
        let mut url = format!(
            "/?span={minutes}&cols={}&pause={}",
            if single { 1 } else { 2 },
            u8::from(paused)
        );
        if include_filter && !self.term().is_empty() {
            url.push_str("&filter=");
            url.extend(form_urlencoded::byte_serialize(self.term().as_bytes()));
        }
        url
    }
    pub fn link(&self, with_filter: bool) -> String {
        self.href(self.minutes(), self.single(), self.paused(), with_filter)
    }
}
fn status(view: &Reading, limits: crate::notify::Limits) -> Markup {
    let h = &view.host;
    let text = if view.sampled.elapsed().as_secs() > 10 {
        "数据过期"
    } else if warning(h, limits).is_some() {
        "需要关注"
    } else if !h.ready {
        "采样中"
    } else if h.cores == 0 || h.disk_total == 0 || h.mem_total == 0 || !h.net_available {
        "部分数据缺失"
    } else {
        "主机资源正常"
    };
    html! {span.status.caution[text!="主机资源正常"]{i{}(text)}}
}
fn container_status(data: &History, now: u64) -> Markup {
    let Some(sample) = data.samples.back() else {
        return html! {};
    };
    if data.latest(now).is_none() {
        return html! {a href="/docker" {(icon("box"))"容器状态未知"}};
    }
    let c = &sample.counts;
    html! {
        a href="/docker" title="查看全部容器，运行状态不代表网站可用"{
            (icon("box")) "容器 " (c.running) "/" (c.total) " 运行中"
        }
        @if let Some((id,name,reason))=&c.first {
            a.status.caution href=(format!("/docker/c/{id}?tab=logs")) title="查看容器日志" {
                i{} span.taskname{ (name) " " (reason) @if c.attention>1 {" · 共 " (c.attention) " 项需关注"} }
            }
        }
    }
}
fn sampling_note(data: &History, now: u64, show_link: bool) -> Markup {
    if data.latest(now).is_none() {
        if data.samples.is_empty() && data.error.is_none() {
            return html! {};
        }
        return html! { div.warn{(icon("alert"))
            span{
                "Docker 采样中断。容器数量未知。"
                @match data.error {
                    Some(issue) => {(issue.message())}
                    None => {"容器列表已过期。"}
                }
                @if let Some(last)=data.samples.back() {"上次获取于 "(date(last.epoch))"。旧图表仅供参考。"}
            }
            a.more href="/docker"{"检查 Docker"(icon("right"))}
        }};
    }
    let Some(last) = data.samples.back() else {
        return html! {};
    };
    let failed = last.entries.iter().filter(|e| e.issue.is_some()).count();
    if failed == 0 {
        return html! {};
    }
    let slow = last
        .entries
        .iter()
        .filter(|e| matches!(e.issue, Some(crate::container_history::StatsIssue::Timeout)))
        .count();
    html! {
        div.warn{
            (icon("alert"))
            span{"容器状态已更新，"(failed)" / "(last.entries.len())" 个容器缺少资源统计。"
                @if slow>0{(slow)" 个超时。"}"下次采样时重试。"}
            @if show_link {a.more href="/systems"{"查看明细"(icon("right"))}}
        }
    }
}
fn time_name(n: usize) -> String {
    if n == 60 {
        "1 小时".into()
    } else {
        format!("{n} 分钟")
    }
}
fn tools(opt: &Options) -> Markup {
    let pause = if opt.paused() {
        "恢复自动刷新"
    } else {
        "暂停自动刷新，每 30 秒刷新一次"
    };
    let layout = if opt.single() {
        "双列布局"
    } else {
        "单列布局"
    };
    html! {div.time-tools{
        a.control.square href=(opt.href(opt.minutes(),opt.single(),!opt.paused(),true)) title=(pause) aria-label=(pause){(icon(if opt.paused(){"play"}else{"pause"}))}
        details.range{
            summary.control{(icon("history"))(time_name(opt.minutes()))(icon("chevron"))}
            div.menu{
                @for n in [1,3,5,15,30,60]{
                    a.selected[n==opt.minutes()] href=(opt.href(n,opt.single(),opt.paused(),true)){(time_name(n))}
                }
            }
        }
        a.control.square.layout href=(opt.href(opt.minutes(),!opt.single(),opt.paused(),true)) title=(layout) aria-label=(layout){(icon(if opt.single(){"home"}else{"one"}))}
    }}
}
pub(crate) fn blocks(percent: f64, width: usize) -> Markup {
    let filled = (percent.clamp(0., 100.) * width as f64 / 100.).round() as usize;
    html! {span.blocks aria-hidden="true"{b{("█".repeat(filled))}("░".repeat(width-filled))}}
}

fn meter(name: &str, id: &str, value: Option<f32>, detail: Markup) -> Markup {
    html! {
        a.reading href=(format!("#{id}")){
            span{(name)}
            @if let Some(v)=value.filter(|v|v.is_finite()){
                span.gauge{(blocks(v.into(),28)) (format!("{v:02.0}%"))}
            }@else{span.gauge{"数据不足"}}
            span{(detail)}
        }
    }
}

fn overview(h: &Host) -> Markup {
    let rate = |n| {
        if h.net_available && h.ready {
            format!("{}/s", size(n))
        } else {
            "暂无数据".into()
        }
    };
    let capacity = |used: u64, total: u64, available: &str| {
        html! { @if total>0 {
            "已用 "(size(used))" / "(size(total))
            small{(available)" "(size(total.saturating_sub(used)))}
        }}
    };
    html! {
        div.overview{
            section{
                div.row{h2{"资源使用率"}button popovertarget="metrics-help"{"怎么看这些数据？"}}
                (meter("CPU","cpu",(h.ready && h.cores>0).then_some(h.cpu),html!{@if h.cores>0{"共 "(h.cores)" 核"}}))
                (meter("内存","memory",percent(h.mem_used,h.mem_total),capacity(h.mem_used,h.mem_total,"可用")))
                (meter("系统盘","disk",percent(h.disk_used,h.disk_total),capacity(h.disk_used,h.disk_total,"剩余")))
            }
            section{
                div.row{h2{"网络流量"}a href="/system/network"{"查看端口 →"}}
                a.reading href="#network"{span{"下载"}span{(rate(h.rx))}}
                a.reading href="#network"{span{"上传"}span{(rate(h.tx))}}
                a.reading href="/system/services?state=failed"{span{"系统服务"}span{"排查失败项 →"}}
            }
        }
        div id="metrics-help" popover="auto" aria-label="资源使用说明"{
            div.row{h2{"资源使用率怎么看？"}button popovertarget="metrics-help" popovertargetaction="hide" autofocus{"[ 关闭 ]"}}
            p{"点击指标可查看对应曲线。短暂升高很常见，先看高占用持续多久，再看网站是否变慢。"}
            p{"CPU 表示所有核心合计用了多少计算能力。内存紧张时，可以对照进程用量找原因。"}
            p{"系统盘显示已用、总容量和剩余空间。空间快用完时，先查哪个目录增长最快，再决定怎么处理。"}
            p{"曲线下方的平均值和峰值只统计所选时段的有效采样。要找出短时高峰，可以暂停刷新，再按峰值时间对照日志。时间统一按 UTC 显示。"}
            div.suggestions{a href="/system/processes"{"查看进程"}a href="/system/storage"{"分析磁盘"}}
        }
    }
}

pub fn dashboard(
    view: &Reading,
    data: &History,
    demo: bool,
    opt: Options,
    health: Markup,
    limits: crate::notify::Limits,
) -> Html<String> {
    let h = &view.host;
    let old = view.sampled.elapsed().as_secs() > 10;
    let alert = if old {
        Some(Warning {
            text: "采样中断，当前显示上一次的数据。请检查面板进程。".into(),
            link: "/system/logs?scope=user&unit=perch-panel.service",
            label: "查看面板日志",
        })
    } else {
        warning(h, limits)
    };
    let now = clock(view.epoch);
    let current = crate::host::unix_seconds();
    let refresh = if opt.paused() {
        None
    } else if (!h.ready || h.history.len() < 2) && !old {
        Some(3)
    } else {
        Some(30)
    };
    layout(
        demo,
        "home",
        "主机概览",
        refresh,
        html! {
            section.panel.host{
                div.host-info{
                    div.vpn-heading{
                        h1{"主机概览" @if opt.paused(){span.frozen{"已暂停 · "(&now)}}}
                        a.control href=(crate::vpn::PATH) title="部署或管理 Shadowrocket 节点"{(icon("network"))"VPN 节点"}
                    }
                    div.details{
                        (status(view,limits))
                        (container_status(data,current))
                        a href="/system" title="系统信息"{(icon("monitor"))(&h.os)}
                        span{(icon("clock"))(uptime(h.uptime))}
                        span.kernel{(icon("kernel"))(&h.kernel)}
                        span.model title=(&h.cpu_model){(icon("cpu")) (if h.cpu_model.is_empty(){&h.arch}else{&h.cpu_model}) " · "(h.cores)" 核"}
                    }
                }
                (tools(&opt))
            }
            @if let Some(alert)=alert{
                div.warn{(icon("alert"))(alert.text) a.more href=(alert.link){(alert.label)(icon("right"))}}
            }
            (health)
            (sampling_note(data,current,true))
            (overview(h))
            (charts::grid(view,data,&opt))
            footer{
                span{"最近采样 " (now)}
                span{"主机 3 秒 · 容器 15 秒 · "(refresh.map_or("页面已暂停".into(), |s|format!("页面 {s} 秒刷新")))}
                a href="/system"{"系统信息"(icon("right"))}
            }
        },
    )
}

pub fn processes(h: &Host) -> Markup {
    html! {section.panel.tasks id="processes"{
        div.row{h2{"活跃进程"}a.back.muted href="/system/processes"{"全部 "(h.process_count)" 个"(icon("right"))}}
        table{
            thead{tr{th{"进程名"}th{"PID"}th{"CPU "(icon("down"))}th{"内存"}}}
            tbody{
                @for proc in h.processes.iter().take(5){
                    tr{
                        td title=(&proc.name){a.taskname.process-link href=(format!("/system/processes/{}",proc.pid)){(&proc.name)}}
                        td{(proc.pid)}
                        td{@if h.ready{(format!("{:.1}%",proc.cpu))}@else{"—"}}
                        td{(size(proc.memory))}
                    }
                }
            }
        }
        @if h.processes.is_empty(){p.muted{"暂无可用进程数据"}}
    }}
}

fn usage(value: Option<f32>) -> Markup {
    html! {
        @if let Some(p)=value{
            div.usage.caution[p>=65.].danger[p>=90.]{
                (blocks(p.into(),12))span{(format!("{p:.1}%"))}
            }
        }@else{"—"}
    }
}
pub fn systems(
    view: &Reading,
    data: &History,
    demo: bool,
    limits: crate::notify::Limits,
) -> Html<String> {
    let h = &view.host;
    let now = crate::host::unix_seconds();
    page(
        demo,
        "systems",
        "资源明细",
        false,
        html! {
            section.panel.fleet {
                div.row{
                    div{h1{"资源明细"}p.muted{"当前主机与运行中容器的最近采样。"}}
                    a.control href="/systems"{(icon("refresh")) "刷新"}
                }
                div.fleet-table{
                    div.fleet-row.keys{
                        @for (key,title) in [("server","主机"),("cpu","CPU"),("memory","内存"),("disk","磁盘"),("network","网络"),("clock","运行时长")]{
                            span{(icon(key))(title)}
                        }
                    }
                    a.fleet-row href="/"{
                        div{b{(&h.hostname)} (status(view,limits))}
                        div{small{"CPU"}(usage((h.ready&&h.cores>0).then_some(h.cpu)))}
                        div{small{"内存"}(usage(percent(h.mem_used,h.mem_total)))}
                        div{small{"磁盘"}(usage(percent(h.disk_used,h.disk_total)))}
                        div{small{"网络"} @if h.net_available&&h.ready{(size(h.rx.saturating_add(h.tx)))"/s"}@else{"—"}}
                        div{small{"运行时长"}(uptime(h.uptime))}
                        (icon("right"))
                    }
                }
            }
            (sampling_note(data,now,false))
            @if let Some(s)=data.latest(now).filter(|s|!s.entries.is_empty()){
                section.panel.fleet{
                    div.row{
                        div{h2{"运行中的容器"}p.muted{"按名称显示最多 12 个容器，资源占比按整机容量计算。"}}
                        a.control href="/docker"{"管理容器"(icon("right"))}
                    }
                    div.fleet-table{
                        div.fleet-row.keys.containers{
                            @for (key,title) in [("box","容器名称"),("cpu","CPU"),("memory","内存"),("disk","内存用量"),("network","网络收发")]{
                                span{(icon(key))(title)}
                            }
                        }
                        @for c in &s.entries{
                            a.fleet-row.containers href=(format!("/docker/c/{}",c.id)){
                                div{span.status.caution[c.issue.is_some()]{i{}(&c.name) @if let Some(issue)=c.issue{" · "(issue.label())}}}
                                div{small{"CPU"}(usage(c.cpu.filter(|_|h.cores>0).map(|v|v as f32/h.cores as f32)))}
                                div{small{"内存"}(usage(c.memory.and_then(|n|percent(n,h.mem_total))))}
                                div{small{"内存用量"}(c.memory.map_or("—".into(),size))}
                                div{small{"网络收发"}(c.network.map_or("—".into(),|n|format!("{}/s",size(n))))}
                                (icon("right"))
                            }
                        }
                    }
                }
            }
        },
    )
}
pub fn pair(title: &str, detail: impl maud::ToHtml) -> Markup {
    html! {div.pair{dt{(title)}dd{(detail)}}}
}
pub fn system(view: &Reading, demo: bool) -> Html<String> {
    let h = &view.host;
    let total = |n| {
        if h.net_available {
            size(n)
        } else {
            "—".into()
        }
    };
    let free = |available: u64, used| {
        if available > 0 {
            size(available.saturating_sub(used))
        } else {
            "—".into()
        }
    };
    page(
        demo,
        "server",
        "系统信息",
        false,
        html! {
            div.row.title{h1{"系统信息"}a.control href="/system"{(icon("refresh")) "刷新"}}

            div.columns {
                section.panel{h2{"主机"}dl{
                    (pair("名称",&h.hostname))(pair("操作系统",&h.os))(pair("内核",&h.kernel))
                    (pair("架构",&h.arch))(pair("运行时长",uptime(h.uptime)))(pair("采样时间",clock(view.epoch)))
                }a.more href="/system/maintenance"{(icon("refresh"))"系统维护与更新预览"}}
                section.panel{h2{"硬件与负载"}dl{
                    (pair("处理器",if h.cpu_model.is_empty(){"—"}else{&h.cpu_model}))
                    (pair("逻辑核心",h.cores))
                    (pair("平均负载",h.load.map_or("—".into(),|[a,b,c]|format!("{a:.2} / {b:.2} / {c:.2}（1、5、15 分钟）"))))
                    (pair("可用内存",free(h.mem_total,h.mem_used)))
                    (pair("系统盘挂载点",&h.mount))(pair("磁盘可用",free(h.disk_total,h.disk_used)))
                }}
                section.panel {h2{"累计网络流量"}dl{
                    (pair("已接收",total(h.rx_total)))(pair("已发送",total(h.tx_total)))
                }p.muted{"按当前网卡计数，排除回环和常见 Docker 虚拟接口。网卡重建或主机重启可能导致计数重置。"}a.more href="/system/network"{(icon("network"))"端口与分时流量"}}
                section.panel {h2{(if crate::fleet_demo::center(){"面板"}else{"Agent"})}dl{
                    (pair("版本",env!("CARGO_PKG_VERSION")))(pair("数据来源",if demo{"模拟主机"}else{"本机"}))
                    (pair("趋势图",if crate::fleet_demo::center(){"近 1 小时 · 保存情况见面板管理"}else if demo{"近 1 小时 · 模拟采样"}else{"近 1 小时 · Agent 采样"}))
                }div.buttons.os-actions{
                    @if crate::fleet_demo::center(){
                        a.control href="/system/panel"{(icon("monitor"))"面板管理"}
                        a.control href="/system/access"{(icon("lock"))"登录与安全"}
                    }@else{a.control href="/system/checks"{(icon("server"))"Agent 状态"}}
                    a.control href="/backups"{(icon("disk"))"备份恢复"}
                    a.control href="/notifications"{(icon("alert"))"消息通知"}
                }}
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn container_summary_includes_stops_beyond_chart_limit_and_expires() {
        use crate::container_history::Sample;
        let mut sample = Sample {
            epoch: 42,
            ..Default::default()
        };
        let id = "a".repeat(64);
        for n in 0..14 {
            sample
                .counts
                .observe(&id, &format!("app-{n}"), "running", "Up 5 seconds");
        }
        sample
            .counts
            .observe(&id, "batch", "exited", "Exited (0) 1 minute ago");
        sample
            .counts
            .observe(&id, "<worker>", "exited", "Exited (2) 2 seconds ago");
        sample
            .counts
            .observe(&id, "proxy", "running", "Up 30 seconds (unhealthy)");
        let mut data = History::default();
        data.samples.push_back(sample);
        let current = container_status(&data, 43).into_string();
        assert!(current.contains("15/17 运行中"));
        assert!(current.contains("&lt;worker&gt; 异常退出"));
        assert!(current.contains("共 2 项需关注"));
        assert!(current.contains("?tab=logs"));
        assert!(
            container_status(&data, 100)
                .into_string()
                .contains("状态未知")
        );
        data.error = Some(crate::container_history::ListIssue::Unavailable);
        assert!(!container_status(&data, 43).into_string().contains("运行中"));
    }
    #[test]
    fn unavailable_metrics_and_an_expired_list_have_separate_messages() {
        use crate::container_history::{Entry, Sample, StatsIssue};
        let mut data = History::default();
        assert!(sampling_note(&data, 100, true).into_string().is_empty());
        data.samples.push_back(Sample {
            epoch: 100,
            entries: vec![
                Entry {
                    issue: Some(StatsIssue::Timeout),
                    ..Default::default()
                },
                Entry::default(),
            ],
            ..Default::default()
        });
        let partial = sampling_note(&data, 145, true).into_string();
        assert!(
            partial.contains("1 / 2") && partial.contains("超时") && partial.contains("查看明细")
        );
        assert!(
            !sampling_note(&data, 145, false)
                .into_string()
                .contains("查看明细")
        );
        let expired = sampling_note(&data, 146, true).into_string();
        assert!(expired.contains("Docker 采样中断") && !expired.contains("状态已更新"));
        data.error = Some(crate::container_history::ListIssue::Unavailable);
        let failure = sampling_note(&data, 101, true).into_string();
        assert!(failure.contains("Docker 采样中断") && failure.contains("服务和权限"));
        data.error = Some(crate::container_history::ListIssue::Timeout);
        assert!(
            sampling_note(&data, 101, true)
                .into_string()
                .contains("列表超时")
        );
        data.samples.clear();
        let first = sampling_note(&data, 101, true).into_string();
        assert!(first.contains("列表超时") && !first.contains("上次获取"));
        data.error = Some(crate::container_history::ListIssue::Unavailable);
        let denied = sampling_note(&data, 101, true).into_string();
        assert!(denied.contains("容器数量未知") && !denied.contains("0 个"));
    }
    #[test]
    fn spikes_are_not_sustained_pressure() {
        let mut h = Host {
            history: vec![
                Point {
                    cpu: 99.,
                    ..Default::default()
                };
                10
            ],
            ..Default::default()
        };
        assert_eq!(warning(&h, Default::default()), None);
        h.history.push(h.history[0]);
        assert!(
            warning(&h, Default::default())
                .unwrap()
                .text
                .contains("CPU")
        );
        h.history.push(Point::default());
        assert_eq!(warning(&h, Default::default()), None);
        h.disk_total = 100;
        h.disk_used = 91;
        assert!(
            warning(&h, Default::default())
                .unwrap()
                .text
                .contains("9 B")
        );
    }
    #[test]
    fn missing_values_are_distinct_from_zero() {
        assert_eq!(percent(0, 0), None);
        assert_eq!(percent(0, 42), Some(0.));
    }
}
