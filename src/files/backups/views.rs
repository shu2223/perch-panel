use super::*;
use crate::ui::{date, size};
fn title() -> Markup {
    html! {div.row.title{h1{"备份恢复"}div.buttons{
        a.control href="/docker/backups"{(icon("box"))"卷备份"}
        a.control href="/notifications"{(icon("alert"))"通知"}
        a.control href="/files"{(icon("folder"))"文件管理"}
    }}}
}
pub(super) fn disabled(reason: &str) -> Markup {
    html! {(title())section.panel.os-panel{
        h2{"启用独立备份库"}
        p{(reason)}
        a.control href="/system/panel#workspace"{"打开面板管理"(icon("right"))}
        p.muted{"管理员可在面板配置中指定 PERCH_FILES_ROOT 和 PERCH_BACKUP_ROOT。两个目录须分开，备份目录仅允许当前用户访问。"}
        p.muted{"面板使用普通用户权限运行，无需安装 Docker。配置示例见安装包使用说明。"}
    }}
}
fn source(entries: &[Entry], selected: &str) -> Markup {
    html! {
        select name="source" aria-label="选择备份来源" required{
            option value="" selected[selected.is_empty()] disabled{"选择文件或目录"}
            @for entry in entries{
                option value=(&entry.name) selected[entry.name==selected]{(&entry.name)@if entry.dir{"/"}}
            }
        }
    }
}
fn lookup(r: &Record) -> Markup {
    html! {
        input type="hidden" name="name" value=(&r.name);
        input type="hidden" name="stamp" value=(&r.stamp);
    }
}
pub(super) fn restore_form(r: &Record) -> Markup {
    let def = format!("restore-{}-{}", r.created, &r.digest[..6]);
    html! {
            form.os-filter method="post" action="/backups"{
                (lookup(r))
                input type="text" name="target" value=(def) aria-label="恢复目录名称" maxlength="96" required;
                button.primary name="op" value="restore"{"预览恢复"}
            }
    }
}
pub(super) fn download_link(r: &Record) -> Markup {
    html! { a.control href=(format!("/backups/download?name={}",encode(&r.name))){(icon("down"))"校验并下载"} }
}
fn record(r: &Record) -> Markup {
    html! {
        details.backup-row{
            summary{
                div{b{(&r.source)}small{(date(r.created))}}
                span{(if r.scheduled(){"定时"}else{"手动"})" · "(size(r.bytes))}
                (icon("right"))
            }
            p.muted{"SHA-256 " code{(&r.digest)}}
            div.buttons{
                form method="post" action="/backups/inspect"{
                    (lookup(r))
                    button.control{(icon("list"))"校验并对比"}
                }
                (download_link(r))
                form method="post" action="/backups"{
                    (lookup(r))
                    button.control.stop name="op" value="delete"{"清理备份"}
                }
            }
            (restore_form(r))
        }
    }
}
pub(super) fn index(files: &dyn Store, vault: &dyn Store) -> Result<Markup> {
    let sources = files.list("");
    let failed = sources.is_err();
    let mut entries = sources.unwrap_or_default().entries;
    entries.retain(|e| storage::valid_source(&e.name));
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let rows = storage::list(vault)?;
    let total = rows.iter().fold(0u64, |acc, r| acc.saturating_add(r.bytes));
    let plan = schedule::State::read(vault);
    Ok(html! {
        (title())
        div.columns.backup-tools{
            section.panel.os-panel{
                h2{"工作目录备份"}
                p.muted{"选择一级文件或目录。每份最多 256 项，原始内容与 ZIP 各不超过 16 MiB。文件历史不会打包。"}
                @if failed{p.warn{"读取工作目录失败，请检查目录权限与项目数。"}}
                @else if entries.is_empty(){p.muted{"请先在工作目录准备一个可备份的文件或文件夹。"}}
                @else {
                    form.os-filter method="post" action="/backups"{
                        (source(&entries,""))
                        button.primary name="op" value="create"{"预览备份"}
                    }
                }
                p.muted{"仅保存普通文件和目录的内容。源名称最多 72 字节。备份前请暂停外部写入，数据库请先导出。"}
            }
            section.panel.os-panel{
                h2{"每日计划"}
                @match plan {
                    Ok(state)=>{
                        @let selected=state.daily.as_ref().map_or("",|d|d.source.as_str());
                        @let at=state.daily.as_ref().map_or_else(||"02:00".into(),|d|format!("{:02}:{:02}",d.next/3600%24,d.next/60%60));
                        @if let Some(day)=&state.daily{
                            p{"下次备份 " b{(&day.source)}" · "(date(day.next))}
                        } @else {p.muted{"当前未启用。停机后恢复运行时，错过的计划只补做一次。"}}
                        @if let Some((when,ok))=state.last{
                            p.warn[!ok].muted[ok]{"上次执行 "(date(when))" · "(if ok{"成功"}else{"未完成，请检查来源、空间和备份数量。"})}
                        }
                        @if !entries.is_empty(){
                            form.os-filter method="post" action="/backups"{
                                input type="hidden" name="stamp" value=(&state.stamp);
                                (source(&entries,selected))
                                label{"UTC " input type="time" name="at" value=(at) required;}
                                button.control name="op" value="schedule"{"预览计划"}
                            }
                        }
                        @if state.daily.is_some(){
                            form method="post" action="/backups"{
                                input type="hidden" name="stamp" value=(&state.stamp);
                                button.control name="op" value="cancel"{"停用计划"}
                            }
                        }
                    },
                    Err(msg)=>p.warn{(msg)}
                }
            }
        }
        section.panel.os-panel.backup-list{
            div.row.os-head{h2{"备份库"}span.muted{(rows.len())" / "(storage::MAX_COPIES)" 份 · "(size(total))}}
            @if rows.len()>=storage::MAX_COPIES{p.warn{(storage::FULL)}}
            @else if rows.len()>=storage::MAX_COPIES-7{
                p.warn{"还可保存 "(storage::MAX_COPIES-rows.len())" 份。达到上限后，新备份和每日计划都会失败，请先下载并核对旧副本。"}
            }
            p.muted{"展开记录可以核对文件清单、比较当前内容、下载或恢复到新目录。备份不会自动删除，请把重要副本下载到服务器以外的位置并妥善保管。"}
            @if rows.is_empty(){p.muted{"还没有备份。"}}
            (trim::controls(&rows))
            @for r in rows.iter().take(storage::MAX_COPIES){(record(r))}
            details.net-more{
                summary{"从本地导入备份"}
                p.muted{"仅选择你保存的 Perch 工作目录 ZIP 副本，保留原文件名。确认来源可信，导入时检查路径、大小和 SHA-256。"}
                form.os-filter method="post" enctype="multipart/form-data" action="/backups/import"{
                    input type="file" name="file" accept=".zip" required;
                    button.control{"校验并导入"}
                }
            }
        }
    })
}
pub(super) fn confirm(f: &FormData, note: &str) -> Markup {
    html! {section.panel.narrow{
        h1{"核对备份操作"}
        p{(note)}
        form.stack method="post" action="/backups"{
            input type="hidden" name="op" value=(f.op.id());
            @for (k,v) in [("name",&f.name),("source",&f.source),("stamp",&f.stamp),("at",&f.at),("target",&f.target)] {
                input type="hidden" name=(k) value=(v);
            }
            @if f.op==Op::Delete && let Some(r)=Record::from_name(&f.name){
                label{"输入 SHA-256 的前 8 位 " code{(&r.digest[..8])}
                    input name="verify" maxlength="8" autocomplete="off" required;
                }
            }
            div.buttons{
                a.control href="/backups"{"取消"}
                button.primary.stop[f.op==Op::Delete] name="confirm" value="yes"{"确认"(f.op.label())}
            }
        }
    }}
}
