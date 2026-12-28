use super::*;
use crate::ui::{icon, page};
use maud::html;
pub(super) fn index(app: &App, note: Option<&str>) -> Response {
    let n = &app.node.notices;
    let state = n.data.lock().unwrap();
    let can_test = matches!(n.channel, Channel::Webhook(_) | Channel::Demo);
    page(app.demo(),"server","消息通知",false,html!{
        div.row.title{h1{"消息通知"}div.buttons{
            a.control href="/system"{(icon("monitor"))"系统信息"}
            a.control href="/notifications"{(icon("refresh"))"刷新"}
        }}
        section.panel.os-panel{
            div.row.os-head{h2{"通知渠道"}
                @if can_test {form method="post" action="/notifications"{button.control{"发送测试通知"}}}
            }
            @if let Some(msg)=note{p.warn{(msg)}}
            @match n.channel{
                Channel::Demo=>p.muted{"演示模式仅模拟送达，不向外发送消息。"},
                Channel::Local=>p.muted{"当前仅在面板内记录。管理员可用 PERCH_NOTIFY_FILE 指定 Webhook 地址文件，重启后生效。"},
                Channel::Invalid=>p.warn{"通知地址文件不可用。请检查路径、权限和地址格式，当前仅在面板内记录。"},
                Channel::Webhook(_)=>p{"已启用 Webhook。请求头附带事件编号，消息只含来源、类型、状态、时间和固定提示。发送失败最多重试两次。"},
            }
            p.muted{"系统服务失败或恢复时提醒。定时备份结束后报告结果。"}
            div.buttons{a.more href="/system/services?state=failed"{"失败服务"(icon("right"))}
                @if app.node.ops.has_checks(){a.more href="/system/availability"{"服务检查"(icon("right"))}}
                a.more href="/backups"{"备份恢复"(icon("right"))}
                @if app.node.sites.configured(){
                    a.more href="/sites/certificates"{"证书检查"(icon("right"))}
                }
            }
            @if state.cert_enabled && app.node.sites.configured(){p.muted{"已开启网站证书定时检查。提醒按整台主机汇总，通知不包含域名。"}}
        }
        (rules::section(app,&state))
        section.panel.os-panel{
            div.row.os-head{h2{"最近消息"}span.muted{"最多保留 100 条"}}
            (app.node.records.notices.note())
            @if state.events.is_empty(){p.muted{"暂无消息。"}}
            @for event in &state.events{
                @let (category,kind,text)=event.description();
                @let label=match event.status{Status::Local=>"仅面板",Status::Pending if event.tries>0=>"等待重试",Status::Pending=>"等待发送",Status::Failed=>"发送失败",Status::Sent=>"已送达",Status::Suspended=>"已停止续发",Status::Demo=>"模拟送达"};
                @let url=match category{"endpoint"=>"/system/availability","certificate"=>"/sites/certificates","service"=>"/system/services?state=failed","backup"=>"/backups","test"=>"/notifications","cpu"=>"/system/processes","memory"=>"/system/processes?sort=memory","disk"=>"/system/storage",_=>"/"};
                a.item.notice-item href=(url){
                    div.appname{b{(text)}small{ @if matches!(kind,"alert"|"error"){"告警 · "} @else if kind=="recovered"{"恢复 · "}(crate::ui::date(event.time))}}
                    span.status.caution[matches!(event.status,Status::Failed |Status::Suspended)].idle[event.status==Status::Local]{i{}(label)}
                    (icon("right"))
                }
            }
        }
    }).into_response()
}
