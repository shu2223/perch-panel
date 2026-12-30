//! Bounded journal queries. The browser selects a preset or two UTC minutes.
//! Only canonical timestamps and fixed flags reach journalctl.
use super::*;
use axum::http::header;
use time::{Date, Month, PrimitiveDateTime};
const BAD_FILTER: &str = "日志筛选条件无效。请检查服务名、级别、时间和条数。";
const BAD_TIME: &str = "请填写完整的起止时间，按 UTC 先后顺序选择，跨度最多 31 天。";
const WINDOWS: [(&str, &str); 6] = [
    ("boot", "本次启动"),
    ("previous", "上次启动"),
    ("hour", "最近 1 小时"),
    ("day", "最近 24 小时"),
    ("week", "最近 7 天"),
    ("custom", "指定时段"),
];
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct LogFilter {
    scope: Scope,
    unit: String,
    level: String,
    source: String,
    q: String,
    period: String,
    start: String,
    end: String,
    count: Option<u16>,
    export: String,
}

fn utc_minute(input: &str) -> Option<PrimitiveDateTime> {
    if input.len() != 16
        || !input.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 => b == b':',
            _ => b.is_ascii_digit(),
        })
    {
        return None;
    }
    let year = input[..4].parse().ok()?;
    if year < 1970 {
        return None;
    }
    let month = Month::try_from(input[5..7].parse::<u8>().ok()?).ok()?;
    Date::from_calendar_date(year, month, input[8..10].parse().ok()?)
        .ok()?
        .with_hms(input[11..13].parse().ok()?, input[14..].parse().ok()?, 0)
        .ok()
}
fn boundary(t: PrimitiveDateTime, end: bool) -> String {
    format!(
        "{}={:04}-{:02}-{:02} {:02}:{:02}:{} UTC",
        if end { "--until" } else { "--since" },
        t.year(),
        t.month() as u8,
        t.day(),
        t.hour(),
        t.minute(),
        if end { "59.999999" } else { "00" }
    )
}
impl LogFilter {
    fn normalize(&mut self) -> Result<()> {
        if self.level.is_empty() {
            self.level = "all".into();
        }
        if self.period.is_empty() {
            self.period = "boot".into();
        }
        if !matches!(self.export.as_str(), "" | "txt")
            || !matches!(self.source.as_str(), "" | "panel")
            || (!self.unit.is_empty() && !unit_name(&self.unit))
            || self.q.chars().count() > 64
            || self.q.chars().any(char::is_control)
            || !matches!(self.level.as_str(), "all" | "warning" | "err")
            || !matches!(self.count, None | Some(100 | 300 | 500))
            || !WINDOWS.iter().any(|(key, _)| self.period == *key)
        {
            return Err(BAD_FILTER);
        }
        if self.source == "panel"
            && (!self.unit.is_empty()
                || self.period != "boot"
                || self.count.is_some()
                || self.level != "all"
                || !self.start.is_empty()
                || !self.end.is_empty())
        {
            return Err(BAD_FILTER);
        }
        if self.period != "custom" {
            self.start.clear();
            self.end.clear();
        }
        Ok(())
    }
    fn options(&self) -> Result<Vec<String>> {
        let mut options = vec![format!("--lines={}", self.count.unwrap_or(100))];
        match self.period.as_str() {
            "boot" => options.push("--boot".into()),
            "previous" => options.push("--boot=-1".into()),
            "hour" => options.push("--since=-1hour".into()),
            "day" => options.push("--since=-24hours".into()),
            "week" => options.push("--since=-7days".into()),
            "custom" => {
                let a = utc_minute(&self.start).ok_or(BAD_TIME)?;
                let b = utc_minute(&self.end).ok_or(BAD_TIME)?;
                if b < a || b - a >= time::Duration::days(31) {
                    return Err(BAD_TIME);
                }
                options.extend([boundary(a, false), boundary(b, true)]);
            }
            _ => return Err(BAD_FILTER),
        }
        Ok(options)
    }
    fn label(&self) -> &'static str {
        WINDOWS
            .iter()
            .find(|(k, _)| *k == self.period)
            .map_or("", |(_, title)| title)
    }
}
pub(super) async fn recent(ops: &Operations, scope: Scope, unit: &str) -> Result<String> {
    journal(
        ops,
        scope,
        unit,
        "all",
        &["--lines=100".into(), "--boot".into()],
    )
    .await
}
async fn journal(
    ops: &Operations,
    scope: Scope,
    unit: &str,
    level: &str,
    options: &[String],
) -> Result<String> {
    if !unit.is_empty() && !unit_name(unit) {
        return Err(UNIT_HELP);
    }
    if !matches!(level, "all" | "warning" | "err") {
        return Err(BAD_FILTER);
    }
    let previous = options.iter().any(|v| v == "--boot=-1");
    if let Some(sim) = &ops.preview {
        let (failed, started) = {
            let sim = sim.lock().unwrap();
            (
                sim.failures().is_some(),
                sim.units
                    .iter()
                    .any(|(_, u)| u.unit == "demo-web.service" && u.active == "active"),
            )
        };
        let mut lines = Vec::new();
        if options.iter().any(|o| o.contains(" UTC")) {
            return Ok(String::new());
        }
        if previous {
            if level == "all" && (unit.is_empty() || unit == "demo-web.service") {
                lines.push("23:50:02 systemd[1] Stopped demo-web.service.");
            }
        } else {
            if (unit == "demo-web.service" || unit.is_empty()) && failed {
                lines.push("10:14:33 demo-web[1892] 无法连接上游服务，退出码 1");
                lines.push("10:14:33 systemd[1] demo-web.service: Failed with result 'exit-code'.");
            }
            if level == "all" {
                if started && (unit.is_empty() || unit == "demo-web.service") {
                    lines.push("10:17:09 systemd[1] Started demo-web.service.");
                }
                lines.push("10:14:31 systemd 已读取服务配置");
            }
        }
        return Ok(lines.join("\n"));
    }
    let mut args = vec!["--quiet", "--utc", "--output=short-iso"];
    args.extend(options.iter().map(String::as_str));
    if !unit.is_empty() {
        args.extend(["--unit", unit]);
    }
    if level != "all" {
        args.extend(["--priority", level]);
    }
    match ops
        .command(Tool::Journal, scope, &args, MAX_LOG, false)
        .await
    {
        Err(OFFLINE) if previous => {
            Err("上次启动的日志不可用。请检查是否留存了上次启动记录，以及当前用户能否读取。")
        }
        result => result,
    }
}
fn search(lines: String, term: &str) -> String {
    let term = term.trim().to_lowercase();
    if term.is_empty() {
        return lines;
    }
    lines
        .lines()
        .filter(|l| l.to_lowercase().contains(&term) || *l == "… 日志已截断。")
        .collect::<Vec<_>>()
        .join("\n")
}
fn download(lines: String, panel: bool) -> Response {
    let file = if panel {
        "attachment; filename=\"perch-operations.txt\""
    } else {
        "attachment; filename=\"perch-journal.txt\""
    };
    (
        [
            (header::CONTENT_DISPOSITION, file),
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
        ],
        lines,
    )
        .into_response()
}
pub(super) async fn logs(State(app): State<App>, Query(mut f): Query<LogFilter>) -> Response {
    let options = match f.normalize().and_then(|_| f.options()) {
        Ok(options) => options,
        Err(msg) => return error(&app, "logs", msg, StatusCode::BAD_REQUEST),
    };
    let ops = &app.node.ops;
    let panel = f.source == "panel";
    let result = if panel {
        Ok(ops
            .events
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n"))
    } else {
        journal(ops, f.scope, &f.unit, &f.level, &options).await
    }
    .map(|lines| search(lines, &f.q));
    if f.export == "txt" {
        return match result {
            Ok(lines) => download(lines, panel),
            Err(msg) => error(&app, "logs", msg, StatusCode::SERVICE_UNAVAILABLE),
        };
    }
    view(
        &app,
        "logs",
        "日志中心",
        html! {
            @if !panel && !f.unit.is_empty(){
                a.back.return-link href=(crate::navigation::from_search(&format!("/system/services/{}/{}#recent-logs",f.scope.key(),encode(&f.unit)))){"← 返回服务详情和最近日志"}
            }
            section.panel.os-panel{
                div.switches{
                    a.selected[!panel&&f.scope==Scope::System] href="/system/logs"{"系统日志"}
                    a.selected[!panel&&f.scope==Scope::User] href="/system/logs?scope=user"{"用户日志"}
                    a.selected[panel] href="/system/logs?source=panel"{"操作记录"}
                }
                form.log-query method="get"{
                    @if let Some(q)=crate::navigation::term(){input type="hidden" name="via" value=(q);}
                    @if !panel{
                        div.os-filter{
                            input type="hidden" name="scope" value=(f.scope.key());
                            input type="search" name="unit" value=(&f.unit) placeholder="服务名，如 cron.service" aria-label="按服务筛选" maxlength="255";
                            select name="level" aria-label="日志级别"{
                                @for (key,label) in [("all","全部级别"),("warning","警告及以上"),("err","错误及以上")]{
                                    option selected[key==f.level] value=(key){(label)}
                                }
                            }
                            select name="period" aria-label="时间范围"{
                                @for (key,title) in WINDOWS{option selected[key==f.period] value=(key){(title)}}
                            }
                            select name="count" aria-label="查询条数"{
                                @for count in [100,300,500]{option selected[count==f.count.unwrap_or(100)] value=(count){(count)" 条"}}
                            }
                        }
                        div.log-dates{
                            p.muted{"指定时段 · 按 UTC 填写，含结束分钟，最多 31 天。"}
                            div.os-filter{
                                label{ "从" input type="datetime-local" name="start" value=(&f.start);}
                                label{ "至" input type="datetime-local" name="end" value=(&f.end);}
                            }
                        }
                    }@else{input type="hidden" name="source" value="panel";}
                    div.os-filter{
                        input type="search" name="q" value=(&f.q) placeholder="在结果中查找" aria-label="日志关键词" maxlength="64";
                        button.primary{"筛选"}
                        button.control name="export" value="txt"{"查询并下载"}
                    }
                }
                p.muted{
                    @if panel{"最近 100 条面板操作记录 · UTC · 重启面板后清空"}
                    @else{(f.label())" · 最近 "(f.count.unwrap_or(100))" 条 · UTC · 最多 64 KiB"}
                    "。关键词仅在这些结果中查找。日志可能含敏感信息，请谨慎分享。"
                }
                (log_view(result))
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_canonical_utc_minutes_and_bounded_queries() {
        let mut f = LogFilter {
            period: "custom".into(),
            start: "2024-02-29T21:12".into(),
            end: "2024-03-01T08:42".into(),
            count: Some(500),
            ..Default::default()
        };
        f.normalize().unwrap();
        assert_eq!(
            f.options().unwrap(),
            [
                "--lines=500",
                "--since=2024-02-29 21:12:00 UTC",
                "--until=2024-03-01 08:42:59.999999 UTC"
            ]
        );
        for bad in [
            "2024-03-01T08:43",
            "2024-01-01T00:01",
            "2024-02-29T24:00",
            "2024-02-29T08:99",
            "2024-02-30T00:00",
            "2023-02-29T00:00",
            "2024-00-02T00:00",
            "2024-02-29T00:00Z",
            "--boot=-1",
            "年月日",
        ] {
            f.start = bad.into();
            assert_eq!(f.options(), Err(BAD_TIME));
        }
        f.period = "previous".into();
        f.normalize().unwrap();
        assert_eq!(f.options().unwrap(), ["--lines=500", "--boot=-1"]);
        f.count = Some(501);
        assert_eq!(f.normalize(), Err(BAD_FILTER));
    }
    #[test]
    fn a_query_cannot_hide_the_truncation_warning() {
        assert_eq!(
            search("first\nSecond\n… 日志已截断。".into(), "SECOND"),
            "Second\n… 日志已截断。"
        );
    }
}
