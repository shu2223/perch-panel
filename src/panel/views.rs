use super::*;

pub(super) fn render(app: &App, content: Markup) -> Response {
    page(
        app.demo(),
        "server",
        "面板管理",
        false,
        html! {
            div.row.title{h1{"面板管理"}a.control href="/system/panel"{(icon("refresh"))"刷新"}}

            @if crate::fleet::managed(){a.item href="/fleet/updates"{b{"更新中心"}span{"管理中心与所有 Agent →"}}}
            (content)
        },
    )
    .into_response()
}
fn option(versions: &Catalog, choice: Choice) -> Markup {
    let Ok(target) = versions.selected(choice) else {
        return html! {};
    };
    html! {
        div.panel-version{
            div{b{(choice.label())" · "(target.version.as_str())}
                small{"SHA-256 "(&target.sha256[..12])"…"}
            }
            form method="post" action="/system/panel"{
                input type="hidden" name="choice" value=(choice.key());
                input type="hidden" name="current" value=(&versions.current.sha256);
                input type="hidden" name="target" value=(&target.sha256);
                button.control{"预览"(if choice==Choice::Upgrade{"升级"}else{"回退"})}
            }
        }
    }
}
pub(super) fn overview(
    app: &App,
    status: Result<Catalog>,
    boot: autostart::Report,
    query: Option<&str>,
) -> Markup {
    let version = status
        .as_ref()
        .map_or(VERSION, |c| c.current.version.as_str());
    html! {
        div.columns.panel-info{
            section.panel.os-panel{
                h2{"版本与运行状态"}
                dl{
                    (pair("当前版本",format!("Perch {version}")))
                    (pair("系统架构",if app.demo(){"模拟主机"}else{std::env::consts::ARCH}))
                    (pair("监听地址",format!("127.0.0.1:{}",app.port)))
                    (pair("安装方式",if app.demo(){"模拟安装"}else if status.is_ok(){"用户服务 · 可切换"}else{"独立运行或手动管理"}))
                    (pair("切换条件",if app.node.jobs.busy(){"请等待当前 Docker 任务完成"}else{"无活动 Docker 任务"}))
                }
                @if let Ok(c)=&status && let Some((ts,outcome))=c.result{
                    p.warn[matches!(outcome,Outcome::Failed|Outcome::Recovered)].muted[!matches!(outcome,Outcome::Failed|Outcome::Recovered)]{
                        (crate::ui::date(ts))" · "
                        (match outcome{Outcome::Installed=>"首次安装完成",Outcome::Adopted=>"已接入版本管理",Outcome::Upgraded=>"升级并验证通过",Outcome::Reverted=>"回退并验证通过",Outcome::Recovered=>"目标版本启动失败，已恢复原版本",Outcome::Failed=>"切换未完成，请检查用户服务日志"})
                    }
                }
            }
            section.panel.os-panel{
                @if crate::fleet::managed(){h2{"管理中心更新"}p{"请从更新中心检查稳定版、安排更新和查看回退结果。"}}@else{
                h2{"可用版本"}
                @match &status{
                    Ok(c)=>{
                        @if app.demo(){p.muted{"仅模拟版本切换，不会下载软件或重启本机。"}}
                        @else{p.muted{"仅显示管理员在本机准备的版本。新包需要在服务器解压后执行 ./perch-panel --stage。"}}
                        @if c.next.is_none() && c.previous.is_none(){p{"当前没有已准备的新版本或可回退的版本。"}}
                        (option(c,Choice::Upgrade))
                        (option(c,Choice::Rollback))
                    }
                    Err(msg)=>{p{(msg)}p.muted{"请使用可信安装包。升级前核对摘要，备份配置，并保留服务商控制台或 SSH 入口。"}}
                }
                }
            }
        }
        (boot.view(app,status.is_ok(),query))
        section.panel.os-panel.panel-getting{
            h2{"本机记录"}
            p{"主机趋势保留一小时，流量按分钟保留最近七个 UTC 日期。"}
            (app.node.records.metrics.note())
            @if !app.demo() {
                @let reading = app.node.reading.read().unwrap();
                @let count = reading.host.history.iter().filter(|p|p.previous).count();
                @if count>0 {p.muted{"当前窗口含 "(count)" 个上次运行的主机样本。"}}
            }
        }
        (workspace(app,&status))
        section.panel.os-panel.panel-getting{
            h2{"首次使用"}
            a.item href="/system/checks"{div.appname{b{"接管检查"}small{"核对本机状态、权限与待配置项"}}(icon("right"))}
            p.muted{"按使用需求逐项配置。没有 Docker 时，系统管理和文件管理仍可使用。"}
            @for (link,title,detail) in [
                ("/system/maintenance","系统维护","检查更新、重启提示和可用空间"),
                ("/system/access","登录与安全","管理员账号、密码、会话与访问密钥"),
                ("/system/network","检查访问范围","核对面板和应用监听地址"),
                ("/files","管理文件","只管理指定目录中的文件"),
                ("/backups","保存独立副本","预览备份、下载、恢复和定时计划"),
                ("/notifications","接收故障通知","验证通知渠道和消息记录"),
                ("/docker/new","部署本机应用","选择模板和本机端口"),
                ("/sites","配置网站入口","绑定域名、限制来源和检查证书")
            ]{
                a.item href=(link){div.appname{b{(title)}small{(detail)}}(icon("right"))}
            }
        }
    }
}
fn workspace(app: &App, status: &Result<Catalog>) -> Markup {
    use crate::files::Workspace;
    html! {
        section.panel.os-panel.panel-getting id="workspace"{
            h2{"工作目录和备份库"}
            @match app.node.files.workspace(){
                Workspace::Managed=>{
                    p{"专用目录已启用，工作文件与本机备份分开存放。"}
                    dl{
                        (pair("文件","~/perch-data/files"))
                        (pair("备份","~/perch-data/backups"))
                    }
                }
                Workspace::Configured=>{
                    @if app.demo(){p.muted{"当前使用演示数据，退出程序后重置。"}}
                    @else{p.muted{"管理员已指定目录，请在文件和备份页面检查可用状态。面板不会覆盖手动设置。"}}
                }
                Workspace::Empty=>{
                    @if let Ok(c)=status{
                        p{"在个人主目录下新建两处专用目录，立即启用文件管理和备份恢复。已有文件不会被接入。"}
                        form method="post" action="/system/panel/workspace"{
                            input type="hidden" name="current" value=(&c.current.sha256);
                            button.primary{"预览创建目录"}
                        }
                    } @else{
                        p.muted{"可通过用户服务接入版本管理后在此创建。也可由管理员指定文件与备份目录。"}
                    }
                }
                Workspace::Invalid(msg)=>{p.warn{(msg)}}
            }
            @if matches!(app.node.files.workspace(),Workspace::Managed | Workspace::Configured){
                div.buttons{a.control href="/files"{(icon("folder"))"文件管理"}a.control href="/backups"{(icon("disk"))"备份恢复"}}
            }
        }
    }
}
pub(super) fn workspace_preview(current: &str) -> Markup {
    html! {section.panel.narrow{
        h2{"核对专用目录"}
        dl{
            (pair("工作目录","~/perch-data/files"))
            (pair("备份库","~/perch-data/backups"))
            (pair("目录权限","0700 · 仅面板运行用户"))
        }
        p{"只创建全新的目录。如果 ~/perch-data 已经存在，操作会停止。无需重启，当前会话保持有效。"}
        p.warn{"两处目录在同一台服务器上，磁盘损坏时可能一起丢失。请定期下载独立副本。"}
        form.buttons method="post" action="/system/panel/workspace"{
            input type="hidden" name="current" value=(current);
            a.control href="/system/panel#workspace"{"取消"}
            button.primary name="confirm" value="yes"{"确认创建目录"}
        }
    }}
}
pub(super) fn preview(old: &Catalog, new: &Catalog, choice: Choice) -> Markup {
    html! {section.panel.narrow{
        h2{"核对版本切换"}
        dl{
            (pair("当前版本",&old.current.version))
            (pair("切换至",&new.current.version))
            (pair("目标 SHA-256",&new.current.sha256))
        }
        p.warn{"面板将重启，需要重新登录。仅在内存中保留的记录将清空。容器和网站代理将继续运行。"}
        p.muted{"请先备份数据并确认没有外部写入。切换仅替换面板程序，无法撤销配置或业务数据变更。"}
        form.buttons method="post" action="/system/panel"{
            input type="hidden" name="choice" value=(choice.key());
            input type="hidden" name="current" value=(&old.current.sha256);
            input type="hidden" name="target" value=(&new.current.sha256);
            a.control href="/system/panel"{"取消"}
            button.primary name="confirm" value="yes"{"确认"(choice.label())}
        }
    }}
}
#[cfg(target_os = "linux")]
pub(super) fn pending() -> Markup {
    html! {section.panel.narrow{
        h2{"正在切换版本"}
        p{"请稍后重新登录，在面板管理中核对实际版本。如果目标版本未能通过启动检查，将尝试恢复原版本。"}
        p.muted{"若面板无法打开，可通过独立终端查看 systemctl --user status perch-panel。"}
        a.primary href="/system/panel"{"重新连接"}
    }}
}
