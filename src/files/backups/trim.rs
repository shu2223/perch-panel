//! Explicit, one-source cleanup of scheduled ZIPs. The browser selects a
//! source and a retention count, never filenames to remove.
use super::*;
use crate::ui::{date, size};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const KEEP: &[usize] = &[1, 3, 7, 14, 30];
const BATCH: usize = 10;
const COUNT: &str = "输入的数量与本次清理不符，未移除备份。";
const CORRUPT: &str = "最新定时备份或待清理的副本未通过校验。未执行批量清理，请单独核对备份。";
pub(super) const PARTIAL: &str = "清理中断，部分旧备份可能已移除。请重新核对备份库和磁盘状态。";

pub(super) fn controls(records: &[Record]) -> Markup {
    let mut sources = BTreeMap::<&str, usize>::new();
    for r in records.iter().filter(|r| r.scheduled()) {
        *sources.entry(&r.source).or_default() += 1;
    }
    sources.retain(|_, n| *n > 1);
    html! {
        @if !sources.is_empty(){
            details.net-more{
                summary{"清理旧定时备份"}
                p.muted{"仅清理选中来源的定时 ZIP。手动备份、导入的副本、应用卷和每日计划都会保留。"}
                form.os-filter action="/backups/trim" method="post"{
                    select name="source" aria-label="定时备份来源" required{
                        @if sources.len()>1{option value="" disabled selected{"选择来源"}}
                        @for (source,n) in sources{
                            option value=(source){(source)" · "(n)" 份"}
                        }
                    }
                    select name="keep" aria-label="定时备份保留数量"{
                        @for &n in KEEP{option value=(n) selected[n==7]{"保留最近 "(n)" 份"}}
                    }
                    button.control name="stage" value="preview"{"预览清理"}
                }
            }
        }
    }
}

struct Plan {
    stamp: String,
    newest: Record,
    remove: Vec<Record>,
    total: usize,
    eligible: usize,
}

fn field(hash: &mut Sha256, value: &str) {
    hash.update((value.len() as u64).to_be_bytes());
    hash.update(value.as_bytes());
}

fn plan(vault: &dyn Store, source: &str, keep: usize) -> Result<Plan> {
    if !KEEP.contains(&keep) || !storage::valid_source(source) {
        return Err("请选择有效的备份来源与保留数量。");
    }
    let mut rows = storage::list(vault)?;
    rows.retain(|r| r.scheduled() && r.source == source);
    let newest = rows.first().ok_or(STALE)?.clone();
    let total = rows.len();
    let mut hash = Sha256::new();
    hash.update(b"perch-scheduled-trim-v1");
    field(&mut hash, source);
    hash.update([keep as u8]);
    let now = unix_seconds();
    for row in &rows {
        let slot = u64::from_str_radix(&row.tag[1..], 16).map_err(|_| STALE)?;
        if slot == 0 || slot % 60 != 0 || slot > row.created || row.created > now {
            return Err("定时备份的计划时刻或保存时间异常，请核对服务器时间并逐份检查。");
        }
        field(&mut hash, &row.name);
        field(&mut hash, &row.stamp);
        hash.update(row.bytes.to_be_bytes());
    }
    let cutoff = rows.get(keep - 1).map_or(0, |r| r.created);
    // Keep all ties on the retention boundary. Clean up the oldest first.
    rows.retain(|r| r.created < cutoff);
    let eligible = rows.len();
    rows.reverse();
    rows.truncate(BATCH);
    Ok(Plan {
        stamp: format!("{:x}", hash.finalize()),
        newest,
        remove: rows,
        total,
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
    source: String,
    keep: usize,
    stage: Stage,
    #[serde(default)]
    stamp: String,
    #[serde(default)]
    count: String,
}

fn preview(f: &Trim, p: &Plan) -> Markup {
    let bytes = p
        .remove
        .iter()
        .fold(0_u64, |sum, r| sum.saturating_add(r.bytes));
    let n = p.remove.len();
    html! {
        div.row.title{h1{"核对定时备份清理"}}
        section.panel.os-panel.file-panel{
            h2{(&f.source)" · "(p.total)" 份定时备份"}
            p.muted{"本次仅处理这个来源。保留最近 "(f.keep)" 份及保留边界同一秒的副本。手动、导入、其他来源和应用卷备份不变。"}
            @if n==0{
                p{"没有符合条件的旧定时备份。"}
                a.control href="/backups"{"返回备份"}
            }@else{
                p{"最新保留副本已校验 · "(date(p.newest.created))" · "(size(p.newest.bytes))}
                (views::download_link(&p.newest))
                h2{"拟清理 "(n)" 份 · "(size(bytes))}
                @if p.eligible>n{
                    p.muted{"共 "(p.eligible)" 份符合条件，每次最多清理 "(BATCH)" 份，本次从最早的开始。"}
                }
                p.warn{"下列定时备份将永久移除。请先将需要的副本下载到其他位置。"}
                @for r in &p.remove{
                    div.item.revision{
                        div.appname{
                            b{(date(r.created))}
                            small{(size(r.bytes))" · SHA-256 前 12 位 "(&r.digest[..12])}
                        }
                        (views::download_link(r))
                    }
                }
                form.stack method="post" action="/backups/trim"{
                    input type="hidden" name="source" value=(&f.source);
                    input type="hidden" name="keep" value=(f.keep);
                    input type="hidden" name="stamp" value=(&p.stamp);
                    label{"输入本次清理数量 "(n)" 以确认"
                        input name="count" inputmode="numeric" required maxlength="2" autocomplete="off";
                    }
                    div.buttons{
                        a.control href="/backups"{"取消"}
                        button.control.stop name="stage" value="confirm"{"永久清理所列备份"}
                    }
                }
            }
        }
    }
}

fn verify(vault: &dyn Store, r: &Record) -> Result<()> {
    let data = r.verified(vault).map_err(|_| CORRUPT)?;
    storage::checked_items(r, &data, "check").map_err(|_| CORRUPT)?;
    Ok(())
}
fn execute(vault: &mut dyn Store, f: &Trim) -> Result<Option<Markup>> {
    let p = plan(vault, &f.source, f.keep)?;
    if f.stage == Stage::Confirm {
        if p.stamp != f.stamp || p.remove.is_empty() {
            return Err(STALE);
        }
        if f.count != p.remove.len().to_string() {
            return Err(COUNT);
        }
    }
    if !p.remove.is_empty() {
        // Read and validate only one ZIP at a time. A damaged copy is left
        // for individual inspection, even when it would have been removed.
        verify(vault, &p.newest)?;
        for r in &p.remove {
            verify(vault, r)?;
        }
    }
    if f.stage == Stage::Preview {
        return Ok(Some(preview(f, &p)));
    }
    // Recheck the inventory after potentially long reads, before any unlink.
    if plan(vault, &f.source, f.keep)?.stamp != p.stamp {
        return Err(STALE);
    }
    for r in &p.remove {
        expected(vault, &p.newest.name, &p.newest.stamp).map_err(|_| PARTIAL)?;
        vault
            .remove_archive(&r.name, &r.stamp)
            .map_err(|_| PARTIAL)?;
    }
    Ok(None)
}

pub(super) async fn trim(State(app): State<App>, Form(form): Form<Trim>) -> Response {
    let node = app.node.clone();
    let result = work(&app, move |_, vault| {
        let result = execute(vault, &form);
        if form.stage == Stage::Confirm {
            node.ops
                .record("备份 · 清理旧定时备份".into(), result.is_ok());
        }
        result
    })
    .await;
    match result {
        Ok(Some(content)) => show(&app, "核对定时备份清理", content),
        Ok(None) => Redirect::to("/backups").into_response(),
        Err(msg) => error(&app, msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const START: u64 = 1_710_000_000;
    fn add(v: &mut dyn Store, source: &str, day: u64, at: u64) -> String {
        let fs = setup(true).unwrap().unwrap();
        storage::create(
            fs.as_ref(),
            v,
            source,
            Some(START + day * 86400),
            START + at * 86400,
        )
        .unwrap()
    }
    fn populate(n: u64) -> Box<dyn Store> {
        let mut store = crate::files::store::vault(true).unwrap().unwrap();
        for i in 0..n {
            add(store.as_mut(), "website", i, i);
        }
        store
    }
    fn request(v: &dyn Store, keep: usize) -> Trim {
        let p = plan(v, "website", keep).unwrap();
        Trim {
            source: "website".into(),
            stage: Stage::Confirm,
            keep,
            stamp: p.stamp,
            count: p.remove.len().to_string(),
        }
    }
    #[test]
    fn manual_imported_and_other_sources_stay_out_of_the_batch() {
        let mut store = populate(16);
        let v = store.as_mut();
        let fs = setup(true).unwrap().unwrap();
        let other = add(v, "app.conf", 0, 0);
        let manual = storage::create(fs.as_ref(), v, "website", None, START).unwrap();
        let oldest = plan(v, "website", 7).unwrap().remove[0].clone();
        let bytes = oldest.verified(v).unwrap();
        storage::import(v, &oldest.name, bytes).unwrap();
        let imported = oldest.name.replacen("-s", "-m", 1);
        v.write("perch-daily-v1.json", b"unchanged".to_vec(), None)
            .unwrap();
        v.write("volume.tar", vec![0, 1], None).unwrap();
        let p = plan(v, "website", 3).unwrap();
        assert_eq!((p.eligible, p.remove.len()), (13, 10));
        assert_eq!(p.remove[0].created, START);
        let mut f = request(v, 3);
        f.stage = Stage::Preview;
        let view = execute(v, &f).unwrap().unwrap().into_string();
        assert!(view.contains("拟清理 10 份") && view.contains("最新保留副本已校验"));
        assert_eq!(storage::list(v).unwrap().len(), 19);
        f.stage = Stage::Confirm;
        assert!(execute(v, &f).unwrap().is_none());
        assert_eq!(execute(v, &f).err(), Some(STALE));
        assert_eq!(storage::list(v).unwrap().len(), 9);
        let next = request(v, 3);
        assert_eq!(next.count, "3");
        execute(v, &next).unwrap();
        assert_eq!(storage::list(v).unwrap().len(), 6);
        for n in [other, manual, imported] {
            Record::load(v, &n).unwrap().verified(v).unwrap();
        }
        assert_eq!(v.read("perch-daily-v1.json", 64).unwrap(), b"unchanged");
        assert_eq!(v.read("volume.tar", 64).unwrap(), vec![0, 1]);
        assert!(plan(v, "website", 3).unwrap().remove.is_empty());
    }
    #[test]
    fn a_clock_tie_and_the_last_readable_scheduled_copy_stay_protected() {
        let mut store = populate(5);
        let v = store.as_mut();
        add(v, "website", 5, 6);
        add(v, "website", 6, 6);
        let f = request(v, 1);
        assert_eq!(f.count, "5");
        execute(v, &f).unwrap();
        assert_eq!(storage::list(v).unwrap().len(), 2);
        assert!(plan(v, "website", 1).unwrap().remove.is_empty());
        assert!(plan(v, "website", 0).is_err());
        assert!(plan(v, "../website", 1).is_err());
        add(v, "website", 7, 2);
        assert!(plan(v, "website", 1).is_err());
    }
    #[test]
    fn invalid_confirmation_stale_inventory_or_corruption_never_starts_removal() {
        let mut store = populate(5);
        let v = store.as_mut();
        let mut f = request(v, 1);
        f.count = "3".into();
        assert_eq!(execute(v, &f).err(), Some(COUNT));
        f.keep = 3;
        assert_eq!(execute(v, &f).err(), Some(STALE));
        f.keep = 1;
        f.count = "4".into();
        add(v, "website", 5, 5);
        assert_eq!(execute(v, &f).err(), Some(STALE));
        let latest = plan(v, "website", 1).unwrap().newest;
        let valid = latest.verified(v).unwrap();
        v.write(&latest.name, vec![1, 2, 3], Some(&latest.stamp))
            .unwrap();
        let f = request(v, 1);
        assert_eq!(execute(v, &f).err(), Some(CORRUPT));
        let modified = Record::load(v, &latest.name).unwrap();
        v.write(&latest.name, valid, Some(&modified.stamp)).unwrap();
        let last = plan(v, "website", 1).unwrap().remove.pop().unwrap();
        v.write(&last.name, vec![3, 2, 1], Some(&last.stamp))
            .unwrap();
        let f = request(v, 1);
        assert_eq!(execute(v, &f).err(), Some(CORRUPT));
        assert_eq!(storage::list(v).unwrap().len(), 6);
    }
    #[test]
    fn capacity_warning_precedes_the_limit_and_a_verified_trim_allows_new_copies() {
        let mut store = populate(57);
        let v = store.as_mut();
        let fs = setup(true).unwrap().unwrap();
        assert!(
            views::index(fs.as_ref(), v)
                .unwrap()
                .into_string()
                .contains("还可保存 7 份")
        );
        for i in 57..64 {
            add(v, "website", i, i);
        }
        assert_eq!(
            storage::create(fs.as_ref(), v, "website", None, START).err(),
            Some(storage::FULL)
        );
        let f = request(v, 30);
        execute(v, &f).unwrap();
        add(v, "website", 64, 64);
        assert_eq!(storage::list(v).unwrap().len(), 55);
    }
}
