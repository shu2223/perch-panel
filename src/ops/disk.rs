use super::*;
use crate::ui::size;
use axum::{Form, extract::State, routing::get};
use serde::Deserialize;

#[derive(Default)]
pub(super) struct Storage {
    scan: Mutex<()>,
}
const ROOTS: [&str; 9] = [
    "/var",
    "/var/log",
    "/var/lib",
    "/var/cache",
    "/home",
    "/opt",
    "/srv",
    "/usr",
    "/",
];
struct Mount {
    path: String,
    kind: String,
    total: u64,
    free: u64,
}
#[derive(Default)]
struct Scan {
    rows: Vec<(String, u64)>,
    entries: usize,
    skips: usize,
    partial: bool,
}
#[cfg(any(test, target_os = "linux"))]
fn mount_points(text: &str) -> Vec<(String, String)> {
    let mut points = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let Some(path) = left.split_ascii_whitespace().nth(4) else {
            continue;
        };
        let Some(fs) = right.split_ascii_whitespace().next() else {
            continue;
        };
        if path != "/"
            && !matches!(
                fs,
                "ext2" | "ext3" | "ext4" | "btrfs" | "xfs" | "f2fs" | "zfs" | "vfat" | "exfat"
            )
        {
            continue;
        }
        let path = path
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\134", "\\");
        points.push((path, fs.to_string()));
    }
    points.sort_unstable();
    points.dedup();
    points.truncate(64);
    points
}

#[cfg(target_os = "linux")]
mod local {
    use super::*;
    use rustix::{
        fd::OwnedFd,
        fs::{self, AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags},
    };
    use std::{collections::HashSet, time::Instant};
    pub fn disks() -> Result<Vec<Mount>> {
        let mounts = std::fs::read_to_string("/proc/self/mountinfo")
            .map_err(|_| "无法读取本机挂载信息。")?;
        Ok(mount_points(&mounts)
            .into_iter()
            .filter_map(|(path, kind)| {
                let info = fs::statvfs(path.as_str()).ok()?;
                if info.f_blocks == 0 {
                    return None;
                }
                Some(Mount {
                    path,
                    kind,
                    total: info.f_blocks.saturating_mul(info.f_frsize),
                    free: info.f_bavail.saturating_mul(info.f_frsize),
                })
            })
            .collect())
    }
    struct Walker {
        deadline: Instant,
        seen: HashSet<u64>,
        scan: Scan,
    }
    const FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::CLOEXEC);
    impl Walker {
        fn tree(&mut self, fd: OwnedFd, depth: usize) -> u64 {
            let Ok(mut dir) = Dir::read_from(&fd) else {
                self.scan.skips += 1;
                return 0;
            };
            let mut total = 0u64;
            while let Some(entry) = dir.read() {
                if self.scan.entries >= 50000 || Instant::now() >= self.deadline {
                    self.scan.partial = true;
                    break;
                }
                let Ok(entry) = entry else {
                    self.scan.skips += 1;
                    continue;
                };
                let label = entry.file_name();
                if matches!(label.to_bytes(), b"." | b"..") {
                    continue;
                }
                self.scan.entries += 1;
                let Ok(stat) = fs::statat(&fd, label, AtFlags::SYMLINK_NOFOLLOW) else {
                    self.scan.skips += 1;
                    continue;
                };
                let bytes = match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Directory if depth < 40 => {
                        let flags = ResolveFlags::BENEATH
                            | ResolveFlags::NO_SYMLINKS
                            | ResolveFlags::NO_XDEV;
                        let Ok(sub) = fs::openat2(&fd, label, FLAGS, Mode::empty(), flags) else {
                            self.scan.skips += 1;
                            continue;
                        };
                        self.tree(sub, depth + 1)
                    }
                    FileType::RegularFile => {
                        if stat.st_nlink > 1 && !self.seen.insert(stat.st_ino) {
                            continue;
                        }
                        (stat.st_blocks as u64).saturating_mul(512)
                    }
                    _ => {
                        self.scan.skips += 1;
                        continue;
                    }
                };
                total = total.saturating_add(bytes);
                if depth == 0 {
                    self.scan
                        .rows
                        .push((label.to_string_lossy().into_owned(), bytes));
                    if self.scan.rows.len() >= 128 {
                        self.scan
                            .rows
                            .sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
                        self.scan.rows.truncate(20);
                    }
                }
            }
            total
        }
    }
    pub fn scan(root: &str) -> Result<Scan> {
        let fd = fs::openat2(
            fs::CWD,
            root,
            FLAGS,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|_| "未能打开该目录。请检查权限和路径是否存在，或确认内核支持 openat2。")?;
        let mut walker = Walker {
            deadline: Instant::now() + Duration::from_secs(5),
            seen: HashSet::new(),
            scan: Scan::default(),
        };
        walker.tree(fd, 0);
        Ok(walker.scan)
    }
}
#[cfg(not(target_os = "linux"))]
mod local {
    use super::*;
    pub fn disks() -> Result<Vec<Mount>> {
        Err("本机磁盘分析需要 Linux。")
    }
    pub fn scan(_: &str) -> Result<Scan> {
        Err("本机磁盘分析需要 Linux。")
    }
}

pub(super) fn routes() -> Router<App> {
    Router::new().route("/system/storage", get(index).post(scan))
}
async fn index(State(app): State<App>) -> Response {
    render(&app, "/var", None).await
}

#[derive(Deserialize)]
struct Target {
    root: String,
}
async fn scan(State(app): State<App>, Form(target): Form<Target>) -> Response {
    if !ROOTS.contains(&target.root.as_str()) {
        return error(
            &app,
            "storage",
            "请选择列表中的分析目录。",
            StatusCode::BAD_REQUEST,
        );
    }
    let ops = app.node.ops.clone();
    let root = target.root.clone();
    let result = if app.demo() {
        let names = match root.as_str() {
            "/var" => vec!["lib", "log", "cache", "backups"],
            "/var/log" => vec!["journal", "nginx", "apt"],
            "/" => vec!["var", "home", "usr", "opt"],
            "/home" => vec!["ubuntu", "deploy"],
            "/var/lib" => vec!["docker", "mysql", "apt"],
            _ => vec!["data", "temp"],
        };
        Ok(Scan {
            entries: 2048,
            skips: 2,
            partial: false,
            rows: names
                .into_iter()
                .enumerate()
                .map(|(i, n)| (n.into(), (2341 >> i) * 1024 * 1024))
                .collect(),
        })
    } else {
        tokio::task::spawn_blocking(move || {
            let _busy = ops
                .storage
                .scan
                .try_lock()
                .map_err(|_| "已有目录分析正在执行。")?;
            local::scan(&root)
        })
        .await
        .unwrap_or(Err("目录分析未完成。"))
    };
    render(&app, &target.root, Some(result)).await
}
async fn render(app: &App, root: &str, result: Option<Result<Scan>>) -> Response {
    let disks = if app.demo() {
        Ok(vec![
            Mount {
                path: "/".into(),
                kind: "ext4".into(),
                total: 80 << 30,
                free: (80 << 30) * 38 / 100,
            },
            Mount {
                path: "/data".into(),
                kind: "xfs".into(),
                total: 160 << 30,
                free: 95 << 30,
            },
        ])
    } else {
        tokio::task::spawn_blocking(local::disks)
            .await
            .unwrap_or(Err("磁盘查询未完成。"))
    };
    let mut result = result;
    if let Some(Ok(scan)) = &mut result {
        scan.rows.sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
    }
    view(
        app,
        "storage",
        "磁盘分析",
        html! {
            section.panel.os-panel{
                div.row{h2{"本机挂载点"}a.control href="/system/storage"{(icon("refresh"))"刷新"}}
                @match disks{
                    Err(msg)=>p.warn{(msg)},
                    Ok(disks)=>{
                        @if disks.is_empty(){p.muted{"未找到可读的本地磁盘。"}}
                        @for d in disks {
                            @let used=d.total.saturating_sub(d.free);
                            @let percent=100.*used as f64/d.total.max(1) as f64;
                            div.mount-row{
                                div.appname{b{(&d.path)}small{(&d.kind)}}
                                div.usage.caution[percent>=65.].danger[percent>=90.]{
                                    span{(format!("{percent:.1}%"))}
                                    progress max="100" value=(format!("{percent:.2}")) aria-label="已占用比例"{}
                                }
                                span{(size(d.free))" 可用 / "(size(d.total))}
                            }
                        }
                        p.muted{"按当前用户可用空间计算。同一文件系统可能有多个挂载点，请勿直接相加。"}
                    }
                }
            }
            section.panel.os-panel{
                div.row.os-head{h2{"目录占用"}a.control href="/docker/resources"{(icon("box"))"Docker 资源引用"(icon("right"))}}
                form.os-filter method="post"{
                    select name="root" aria-label="分析目录"{
                        @for dir in ROOTS{option value=(dir) selected[dir==root]{(dir)}}
                    }
                    button.primary{(icon("disk"))"开始分析"}
                }
                p.muted{"只读统计文件实际分配的磁盘块，按占用显示前 20 项。跳过符号链接、其他挂载点和无权读取的内容。最多检查 5 万项，约 5 秒后停止。"}
                @if let Some(scan)=result{
                    @match scan{
                        Err(msg)=>p.warn{(msg)},
                        Ok(scan)=>{
                            @let max=scan.rows.first().map_or(1,|v|v.1.max(1));
                            p.muted{"已检查 "(scan.entries)" 项 · 跳过 "(scan.skips)" 项"}
                            @if scan.partial{p.warn{"已达到分析上限，仅显示部分结果。"}}
                            @for (name,bytes) in scan.rows.iter().take(20){
                                div.mount-row{
                                    b{(root.trim_end_matches('/'))"/"(name)}
                                    progress max=(max) value=(bytes) aria-label="相对最大项的占比"{}
                                    span{(size(*bytes))}
                                }
                            }
                        }
                    }
                }
            }
        },
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skip_remote_and_virtual_mounts() {
        let input = "1 0 8:2 / / rw - ext4 /dev/vda1 rw\n2 1 8:3 / /data\\0401 rw - xfs /dev/vdb rw\n3 1 0:4 / /mnt rw - nfs host:/foo rw\n4 1 0:2 / /proc rw - proc proc rw";
        assert_eq!(
            mount_points(input),
            vec![
                ("/".into(), "ext4".into()),
                ("/data 1".into(), "xfs".into())
            ]
        );
    }
}
