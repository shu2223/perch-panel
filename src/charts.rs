//! Server-rendered SVG and a keyboard/touch-friendly readout, without a client runtime.
use crate::{
    Options, Reading,
    container_history::Entry,
    history::History,
    ui::{clock, icon, size},
};
use maud::{Html, html};
use std::fmt::Write;
const SLOTS: usize = 88;
const PALETTE: [&str; 12] = [
    "red", "orange", "yellow", "lime", "green", "cyan", "blue", "indigo", "pink", "sand", "teal",
    "purple",
];

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Percent,
    Bytes,
    Rate,
    Load,
}
impl Unit {
    fn value(self, n: f64) -> String {
        match self {
            Self::Percent => format!("{n:.2}%"),
            Self::Bytes => size(n as u64),
            Self::Rate => format!("{}/s", size(n as u64)),
            Self::Load => format!("{n:.2}"),
        }
    }
    fn scale(self, peak: f64) -> (f64, &'static str) {
        if self == Self::Percent {
            return (1., "%");
        }
        if self == Self::Load {
            return (1., "");
        }
        let mut factor = 1.;
        for suffix in ["B", "KiB", "MiB", "GiB", "TiB"] {
            if peak < factor * 1024. || suffix == "TiB" {
                return (factor, suffix);
            }
            factor *= 1024.;
        }
        unreachable!()
    }
}

struct Frame {
    epoch: u64,
    values: Vec<Option<f64>>,
}
#[derive(Default)]
struct Stats {
    current: Option<f64>,
    average: f64,
    peak: Option<(f64, u64)>,
    count: usize,
}

struct Chart<'a> {
    labels: Vec<(&'a str, &'a str)>,
    unit: Unit,
    stack: bool,
    fixed: Option<f64>,
    frames: Vec<Frame>,
}
impl Frame {
    fn magnitude(&self, stack: bool) -> f64 {
        let values = self.values.iter().flatten().copied();
        if stack {
            values.sum()
        } else {
            values.fold(0., f64::max)
        }
    }
}
fn ticks(n: f64) -> String {
    format!("{n:.2}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}
fn stamp(epoch: u64, with_seconds: bool) -> String {
    let s = clock(epoch);
    if with_seconds {
        s[..8].into()
    } else {
        s[..5].into()
    }
}
fn empty(msg: &str) -> Html {
    html! {div.empty{(msg)}}
}

// Keep peaks when condensing a long window. Empty buckets are gaps, never fabricated zeroes.
fn buckets(frames: &[Frame], stack: bool, cadence: u64) -> Vec<Option<&Frame>> {
    let start = frames[0].epoch;
    let duration = frames.last().unwrap().epoch.saturating_sub(start).max(1);
    let width = ((duration as f64 / cadence as f64).round() as usize).clamp(1, SLOTS - 1) + 1;
    let mut out: Vec<Option<&Frame>> = vec![None; width];
    for f in frames {
        let k = ((f.epoch.saturating_sub(start) as f64 / duration as f64) * (width - 1) as f64)
            .round() as usize;
        let k = k.min(width - 1);
        if out[k].is_none_or(|old| f.magnitude(stack) >= old.magnitude(stack)) {
            out[k] = Some(f)
        }
    }
    out
}

impl Chart<'_> {
    // The plot keeps spikes when compressing a window. Its buckets cannot be
    // used for averages, or even for the peak of an individual stacked series.
    fn stats(&self, index: usize) -> Stats {
        let mut stats = Stats::default();
        for frame in &self.frames {
            stats.current = frame.values[index].filter(|v| v.is_finite());
            if let Some(v) = stats.current {
                stats.count += 1;
                stats.average += (v - stats.average) / stats.count as f64;
                if stats.peak.is_none_or(|(peak, _)| v >= peak) {
                    stats.peak = Some((v, frame.epoch));
                }
            }
        }
        stats
    }

    fn readout(&self) -> Html {
        let rows = |range: std::ops::Range<usize>| {
            html! {
                @for index in range {
                    @let (label, color) = self.labels[index];
                    @let stats = self.stats(index);
                    div.series{
                        @if self.labels.len()>1 {
                            div.series-label{i class=(color){}(label)}
                        }
                        dl{
                            div{dt{"当前"}dd{(stats.current.map_or_else(||"—".into(),|v|self.unit.value(v)))}}
                            div{dt{"平均"}dd{ @if stats.count>0{(self.unit.value(stats.average))}@else{"—"} }}
                            div{dt{"峰值"}dd{ @if let Some((v,_))=stats.peak{(self.unit.value(v))}@else{"—"} }}
                            div{dt{"峰值时间"}dd{ @if let Some((_,time))=stats.peak{time title=(crate::ui::date(time)){(stamp(time,true))}}@else{"—"} }}
                        }
                    }
                }
            }
        };
        let count = self.labels.len();
        html! {
            div.readout{
                (rows(0..count.min(2)))
                @if count>2 {
                    details.explain{
                        summary{"其余 "(count-2)" 项"}
                        (rows(2..count))
                    }
                }
                details.explain.chart-note{
                    summary{"UTC · 统计说明"}
                    p{"当前值取最后一次采样。平均值按所选时段内的有效样本计算，缺测显示为 —，不计入平均值。峰值相同时取最近一次。曲线较长时只展示部分采样点。"}
                }
            }
        }
    }

    fn draw(&self, cadence: u64) -> Html {
        if self.frames.is_empty()
            || self
                .frames
                .iter()
                .all(|f| f.values.iter().all(Option::is_none))
        {
            return empty("暂时没有可用的采样数据");
        }
        if self
            .frames
            .iter()
            .filter(|f| f.values.iter().any(Option::is_some))
            .take(2)
            .count()
            < 2
        {
            return empty("已收到首个样本，等待下一次采样…");
        }
        let points = buckets(&self.frames, self.stack, cadence);
        let peak = points
            .iter()
            .flatten()
            .map(|f| f.magnitude(self.stack))
            .fold(0., f64::max);
        let (factor, suffix) = self.unit.scale(self.fixed.unwrap_or(peak));
        let step = if peak / factor < 2. {
            0.1
        } else if peak / factor < 10. {
            0.5
        } else {
            1.
        };
        let scale = self
            .fixed
            .unwrap_or_else(|| {
                ((peak / factor * 1.06 / (step * 4.)).ceil().max(1.)) * step * 4. * factor
            })
            .max(0.001);
        let start = self.frames[0].epoch;
        let end = self.frames.last().unwrap().epoch;
        let duration = end.saturating_sub(start);
        let n = points.len();
        // A trailing sentinel closes any open area at the right edge.
        let mut accum = vec![0.; n + 1];
        let mut layers = Vec::new();
        // Construct closed areas between consecutive cumulative boundaries, not translucent overlays.
        for (index, (_, color)) in self.labels.iter().enumerate().rev() {
            let mut line = String::new();
            let mut area = String::new();
            let mut segment = String::new();
            let mut bottom = Vec::new();
            for (i, total) in accum.iter_mut().enumerate() {
                let val = points.get(i).and_then(|p| *p).and_then(|f| f.values[index]);
                if let Some(v) = val {
                    let x = 640. * i as f64 / (n - 1) as f64;
                    let base = if self.stack { *total } else { 0. };
                    let y = 180. * (1. - ((base + v) / scale).clamp(0., 1.));
                    let cmd = if segment.is_empty() { "M" } else { "L" };
                    write!(segment, "{cmd}{x:.1} {y:.1}").unwrap();
                    bottom.push((x, 180. * (1. - base / scale)));
                    *total = base + v;
                } else if !segment.is_empty() {
                    line.push_str(&segment);
                    area.push_str(&segment);
                    for (x, y) in bottom.drain(..).rev() {
                        write!(area, "L{x:.1} {y:.1}").unwrap();
                    }
                    area.push('Z');
                    segment.clear();
                }
            }
            layers.push(html! {g class=(color){
                @if self.unit!=Unit::Load {path class="fill" d=(area) {}}
                path class="line" d=(line) vector-effect="non-scaling-stroke" {}
            }});
        }
        html! {
            div.graph{
                div.axis{
                    @for i in (0..=4).rev(){
                        span{(ticks(scale/factor*i as f64/4.))(suffix) @if self.unit==Unit::Rate {"/s"}}
                    }
                }
                div.plot{
                    svg viewBox="0 0 640 180" preserveAspectRatio="none" aria-hidden="true" {
                        @for layer in layers{(layer)}
                    }
                    div.probes{
                        @for (i,frame) in points.iter().enumerate(){
                            @if let Some(f)=frame{
                                div.probe.flipped[i>=(n/2)] tabindex=(if i==n-1{"0"}else{"-1"}){
                                    div.tip{
                                        strong{(stamp(f.epoch,true))" UTC"}
                                        @for ((label,color),v) in self.labels.iter().zip(&f.values){
                                            span{
                                                i class=(color){}
                                                em{(label)}
                                                b{(v.map_or("—".into(),|value|self.unit.value(value)))}
                                            }
                                        }
                                    }
                                }
                            } @else {div.probe{}}
                        }
                    }
                    div.times{
                        @for i in 1..=6{
                            span{(stamp(start+duration*i/6,duration<360))}
                        }
                    }
                }
            }
            (self.readout())
        }
    }
}
fn panel(id: &str, title: &str, subtitle: &str, extra: Html, body: Html) -> Html {
    html! {section.panel.chart id=(id){
        div.charthead{div{h2{(title)}p.muted{(subtitle)}}(extra)}
        (body)
    }}
}
fn filter_form(opt: &Options) -> Html {
    html! {form.filter method="get" action="/" role="search"{
        (opt.fields())
        input type="search" name="filter" aria-label="筛选所有 Docker 图表" placeholder="筛选容器…" maxlength="64" value=(opt.term());
        @if !opt.term().is_empty(){a href=(opt.link(false)) title="清除筛选" aria-label="清除筛选"{(icon("close"))}}
        @else {button aria-label="筛选" title="筛选所有 Docker 图表"{(icon("search"))}}
    }}
}
fn docker_panel(
    data: &History,
    opt: &Options,
    from: u64,
    id: &str,
    title: &str,
    unit: Unit,
) -> Html {
    let term = opt.term().to_ascii_lowercase();
    // Retain stopped services until their last observation leaves the selected window.
    let mut seen = std::collections::HashSet::new();
    let containers = data
        .samples
        .iter()
        .rev()
        .take_while(|s| s.epoch >= from)
        .flat_map(|s| &s.entries)
        .filter(|e| seen.insert(e.id.as_str()) && e.name.to_ascii_lowercase().contains(&term))
        .take(PALETTE.len())
        .collect::<Vec<_>>();
    let extract = |e: &Entry| match unit {
        Unit::Percent => e.cpu,
        Unit::Bytes => e.memory.map(|n| n as f64),
        _ => e.network.map(|n| n as f64),
    };
    let labels = containers
        .iter()
        .enumerate()
        .map(|(i, e)| (e.name.as_str(), PALETTE[i % PALETTE.len()]))
        .collect();
    let frames = data
        .samples
        .iter()
        .filter(|s| s.epoch >= from)
        .map(|s| Frame {
            epoch: s.epoch,
            values: containers
                .iter()
                .map(|e| s.entries.iter().find(|p| p.id == e.id).and_then(extract))
                .collect(),
        })
        .collect();
    let graph = Chart {
        labels,
        unit,
        stack: true,
        fixed: None,
        frames,
    };
    let caption = match unit {
        Unit::Percent => "容器 CPU 用量 · 单核为 100%",
        Unit::Bytes => "各容器的内存用量",
        _ => "各容器的网络收发总速率",
    };
    panel(
        id,
        title,
        caption,
        filter_form(opt),
        if containers.is_empty() {
            empty("没有匹配的容器")
        } else {
            graph.draw(crate::history::STEP)
        },
    )
}
pub(crate) fn process(points: &[(u64, Option<f32>, u64)], live: bool) -> Html {
    let plot = |unit: Unit, label: &'static str, color: &'static str| {
        let frames: Vec<_> = points
            .iter()
            .map(|(epoch, cpu, mem)| Frame {
                epoch: *epoch,
                values: vec![if unit == Unit::Percent {
                    cpu.map(f64::from)
                } else {
                    Some(*mem as f64)
                }],
            })
            .collect();
        let count = frames
            .iter()
            .filter(|f| f.values[0].is_some())
            .take(2)
            .count();
        if !live && count < 2 {
            return empty("记录已结束，样本不足");
        }
        if count == 0 {
            return empty(if unit == Unit::Percent {
                "正在等待完整的 CPU 采样间隔…"
            } else {
                "正在等待第一个内存样本…"
            });
        }
        Chart {
            labels: vec![(label, color)],
            unit,
            stack: false,
            fixed: None,
            frames,
        }
        .draw(3)
    };
    html! {
        div.charts{
            (panel("process-cpu","CPU 使用率","按整机容量计算",html!{},plot(Unit::Percent,"CPU","blue")))
            (panel("process-memory","内存占用","常驻内存",html!{},plot(Unit::Bytes,"内存","green")))
        }
    }
}

pub fn grid(view: &Reading, data: &History, opt: &Options) -> Html {
    let h = &view.host;
    let from = view.epoch.saturating_sub(opt.minutes() as u64 * 60);
    let points = &h.history[h.history.partition_point(|p| p.epoch < from)..];
    let single = |label: &'static str,
                  color: &'static str,
                  unit: Unit,
                  fixed: Option<f64>,
                  select: &dyn Fn(&crate::host::Point) -> Option<f64>| {
        Chart {
            labels: vec![(label, color)],
            unit,
            stack: false,
            fixed,
            frames: points
                .iter()
                .map(|p| Frame {
                    epoch: p.epoch,
                    values: vec![select(p)],
                })
                .collect(),
        }
        .draw(3)
    };
    let cpu = panel(
        "cpu",
        "CPU 使用率",
        "按整机所有核心的总算力计算",
        html! {},
        if h.cores > 0 {
            single("CPU", "blue", Unit::Percent, None, &|p| Some(p.cpu as f64))
        } else {
            empty("无法读取处理器数据")
        },
    );
    let memory = panel(
        "memory",
        "内存使用率",
        &if h.mem_total > 0 {
            format!(
                "已用 {} / {} · 可用 {}",
                size(h.mem_used),
                size(h.mem_total),
                size(h.mem_total.saturating_sub(h.mem_used))
            )
        } else {
            "物理内存用量".into()
        },
        html! {},
        if h.mem_total > 0 {
            Chart {
                labels: vec![("可用", "reserve"), ("已用", "green")],
                unit: Unit::Bytes,
                stack: true,
                fixed: Some(h.mem_total as f64),
                frames: points
                    .iter()
                    .map(|p| {
                        let used = h.mem_total as f64 * p.memory as f64 / 100.;
                        Frame {
                            epoch: p.epoch,
                            values: vec![
                                p.ram_available.then_some(h.mem_total as f64 - used),
                                p.ram_available.then_some(used),
                            ],
                        }
                    })
                    .collect(),
            }
            .draw(3)
        } else {
            empty("无法读取内存数据")
        },
    );
    let disk = panel(
        "disk",
        "磁盘使用率",
        &if h.disk_total > 0 {
            format!(
                "系统盘 {} · 已用 {} / {} · 剩余 {}",
                h.mount,
                size(h.disk_used),
                size(h.disk_total),
                size(h.disk_total.saturating_sub(h.disk_used))
            )
        } else {
            "系统盘容量".into()
        },
        html! {},
        if h.disk_total > 0 {
            single(
                "已用",
                "purple",
                Unit::Bytes,
                Some(h.disk_total as f64),
                &|p| {
                    p.disk_available
                        .then_some(p.disk as f64 * h.disk_total as f64 / 100.)
                },
            )
        } else {
            empty("无法读取系统盘容量")
        },
    );
    let io = panel(
        "io",
        "磁盘 I/O",
        "系统盘读写速率",
        html! {},
        Chart {
            labels: vec![("写入", "orange"), ("读取", "blue")],
            unit: Unit::Rate,
            stack: true,
            fixed: None,
            frames: points
                .iter()
                .map(|p| Frame {
                    epoch: p.epoch,
                    values: vec![
                        p.disk_write.map(|n| n as f64),
                        p.disk_read.map(|n| n as f64),
                    ],
                })
                .collect(),
        }
        .draw(3),
    );
    let net = panel(
        "network",
        "网络带宽",
        &if h.net_available && h.ready {
            format!("下载 {}/s · 上传 {}/s", size(h.rx), size(h.tx))
        } else {
            "网卡收发速率".into()
        },
        html! {},
        if h.net_available {
            Chart {
                labels: vec![("下载", "green"), ("上传", "red")],
                unit: Unit::Rate,
                stack: true,
                fixed: None,
                frames: points
                    .iter()
                    .map(|p| Frame {
                        epoch: p.epoch,
                        values: vec![
                            p.net_available.then_some(p.rx as f64),
                            p.net_available.then_some(p.tx as f64),
                        ],
                    })
                    .collect(),
            }
            .draw(3)
        } else {
            empty("未找到可用网卡")
        },
    );
    let load = panel(
        "load",
        "系统负载",
        "1、5、15 分钟平均负载",
        html! {},
        Chart {
            labels: vec![
                ("1 分钟", "blue"),
                ("5 分钟", "green"),
                ("15 分钟", "orange"),
            ],
            unit: Unit::Load,
            stack: false,
            fixed: None,
            frames: points
                .iter()
                .map(|p| Frame {
                    epoch: p.epoch,
                    values: (0..3).map(|i| p.load.map(|l| l[i])).collect(),
                })
                .collect(),
        }
        .draw(3),
    );
    let containers = data
        .samples
        .iter()
        .rev()
        .take_while(|sample| sample.epoch >= from)
        .any(|s| !s.entries.is_empty());
    html! {
        div.charts.single[opt.single()] {
            (cpu)
            @if containers{(docker_panel(data,opt,from,"docker-cpu","Docker CPU 使用率",Unit::Percent))}
            (memory)
            @if containers{(docker_panel(data,opt,from,"docker-memory","Docker 内存用量",Unit::Bytes))}
            (disk)(io)(net)
            @if containers{(docker_panel(data,opt,from,"docker-network","Docker 网络 I/O",Unit::Rate))}
            (load)
            (crate::ui::processes(h))
            @if !containers{
                section.panel.nodocker{h2{"Docker"}
                    p.muted{@if data.error==Some(crate::container_history::ListIssue::Timeout){"正在等待 Docker 恢复响应，主机监控仍可使用。"}@else if data.error.is_some(){"Docker 统计未连接，主机监控仍可使用。"}@else if data.samples.is_empty(){"正在检查本机 Docker…"}@else{"当前没有运行中容器的采样数据。"}}
                    a.control href="/docker"{"查看 Docker"(icon("right"))}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn summary_uses_raw_samples_and_never_carries_a_missing_value_forward() {
        let chart = Chart {
            labels: vec![("a", "blue"), ("b", "green")],
            unit: Unit::Percent,
            stack: true,
            fixed: None,
            frames: (0..200)
                .map(|epoch| Frame {
                    epoch,
                    values: vec![
                        Some(if epoch == 65 { 100. } else { 0. }),
                        (epoch == 64).then_some(12.),
                    ],
                })
                .collect(),
        };
        let output = chart.draw(1).into_string();
        for expected in [
            "0.50%",
            "00:01:05",
            "12.00%",
            "00:01:04",
            "当前",
            "峰值时间",
            "平均",
        ] {
            assert!(output.contains(expected), "{expected}");
        }
        let stats = chart.stats(1);
        assert_eq!(stats.current, None);
        assert_eq!(stats.count, 1);
        assert_eq!(stats.peak, Some((12., 64)));
    }
    #[test]
    fn disconnects_leave_gaps_and_warmup_values_are_missing() {
        let frames = [0, 15, 75, 90].map(|epoch| Frame {
            epoch,
            values: vec![Some(1.)],
        });
        let points = buckets(&frames, true, 15);
        assert_eq!(points.len(), 7);
        assert!(points[2..5].iter().all(Option::is_none));
        let graph = Chart {
            labels: vec![("worker", "blue")],
            unit: Unit::Rate,
            stack: true,
            fixed: None,
            frames: vec![
                Frame {
                    epoch: 0,
                    values: vec![None],
                },
                Frame {
                    epoch: 15,
                    values: vec![Some(100.)],
                },
            ],
        };
        assert!(graph.draw(15).into_string().contains("下一次采样"));
    }
    #[test]
    fn downsampling_keeps_spikes_and_stable_limits() {
        let frames = (0..1200)
            .map(|i| Frame {
                epoch: i,
                values: vec![Some(if i == 67 { 100. } else { 0. })],
            })
            .collect::<Vec<_>>();
        let v = buckets(&frames, false, 1);
        assert_eq!(v.len(), SLOTS);
        assert!(v.iter().flatten().any(|f| f.epoch == 67));
        let chart = Chart {
            labels: vec![("CPU", "blue")],
            unit: Unit::Percent,
            stack: false,
            fixed: None,
            frames,
        };
        assert!(!chart.draw(3).into_string().contains("NaN"));
    }
}
