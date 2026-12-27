use crate::{
    Options, Reading, charts,
    history::History,
    host::{Host, Point},
};
use axum::response::Html;
use maud::{DOCTYPE, Html as Markup, html};

pub fn icon(key: &str) -> Markup {
    let path = match key {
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
                    link rel="icon" href="/mark.svg";
                    link rel="stylesheet" href="/style.css?v=3";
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
fn layout(
    demo: bool,
    section: &str,
    title: &str,
    refresh: Option<u8>,
    content: Markup,
) -> Html<String> {
    let theme = if light() {
        "切换深色"
    } else {
        "切换浅色"
    };
    doc(
        title,
        refresh,
        html! {
            header.wrap.panel.top {
                (brand())
                form.find action="/search" method="get" role="search"{
                    button title="搜索主机、指标和容器" aria-label="搜索"{(icon("search"))}
                    input name="q" type="search" placeholder="搜索…" aria-label="搜索主机、指标和容器" maxlength="64";
                }
                nav aria-label="主菜单"{
                    @if demo {span.demo title="仅使用模拟数据，不连接真实主机、Docker 或 Kubernetes"{"演示模式"}}
                    a.tool.mobile-search href="/search" title="搜索" aria-label="搜索"{(icon("search"))}
                    a.tool.selected[section=="systems"] href="/systems" title="主机列表" aria-label="主机列表"{(icon("server"))}
                    a.tool.selected[section=="server"] href="/system" title="系统信息" aria-label="系统信息"{(icon("monitor"))}
                    a.tool.selected[section=="box"] href="/docker" title="Docker 管理" aria-label="Docker 管理"{(icon("box"))}
                    a.tool.kube-link.selected[section=="k8s"] href="/k8s" title="Kubernetes 管理" aria-label="K8s 工作室"{(icon("k8s")) span{"K8s"}}
                    form method="post" action="/theme"{
                        button.tool title=(theme) aria-label=(theme){(icon(if light(){"moon"}else{"sun"}))}
                    }
                    @if !demo{
                        form method="post" action="/logout" {button.tool title="退出登录" aria-label="退出登录"{(icon("exit"))}}
                    }
                    @if section!="k8s" {
                        a.control.create href="/docker/new" title="使用 Docker 部署应用" aria-label="部署应用"{(icon("plus")) span{"部署应用"}}
                    }
                }
            }
            main.wrap{(content)}
        },
    )
}

pub fn login(error: &str) -> Html<String> {
    doc(
        "登录",
        None,
        html! {main.login{
            section.panel{
                (brand())
                h1{"登录服务器"}
                p.muted{"输入启动面板时生成的访问密钥。"}
                form method="post" action="/login"{
                    label for="token" {"访问密钥"}
                    input id="token" type="password" autocomplete="current-password" required name="token" maxlength="128";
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
fn uptime(t: u64) -> String {
    match t {
        0 => "暂不可用".into(),
        1..=59 => format!("{t} 秒"),
        60..=86399 => format!("{} 小时 {} 分钟", t / 3600, t % 3600 / 60),
        _ => format!("{} 天 {} 小时", t / 86400, t % 86400 / 3600),
    }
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
fn warning(h: &Host) -> Option<String> {
    if percent(h.disk_used, h.disk_total).is_some_and(|p| p >= 90.) {
        return Some(format!(
            "系统盘仅剩 {}，请检查日志、备份和未使用的文件。",
            size(h.disk_total.saturating_sub(h.disk_used))
        ));
    }
    let sustained = |metric: fn(&Point) -> f32| {
        h.history.len() >= 11 && h.history.iter().rev().take(11).all(|p| metric(p) >= 90.)
    };
    if sustained(|p| p.memory) {
        return Some("内存占用连续 30 秒达到 90% 以上，请检查占用较高的进程。".into());
    }
    if sustained(|p| p.cpu) {
        return Some("CPU 占用连续 30 秒达到 90% 以上，请检查下方进程列表。".into());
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
fn status(view: &Reading) -> Markup {
    let h = &view.host;
    let text = if view.sampled.elapsed().as_secs() > 10 {
        "数据过期"
    } else if warning(h).is_some() {
        "需要关注"
    } else if !h.ready {
        "采样中"
    } else if h.cores == 0 || h.disk_total == 0 || h.mem_total == 0 || !h.net_available {
        "部分数据缺失"
    } else {
        "运行正常"
    };
    html! {span.status.caution[text!="运行正常"]{i{}(text)}}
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
pub fn dashboard(view: &Reading, data: &History, demo: bool, opt: Options) -> Html<String> {
    let h = &view.host;
    let old = view.sampled.elapsed().as_secs() > 10;
    let alert = if old {
        Some("采样中断，当前显示上一次的数据。请检查面板进程。".into())
    } else {
        warning(h)
    };
    let now = clock(view.epoch);
    let refresh = if opt.paused() {
        None
    } else if h.history.len() < 2 && !old {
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
                    h1{(&h.hostname) @if opt.paused(){span.frozen{"已暂停 · "(&now)}}}
                    div.details{
                        (status(view))
                        a href="/system" title="系统信息"{(icon("monitor"))(&h.os)}
                        span{(icon("clock"))(uptime(h.uptime))}
                        span.kernel{(icon("kernel"))(&h.kernel)}
                        span.model title=(&h.cpu_model){(icon("cpu")) (if h.cpu_model.is_empty(){&h.arch}else{&h.cpu_model}) " · "(h.cores)" 核"}
                    }
                }
                (tools(&opt))
            }
            @if let Some(msg)=alert{div.warn{(icon("alert"))(msg)}}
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
        div.row{h2{"活跃进程"}span.muted{"共 "(h.process_count)" 个"}}
        table{
            thead{tr{th{"进程名"}th{"PID"}th{"CPU "(icon("down"))}th{"内存"}}}
            tbody{
                @for proc in &h.processes{
                    tr{
                        td title=(&proc.name){span.taskname{(&proc.name)}}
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
                span{(format!("{p:.1}%"))}
                progress max="100" value=(format!("{p:.2}")) aria-label="占用比例"{}
            }
        }@else{"—"}
    }
}
pub fn systems(view: &Reading, data: &History, demo: bool) -> Html<String> {
    let h = &view.host;
    page(
        demo,
        "systems",
        "主机列表",
        false,
        html! {
            section.panel.fleet {
                div.row{
                    div{h1{"所有主机"}p.muted{"选择主机查看资源趋势和容器用量。"}}
                    a.control href="/systems"{(icon("refresh")) "刷新"}
                }
                div.fleet-table{
                    div.fleet-row.keys{
                        @for (key,title) in [("server","主机"),("cpu","CPU"),("memory","内存"),("disk","磁盘"),("network","网络"),("clock","运行时长")]{
                            span{(icon(key))(title)}
                        }
                    }
                    a.fleet-row href="/"{
                        div{b{(&h.hostname)} (status(view))}
                        div{small{"CPU"}(usage((h.ready&&h.cores>0).then_some(h.cpu)))}
                        div{small{"内存"}(usage(percent(h.mem_used,h.mem_total)))}
                        div{small{"磁盘"}(usage(percent(h.disk_used,h.disk_total)))}
                        div{small{"网络"} @if h.net_available&&h.ready{(size(h.rx.saturating_add(h.tx)))"/s"}@else{"—"}}
                        div{small{"运行时长"}(uptime(h.uptime))}
                        (icon("right"))
                    }
                }
            }
            @if let Some(s)=data.samples.back().filter(|s|data.error.is_none()&&!s.entries.is_empty()){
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
                                div{span.status{i{}(&c.name)}}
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
                }}
                section.panel{h2{"硬件与负载"}dl{
                    (pair("处理器",if h.cpu_model.is_empty(){"—"}else{&h.cpu_model}))
                    (pair("逻辑核心",h.cores))
                    (pair("平均负载",h.load.map_or("—".into(),|[a,b,c]|format!("{a:.2} / {b:.2} / {c:.2}（1、5、15 分钟）"))))
                    (pair("可用内存",free(h.mem_total,h.mem_used)))
                    (pair("系统盘挂载点",&h.mount))(pair("磁盘可用",free(h.disk_total,h.disk_used)))
                }}
                section.panel {h2{"累计网络流量"}dl{
                    (pair("已接收",total(h.rx_total)))(pair("已发送",total(h.tx_total)))
                }p.muted{"按当前网卡计数，排除回环和常见 Docker 虚拟接口。网卡重建或主机重启可能导致计数重置。"}}
                section.panel {h2{"面板"}dl{
                    (pair("版本",env!("CARGO_PKG_VERSION")))(pair("数据来源",if demo{"模拟主机"}else{"本机"}))
                    (pair("历史记录","仅在内存保留近 1 小时"))
                }}
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(warning(&h), None);
        h.history.push(h.history[0]);
        assert!(warning(&h).unwrap().contains("CPU"));
        h.history.push(Point::default());
        assert_eq!(warning(&h), None);
        h.disk_total = 100;
        h.disk_used = 91;
        assert!(warning(&h).unwrap().contains("9 B"));
    }
    #[test]
    fn missing_values_are_distinct_from_zero() {
        assert_eq!(percent(0, 0), None);
        assert_eq!(percent(0, 42), Some(0.));
    }
}
