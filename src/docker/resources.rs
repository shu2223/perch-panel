//! On-demand catalog audit. A missing reference is never permission to delete.
use super::*;
use crate::{
    model::Resource,
    ops::{encode, pages, window},
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Kind {
    Image,
    Volume,
    Network,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Volume => "volume",
            Self::Network => "network",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Image => "镜像",
            Self::Volume => "数据卷",
            Self::Network => "网络",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Status {
    Linked,
    Idle,
    Retained,
    Unlinked,
    Unknown,
}
impl Status {
    fn key(self) -> &'static str {
        match self {
            Self::Linked => "linked",
            Self::Idle => "idle",
            Self::Retained => "retained",
            Self::Unlinked => "unlinked",
            Self::Unknown => "unknown",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Linked => "有容器引用",
            Self::Idle => "仅停用或待启动",
            Self::Retained => "有保留用途",
            Self::Unlinked => "未查到引用",
            Self::Unknown => "待核对",
        }
    }
}
struct Row<'a> {
    kind: Kind,
    item: &'a Resource,
    users: Vec<&'a Service>,
    status: Status,
    note: Option<&'static str>,
}
impl Row<'_> {
    fn matches(&self, q: &str) -> bool {
        q.is_empty()
            || self.item.name.to_lowercase().contains(q)
            || self.item.id.to_lowercase().contains(q)
            || self
                .item
                .project
                .as_ref()
                .is_some_and(|v| v.to_lowercase().contains(q))
            || self.users.iter().any(|s| {
                s.name.to_lowercase().contains(q)
                    || s.project
                        .as_ref()
                        .is_some_and(|v| v.to_lowercase().contains(q))
            })
    }
}
fn rows<'a>(snap: &'a Snapshot) -> Vec<Row<'a>> {
    let mut refs: HashMap<(Kind, &str), Vec<&Service>> = HashMap::new();
    let mut missing_image = false;
    for s in &snap.services {
        if crate::engine::valid_image_id(&s.image_id) {
            refs.entry((Kind::Image, &s.image_id)).or_default().push(s);
        } else {
            missing_image = true;
        }
        for (kind, names) in [
            (Kind::Volume, &s.volume_names),
            (Kind::Network, &s.networks),
        ] {
            for name in names {
                let users = refs.entry((kind, name)).or_default();
                // A container can mount the same volume at several destinations.
                if users.last().is_none_or(|prior| prior.id != s.id) {
                    users.push(s);
                }
            }
        }
    }
    let retained: HashSet<_> = snap.saved.iter().map(|r| r.name.as_str()).collect();
    let mut result = Vec::new();
    for (kind, items) in [
        (Kind::Image, &snap.images),
        (Kind::Volume, &snap.volumes),
        (Kind::Network, &snap.networks),
    ] {
        let key = |r: &'a Resource| {
            if kind == Kind::Image {
                r.id.as_str()
            } else {
                r.name.as_str()
            }
        };
        let mut ids = HashSet::new();
        let duplicates: HashSet<_> = items.iter().map(key).filter(|v| !ids.insert(*v)).collect();
        for item in items {
            let name = key(item);
            let ambiguous = name.is_empty()
                || duplicates.contains(name)
                || (kind == Kind::Image && !crate::engine::valid_image_id(name));
            let mut users = if ambiguous {
                vec![]
            } else {
                refs.remove(&(kind, name)).unwrap_or_default()
            };
            users.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            let note = if ambiguous {
                Some("资源标识缺失或重复，无法唯一定位。")
            } else if kind == Kind::Network && matches!(name, "bridge" | "host" | "none") {
                Some("Docker 内置网络")
            } else if kind == Kind::Volume && retained.contains(name) {
                Some("模板数据卷，可用于保留数据或重装。")
            } else if item.project.is_some() {
                Some("含 Compose 项目标记，请核对原配置。")
            } else {
                None
            };
            let status = if ambiguous
                || (users.is_empty()
                    && ((kind == Kind::Volume && snap.volume_warnings)
                        || (kind == Kind::Image && missing_image)))
            {
                Status::Unknown
            } else if users.is_empty() {
                if note.is_some() {
                    Status::Retained
                } else {
                    Status::Unlinked
                }
            } else if users
                .iter()
                .all(|s| matches!(s.state.as_str(), "exited" | "created"))
            {
                Status::Idle
            } else {
                Status::Linked
            };
            result.push(Row {
                kind,
                item,
                users,
                status,
                note,
            });
        }
    }
    result.sort_unstable_by(|a, b| {
        a.kind
            .key()
            .cmp(b.kind.key())
            .then_with(|| a.item.name.cmp(&b.item.name))
            .then_with(|| a.item.id.cmp(&b.item.id))
    });
    result
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Filter {
    kind: String,
    usage: String,
    q: String,
    page: Option<usize>,
}
const KINDS: [Kind; 3] = [Kind::Image, Kind::Volume, Kind::Network];
const STATES: [Status; 5] = [
    Status::Linked,
    Status::Idle,
    Status::Retained,
    Status::Unlinked,
    Status::Unknown,
];

pub(super) async fn index(State(app): State<App>, Query(f): Query<Filter>) -> Response {
    if f.q.chars().count() > 128
        || !f.kind.is_empty() && !KINDS.iter().any(|k| k.key() == f.kind)
        || !f.usage.is_empty() && !STATES.iter().any(|k| k.key() == f.usage)
    {
        let mut response = render(
            &app,
            "资源引用",
            html! {section.panel.narrow{p.warn{"筛选条件无效，请重新选择。"}a.control href="/docker/resources"{"重置筛选"}}},
        );
        *response.status_mut() = StatusCode::BAD_REQUEST;
        return response;
    }
    let snap = match catalog_snapshot(&app).await {
        Ok(snap) => snap,
        Err(msg) => {
            return render(
                &app,
                "资源引用",
                html! {
                    section.panel.narrow{h1{"Docker 资源引用"}p.warn{(msg)}p{"清单不可用，无法判断资源是否有引用。"}
                        div.buttons{a.control href="/docker"{"Docker 管理"}a.control href="/system/storage"{"磁盘分析"}}}
                },
            );
        }
    };
    render(&app, "资源引用", list(&snap, &f, app.port))
}
fn list(snap: &Snapshot, f: &Filter, port: u16) -> Markup {
    let mut items = rows(snap);
    let q = f.q.trim().to_lowercase();
    items.retain(|r| (f.kind.is_empty() || r.kind.key() == f.kind) && r.matches(&q));
    let total = items.len();
    let n = |state: Status| items.iter().filter(|row| row.status == state).count();
    let counts = STATES.map(n);
    let base = format!("/docker/resources?kind={}&q={}", f.kind, encode(&f.q));
    let selected = format!("{base}&usage={}", f.usage);
    items.retain(|r| f.usage.is_empty() || f.usage == r.status.key());
    let (page, count, range) = window(f.page, items.len());
    html! {
        div.row.title{
            h1{"Docker 资源引用"}
            div.buttons{
                a.control href="/system/storage"{(icon("disk"))"磁盘分析"}
                a.control href="/docker"{(icon("box"))"Docker 管理"}
                a.control href=(format!("{selected}&page={page}")){(icon("refresh"))"刷新"}
            }
        }
        section.panel.os-panel.resource-audit{
            h2{"镜像、数据卷与网络"}
            p.muted{"已对照 "(snap.services.len())" 个容器，包括停止的实例和为回退保留的版本。展开资源可查看对应容器。"}
            form.os-filter method="get"{
                input type="search" name="q" value=(&f.q) maxlength="128" placeholder="名称、ID、容器或项目" aria-label="查找资源";
                select name="kind" aria-label="资源类型"{
                    option value=""{"全部类型"}
                    @for kind in KINDS{option value=(kind.key()) selected[kind.key()==f.kind]{(kind.label())}}
                }
                input type="hidden" name="usage" value=(&f.usage);
                button.primary{"筛选"}
                a.control href="/docker/resources"{"重置"}
            }
            div.subnav{
                a.selected[f.usage.is_empty()] href=(&base){"全部 "(total)}
                @for (status,num) in STATES.iter().zip(counts){
                    a.selected[f.usage==status.key()] href=(format!("{base}&usage={}",status.key())){(status.label())" "(num)}
                }
            }
            p.muted{"仅核对本次清单中的直接引用。未查到引用的卷仍可能有数据，镜像可能用于恢复，网络也可能有其他用途。镜像层可能共享，显示大小不能直接相加估算可释放空间。"}
            @if snap.volume_warnings{p.warn{"Docker 返回了数据卷警告。卷清单可能不完整，请检查存储驱动。"}}
            @if items.is_empty(){p{"没有符合条件的资源。"}}
            @for row in &items[range]{
                details.ref-row{
                    summary{
                        div.appname{b{(&row.item.name)}small{(row.kind.label())" · "(&row.item.detail)}}
                        span.caution[row.status==Status::Unknown]{(row.status.label())@if !row.users.is_empty(){" · "(row.users.len())}}
                        (icon("right"))
                    }
                    @if !row.item.id.is_empty(){p.muted{"ID " code{(&row.item.id)}}}
                    @if let Some(owner)=&row.item.project{p.muted{"Compose 项目 "(owner)}}
                    @if let Some(message)=row.note{p.muted{(message)}}
                    @if row.status==Status::Unknown{p.warn{"信息不足，无法判定引用。"}}
                    @if row.status==Status::Unlinked{p.muted{"没有找到直接引用它的容器。请先核对备份、原项目配置及其他用途。"}}
                    @if row.kind==Kind::Volume&&row.status==Status::Retained{
                        (lifecycle::volume_link(snap,&row.item.name,port))
                    }
                    @for s in &row.users{
                        a.item href=(service_url(s)){
                            div.appname{b{(&s.name)}small{(&s.image)@if lifecycle::reserved(s){" · 保留版本"}@if let Some(project)=&s.project{" · "(project)}}}
                            (badge(s))(icon("right"))
                        }
                    }
                }
            }
            (pages(&selected,page,count))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matching_uses_exact_image_ids_and_includes_created_and_stopped_containers() {
        let image = |ch: &str| Resource {
            name: "shared:latest".into(),
            id: format!("sha256:{}", ch.repeat(64)),
            ..Default::default()
        };
        let volume = Resource {
            name: "user-data".into(),
            ..Default::default()
        };
        let mut snap = Snapshot {
            images: vec![image("a"), image("b")],
            volumes: vec![volume],
            ..Default::default()
        };
        for (name, state) in [("first", "exited"), ("second", "created")] {
            snap.services.push(Service {
                state: state.into(),
                name: name.into(),
                id: name.into(),
                image: "shared:latest".into(),
                image_id: image("b").id,
                volume_names: vec!["user-data".into(), "user-data".into()],
                ..Default::default()
            });
        }
        let found = rows(&snap);
        assert_eq!(found[0].status, Status::Unlinked);
        assert_eq!(found[1].status, Status::Idle);
        assert_eq!(found[2].users.len(), 2);
        assert_eq!(found[2].status, Status::Idle);
        snap.services[0].state = "running".into();
        assert_eq!(rows(&snap)[2].status, Status::Linked);
        snap.services[0].image_id.clear();
        assert_eq!(rows(&snap)[0].status, Status::Unknown);
    }
    #[test]
    fn duplicate_names_partial_catalog_and_reserved_resources_never_look_unused() {
        let resource = |name: &str| Resource {
            name: name.into(),
            ..Default::default()
        };
        let mut snap = Snapshot {
            networks: vec![resource("bridge"), resource("shared"), resource("shared")],
            volumes: vec![resource("notes")],
            volume_warnings: true,
            ..Default::default()
        };
        let all = rows(&snap);
        assert_eq!(all[0].status, Status::Retained);
        assert!(all[1..].iter().all(|r| r.status == Status::Unknown));
        snap.volume_warnings = false;
        snap.volumes[0].project = Some("compose".into());
        assert_eq!(rows(&snap)[3].status, Status::Retained);
    }
}
