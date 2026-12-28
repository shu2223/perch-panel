//! Read-only links between host PIDs and Docker. Membership is never authorization.
//! Never show command lines, environment variables or arbitrary cgroup paths.
use super::*;
use crate::model::Service;

fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn identity(text: &str) -> Option<String> {
    // Only the host's unified hierarchy, using Docker's two default drivers.
    let mut paths = text.lines().filter_map(|line| line.strip_prefix("0::/"));
    let path = paths.next()?;
    if paths.next().is_some() {
        return None;
    }
    let id = if let Some(part) = path.strip_prefix("system.slice/docker-") {
        part.strip_suffix(".scope")?
    } else {
        path.strip_prefix("docker/")?
    };
    valid_id(id).then(|| id.to_owned())
}

pub(super) fn simulated(app: &App, pid: u32) -> Option<String> {
    let sim = app.node.simulation.as_ref()?.lock().ok()?;
    Some(sim.container_for_pid(pid)?.id.clone())
}

pub(super) async fn card(app: &App, proc: &Process, id: &str, stamp: u64) -> Markup {
    let lookup = async {
        if app.demo() {
            let s = app.find(id).await.ok()?;
            return (s.id == id && matches!(s.state.as_str(), "running" | "paused")).then_some(
                crate::engine::ProcessOwner {
                    name: s.name,
                    image: s.image,
                    project: s.project,
                },
            );
        }
        crate::engine::Engine::connect()
            .await
            .ok()?
            .process_owner(id)
            .await
    };
    let found = tokio::time::timeout(Duration::from_secs(4), lookup).await;
    let timed_out = found.is_err();
    let verified = found.ok().flatten().filter(|_| {
        info(app, proc)
            .is_some_and(|now| now.stamp == stamp && now.container.as_deref() == Some(id))
    });
    html! {
        section.panel.os-panel {
            h2{"所属容器"}
            @if let Some(s)=verified {
                @let url=format!("/docker/c/{id}");
                dl{
                    (pair("容器",&s.name))
                    (pair("镜像",&s.image))
                    @if let Some(project)=&s.project {
                        (pair("Compose 项目",project))
                    }
                }
                div.buttons.os-actions{
                    a.control href=(&url){"容器详情"(icon("right"))}
                    a.control href=(format!("{url}?tab=processes")){"容器进程"(icon("right"))}
                    a.control href=(format!("{url}?tab=logs")){"查看容器日志"(icon("right"))}
                }
            } @else if timed_out {
                p.muted{"Docker 响应超时，暂时无法核对容器。进程信息仍可查看，请稍后刷新。"}
            } @else {
                p.muted{"检测到容器进程，暂时无法核对容器。请刷新页面或检查 Docker 连接和权限。"}
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn members(id: &str) -> Option<std::collections::HashSet<u32>> {
    use std::io::Read;
    if !valid_id(id) {
        return None;
    }
    for path in [
        format!("/sys/fs/cgroup/system.slice/docker-{id}.scope/cgroup.procs"),
        format!("/sys/fs/cgroup/docker/{id}/cgroup.procs"),
    ] {
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let mut contents = String::new();
        file.take(65537).read_to_string(&mut contents).ok()?;
        if contents.len() > 65536 {
            return None;
        }
        return contents.lines().map(|s| s.parse::<u32>().ok()).collect();
    }
    None
}

const LIMIT: usize = 100;

fn rows(app: &App, id: &str, mut sampled: Vec<Process>) -> Option<Vec<(Process, u64)>> {
    if !valid_id(id) {
        return None;
    }
    if app.demo() {
        sampled.retain(|proc| simulated(app, proc.pid).as_deref() == Some(id));
    } else {
        #[cfg(target_os = "linux")]
        {
            let pids = members(id)?;
            sampled.retain(|proc| pids.contains(&proc.pid));
        }
        #[cfg(not(target_os = "linux"))]
        return None;
    }
    sampled.sort_unstable_by(|a, b| {
        b.cpu
            .total_cmp(&a.cpu)
            .then_with(|| b.memory.cmp(&a.memory))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    Some(
        sampled
            .into_iter()
            .take(LIMIT)
            .filter_map(|proc| {
                let live = info(app, &proc)?;
                (live.container.as_deref() == Some(id)).then_some((proc, live.stamp))
            })
            .collect(),
    )
}

pub(crate) async fn container_processes(app: &App, service: &Service) -> Markup {
    if !matches!(service.state.as_str(), "running" | "paused") {
        return html! { section.panel.os-panel{h2{"容器进程"}p.muted{"该容器没有稳定运行的进程。请先查看容器状态和运行日志。"}}};
    }
    let (sampled, epoch, ready, stale) = {
        let data = app.node.reading.read().unwrap();
        (
            data.host.processes.clone(),
            data.epoch,
            data.host.ready && data.host.cores > 0,
            data.sampled.elapsed() > Duration::from_secs(10),
        )
    };
    let id = service.id.clone();
    let current = app.clone();
    let verified = if stale {
        None
    } else {
        tokio::task::spawn_blocking(move || rows(&current, &id, sampled))
            .await
            .ok()
            .flatten()
    };
    html! {
        section.panel.os-panel{
            div.row.os-head{
                h2{"容器进程"}
                a.control href=(format!("/docker/c/{}?tab=processes",service.id)){(icon("refresh"))"刷新"}
            }
            @if stale {
                p.warn{"主机采样过期。请等待下一次采样后再试。"}
            } @else if let Some(rows)=verified{
                @if rows.is_empty(){
                    p.muted{"暂未核对到进程。进程可能刚刚启动、已经退出或当前用户无法读取。请稍后刷新。"}
                } @else {
                    p.muted{(date(epoch))" · 显示 "(rows.len())" 个进程。PID 和 CPU 按主机口径计算。"}
                    div.process-list{
                        div.process-row.keys{span{"进程名"}span{"PID"}span{"CPU"}span{"内存"}}
                        @for (p,stamp) in rows{
                            div.process-row{
                                a.process-link href=(format!("/system/processes/{}?container={}&stamp={stamp}",p.pid,service.id)){b{(&p.name)}}
                                span{(p.pid)}
                                span{@if ready{(format!("{:.1}%",p.cpu))}@else{"—"}}
                                span{(size(p.memory))}
                            }
                        }
                    }
                }
                p.muted{"按主机采样的 CPU 用量排序，最多核对前 100 个直属进程。仅显示身份可核对的进程，内存合计可能包含共享部分。"}
            } @else {
                p.muted{"无法读取这个容器的进程组。请检查主机是否使用标准的 Docker cgroup v2 路径，以及面板的读取权限。"}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recognizes_only_full_ids_in_default_docker_groups() {
        let id = "a13b".repeat(16);
        for path in [
            format!("system.slice/docker-{id}.scope"),
            format!("docker/{id}"),
        ] {
            let line = format!("0::/{path}");
            assert_eq!(identity(&line), Some(id.clone()));
            for other in [
                format!("{line}/child"),
                format!("{line}\n{line}"),
                format!("2:cpu:/{path}"),
                format!("0::/user.slice/{path}"),
                format!("0::/x/../{path}"),
                line.replace(&id, &id[..12]),
                line.replace(&id, &"g".repeat(64)),
            ] {
                assert_eq!(identity(&other), None);
            }
        }
    }
}
