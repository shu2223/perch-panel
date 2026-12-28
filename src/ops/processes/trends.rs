//! Bounded one-hour, opt-in observations. Nothing here changes a process.
use super::*;
use crate::{
    Reading,
    ui::{date, layout},
};
use std::time::Instant;

const LIMIT: usize = 8;
const HOUR: Duration = Duration::from_secs(3600);
const LOST: &str = "未找到这条记录。可能已过期，或面板已重新启动。";
const ROOT: &str = "/system/processes/trends";

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    pid: u32,
    name: String,
    stamp: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum End {
    User,
    Missing,
    Complete,
    Clock,
}
#[derive(Clone)]
struct Track {
    id: String,
    subject: Identity,
    since: Instant,
    epoch: u64,
    end: Option<(End, Instant)>,
    points: Vec<(u64, Option<f32>, u64)>,
}
impl Track {
    fn link(&self) -> String {
        format!("{ROOT}/{}", self.id)
    }
    fn active(&self) -> bool {
        self.end.is_none()
    }
    fn cpu_peak(&self) -> Option<(u64, f32)> {
        self.points
            .iter()
            .filter_map(|(epoch, cpu, _)| Some((*epoch, (*cpu)?)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }
    fn memory_peak(&self) -> Option<(u64, u64)> {
        self.points
            .iter()
            .map(|(epoch, _, value)| (*epoch, *value))
            .max_by_key(|(_, value)| *value)
    }
    fn state(&self) -> &'static str {
        match self.end {
            None => "记录中",
            Some((End::Missing, _)) => "已停止 · 无法继续核对原进程",
            Some((End::Complete, _)) => "已完成 · 达到记录时限",
            Some((End::User, _)) => "已手动停止记录",
            Some((End::Clock, _)) => "已停止 · 系统时间回退",
        }
    }
    fn push(&mut self, now: Instant, epoch: u64, sample: Option<(Option<f32>, u64)>) {
        if !self.active() || now <= self.since {
            return;
        }
        if now.duration_since(self.since) >= HOUR || self.points.len() >= crate::host::HISTORY {
            self.end = Some((End::Complete, now));
            return;
        }
        let Some((cpu, memory)) = sample else {
            self.end = Some((End::Missing, now));
            return;
        };
        let last = self.points.last().map(|p| p.0);
        if epoch < last.unwrap_or(self.epoch) {
            self.end = Some((End::Clock, now));
            return;
        }
        if last == Some(epoch) {
            return;
        }
        // Do not attribute an interval which began before the user selected this PID.
        let cpu = if last.is_some() {
            cpu.filter(|percent| percent.is_finite() && (0.0..=100.0).contains(percent))
        } else {
            None
        };
        self.points.push((epoch, cpu, memory));
    }
}
#[derive(Default)]
pub(in crate::ops) struct Book(VecDeque<Track>);
impl Book {
    fn prune(&mut self, now: Instant) {
        self.0.retain_mut(|track| {
            if track.active() && now.saturating_duration_since(track.since) >= HOUR {
                track.end = Some((End::Complete, track.since + HOUR));
            }
            track
                .end
                .is_none_or(|(_, stop)| now.saturating_duration_since(stop) < HOUR)
        });
    }
    fn active(&self, subject: &Identity) -> Option<&Track> {
        self.0
            .iter()
            .find(|track| track.active() && &track.subject == subject)
    }
    fn start(&mut self, subject: Identity, now: Instant, epoch: u64) -> Result<String> {
        self.prune(now);
        if let Some(track) = self.active(&subject) {
            return Ok(track.link());
        }
        if self.0.len() >= LIMIT {
            let Some((index, _)) = self
                .0
                .iter()
                .enumerate()
                .filter_map(|(i, t)| Some((i, t.end?.1)))
                .min_by_key(|(_, stop)| *stop)
            else {
                return Err("已有 8 个进程正在记录。请先停止其中一条记录。");
            };
            self.0.remove(index);
        }
        let track = Track {
            id: format!("{:032x}", rand::random::<u128>()),
            subject,
            since: now,
            epoch,
            end: None,
            points: Vec::new(),
        };
        let url = track.link();
        self.0.push_front(track);
        Ok(url)
    }
    fn stop(&mut self, id: &str, now: Instant) -> bool {
        self.prune(now);
        if let Some(track) = self
            .0
            .iter_mut()
            .find(|track| track.active() && track.id == id)
        {
            track.end = Some((End::User, now));
            return true;
        }
        false
    }
}
impl Operations {
    pub(crate) fn sample_trends(&self, current: &Reading) {
        let active: Vec<_> = {
            let mut book = self.trends.lock().unwrap();
            if book.0.is_empty() {
                return;
            }
            book.prune(current.sampled);
            book.0
                .iter()
                .filter(|t| t.active() && t.since < current.sampled)
                .map(|t| (t.id.clone(), t.subject.clone()))
                .collect()
        };
        for (id, subject) in active {
            let h = &current.host;
            let sample = h
                .processes
                .iter()
                .find(|p| p.pid == subject.pid && p.name == subject.name)
                .filter(|p| {
                    if self.preview.is_some() {
                        subject.stamp == 1
                    } else {
                        observe::sample_stamp(p) == Some(subject.stamp)
                    }
                })
                .map(|p| ((h.ready && h.cores > 0).then_some(p.cpu), p.memory));
            let mut book = self.trends.lock().unwrap();
            if let Some(t) = book.0.iter_mut().find(|t| t.id == id) {
                t.push(current.sampled, current.epoch, sample);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    stamp: u64,
    name: String,
}
pub(super) fn matches(app: &App, token: &str, proc: &Process, stamp: u64) -> bool {
    let book = app.node.ops.trends.lock().unwrap();
    book.0.iter().any(|row| {
        row.id == token
            && row.active()
            && row.subject.pid == proc.pid
            && row.subject.name == proc.name
            && row.subject.stamp == stamp
    })
}
pub(super) fn controls(app: &App, proc: &Process, stamp: u64) -> Markup {
    let key = Identity {
        pid: proc.pid,
        stamp,
        name: proc.name.clone(),
    };
    let link = app
        .node
        .ops
        .trends
        .lock()
        .unwrap()
        .active(&key)
        .map(Track::link);
    html! {
        @if let Some(url)=link{
            a.control href=(url){(icon("clock"))"查看进程趋势"}
        }@else{
            form action=(format!("/system/processes/{}/track",proc.pid)) method="post"{
                input type="hidden" name="stamp" value=(stamp);
                input type="hidden" name="name" value=(&proc.name);
                button.control{(icon("clock"))"记录 1 小时趋势"}
            }
        }
    }
}
pub(super) async fn start(
    State(app): State<App>,
    Path(pid): Path<u32>,
    Form(form): Form<Start>,
) -> Response {
    let proc = {
        let view = app.node.reading.read().unwrap();
        if view.sampled.elapsed() > Duration::from_secs(10) {
            None
        } else {
            view.host
                .processes
                .iter()
                .find(|p| p.pid == pid && p.name == form.name)
                .cloned()
        }
    };
    let Some(proc) = proc.filter(|p| observe::live_stamp(&app, p) == Some(form.stamp)) else {
        return error(
            &app,
            "processes",
            "当前采样已过期或原进程发生变化，请返回列表复查。",
            StatusCode::CONFLICT,
        );
    };
    let subject = Identity {
        pid,
        name: proc.name,
        stamp: form.stamp,
    };
    let result = app
        .node
        .ops
        .trends
        .lock()
        .unwrap()
        .start(subject, Instant::now(), unix_seconds());
    match result {
        Ok(link) => Redirect::to(&link).into_response(),
        Err(msg) => error(&app, "processes", msg, StatusCode::CONFLICT),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Finish {
    action: String,
}
pub(super) async fn stop(
    State(app): State<App>,
    Path(id): Path<String>,
    Form(form): Form<Finish>,
) -> Response {
    if form.action != "finish"
        || !app
            .node
            .ops
            .trends
            .lock()
            .unwrap()
            .stop(&id, Instant::now())
    {
        return error(
            &app,
            "processes",
            "记录已结束或不可用，请重新查看进程趋势。",
            StatusCode::CONFLICT,
        );
    }
    Redirect::to(&format!("{ROOT}/{id}")).into_response()
}
fn lookup(app: &App, id: &str) -> Option<Track> {
    let mut book = app.node.ops.trends.lock().unwrap();
    book.prune(Instant::now());
    book.0.iter().find(|t| t.id == id).cloned()
}
pub(super) async fn export(State(app): State<App>, Path(id): Path<String>) -> Response {
    use std::fmt::Write;
    let Some(track) = lookup(&app, &id) else {
        return error(&app, "processes", LOST, StatusCode::NOT_FOUND);
    };
    if track.points.is_empty() {
        return error(
            &app,
            "processes",
            "尚无样本可供导出。",
            StatusCode::CONFLICT,
        );
    }
    // Numeric data only. Never include a user-controlled name in the file or header.
    let mut csv = String::from("unix_seconds,cpu_percent,memory_bytes\r\n");
    for (ts, cpu, bytes) in &track.points {
        let cpu = cpu.map(|v| format!("{v:.4}")).unwrap_or_default();
        write!(csv, "{ts},{cpu},{bytes}\r\n").unwrap();
    }
    (
        [
            ("Content-Type", "text/csv; charset=utf-8".to_owned()),
            (
                "Content-Disposition",
                format!(
                    "attachment; filename=\"perch-process-{}-{}.csv\"",
                    track.subject.pid, track.epoch
                ),
            ),
        ],
        csv,
    )
        .into_response()
}
pub(super) async fn list(State(app): State<App>) -> Response {
    let mut book = app.node.ops.trends.lock().unwrap();
    book.prune(Instant::now());
    view(
        &app,
        "processes",
        "进程趋势",
        html! {
            section.panel.os-panel{
                div.row.os-head{
                    h2{"最近记录"}
                    div.buttons{
                        a.control href="/system/processes"{"选择进程"}
                        a.control href=(ROOT){(icon("refresh"))"刷新"}
                    }
                }
                p.muted{"在进程详情点「记录 1 小时趋势」。关闭网页后仍会采样。仅在内存保留，面板重启后清空。"}
                p.muted{"最多 8 条。结束后保留 1 小时，空间不足时先替换最早结束的记录。停止记录不会结束进程。"}
                @if book.0.is_empty(){p{"还没有记录。"}}
                @if book.0.iter().filter(|row|row.active()).count()==LIMIT{p.warn{"已有 8 条进行中的记录。如需记录其他进程，请先停止一条记录。"}}
                @for row in &book.0 {
                    a.item href=(row.link()){
                        div.appname{
                            b{(&row.subject.name)" · PID "(row.subject.pid)}
                            small{(date(row.epoch))" · "(row.points.len())" 个样本 · "(row.state())}
                            @if let Some((_,bytes))=row.memory_peak(){
                                small{"峰值 · CPU "(row.cpu_peak().map_or_else(||"—".to_owned(),|(_,v)|format!("{v:.2}%")))" · 内存 "(size(bytes))}
                            }
                        }
                        (icon("right"))
                    }
                }
            }
        },
    )
}

#[derive(Deserialize)]
pub(super) struct Refresh {
    pause: Option<u8>,
}
pub(super) async fn detail(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(options): Query<Refresh>,
) -> Response {
    let Some(track) = lookup(&app, &id) else {
        return error(&app, "processes", LOST, StatusCode::NOT_FOUND);
    };
    let live = track.active();
    let paused = options.pause == Some(1);
    let link = track.link();
    let data = &track.points;
    let cpu = track.cpu_peak();
    let memory = track.memory_peak();
    let pid = track.subject.pid;
    let latest = data.last().map(|p| p.0);
    let stale = live && unix_seconds().saturating_sub(latest.unwrap_or(track.epoch)) > 10;
    layout(app.demo(),"server","进程趋势",(live&&!paused).then_some(10),html! {
        div.row.title{h1{"进程趋势"}a.control href=(ROOT){"全部记录"}}
        (tabs("processes"))
        section.panel.os-panel{
            div.row.os-head{
                h2{(&track.subject.name)" · PID "(pid)}
                div.buttons{
                    @if live{
                        a.control href=(format!("/system/processes/{pid}?trend={id}")){"进程详情"}
                        @if paused{
                            a.control href=(&link){(icon("play"))"恢复刷新"}
                        }@else{
                            a.control href=(format!("{link}?pause=1")){(icon("pause"))"暂停刷新"}
                        }
                        a.control href=(if paused{format!("{link}?pause=1")}else{link.clone()}){(icon("refresh"))"刷新"}
                    }
                    @if !data.is_empty(){
                        a.control href=(format!("{link}/csv")){"下载 CSV"}
                    }
                }
            }
            p.muted{(track.state())" · 开始于 "(date(track.epoch))" · "(data.len())" 个样本"
                @if let Some(epoch)=latest{" · 最后采样 "(clock(epoch))}
                @else if live{" · 等待第一个样本"}
            }
            @if stale{p.warn{"采样未及时更新。请核对主机状态，下方保留最后一次读数。"}}
            div.columns{
                dl{
                    (pair("最近 CPU",data.last().and_then(|p|p.1).map_or_else(||"—".to_owned(),|v|format!("{v:.2}%"))))
                    (pair("CPU 峰值",cpu.map_or_else(||"—".to_owned(),|(epoch,v)|format!("{v:.2}% · {}",clock(epoch)))))
                }
                dl{
                    (pair("最近内存",data.last().map_or_else(||"—".to_owned(),|p|size(p.2))))
                    (pair("内存峰值",memory.map_or_else(||"—".to_owned(),|(epoch,bytes)|format!("{} · {}",size(bytes),clock(epoch)))))
                }
            }
            @if live{
                p.muted{"约每 3 秒采样一次，最多记录 1 小时。CPU 从第二次采样开始。"
                    (if paused{"已暂停页面刷新。"}else{"页面每 10 秒刷新。"})
                    "关闭页面不影响记录。"
                }
                div.buttons.os-actions{
                    form method="post" action=(format!("{link}/stop")){
                        button.control name="action" value="finish"{"停止记录"}
                    }
                    span.muted{"只停止记录，进程继续运行。"}
                }
            }@else if let Some((End::Missing,_))=track.end{
                p.muted{"进程可能已退出、更换身份或无法读取。新进程不会接续原记录。"}
            }
            p.muted{"样本仅保留在本次面板运行期间。需要留存时请下载 CSV。"}
        }
        @if live || data.len()>1{
            (crate::charts::process(data,live))
        }@else{section.panel.os-panel{p.muted{"记录已结束，样本不足以绘制趋势。"}}}
    }).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(pid: u32, stamp: u64) -> Identity {
        Identity {
            pid,
            stamp,
            name: "example".into(),
        }
    }
    #[test]
    fn slot_limits_never_evict_a_live_record_or_follow_a_reused_pid() {
        let mut book = Book::default();
        let start = Instant::now();
        let url = book.start(key(1, 23), start, 100).unwrap();
        assert_eq!(book.start(key(1, 23), start, 100), Ok(url));
        assert!(book.active(&key(1, 24)).is_none());
        for n in 2..=8 {
            book.start(key(n, 23), start, 100).unwrap();
        }
        assert!(book.start(key(9, 23), start, 100).is_err());
        let old = book.active(&key(3, 23)).unwrap().id.clone();
        assert!(book.stop(&old, start));
        assert!(!book.stop(&old, start));
        let second = book.active(&key(1, 23)).unwrap().id.clone();
        assert!(book.stop(&second, start + Duration::from_secs(1)));
        book.start(key(1, 24), start + Duration::from_secs(2), 102)
            .unwrap();
        assert_eq!(book.0.len(), LIMIT);
        assert!(book.0.iter().all(|t| t.id != old));
        assert!(book.0.iter().any(|t| t.id == second && !t.active()));
        assert!(book.active(&key(1, 24)).is_some());
        assert!(book.active(&key(1, 23)).is_none());
    }
    #[test]
    fn no_prior_cpu_no_resumption_on_loss_and_no_fabricated_readings() {
        let now = Instant::now();
        let mut book = Book::default();
        book.start(key(5, 23), now, 99).unwrap();
        let track = &mut book.0[0];
        let mut at = |n, cpu: Option<f32>| {
            track.push(
                now + Duration::from_secs(n),
                n + 99,
                cpu.map(|v| (Some(v), 1024)),
            )
        };
        at(0, Some(22.));
        at(1, Some(44.));
        at(4, Some(19.));
        at(5, Some(f32::NAN));
        at(8, None);
        at(11, Some(3.));
        assert_eq!(
            track.points,
            vec![(100, None, 1024), (103, Some(19.), 1024), (104, None, 1024)]
        );
        assert_eq!(track.end.unwrap().0, End::Missing);
        book.prune(now + HOUR + Duration::from_secs(8));
        assert!(book.0.is_empty());
    }
    #[test]
    fn automatic_expiry_uses_elapsed_time_and_a_clock_rollback_ends_the_record() {
        let now = Instant::now();
        let mut book = Book::default();
        book.start(key(1, 7), now, 50).unwrap();
        book.start(key(2, 7), now, 50).unwrap();
        book.0[0].push(now + Duration::from_secs(3), 49, Some((Some(7.), 12)));
        assert_eq!(book.0[0].end.unwrap().0, End::Clock);
        for i in 1..=1250 {
            book.0[1].push(
                now + Duration::from_secs(i * 3),
                50 + i * 3,
                Some((Some(18.), 2048)),
            );
        }
        assert_eq!(book.0[1].points.len(), 1199);
        assert_eq!(book.0[1].end.unwrap().0, End::Complete);
        book.prune(now + HOUR + Duration::from_secs(10));
        assert_eq!(book.0.len(), 1);
        book.prune(now + HOUR * 2);
        assert!(book.0.is_empty());
    }
}
