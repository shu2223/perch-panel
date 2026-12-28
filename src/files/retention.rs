//! Trim only older revisions in one explicit directory. Rebuild and compare
//! the plan on confirmation. Never take a filename to delete from the client.
use super::*;
use crate::ui::{date, size};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
const MAX_BATCH: usize = 50;
const CHANGED_PLAN: &str = "历史版本或保留设置有变化，请重新预览。";
const COUNT: &str = "请核对待清理版本数量，再输入相同的数字确认。";
const PARTIAL: &str = "清理中断，部分旧版本可能已移除。请检查磁盘状态并重新查看历史版本。";

pub(super) fn saved(e: &Entry) -> u64 {
    e.name
        .split('-')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| e.modified.saturating_mul(1_000_000))
}
pub(super) fn label(e: &Entry) -> &str {
    e.name
        .split('-')
        .nth(1)
        .and_then(|s| s.get(..6))
        .unwrap_or("—")
}
fn total(entries: &[Entry]) -> u64 {
    entries.iter().fold(0u64, |n, e| n.saturating_add(e.bytes))
}
pub(super) fn list(s: &dyn Store, dir: &str) -> Result<Listing> {
    valid_dir(dir)?;
    let mut listing = match s.list(&versions(dir)) {
        Ok(data) => data,
        Err(MISSING) => Listing::default(),
        Err(msg) => return Err(msg),
    };
    listing
        .entries
        .retain(|e| !e.dir && original(&e.name).is_some());
    listing
        .entries
        .sort_unstable_by(|a, b| saved(b).cmp(&saved(a)).then_with(|| b.name.cmp(&a.name)));
    Ok(listing)
}
pub(super) fn filtered(s: &dyn Store, dir: &str, q: &str) -> Result<Listing> {
    if q.chars().count() > 180 || q.chars().any(char::is_control) {
        return Err("请检查文件名关键词。");
    }
    let mut listing = list(s, dir)?;
    let term = q.trim().to_lowercase();
    listing
        .entries
        .retain(|e| original(&e.name).is_some_and(|name| name.to_lowercase().contains(&term)));
    Ok(listing)
}
pub(super) fn controls(dir: &str, listing: &Listing, q: &str) -> Markup {
    let entries = &listing.entries;
    html! {
        @if !entries.is_empty(){
            div.row.os-head{
                b{(entries.len())" 个版本 · "(size(total(entries)))}
                a.control href="/backups"{"备份恢复"}
            }
            p.muted{"按原文件名分别保留最近版本。清理范围包含当前筛选结果的所有分页，容量按文件大小合计。"}
            form.os-filter method="post" action="/files/history"{
                input type="hidden" name="path" value=(dir);
                input type="hidden" name="q" value=(q);
                select name="keep" aria-label="每个文件保留数量"{
                    @for n in [1,3,5,10]{option value=(n) selected[n==5]{"每个文件保留最近 "(n)" 版"}}
                }
                button.control name="stage" value="preview"{"预览清理"}
            }
        }
        @if listing.skipped!=0{
            p.warn{"已跳过 "(listing.skipped)" 个无法识别或检查的项目，不计入大小，也不参与清理。"}
        }
    }
}
struct Plan {
    stamp: String,
    entries: Vec<Entry>,
    eligible: usize,
}
fn field(hash: &mut Sha256, text: &str) {
    hash.update((text.len() as u64).to_be_bytes());
    hash.update(text.as_bytes());
}
fn plan(s: &dyn Store, path: &str, q: &str, keep: usize) -> Result<Plan> {
    if !matches!(keep, 1 | 3 | 5 | 10) {
        return Err("请选择有效的保留数量。");
    }
    let snapshot = filtered(s, path, q)?;
    let mut groups = BTreeMap::<String, (usize, u64)>::new();
    let mut hash = Sha256::new();
    hash.update([keep as u8]);
    field(&mut hash, path);
    field(&mut hash, q);
    hash.update((snapshot.skipped as u64).to_be_bytes());
    let mut old = Vec::new();
    for item in snapshot.entries {
        field(&mut hash, &item.name);
        field(&mut hash, &item.stamp);
        hash.update(item.bytes.to_be_bytes());
        let base = original(&item.name).ok_or(UNSAFE)?;
        let group = groups.entry(base.into()).or_default();
        group.0 += 1;
        if group.0 <= keep {
            group.1 = saved(&item);
        } else if saved(&item) < group.1 {
            // Preserve ties, e.g. when two writes have the same clock tick.
            old.push(item);
        }
    }
    let eligible = old.len();
    old.reverse();
    old.truncate(MAX_BATCH);
    Ok(Plan {
        stamp: format!("{:x}", hash.finalize()),
        entries: old,
        eligible,
    })
}
#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Preview,
    Confirm,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Trim {
    path: String,
    keep: usize,
    stage: Stage,
    #[serde(default)]
    q: String,
    #[serde(default)]
    stamp: String,
    #[serde(default)]
    count: String,
}
fn preview(f: &Trim, plan: &Plan) -> Markup {
    let n = plan.entries.len();
    html! {
        div.row.title{h1{"核对历史清理"}}
        section.panel.os-panel.file-panel{
            (views::crumbs(&f.path))
            @if !f.q.trim().is_empty(){p.muted{"仅限原文件名含「"(&f.q)"」的版本。"}}
            p{"每个文件保留最近 "(f.keep)" 个历史版本，当前文件和备份库保持原样。"}
            @if n==0{
                p.muted{"没有符合清理条件的旧版本。"}
                a.control href=(format!("{}&q={}",url("/history",&f.path),encode(&f.q))){"返回历史版本"}
            }@else{
                h2{"本次清理 "(n)" 个版本 · "(size(total(&plan.entries)))}
                p.warn{"下列旧版本会永久移除，无法从历史中撤销。请先保存需要的副本。"}
                @if plan.eligible>n{
                    p.muted{"共 "(plan.eligible)" 个符合条件，每次最多清理 "(MAX_BATCH)" 个，从最早的版本开始。"}
                }
                @for item in &plan.entries{
                    div.item.revision{
                        div.appname{
                            b{(original(&item.name).unwrap_or_default())}
                            small{(size(item.bytes))" · "(date(saved(item)/1_000_000))" · "(label(item))}
                        }
                        @if item.bytes<=MAX_FILE as u64{
                            a.control href=(format!("{}&rev={}",url("/download",&f.path),encode(&item.name))){"下载"}
                        }
                    }
                }
                form method="post" action="/files/history"{
                    input type="hidden" name="path" value=(&f.path);
                    input type="hidden" name="q" value=(&f.q);
                    input type="hidden" name="keep" value=(f.keep);
                    input type="hidden" name="stamp" value=(&plan.stamp);
                    label{"输入本次清理数量 "(n)" 以确认"
                        input name="count" inputmode="numeric" required maxlength="2" autocomplete="off";
                    }
                    div.buttons.os-actions{
                        a.control href=(format!("{}&q={}",url("/history",&f.path),encode(&f.q))){"取消"}
                        button.control.stop name="stage" value="confirm"{"永久清理所列版本"}
                    }
                }
            }
        }
    }
}
fn execute(s: &mut dyn Store, form: &Trim) -> Result<Option<Markup>> {
    let expected_plan = plan(s, &form.path, &form.q, form.keep)?;
    if form.stage == Stage::Preview {
        return Ok(Some(preview(form, &expected_plan)));
    }
    if expected_plan.entries.is_empty() || form.stamp != expected_plan.stamp {
        return Err(CHANGED_PLAN);
    }
    if form.count != expected_plan.entries.len().to_string() {
        return Err(COUNT);
    }
    // Check every candidate before the first unlink. The store also checks
    // the expected revision on the private directory just before each unlink.
    for item in &expected_plan.entries {
        let file = snapshot_path(&form.path, &item.name)?;
        expected(s, &file, &item.stamp).map_err(|_| CHANGED_PLAN)?;
    }
    for item in expected_plan.entries {
        s.remove_revision(&form.path, &item.name, &item.stamp)
            .map_err(|_| PARTIAL)?;
    }
    Ok(None)
}
pub(super) async fn trim(State(app): State<App>, Form(form): Form<Trim>) -> Response {
    let action = (form.stage == Stage::Confirm).then_some("清理历史版本");
    let back = format!("{}&q={}", url("/history", &form.path), encode(&form.q));
    match run(&app, action, move |s| execute(s, &form)).await {
        Ok(Some(content)) => show(&app, "核对历史清理", content),
        Ok(None) => Redirect::to(&back).into_response(),
        Err(message) => {
            let mut response = show(
                &app,
                "历史版本",
                html! {
                    section.panel.narrow{
                        h2{"清理未完成"}p{(message)}
                        a.control href=(&back){"返回历史版本"}
                    }
                },
            );
            *response.status_mut() = match message {
                CHANGED_PLAN => StatusCode::CONFLICT,
                PARTIAL => StatusCode::INTERNAL_SERVER_ERROR,
                _ => problem_status(message),
            };
            response
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn insert(s: &mut dyn Store, dir: &str, name: &str, t: u64, nonce: u64) {
        let folder = ensure_history(s, dir).unwrap();
        let file = join(&folder, &format!("{t}-{nonce:016x}-{name}"));
        s.write(&file, t.to_string().into_bytes(), None).unwrap();
    }
    fn confirm(p: &Plan, q: &str) -> Trim {
        Trim {
            path: String::new(),
            stage: Stage::Confirm,
            q: q.into(),
            keep: 1,
            count: p.entries.len().to_string(),
            stamp: p.stamp.clone(),
        }
    }
    #[test]
    fn protect_each_newest_revision_including_trash_only_files() {
        let mut store = setup(true).unwrap().unwrap();
        let s = store.as_mut();
        let original = s.read("app.conf", 100).unwrap();
        for t in [1000, 1100, 1200] {
            insert(s, "", "app.conf", t, 0);
            insert(s, "", "gone.txt", t, 1);
            insert(s, "website", "app.conf", t, 2);
        }
        insert(s, "", "gone.txt", 1200, 3);
        let p = plan(s, "", "APP", 1).unwrap();
        assert_eq!(p.entries.len(), 2);
        assert!(p.entries.iter().all(|r| r.name.ends_with("app.conf")));
        execute(s, &confirm(&p, "APP")).unwrap();
        assert_eq!(filtered(s, "", "app").unwrap().entries.len(), 1);
        assert_eq!(filtered(s, "", "gone").unwrap().entries.len(), 4);
        assert_eq!(filtered(s, "website", "app").unwrap().entries.len(), 3);
        let whole = plan(s, "", "", 1).unwrap();
        assert_eq!(whole.entries.len(), 2);
        execute(s, &confirm(&whole, "")).unwrap();
        assert_eq!(filtered(s, "", "gone").unwrap().entries.len(), 2);
        assert_eq!(s.read("app.conf", 100).unwrap(), original);
        assert!(plan(s, "", "", 1).unwrap().entries.is_empty());
    }
    #[test]
    fn reject_stale_or_changed_scope_and_cap_the_batch() {
        let mut store = setup(true).unwrap().unwrap();
        let s = store.as_mut();
        for n in 1..=55 {
            insert(s, "", "example", n, 2);
        }
        let p = plan(s, "", "", 1).unwrap();
        assert_eq!(p.entries.len(), MAX_BATCH);
        assert_eq!(p.eligible, 54);
        assert_eq!(saved(&p.entries[0]), 1);
        let mut f = confirm(&p, "");
        f.count = "49".into();
        assert!(matches!(execute(s, &f), Err(COUNT)));
        f.count = "50".into();
        f.keep = 3;
        assert!(matches!(execute(s, &f), Err(CHANGED_PLAN)));
        assert!(matches!(
            execute(s, &confirm(&p, "exam")),
            Err(CHANGED_PLAN)
        ));
        insert(s, "", "example", 56, 2);
        assert!(matches!(execute(s, &confirm(&p, "")), Err(CHANGED_PLAN)));
        assert_eq!(list(s, "").unwrap().entries.len(), 56);
        let p = plan(s, "", "", 1).unwrap();
        execute(s, &confirm(&p, "")).unwrap();
        assert_eq!(list(s, "").unwrap().entries.len(), 6);
        assert!(matches!(execute(s, &confirm(&p, "")), Err(CHANGED_PLAN)));
        assert!(plan(s, "", "", 0).is_err());
        assert!(plan(s, "../", "", 1).is_err());
        assert!(s.remove_revision("", "app.conf", "").is_err());
        assert!(s.remove_revision("", "../../app.conf", "").is_err());
    }
}
