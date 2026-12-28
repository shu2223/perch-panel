use super::*;
use crate::{
    host::unix_seconds,
    ops::{pages, window},
    ui::{clock, size},
};

pub(super) fn disabled(state: Workspace) -> Markup {
    html! {
        div.row.title{h1{"文件管理"}a.control href="/system/storage"{(icon("disk"))"磁盘分析"}}
        section.panel.os-panel{
            h2{"先指定工作目录"}
            @if let Workspace::Invalid(msg) = state {p.warn{(msg)}}
            p{"文件管理默认关闭。已接入版本管理的用户服务可从面板管理中创建专用目录。"}
            a.control href="/system/panel#workspace"{"打开面板管理"(icon("right"))}
            p{"在启动配置中设置 " code{"PERCH_FILES_ROOT"} "，使用个人主目录、/srv 或 /opt 下的子目录，重启面板后生效。"}
            p.muted{"请将登录密钥、程序和服务配置放在工作目录外。配置示例见安装包内的使用说明。"}
        }
    }
}
fn age(t: u64) -> String {
    match unix_seconds().saturating_sub(t) {
        _ if t == 0 => "—".into(),
        0..=59 => "刚刚".into(),
        n @ 60..=3599 => format!("{} 分钟前", n / 60),
        n @ 3600..=86399 => format!("{} 小时前", n / 3600),
        n => format!("{} 天前", n / 86400),
    }
}
pub(super) fn crumbs(dir: &str) -> Markup {
    let mut path = String::new();
    html! {div.crumbs aria-label="目录路径"{
        a href="/files"{(icon("folder"))"工作目录"}
        @for part in dir.split('/').filter(|s|!s.is_empty()){
            @let link={path=join(&path,part);url("",&path)};
            (icon("right"))
            a href=(link){(part)}
        }
    }}
}
fn hidden(path: &str, stamp: &str) -> Markup {
    html! {input type="hidden" name="path" value=(path);input type="hidden" name="stamp" value=(stamp);}
}
fn tools(dir: &str) -> Markup {
    html! {div.file-tools{
        details{
            summary.control{(icon("plus"))"新建"}
            form.os-filter method="post" action="/files/change"{
                (hidden(dir,""))
                input name="target" required maxlength="180" placeholder="文件或目录名" aria-label="新建名称";
                button.control name="action" value="folder" {"新建目录"}
                button.primary name="action" value="file" {"新建文件"}
            }
        }
        details{
            summary.primary{(icon("up"))"上传文件"}
            form.os-filter method="post" enctype="multipart/form-data" action=(url("/upload",dir)){
                input name="file" type="file" required aria-label="选择文件";
                button.primary{"上传"}
            }
            p.muted{"单个文件最多 16 MiB，已有文件不会被覆盖。"}
        }
    }}
}
pub(super) fn directory(s: &dyn Store, loc: Location) -> Result<Markup> {
    let dir = &loc.path;
    valid_dir(dir)?;
    let mut list = s.list(dir)?;
    let q = loc.q.trim();
    if q.chars().count() > 180 {
        return Err("请缩短文件名关键词。");
    }
    let count = list.entries.len();
    let needle = q.to_lowercase();
    list.entries
        .retain(|e| e.name.to_lowercase().contains(&needle));
    list.entries
        .sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
    let (page, total, range) = window(loc.page, list.entries.len());
    let base = format!("{}&q={}", url("", dir), encode(q));
    Ok(html! {
        div.row.title{h1{"文件管理"}div.buttons{
            a.control href="/backups"{(icon("disk"))"备份恢复"}
            a.control href=(url("/history",dir)){(icon("history"))"历史版本"}
        }}
        section.panel.os-panel.file-panel{
            div.row.file-bar{(crumbs(dir))(tools(dir))}
            form.os-filter method="get" action="/files"{
                input type="hidden" name="path" value=(dir);
                input type="search" name="q" value=(q) placeholder="在当前目录查找文件或文件夹" aria-label="筛选文件" maxlength="180";
                button.control{(icon("search"))"查找"}
                @if !q.is_empty(){a.control href=(url("",dir)){"清除"}}
            }
            div.file-row.keys{span{"名称"}span{"大小"}span{"修改时间"}span{"权限"}span{"操作"}}
            @if !dir.is_empty(){a.file-row.parent href=(url("",split(dir).0)){span{(icon("back"))"上级目录"}}}
            @for e in &list.entries[range]{
                @let path=join(dir,&e.name);
                div.file-row{
                    a.file-name href=(url(if e.dir{""}else{"/item"},&path)){(icon(if e.dir{"folder"}else{"file"})) span{(&e.name)}}
                    span{(if e.dir{"—".into()}else{size(e.bytes)})}
                    span title=(clock(e.modified)){(age(e.modified))}
                    span{(format!("{:03o}",e.mode))}
                    div.file-links{
                        @if e.dir{a href=(url("/item",&path)){"管理"}}
                        @else{
                            @if e.bytes<=MAX_EDIT as u64{a href=(url("/edit",&path)){"编辑"}}
                            @if e.bytes<=MAX_FILE as u64{a href=(url("/download",&path)){"下载"}}
                            @if e.bytes>MAX_FILE as u64{a href=(url("/item",&path)){"详情"}}
                        }
                    }
                }
            }
            @if list.entries.is_empty(){p.muted{(if q.is_empty(){"当前目录没有可显示的文件。"}else{"没有匹配的项目。"})}}
            (pages(&base,page,total))
            p.muted{
                @if !q.is_empty(){"找到 "(list.entries.len())" 项 · "}
                "共 "(count)" 项"
                @if list.skipped>0{" · "(list.skipped)" 项因名称、类型或权限限制未显示"}
            }
        }
    })
}
fn target_form(path: &str, stamp: &str, action: &str, title: &str, target: &str) -> Markup {
    html! {form.os-filter method="post" action="/files/change"{
        (hidden(path,stamp))
        input name="target" value=(target) required maxlength="1024" aria-label=(title);
        button.control name="action" value=(action){(title)}
    }}
}
pub(super) fn item(path: &str, e: &Entry) -> Markup {
    let (dir, name) = split(path);
    let stamp = &e.stamp;
    html! {
        div.row.title{h1{(name)}a.control href=(url("",dir)){(icon("back"))"返回目录"}}
        section.panel.os-panel.file-panel{
            div.row.file-bar{
                (crumbs(dir))
                div.buttons{
                    @if e.dir{a.primary href=(url("",path)){"打开目录"}}
                    @else{
                        @if e.bytes<=MAX_EDIT as u64{a.primary href=(url("/edit",path)){"编辑文本"}}
                        @if e.bytes<=MAX_FILE as u64{a.control href=(url("/download",path)){(icon("down"))"下载"}}
                        a.control href=(url("/history",dir)){(icon("history"))"历史版本"}
                    }
                }
            }
            p.muted{(if e.dir{"目录".into()}else{size(e.bytes)})" · 权限 "(format!("{:03o}",e.mode))" · "(age(e.modified))"修改"}
            @if !e.dir&&e.bytes>MAX_FILE as u64{p.muted{"此文件超过 16 MiB，暂不支持浏览器传输。"}}
        }
        div.columns.file-blocks{
            section.panel.os-panel{
                h2{"移动与复制"}
                p.muted{"填写相对工作目录的完整路径，目标目录须已存在。只改末尾名称即可重命名。历史版本留在原目录。"}
                (target_form(path,stamp,"move","移动或重命名",path))
                @if !e.dir&&e.bytes<=MAX_FILE as u64{
                    (target_form(path,stamp,"copy","复制文件",&join(dir,&format!("副本-{name}"))))
                }
            }
            section.panel.os-panel{
                h2{"ZIP 压缩包"}
                p.muted{"保存到当前目录，最多 256 项、合计 16 MiB。压缩时不包含历史版本。"}
                (target_form(path,stamp,"pack","压缩",&format!("{name}.zip")))
                @if !e.dir&&name.to_lowercase().ends_with(".zip"){
                    (target_form(path,stamp,"extract","解压到新目录",&name[..name.len()-4]))
                }
            }
            @if !e.dir{
                section.panel.os-panel{
                    h2{"文件权限"}
                    p.muted{"仅修改这个文件。新权限会移除执行位。"}
                    form.os-filter method="post" action="/files/change"{
                        (hidden(path,stamp))
                        input type="hidden" name="action" value="chmod";
                        select name="target" aria-label="文件权限"{
                            @for (mode,label) in [(0o600,"600 · 仅本人读写"),(0o640,"640 · 同组可读"),(0o644,"644 · 所有人可读")]{
                                option value=(format!("{mode:o}")) selected[e.mode==mode]{(label)}
                            }
                        }
                        button.control name="confirm" value="yes"{"确认更改"}
                    }
                }
                section.panel.os-panel{
                    h2{"移入历史"}
                    p.muted{"文件将从此目录移除，仍占用磁盘空间。可在当前目录的历史版本中找回。"}
                    form.os-filter method="post" action="/files/change"{
                        (hidden(path,stamp))
                        input type="hidden" name="action" value="trash";
                        button.control.stop name="confirm" value="yes"{"确认移入历史"}
                    }
                }
            }
        }
    }
}
pub(super) fn editor(path: &str, item: &Entry, text: &str) -> Markup {
    html! {
        div.row.title{h1{"编辑文本"}a.control href=(url("",split(path).0)){(icon("back"))"返回目录"}}
        section.panel.os-panel.file-panel{
            (crumbs(split(path).0))
            form method="post" action="/files/edit"{
                (hidden(path,&item.stamp))
                label for="editor"{(&item.name)}
                textarea id="editor" name="content" rows="18" spellcheck="false" autocapitalize="off" autocomplete="off"{"\n"(text)}
                div.row.file-bar{
                    span.muted{"UTF-8 · 最多 256 KiB · 修改前自动保留原文件"}
                    div.buttons{a.control href=(url("/item",path)){"取消"}button.primary{"保存修改"}}
                }
            }
        }
    }
}
pub(super) fn restore(dir: &str, e: &Entry, stamp: &str) -> Markup {
    html! {
        form method="post" action="/files/change"{
            (hidden(dir,stamp))
            input type="hidden" name="action" value="recover";
            input type="hidden" name="rev" value=(&e.name);
            input type="hidden" name="revision_stamp" value=(&e.stamp);
            button.control name="confirm" value="yes"{(if stamp=="absent"{"恢复原文件"}else{"保留当前版本并恢复"})}
        }
    }
}
pub(super) fn history(s: &dyn Store, loc: Location) -> Result<Markup> {
    use retention::saved;
    let dir = &loc.path;
    let list = retention::filtered(s, dir, &loc.q)?;
    let summary = retention::controls(dir, &list, &loc.q);
    let term = loc.q.trim();
    let base = format!("{}&q={}", url("/history", dir), encode(&loc.q));
    let (page, total, range) = window(loc.page, list.entries.len());
    Ok(html! {
        div.row.title{h1{"历史版本"}a.control href=(url("",dir)){(icon("back"))"返回目录"}}
        section.panel.os-panel.file-panel{
            (crumbs(dir))
            p.muted{"此处保留当前目录中编辑前和移入历史的文件。历史与原文件保存在同一块磁盘上，请另做异地备份。"}
            (summary)
            @if !list.entries.is_empty()||!term.is_empty(){
                form.os-filter method="get" action="/files/history"{
                    input type="hidden" name="path" value=(dir);
                    input type="search" name="q" value=(&loc.q) maxlength="180" placeholder="按原文件名筛选" aria-label="按原文件名查找";
                    button.control{"筛选版本"}
                }
                @if !term.is_empty(){a.control href=(url("/history",dir)){"查看全部版本"}}
            }
            @if list.entries.is_empty(){p{(if term.is_empty(){"还没有历史版本。"}else{"没有匹配的版本。"}) }}
            @for e in &list.entries[range]{
                @let Some(name)=original(&e.name) else{continue};
                @let dest=join(dir,name);
                @let stamp=match s.info(&dest){Ok(it) if !it.dir&&it.bytes<=MAX_FILE as u64=>it.stamp,Err(MISSING)=>"absent".into(),_=>String::new()};
                div.item.revision{
                    div.appname{b{(name)}small{(size(e.bytes))" · "(age(saved(e)/1_000_000))" · "(clock(saved(e)/1_000_000))" · "(retention::label(e))}}
                    @if e.bytes<=MAX_EDIT as u64{
                        a.control href=(format!("{}&rev={}",url("/history/compare",dir),encode(&e.name))){"查看差异"}
                    }
                    @if e.bytes<=MAX_FILE as u64{a.control href=(format!("{}&rev={}",url("/download",dir),encode(&e.name))){"下载"}}
                    @if stamp.is_empty()||(e.bytes>MAX_FILE as u64&&stamp!="absent"){span.muted{"原位置已占用"}}
                    @else{
                        (restore(dir,e,&stamp))
                    }
                }
            }
            (pages(&base,page,total))
        }
    })
}
