//! Only the three numeric limits can be changed from a browser. Destinations
//! and message templates remain controlled by the installation.
use super::*;
use crate::ui::{icon, page};
use axum::Form;
use maud::{Html as Markup, html};
use std::collections::BTreeMap;

const STALE: &str = "此页面打开后告警设置已有变化。请返回通知页重新核对。";
const INVALID: &str = "请为每项资源输入 10 到 100 之间的整数百分比。";
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    pub cpu: u8,
    pub memory: u8,
    pub disk: u8,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            cpu: 90,
            memory: 90,
            disk: 90,
        }
    }
}
impl Limits {
    fn fields(self) -> [(&'static str, &'static str, u8); 3] {
        [
            ("cpu", "CPU", self.cpu),
            ("memory", "内存", self.memory),
            ("disk", "系统盘", self.disk),
        ]
    }
    fn valid(self) -> bool {
        self.fields().iter().all(|(_, _, n)| (10..=100).contains(n))
    }
    pub(super) fn threshold(self, msg: Message) -> Option<u8> {
        let (high, alert) = match msg {
            Message::Cpu(on) => (self.cpu, on),
            Message::Memory(on) => (self.memory, on),
            Message::Disk(on) => (self.disk, on),
            _ => return None,
        };
        Some(if alert { high } else { high.saturating_sub(5) })
    }
}

// Keep the original inbox schema readable by older panels. Numbers are
// associated with a particular event, never inferred from today's settings.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    limits: Limits,
    applied: BTreeMap<u64, u8>,
}
impl Settings {
    pub(super) fn capture(data: &StateData) -> Self {
        Self {
            limits: data.limits,
            applied: data
                .events
                .iter()
                .filter_map(|e| e.threshold.map(|v| (e.id, v)))
                .collect(),
        }
    }
    pub(super) fn valid(&self, _saved: u64) -> bool {
        self.limits.valid()
            && self.applied.len() <= 100
            && self.applied.values().all(|n| (5..=100).contains(n))
    }
    pub(super) fn apply(&self, data: &mut StateData) {
        data.limits = self.limits;
        for event in &mut data.events {
            if data.limits.threshold(event.message).is_some() {
                event.threshold = self.applied.get(&event.id).copied();
            }
        }
    }
}
impl Notices {
    pub(crate) fn limits(&self) -> Limits {
        self.data.lock().unwrap().limits
    }
}
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Preview,
    Reset,
    Apply,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuleForm {
    revision: u64,
    stage: Stage,
    #[serde(default)]
    cpu: u8,
    #[serde(default)]
    memory: u8,
    #[serde(default)]
    disk: u8,
}
pub(super) fn section(app: &App, state: &StateData) -> Markup {
    html! {
        section.panel.os-panel{
            h2{"资源告警"}
            p.muted{"每项填写 10 到 100 的整数。每 15 秒检查一次，连续 3 次达到告警值时提醒。连续 3 次降到恢复值或以下时通知恢复。首页使用相同的告警值。"}
            (app.node.records.rules.note())
            form method="post" action="/notifications/rules"{
                input type="hidden" name="revision" value=(state.settings_revision);
                div.rule-fields{
                    @for (idx,(key,name,limit)) in state.limits.fields().iter().enumerate(){
                        label{
                            b{(name)" 告警值（%）"}
                            input type="number" min="10" max="100" step="1" required name=(key) value=(limit);
                            small{ "当前恢复值 "(*limit-5)"%" @if state.watches[idx+1].active{" · 告警中"}}
                        }
                    }
                }
                div.buttons.os-actions{
                    button.control name="stage" value="preview"{"预览设置"}
                    button.control form="reset-rules" name="stage" value="reset"{"恢复默认值"}
                }
            }
            form id="reset-rules" method="post" action="/notifications/rules"{
                input type="hidden" name="revision" value=(state.settings_revision);
            }
        }
    }
}
fn reject(app: &App, text: &'static str, status: StatusCode) -> Response {
    let mut r = page(
        app.demo(),
        "server",
        "资源告警",
        false,
        html! {
            section.panel.narrow{
                h1{"设置未更改"}p{(text)}
                a.control href="/notifications"{"返回通知页"}
            }
        },
    )
    .into_response();
    *r.status_mut() = status;
    r
}
fn preview(app: &App, revision: u64, old: Limits, new: Limits) -> Response {
    page(app.demo(),"server","核对告警设置",false,html!{
        section.panel.narrow{
            h1{"核对告警设置"}
            @if old==new{
                p{"当前已使用这组告警值。"}
                a.control href="/notifications"{"返回通知页"}
            }@else{
                p.muted{"告警值与恢复值相差 5 个百分点。以下列出调整后的告警条件。"}
                @for ((_,name,a),(_,_,b)) in old.fields().into_iter().zip(new.fields()){
                    div.panel-version{
                        div{b{(name)" · "(a)"% → "(b)"%"} small{"告警 ≥ "(b)"% · 恢复 ≤ "(b-5)"%"}}
                        @if a==b{span.muted{"不变"}}
                    }
                }
                p{"修改的指标从下次检查开始重新计数。已发出的告警会按新恢复值判断是否恢复，历史消息和待发送通知保持原样。"}
                @if !app.node.records.rules.enabled(){
                    p.warn{"当前仅在内存中生效，重启后不会保留本次修改。"}
                }
                form.buttons.os-actions method="post" action="/notifications/rules"{
                    input type="hidden" name="revision" value=(revision);
                    @for (key,_,value) in new.fields(){input type="hidden" name=(key) value=(value);}
                    a.control href="/notifications"{"取消"}
                    button.primary name="stage" value="apply"{(icon("check"))"确认应用设置"}
                }
            }
        }
    }).into_response()
}
pub(super) async fn change(State(app): State<App>, Form(f): Form<RuleForm>) -> Response {
    let new = match f.stage {
        Stage::Reset => Limits::default(),
        _ => Limits {
            cpu: f.cpu,
            memory: f.memory,
            disk: f.disk,
        },
    };
    if !new.valid() {
        return reject(&app, INVALID, StatusCode::BAD_REQUEST);
    }
    let notices = &app.node.notices;
    {
        let mut data = notices.data.lock().unwrap();
        if data.settings_revision != f.revision {
            return reject(&app, STALE, StatusCode::CONFLICT);
        }
        if !matches!(f.stage, Stage::Apply) || data.limits == new {
            return preview(&app, f.revision, data.limits, new);
        }
        for (i, ((_, _, old), (_, _, next))) in data
            .limits
            .fields()
            .into_iter()
            .zip(new.fields())
            .enumerate()
        {
            if old != next {
                data.watches[i + 1].count = 0;
            }
        }
        data.limits = new;
        data.revision = data.revision.wrapping_add(1);
        data.settings_revision = data.settings_revision.wrapping_add(1);
        notices.wake.notify_one();
    }
    notices.flush(&app.node.records).await;
    app.node.ops.record("通知 · 调整资源告警值".into(), true);
    Redirect::to("/notifications").into_response()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn measured_thresholds_are_retained_per_event_across_settings_and_restarts() {
        let notices = Notices::new(false);
        notices.data.lock().unwrap().limits.disk = 45;
        let mut host = Host {
            disk_total: 100,
            disk_used: 45,
            ..Default::default()
        };
        for _ in 0..3 {
            notices.sample(&host, Some(false));
        }
        {
            let mut data = notices.data.lock().unwrap();
            assert_eq!(data.events.len(), 1);
            assert_eq!(data.events[0].threshold, Some(45));
            assert!(data.events[0].payload().contains("45%"));
            data.limits.disk = 80;
        }
        host.disk_used = 76;
        for _ in 0..4 {
            notices.sample(&host, None);
        }
        assert_eq!(notices.data.lock().unwrap().events.len(), 1);
        host.disk_used = 75;
        for _ in 0..3 {
            notices.sample(&host, None);
        }
        let data = notices.data.lock().unwrap();
        assert_eq!(data.events.len(), 2);
        assert_eq!(data.events[0].threshold, Some(75));
        let settings = Settings::capture(&data);
        let raw = serde_json::to_string(&settings).unwrap();
        let settings: Settings = serde_json::from_str(&raw).unwrap();
        assert!(settings.valid(1));
        let old = serde_json::to_string(&data.events).unwrap();
        assert!(!old.contains("threshold"));
        let mut reloaded = StateData {
            events: serde_json::from_str(&old).unwrap(),
            ..Default::default()
        };
        assert_eq!(reloaded.events[1].threshold, None);
        settings.apply(&mut reloaded);
        assert_eq!(reloaded.limits.disk, 80);
        assert!(reloaded.events[1].description().2.contains("45%"));
        assert!(reloaded.events[0].description().2.contains("75%"));
    }
    #[test]
    fn malformed_saved_rules_and_missing_samples_are_rejected() {
        let mut state = StateData::default();
        state.limits.memory = 9;
        assert!(!Settings::capture(&state).valid(1));
        let mut watch = Watch::default();
        for value in [
            Some(80.),
            Some(97.),
            None,
            Some(99.),
            Some(f32::NAN),
            Some(99.),
            Some(99.),
        ] {
            assert_eq!(watch.change(value, 3, 80), None);
        }
        assert_eq!(watch.change(Some(80.), 3, 80), Some(true));
    }
}
