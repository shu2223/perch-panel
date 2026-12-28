use super::*;
use crate::ui::{date, size};

pub(super) fn list(app: &App, rows: Result<Vec<Blob>, &str>) -> Markup {
    html! {
        div.row.title{
            h1{"应用卷备份"}
            div.buttons{
                a.control href="/backups"{(icon("folder"))"文件备份"}
                a.control href="/docker/jobs"{(icon("clock"))"任务记录"}
                a.control href="/docker"{(icon("box"))"Docker 管理"}
            }
        }
        section.panel.os-panel.backup-list{
            @match rows{
                Err(msg)=>{h2{"备份库不可用"}p{(msg)}p.muted{"请先指定只允许当前用户访问的独立备份目录。"}},
                Ok(items)=>{
                    div.row.os-head{
                        h2{"应用副本"}
                        span.muted{(items.len())" / 16 份"}
                    }
                    p.muted{"在面板部署的 FreshRSS 或 Uptime Kuma 详情中选择「备份数据卷」。先停止原应用，确认没有其他容器写入。"}
                    p.muted{"每份 TAR 最多 32 MiB、2048 项。恢复时使用相同版本的本地镜像、新容器和新数据卷。"}
                    @if volume::accepts_import(app) {
                        div.buttons{a.control href="/docker/backups/import"{(icon("folder"))"导入卷备份"}}
                    }@else{
                        p.muted{"如需从其他受信任的面板迁移副本，管理员可临时设置 PERCH_VOLUME_IMPORT=on 并重启面板。"}
                    }
                    @if items.is_empty(){p{"还没有卷备份。"}}
                    @for r in items.iter().take(16){
                        @let title=template(&r.kind).map_or("应用",|t|t.title);
                        details.backup-row{
                            summary{
                                div{b{(&r.app)}small{(title)" · "(date(r.epoch))}}
                                span{(size(r.bytes))}(icon("right"))
                            }
                            @if r.version==1{p.warn{"旧版副本没有来源平台记录，恢复时需要单独确认。"}}
                            p.muted{"SHA-256 " code{(&r.hash)}}
                            div.buttons{
                                a.control href=(url(&r.name,"download")){(icon("down"))"校验并下载"}
                                form method="post" action=(url(&r.name,"inspect")){
                                    input type="hidden" name="stamp" value=(&r.stamp);
                                    button.control{"检查恢复条件"}
                                }
                                form method="post" action=(url(&r.name,"delete")){
                                    input type="hidden" name="stamp" value=(&r.stamp);
                                    button.control.stop{"清理备份"}
                                }
                            }
                            form.os-filter method="post" action=(url(&r.name,"restore")){
                                input type="hidden" name="stamp" value=(&r.stamp);
                                input name="name" placeholder="新应用名称" aria-label="新应用名称" required maxlength="40";
                                input type="number" name="port" min="1024" max="65535" aria-label="新应用端口" placeholder="新应用端口" required;
                                (limits::choices(&ResourceLimits::default(),app))
                                button.primary{"预览恢复"}
                            }
                        }
                    }
                    p.muted{"副本可能含有用户资料和凭据。请保管好未加密的下载文件。"}
                }
            }
        }
    }
}
pub(super) fn stop(s: &Service) -> Markup {
    html! {section.panel.narrow{
        h1{"先停止应用"}
        p{"为防止数据库写入时复制到不完整的数据，先停止 " b{(&s.name)} "。停机期间用户将无法访问此应用。"}
        p.muted{"停止后回到容器详情选择「备份数据卷」。备份结束后请手动启动应用。"}
        div.buttons{
            a.control href=(service_url(s)){"返回容器"}
            a.primary href=(format!("{}/stop",service_url(s))){"查看停止操作"}
        }
    }}
}
pub(super) fn preview(s: &Service, plan: &Plan) -> Markup {
    html! {section.panel.narrow{
        h1{"备份数据卷"}
        dl{
            (pair("应用",&s.name))(pair("镜像",plan.image))
            (pair("数据卷",plan.volume.as_deref().unwrap_or_default()))
            (pair("挂载位置",plan.data_path.unwrap_or_default()))
        }
        p{"将普通文件、目录及读写权限保存到独立的备份库。只支持 32 MiB 和 2048 项以内的 TAR。请暂停所有外部写入。"}
        p.warn{"仅备份此数据卷。外部数据库、其他存储和镜像不包含在内。原应用仍会保持停止。"}
        form.buttons method="post" action=(format!("{}/backup",service_url(s))){
            input type="hidden" name="volume" value=(plan.volume.as_deref().unwrap_or_default());
            a.control href=(service_url(s)){"取消"}
            button.primary name="confirm" value="yes"{"确认备份数据卷"}
        }
    }}
}
pub(super) fn restore(r: &Blob, plan: &Plan, check: &transfer::Assessment) -> Markup {
    html! {section.panel.narrow.volume-transfer{
        h1{"恢复到独立应用"}
        dl{
            (pair("备份来源",&r.app))(pair("备份时间",date(r.epoch)))
            (pair("镜像",plan.image))
            (pair("来源平台",check.meta.platform.map_or("旧版未记录",Platform::name)))
            @if let Some(img)=&check.local{(pair("目标平台",img.platform.name()))}
            (pair("新名称",&plan.name))
            (pair("新入口",format!("127.0.0.1:{}",plan.port)))
            (limits::summary(plan.limits))
        }
        p.muted{"已校验 "(check.count)" 项。备份镜像 ID" code{(&check.meta.image_id)}}
        p{"新建容器和空卷。逐项核对内容与权限后，将启动新应用并检查本机 HTTP 响应。原卷不会被替换。"}
        p.warn{"恢复的应用会使用副本中已有的账号配置，也可能恢复出站请求、订阅和通知。请先确认不会与正在运行的任务重复。"}
        form.buttons method="post" action=(url(&r.name,"restore")){
            input type="hidden" name="stamp" value=(&r.stamp);
            input type="hidden" name="name" value=(&plan.name);
            input type="hidden" name="port" value=(plan.port);
            (limits::hidden(plan.limits))
            @if check.meta.platform.is_none(){
                label.tick{input type="checkbox" name="legacy" value="checked" required;"旧版副本没有平台记录。我已独立核对来源和目标平台一致。"}
            }
            a.control href="/docker/backups"{"取消"}
            button.primary name="confirm" value="yes"{"确认恢复并启动"}
        }
    }}
}
pub(super) fn delete(r: &Blob) -> Markup {
    html! {section.panel.narrow{
        h1{"永久删除卷备份"}
        p.warn{"将永久删除 "(&r.app)" 于 "(date(r.epoch))" 的副本，无法撤回。不会移除容器或数据卷。"}
        form.stack method="post" action=(url(&r.name,"delete")){
            input type="hidden" name="stamp" value=(&r.stamp);
            label{"输入 SHA-256 的前 8 位 " code{(&r.hash[..8])}
                input name="verify" required maxlength="8" autocomplete="off";
            }
            div.buttons{
                a.control href="/docker/backups"{"取消"}
                button.control.stop name="confirm" value="yes"{"确认永久删除"}
            }
        }
    }}
}
