//! Read-only inventory. Keep file bytes out of responses, form data and logs.
use super::*;
use crate::ui::{date, size};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    name: String,
    stamp: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Directory,
    File(u64),
}
impl Item {
    fn of(bytes: Option<&[u8]>) -> Self {
        bytes.map_or(Self::Directory, |s| Self::File(s.len() as u64))
    }
    fn label(self) -> String {
        match self {
            Self::Directory => "目录".to_owned(),
            Self::File(n) => size(n),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Same,
    Directory,
    Changed,
    Replaced,
    BackupOnly,
    LiveOnly,
    Unknown,
}
impl Change {
    fn label(self) -> &'static str {
        match self {
            Self::Same => "内容相同",
            Self::Directory => "同名目录",
            Self::Changed => "内容不同",
            Self::Replaced => "类型不同",
            Self::BackupOnly => "仅备份有",
            Self::LiveOnly => "仅当前有",
            Self::Unknown => "未比较",
        }
    }
    fn different(self) -> bool {
        matches!(
            self,
            Self::Changed | Self::Replaced | Self::BackupOnly | Self::LiveOnly
        )
    }
    fn compare(saved: Option<&Option<Vec<u8>>>, now: Option<&[u8]>) -> Self {
        match (saved, now) {
            (None, _) => Self::LiveOnly,
            (Some(None), None) => Self::Directory,
            (Some(Some(old)), Some(data)) if old.as_slice() == data => Self::Same,
            (Some(Some(_)), Some(_)) => Self::Changed,
            _ => Self::Replaced,
        }
    }
}

struct Line {
    backup: Option<Item>,
    current: Option<Item>,
    change: Change,
}

// Compare exact bytes during the same bounded traversal used for a backup.
// If the source changes during that traversal, no partial comparison is shown.
fn current(
    files: &dyn Store,
    path: &str,
    saved: &storage::Contents,
) -> Result<BTreeMap<String, (Item, Change)>> {
    let mut live = BTreeMap::new();
    match files.info(path) {
        Err(MISSING) => return Ok(live),
        Err(reason) => return Err(reason),
        Ok(_) => (),
    }
    archive::visit(files, path, |name, bytes| {
        live.insert(
            name.to_owned(),
            (Item::of(bytes), Change::compare(saved.get(name), bytes)),
        );
        Ok(())
    })?;
    Ok(live)
}

struct Inventory {
    lines: BTreeMap<String, Line>,
    problem: Option<&'static str>,
    count: usize,
    total: u64,
}

fn inspect(files: &dyn Store, vault: &dyn Store, r: &Record) -> Result<Inventory> {
    let saved = storage::checked_items(r, &r.verified(vault)?, "")?;
    let mut lines = BTreeMap::new();
    let mut count = 0;
    let mut total = 0;
    for (name, bytes) in &saved {
        let backup = Item::of(bytes.as_deref());
        if let Item::File(n) = backup {
            count += 1;
            total += n;
        }
        lines.insert(
            name.clone(),
            Line {
                backup: Some(backup),
                current: None,
                change: Change::Unknown,
            },
        );
    }
    let problem = match current(files, &r.source, &saved) {
        Err(msg) => Some(msg),
        Ok(live) => {
            for line in lines.values_mut() {
                line.change = Change::BackupOnly;
            }
            for (name, (item, change)) in live {
                let line = lines.entry(name).or_insert(Line {
                    backup: None,
                    current: None,
                    change,
                });
                line.current = Some(item);
                line.change = change;
            }
            None
        }
    };
    expected(vault, &r.name, &r.stamp)?;
    Ok(Inventory {
        lines,
        problem,
        count,
        total,
    })
}

fn row(name: &str, line: &Line) -> Markup {
    html! {
        div.inventory-row{
            b{(name)}
            span{small{"备份 "}(line.backup.map(Item::label).unwrap_or_else(||"—".into()))}
            span{small{"当前 "}(line.current.map(Item::label).unwrap_or_else(||"—".into()))}
            span.changed[line.change.different()]{(line.change.label())}
        }
    }
}

fn view(record: &Record, inventory: Inventory) -> Markup {
    let Inventory {
        lines,
        problem,
        count,
        total,
    } = inventory;
    let changes = lines.values().filter(|l| l.change.different()).count();
    let dirs = lines
        .values()
        .filter(|l| l.backup == Some(Item::Directory))
        .count();
    html! {
        div.row.title{
            h1{"备份对比"}
            a.control href="/backups"{(icon("back"))"返回备份库"}
        }
        section.panel.os-panel.backup-list{
            div.row.os-head{h2{(&record.source)}span.muted{(date(record.created))" · "(if record.scheduled(){"定时"}else{"手动"})}}
            p{"备份内有 "(count)" 个文件、"(dirs)" 个目录，文件共 "(size(total))"。"}
            p.muted{"已核对 ZIP 的 SHA-256、路径和内容结构。按文件内容和路径比较，忽略权限、修改时间和历史版本。"}
            @if let Some(msg)=problem {
                p.warn{"无法完整读取当前内容，仅列出已校验的备份清单。"(msg)}
            } @else if changes>0 {
                p.warn{(changes)" 项有差异。恢复时只写入备份内的内容。"}
            } @else {
                p.hint{(icon("check"))"已比较的文件内容和目录结构一致。"}
            }
            div.inventory{
                div.inventory-row.keys{span{"相对路径"}span{"备份"}span{"当前"}span{"结果"}}
                @for (name,line) in &lines {
                    @if changes==0 || line.change.different(){(row(name,line))}
                }
                @if changes>0 && lines.len()>changes{
                    details.net-more{
                        summary{"查看其余 "(lines.len()-changes)" 项相同文件和同名目录"}
                        @for (name,line) in &lines {
                            @if !line.change.different(){(row(name,line))}
                        }
                    }
                }
            }
        }
        section.panel.os-panel.backup-list{
            div.row.os-head{h2{"恢复到新目录"} (views::download_link(record))}
            p.muted{"对比不会修改工作目录。确认恢复时将再次校验备份，保留当前位置的文件。"}
            (views::restore_form(record))
        }
    }
}

pub(super) async fn check(State(app): State<App>, Form(request): Form<Request>) -> Response {
    let result = work(&app, move |files, vault| {
        let record = Record::load(vault, &request.name)?;
        if record.stamp != request.stamp {
            return Err(STALE);
        }
        Ok(view(&record, inspect(files, vault, &record)?))
    })
    .await;
    match result {
        Ok(markup) => show(&app, "备份对比", markup),
        Err(msg) => error(&app, msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_size_edits_empty_files_directories_and_missing_sources_are_distinct() {
        let mut store = setup(true).unwrap().unwrap();
        let mut copy = crate::files::store::vault(true).unwrap().unwrap();
        let (files, vault) = (store.as_mut(), copy.as_mut());
        files.mkdir("work").unwrap();
        files.mkdir("work/dir").unwrap();
        files.write("work/old", Vec::new(), None).unwrap();
        files
            .write("work/秘密 <b>.txt", b"original value".to_vec(), None)
            .unwrap();
        files.write("work/fixed", vec![0, 1, 2, 255], None).unwrap();
        let name = storage::create(files, vault, "work", None, 1800000001).unwrap();
        let r = Record::load(vault, &name).unwrap();
        let report = inspect(files, vault, &r).unwrap();
        assert_eq!(report.count, 3);
        assert_eq!(report.total, 18);
        assert_eq!(report.lines["work/old"].change, Change::Same);
        assert_eq!(report.lines["work/dir"].change, Change::Directory);
        files.rename("work/dir", "outside").unwrap();
        files.write("work/dir", vec![], None).unwrap();
        files.rename("work/old", "work/new").unwrap();
        let key = "work/秘密 <b>.txt";
        files
            .write(
                key,
                b"modified value".to_vec(),
                Some(&files.info(key).unwrap().stamp),
            )
            .unwrap();
        let report = inspect(files, vault, &r).unwrap();
        assert_eq!(report.lines[key].change, Change::Changed);
        assert_eq!(report.lines["work/dir"].change, Change::Replaced);
        assert_eq!(report.lines["work/old"].change, Change::BackupOnly);
        assert_eq!(report.lines["work/new"].change, Change::LiveOnly);
        assert_eq!(report.lines["work/fixed"].change, Change::Same);
        let html = view(&r, report).into_string();
        assert!(html.contains("秘密 &lt;b&gt;.txt") && html.contains("4 项有差异"));
        for forbidden in ["original value", "modified value", ".perch-history"] {
            assert!(!html.contains(forbidden));
        }
        assert_eq!(files.read(key, 30).unwrap(), b"modified value");
        assert_eq!(r.stamp, Record::load(vault, &name).unwrap().stamp);
        files.rename("work", "gone").unwrap();
        let missing = inspect(files, vault, &r).unwrap();
        assert!(
            missing
                .lines
                .values()
                .all(|line| line.change == Change::BackupOnly)
        );
    }

    #[test]
    fn an_incomplete_comparison_cannot_claim_files_are_missing_or_equal() {
        let mut store = setup(true).unwrap().unwrap();
        let mut copy = crate::files::store::vault(true).unwrap().unwrap();
        let (files, vault) = (store.as_mut(), copy.as_mut());
        let name = storage::create(files, vault, "website", None, 1800000002).unwrap();
        let r = Record::load(vault, &name).unwrap();
        for i in 0..256 {
            files
                .write(&format!("website/extra-{i}"), vec![], None)
                .unwrap();
        }
        let report = inspect(files, vault, &r).unwrap();
        assert!(report.problem.is_some());
        assert!(
            report
                .lines
                .values()
                .all(|line| line.change == Change::Unknown)
        );
        let html = view(&r, report).into_string();
        assert!(html.contains("仅列出已校验") && !html.contains("extra-"));
        vault
            .write(&name, b"truncated".to_vec(), Some(&r.stamp))
            .unwrap();
        assert!(matches!(inspect(files, vault, &r), Err(CHANGED)));
        let bad = Record::load(vault, &name).unwrap();
        assert!(matches!(inspect(files, vault, &bad), Err(storage::BROKEN)));
    }
}
