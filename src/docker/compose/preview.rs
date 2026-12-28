//! Preview a user-provided Compose document against existing container labels.
//! These routes never execute Compose or start a job. Only the projection survives parsing.
use crate::document;
mod fields;

use super::*;
use axum::extract::{DefaultBodyLimit, Multipart, multipart::MultipartRejection};
use fields::{Config, FIELDS, Field, Proposed};
use std::collections::BTreeSet;

const TITLE: &str = "核对 Compose 配置";
const INVALID: &str = "请粘贴文本或选择一份 UTF-8 配置，大小不超过 64 KiB。";
const EXAMPLE: &str = r#"name: blog
services:
  web:
    image: wordpress:6-apache
    ports: ["127.0.0.1:8090:80"]
    depends_on: [db]
    volumes: ["site:/var/www/html"]
  db:
    image: mariadb:11.4
    volumes: ["db:/var/lib/mysql"]
volumes:
  site:
  db:
"#;

pub(super) fn routes() -> Router<App> {
    Router::new().route(
        "/docker/compose/{name}/compare",
        get(form)
            .post(compare)
            .layer(DefaultBodyLimit::max(document::MAX + 8192)),
    )
}
fn back(name: &str) -> Markup {
    html! {a.back href=(format!("/docker/compose/{name}")){(icon("back"))(name)" · Compose 项目"}}
}
fn entry(app: &App, name: &str, issue: Option<&str>) -> Response {
    let url = format!("/docker/compose/{name}/compare");
    let example = app.demo() && name == "blog" && issue.is_none();
    let body = html! {
        (back(name))
        div.row.title{h1{(TITLE)}}
        @if let Some(msg)=issue {p.warn role="alert"{(msg)}}
        p.warn.compose-caution{"提交前请移除密码、密钥和其他私密内容。"}
        div.columns.compose-input{
            section.panel.os-panel.file-panel{
                h2{"粘贴配置"}
                @if example {
                    p.muted{"示例把博客的本机端口从 8088 改为 8090。可以直接预览。"}
                } @else {
                    p.muted{"只需保留要核对的服务、镜像、端口、挂载和依赖。"}
                }
                form action=(&url) method="post" enctype="multipart/form-data" autocomplete="off"{
                    textarea name="config" required rows="13" maxlength="65536" spellcheck="false" aria-label="Compose 配置" placeholder="services:\n  web:\n    image: nginx:alpine"{
                        @if example{(EXAMPLE)}
                    }
                    button.primary type="submit"{"预览配置差异"}
                }
            }
            div{
                section.panel.os-panel{
                    h2{"选择文件"}
                    p.muted{"也可以从这台设备选择一份 YAML 或 JSON。UTF-8，最多 64 KiB。"}
                    form.stack action=(&url) method="post" enctype="multipart/form-data" autocomplete="off"{
                        input name="config" type="file" aria-label="配置文件" accept=".yaml,.yml,.json" required;
                        button.control type="submit"{"预览文件差异"}
                    }
                }
                section.panel.os-panel{
                    h2{"核对范围"}
                    p{"按服务名逐个比较镜像引用、发布端口、命名卷挂载和依赖名。会列出仅在一侧出现的服务。"}
                    p.muted{"仅在本次请求中读取。不会保存原文、展开变量、读取引用文件或更改容器。"}
                }
            }
        }
    };
    let mut response = render(app, TITLE, body);
    if issue.is_some() {
        *response.status_mut() = StatusCode::BAD_REQUEST;
    }
    response
}

async fn form(State(app): State<App>, Path(name): Path<String>) -> Response {
    if !valid(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match read_project(&app, &name).await {
        Ok(_) => entry(&app, &name, None),
        Err(msg) => error(&app, &msg),
    }
}

async fn receive(mut data: Multipart, project: &str) -> Result<Config, &'static str> {
    let Some(mut part) = data.next_field().await.map_err(|_| INVALID)? else {
        return Err(INVALID);
    };
    if part.name() != Some("config") {
        return Err(INVALID);
    }
    let mut raw = Vec::new();
    while let Some(bytes) = part.chunk().await.map_err(|_| INVALID)? {
        if raw.len() + bytes.len() > document::MAX {
            return Err(INVALID);
        }
        raw.extend_from_slice(&bytes);
    }
    drop(part);
    if data.next_field().await.map_err(|_| INVALID)?.is_some() {
        return Err(INVALID);
    }
    let text = std::str::from_utf8(&raw).map_err(|_| INVALID)?;
    fields::config(project, text.strip_prefix('\u{feff}').unwrap_or(text))
}

async fn compare(
    State(app): State<App>,
    Path(name): Path<String>,
    data: Result<Multipart, MultipartRejection>,
) -> Response {
    if !valid(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(data) = data else {
        return entry(&app, &name, Some(INVALID));
    };
    let config = match receive(data, &name).await {
        Ok(config) => config,
        Err(msg) => return entry(&app, &name, Some(msg)),
    };
    let snapshot = match app.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(msg) => return error(&app, &msg),
    };
    let items = match members(&snapshot, &name) {
        Ok(items) if items.len() <= 32 => items,
        Ok(_) => return entry(&app, &name, Some("项目超过 32 个容器，无法完整核对。")),
        Err(msg) => return error(&app, &msg),
    };
    report(&app, &name, &items, &config, &snapshot)
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum Kind {
    Changed,
    Review,
    Match,
    Current,
    Proposed,
}
impl Kind {
    fn text(self) -> &'static str {
        match self {
            Self::Changed => "有差异",
            Self::Review => "待核对",
            Self::Match => "四项一致",
            Self::Current => "仅主机有",
            Self::Proposed => "仅配置有",
        }
    }
    fn mark(self) -> Markup {
        let class = match self {
            Self::Match => "ok",
            Self::Review => "review",
            _ => "diff",
        };
        html! {span class=(format!("compare-mark {class}")){(self.text())}}
    }
}

fn difference(actual: &Field, next: &Field) -> Kind {
    if !actual.confirmed() || !next.confirmed() {
        Kind::Review
    } else if actual.values != next.values {
        Kind::Changed
    } else {
        Kind::Match
    }
}
struct Row<'a> {
    service: &'a str,
    container: Option<&'a Service>,
    now: Option<[Field; 4]>,
    next: Option<&'a Proposed>,
    kind: Kind,
}
impl<'a> Row<'a> {
    fn new(service: &'a str, container: Option<&'a Service>, next: Option<&'a Proposed>) -> Self {
        let now = container.map(fields::current);
        let kind = match (&now, next) {
            (Some(left), Some(right)) => {
                let mut state = Kind::Match;
                for (current, desired) in left.iter().zip(&right.fields) {
                    match difference(current, desired) {
                        Kind::Changed => {
                            state = Kind::Changed;
                            break;
                        }
                        Kind::Review => state = Kind::Review,
                        _ => {}
                    }
                }
                state
            }
            (None, Some(_)) => Kind::Proposed,
            _ => Kind::Current,
        };
        Self {
            service,
            container,
            now,
            next,
            kind,
        }
    }

    fn view(&self) -> Markup {
        let volume_change = match (&self.now, self.next) {
            (Some(now), Some(next)) => difference(&now[2], &next.fields[2]) != Kind::Match,
            (Some(now), None) => !now[2].values.is_empty() || !now[2].confirmed(),
            (None, Some(next)) => !next.fields[2].values.is_empty() || !next.fields[2].confirmed(),
            _ => false,
        };
        html! {
            section.panel.os-panel.compose-entry {
                div.row.os-head {
                    h2{(self.service)}
                    (self.kind.mark())
                }
                @if let Some(c)=self.container{
                    a.more href=(service_url(c)){(&c.name)" · "(crate::model::container_state(&c.state,&c.status).0)(icon("right"))}
                }
                @if self.kind==Kind::Current {
                    p.muted{"此服务未列在提交的配置里。请核实是否遗漏文件或启用条件。现有容器会保留。"}
                }
                @if self.kind==Kind::Proposed {
                    p.muted{"项目里没有对应容器。可能尚未部署或未启用。"}
                }
                div.compose-grid.compose-labels {
                    span{"对照项"}span{"当前容器"}span{"提交的配置"}
                }
                @for (i,title) in FIELDS.iter().enumerate(){
                    @let left=self.now.as_ref().map(|v| &v[i]);
                    @let right=self.next.map(|s|&s.fields[i]);
                    @let change=left.zip(right).map(|(a,b)|difference(a,b));
                    div class=(if change.is_some_and(|v|v!=Kind::Match){"compose-grid different"}else{"compose-grid"}){
                        div.compare-type{
                            b{(title)}
                            @if let Some(kind)=change.filter(|v|*v!=Kind::Match){(kind.mark())}
                        }
                        (cell(left,"当前容器"))
                        (cell(right,"提交的配置"))
                    }
                }
                @if volume_change {
                    p.warn{"挂载需要复核。更换卷或路径可能使应用看不到原数据，先备份并验证恢复。"}
                }
                @if let Some(next)=self.next{
                    @if self.now.as_ref().is_some_and(|s|s[1].confirmed()&&s[1].values.is_empty()) && !next.fields[1].values.is_empty(){
                        p.warn{"配置里声明了端口，Docker 当前没有报告发布映射。请核对容器网络和主机监听情况。"}
                    }
                    @if !next.bindings.is_empty(){
                        div.buttons.compare-links{
                            @for (port,proto) in &next.bindings{
                                a.control href=(format!("/system/network?q={port}&protocol={proto}")) target="_blank" rel="noopener"{"核对 "(port)"/"(proto)" 监听 ↗"}
                            }
                        }
                    }
                    @if next.access{p.warn{"含非回环或未指定地址的端口，发布前请核对访问范围。"}}
                    @if next.elevated{p.warn{"含权限、设备或命名空间相关设置，需要管理员另行核实。"}}
                    @if next.other{p.muted{"该服务还有未比较的配置项。"}}
                }
            }
        }
    }
}

fn cell(field: Option<&Field>, label: &str) -> Markup {
    html! {
        div.compare-values {
            small{(label)}
            @if let Some(field)=field{
                @if field.values.is_empty() && field.confirmed(){span.muted{"无"}}
                @for value in &field.values{code{(value)}}
                @if let Some(note)=field.note{span.compare-note{(note)}}
            }@else{span.muted{"—"}}
        }
    }
}

fn volume_notes(project: &str, config: &Config, snapshot: &Snapshot) -> Markup {
    if config.volumes.is_empty() {
        return html! {};
    }
    let mut notes = Vec::new();
    for (name, external) in &config.volumes {
        let found = snapshot.volumes.iter().find(|v| &v.name == name);
        let linked = |s: &Service| s.volume_names.contains(name);
        let other = snapshot
            .services
            .iter()
            .any(|s| linked(s) && s.project.as_deref() != Some(project));
        let note = if snapshot.volume_warnings && found.is_none() {
            "卷清单不完整，暂时无法核实。"
        } else if other
            || found
                .and_then(|v| v.project.as_deref())
                .is_some_and(|p| p != project)
        {
            "其他项目或容器也关联此卷，请确认是否要共用数据。"
        } else if found.is_none() && *external {
            "未在本机清单找到该外部卷，部署前需要单独准备。"
        } else if found.is_none() {
            "未在本机清单找到，切换后可能使用空卷。"
        } else if !snapshot.services.iter().any(linked) {
            "本机有同名卷，未查到引用。请核实卷中已有的数据。"
        } else {
            continue;
        };
        notes.push((name, note));
    }
    html! {
        @if !notes.is_empty(){
            details.volume-check open{
                summary{"需核对的数据卷 · "(notes.len())}
                @for (name,note) in notes {p{code{(name)}" "(note)}}
            }
        }
    }
}

fn report(
    app: &App,
    name: &str,
    items: &[Service],
    config: &Config,
    snapshot: &Snapshot,
) -> Response {
    let mut rows = Vec::new();
    let mut present = BTreeSet::new();
    let mut omitted = 0;
    for item in items {
        if !item.one_off
            && let Some(key) = item.compose_service.as_deref().filter(|s| fields::label(s))
        {
            present.insert(key);
            rows.push(Row::new(key, Some(item), config.services.get(key)));
        } else {
            omitted += 1;
        }
    }
    for (key, next) in &config.services {
        if !present.contains(key.as_str()) {
            rows.push(Row::new(key, None, Some(next)));
        }
    }
    rows.sort_by_key(|row| (row.kind == Kind::Match, row.service));
    let count = |kind| rows.iter().filter(|row| row.kind == kind).count();
    let extra = config.other || config.services.values().any(|s| s.other);
    let body = html! {
        (back(name))
        div.row.title{
            h1{"配置差异"}
            a.control href=(format!("/docker/compose/{name}/compare")){(icon("refresh"))"重新核对"}
        }
        section.panel.os-panel.compose-top{
            h2{"只读预览"}
            p{"本次读取 "(items.len())" 个容器和 "(config.services.len())" 个配置服务。按服务名匹配，多个副本分别列出。未执行任何变更。"}
            div.compare-totals{
                @for kind in [Kind::Changed,Kind::Review,Kind::Current,Kind::Proposed,Kind::Match]{
                    div{b{(count(kind))}small{(kind.text())}}
                }
            }
            @if omitted>0{p.warn{(omitted)" 个容器属于一次性任务或缺少可用的服务标签，未参与匹配。"}}
            @if extra {p.muted{"配置包含未比对字段。环境变量、命令、权限、网络等设置均需另行核对。"}}
            p.muted{"只核对下列四项。端口取自 Docker 实际映射，不代表应用可访问。镜像只比较引用，依赖只比较名称。更新前保留原配置和镜像，核实数据卷的备份与恢复方式。"}
            (volume_notes(name,config,snapshot))
            div.buttons{
                a.control href=(format!("/docker/resources?kind=volume&q={name}")){(icon("disk"))"查看卷引用"}
            }
        }
        @for row in rows{(row.view())}
    };
    render(app, "配置差异", body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_list_never_confirms_an_absent_volume() {
        let mut snap = crate::demo::Demo::default().snapshot();
        let c = fields::config(
            "blog",
            r#"
services:
  web:
    image: nginx
    volumes: ["outside:/data","previous:/old","archive_old:/archive"]
volumes:
  outside: {external: true}
  previous: {}
  archive_old: {external: true}
"#,
        )
        .unwrap();
        let full = volume_notes("blog", &c, &snap).into_string();
        assert!(
            full.contains("外部卷")
                && full.contains("可能使用空卷")
                && full.contains("本机有同名卷")
        );
        snap.volume_warnings = true;
        let partial = volume_notes("blog", &c, &snap).into_string();
        assert!(partial.contains("卷清单不完整"));
        assert!(!partial.contains("可能使用空卷") && !partial.contains("未在本机清单找到"));
    }

    #[test]
    fn requested_ports_can_be_missing_from_a_running_container() {
        let snap = crate::demo::Demo::default().snapshot();
        let db = snap
            .services
            .iter()
            .find(|s| s.name == "blog-db-1")
            .unwrap();
        let config=fields::config("blog",
            "services: {db: {image: 'mariadb:11.4', ports: ['127.0.0.1:8319:80','[::1]:8319:80','127.0.0.1:953:53/udp'], volumes: ['db:/var/lib/mysql']}}\nvolumes: {db: {}}"
        ).unwrap();
        let row = Row::new("db", Some(db), config.services.get("db"));
        assert_eq!(row.kind, Kind::Changed);
        let html = row.view().into_string();
        assert!(html.contains("Docker 当前没有报告发布映射"));
        assert_eq!(
            html.matches("/system/network?q=8319&amp;protocol=tcp")
                .count(),
            1
        );
        assert!(html.contains("/system/network?q=953&amp;protocol=udp"));
        assert!(!html.contains("挂载需要复核"));
    }
}
