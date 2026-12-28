//! Compare the current file with a specific revision in the direction of
//! recovery. Bound both CPU and memory for files with many short lines.
use super::*;
use crate::ui::{date, size};

const TOO_COMPLEX: &str = "文本行数较多，已改为分别显示两份内容。";
#[derive(Debug, PartialEq, Eq)]
enum Line<'a> {
    Keep(&'a str),
    Delete(&'a str),
    Add(&'a str),
}
fn changes<'a>(current: &'a str, restored: &'a str) -> Result<Vec<Line<'a>>> {
    let a: Vec<_> = current.split_inclusive('\n').take(2001).collect();
    let b: Vec<_> = restored.split_inclusive('\n').take(2001).collect();
    let width = b.len() + 1;
    if a.len() > 2000 || b.len() > 2000 || width * (a.len() + 1) > 500_000 {
        return Err(TOO_COMPLEX);
    }
    let mut lengths = vec![0u16; width * (a.len() + 1)];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let offset = i * width + j;
            lengths[offset] = if a[i] == b[j] {
                1 + lengths[offset + width + 1]
            } else {
                lengths[offset + width].max(lengths[offset + 1])
            };
        }
    }
    let mut lines = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let offset = i * width + j;
        if i < a.len() && j < b.len() && a[i] == b[j] {
            lines.push(Line::Keep(a[i]));
            i += 1;
            j += 1;
        } else if j == b.len() || (i < a.len() && lengths[offset + width] >= lengths[offset + 1]) {
            lines.push(Line::Delete(a[i]));
            i += 1;
        } else {
            lines.push(Line::Add(b[j]));
            j += 1;
        }
    }
    Ok(lines)
}
fn differences(before: &str, after: &str) -> Markup {
    if before == after {
        return html! {p.muted{"两个版本的内容完全相同。"}};
    }
    let Ok(rows) = changes(before, after) else {
        return html! {
            p.muted{(TOO_COMPLEX)}
            div.columns{
                div{h2{"当前内容"}pre{(before)}}
                div{h2{"恢复后的内容"}pre{(after)}}
            }
        };
    };
    let added = rows.iter().filter(|r| matches!(r, Line::Add(_))).count();
    let removed = rows.iter().filter(|r| matches!(r, Line::Delete(_))).count();
    html! {
        p.muted{"恢复后将移除 "(removed)" 行，加入 "(added)" 行。以 − 标出当前版本中将被移除的行，以 + 标出将恢复的行。"}
        pre.file-changes{
            @for item in &rows{
                @let (mark,text)=match item{Line::Keep(s)=>("  ",*s),Line::Delete(s)=>("− ",*s),Line::Add(s)=>("+ ",*s)};
                span.removed[matches!(item,Line::Delete(_))].added[matches!(item,Line::Add(_))]{
                    (mark)(text.strip_suffix("\r\n").or_else(||text.strip_suffix('\n')).unwrap_or(text))
                    @if !matches!(item,Line::Keep(_)) && !text.ends_with('\n'){small{" 〔末尾无换行〕"}}
                    @else if text.ends_with("\r\n"){small{" 〔CRLF〕"}}
                }
            }
        }
    }
}
fn content(s: &dyn Store, loc: Location) -> Result<Markup> {
    let dir = &loc.path;
    valid_dir(dir)?;
    let rev = snapshot_path(dir, &loc.rev)?;
    let name = original(&loc.rev).ok_or(UNSAFE)?;
    let active = child(dir, name)?;
    let item = s.info(&rev)?;
    if item.dir {
        return Err(UNSAFE);
    }
    let after = read_text(s, &rev);
    let current = load(s, &active);
    let mut restore_stamp = None;
    let markup = match (after, current) {
        (Ok((history, restored)), Ok((live, now))) => {
            if history.stamp != item.stamp {
                return Err(CHANGED);
            }
            if restored != now {
                restore_stamp = Some(live.stamp);
            }
            differences(&now, &restored)
        }
        (Ok((history, restored)), Err(MISSING)) => {
            if history.stamp != item.stamp {
                return Err(CHANGED);
            }
            restore_stamp = Some("absent".to_string());
            html! {p.muted{"原位置没有文件。恢复后将重新出现以下内容。"}pre{(restored)}}
        }
        (Err(BINARY), _) | (_, Err(BINARY)) => {
            html! {p.muted{"仅支持对比不超过 256 KiB 的 UTF-8 文本。可以先下载历史版本。"}}
        }
        (Err(msg), _) | (_, Err(msg)) => return Err(msg),
    };
    Ok(html! {
        div.row.title{h1{"版本差异"}a.control href=(url("/history",dir)){(icon("back"))"历史版本"}}
        section.panel.os-panel.file-panel{
            (views::crumbs(dir))
            h2{(name)}
            p.muted{"目标版本 "(retention::label(&item))" · "(date(retention::saved(&item)/1_000_000))" · "(size(item.bytes))}
            (markup)
            div.buttons.os-actions{
                @if item.bytes<=MAX_FILE as u64{
                    a.control href=(format!("{}&rev={}",url("/download",dir),encode(&item.name))){"下载历史版本"}
                }
                @if let Some(stamp)=restore_stamp{(views::restore(dir,&item,&stamp))}
            }
        }
    })
}
pub(super) async fn index(State(app): State<App>, Query(loc): Query<Location>) -> Response {
    match run(&app, None, move |s| content(s, loc)).await {
        Ok(body) => show(&app, "版本差异", body),
        Err(msg) => problem(&app, msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restoration_direction_retains_shared_lines_and_line_terminators() {
        assert_eq!(
            changes("a\nnew\nb\n", "a\nold\nb\n").unwrap(),
            [
                Line::Keep("a\n"),
                Line::Delete("new\n"),
                Line::Add("old\n"),
                Line::Keep("b\n")
            ]
        );
        for a in [
            "",
            "new",
            "two\nlines\n",
            "1\n1\n",
            "a\r\nb",
            "foo\nbar\nbaz",
        ] {
            for b in ["", "old", "two\nlines", "1\n2\n1\n", "a\nb", "bar\nfoo"] {
                let rows = changes(a, b).unwrap();
                let before: String = rows
                    .iter()
                    .filter_map(|v| match v {
                        Line::Delete(s) | Line::Keep(s) => Some(*s),
                        _ => None,
                    })
                    .collect();
                let after: String = rows
                    .iter()
                    .filter_map(|v| match v {
                        Line::Add(s) | Line::Keep(s) => Some(*s),
                        _ => None,
                    })
                    .collect();
                assert_eq!((before.as_str(), after.as_str()), (a, b));
            }
        }
        let large = "x\n".repeat(1000);
        assert_eq!(changes(&large, &large), Err(TOO_COMPLEX));
        assert_eq!(changes(&"x\n".repeat(2001), ""), Err(TOO_COMPLEX));
        let rendered = differences("<script>\n", "</pre>").into_string();
        assert!(
            rendered.contains("&lt;script&gt;")
                && !rendered.contains("<script>")
                && rendered.contains("末尾无换行")
        );
    }
}
