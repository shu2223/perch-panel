//! Store an outcome and safe links only. Never persist Docker errors, logs,
// registry responses, volume contents, CLI arguments or credentials.
use super::*;
use crate::panel::records::Record;
use serde::{Deserialize, Serialize};

const LABELS: &[&str] = &[
    "部署",
    "启动项目",
    "停止项目",
    "备份卷",
    "恢复卷",
    "更新应用",
    "回退版本",
];
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: String,
    label: String,
    name: String,
    submitted: u64,
    result: Option<(u64, bool)>,
    container: Option<String>,
    project: Option<String>,
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|v| v.is_ascii_hexdigit())
}
fn name(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"_-.".contains(&v))
}
impl Receipt {
    fn valid(&self) -> bool {
        hex(&self.id, 32)
            && LABELS.contains(&self.label.as_str())
            && name(&self.name, 255)
            && self.submitted > 0
            && self.submitted <= 253_402_300_799
            && self.container.as_ref().is_none_or(|s| hex(s, 64))
            && self
                .project
                .as_ref()
                .is_none_or(|p| p == &self.name && name(p, 128) && !p.contains('.'))
    }
    fn from(job: &Job) -> Self {
        let s = job.state.lock().unwrap();
        Self {
            id: job.id.clone(),
            name: job.name.clone(),
            // Keep the v1 receipt readable when the panel itself is rolled back.
            label: match job.label {
                "调整资源" => "更新应用",
                crate::vpn::DEPLOY => "部署",
                other => other,
            }
            .into(),
            submitted: s.events[0].0,
            result: if s.interrupted {
                None
            } else {
                s.outcome.as_ref().map(|(n, r)| (*n, r.is_ok()))
            },
            container: s.container.clone(),
            project: s.project.clone(),
        }
    }
    fn restored(self) -> Option<Arc<Job>> {
        if !self.valid() {
            return None;
        }
        let label = LABELS.iter().copied().find(|s| *s == self.label)?;
        let (seconds, summary) = match self.result {
            Some((secs, true)) => (
                secs,
                Ok("上次运行已完成此任务。请打开容器或项目查看当前状态。".into()),
            ),
            Some((secs, false)) => (
                secs,
                Err("上次运行未确认任务成功，请核对容器状态和日志。".into()),
            ),
            None => (
                0,
                Err("任务执行期间面板中断，最终状态未知。请先核对实际结果，未自动重试。".into()),
            ),
        };
        Some(Arc::new(Job {
            id: self.id,
            label,
            name: self.name,
            started: Instant::now(),
            state: Mutex::new(StateData {
                events: vec![(self.submitted, "已提交任务 · 从本机记录恢复".to_owned())],
                interrupted: self.result.is_none(),
                container: self.container,
                project: self.project,
                outcome: Some((seconds, summary)),
                ..Default::default()
            }),
        }))
    }
}
impl Jobs {
    pub(crate) fn resume(record: &Record) -> Self {
        let queue: Vec<Receipt> = record
            .load(|list: &Vec<Receipt>, _| {
                let mut ids = std::collections::BTreeSet::new();
                list.len() <= 20 && list.iter().all(|r| r.valid() && ids.insert(&r.id))
            })
            .unwrap_or_default();
        Self(
            Mutex::new(queue.into_iter().filter_map(Receipt::restored).collect()),
            Default::default(),
        )
    }
    pub(super) async fn remember(&self, record: &Record) {
        if !record.enabled() {
            return;
        }
        let _serial = self.1.lock().await;
        let list = self
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|j| Receipt::from(j))
            .filter(Receipt::valid)
            .collect::<Vec<_>>();
        let record = record.clone();
        let _ = tokio::task::spawn_blocking(move || record.persist(&list)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_interrupted_receipt_is_never_requeued_or_assumed_successful() {
        let job = Job::new("部署", "alpha".into());
        let restored = Receipt::from(&job).restored().unwrap();
        assert!(!restored.active());
        assert!(restored.state.lock().unwrap().interrupted);
        assert!(Receipt::from(&restored).result.is_none());
        job.finish(Err("private driver detail".into()));
        let failed = Receipt::from(&job);
        assert!(!serde_json::to_string(&failed).unwrap().contains("private"));
        assert!(
            failed
                .restored()
                .unwrap()
                .state
                .lock()
                .unwrap()
                .outcome
                .as_ref()
                .unwrap()
                .1
                .is_err()
        );
    }
    #[test]
    fn a_resource_change_is_readable_as_an_app_update_by_older_panels() {
        let job = Job::new("调整资源", "reader".into());
        job.attach(&"f".repeat(64));
        job.finish(Ok("done".into()));
        let restored = Receipt::from(&job).restored().unwrap();
        assert_eq!(restored.label, "更新应用");
        assert_eq!(restored.href(), job.href());
        assert!(!restored.active());
    }
    #[test]
    fn stored_identifiers_cannot_redirect_a_link() {
        let mut receipt = Receipt::from(&Job::new("启动项目", "alpha".into()));
        receipt.project = Some("../system".into());
        assert!(receipt.restored().is_none());
        let job = Job::new("备份卷", "rss".into());
        job.attach(&"a".repeat(64));
        job.finish(Ok("complete".into()));
        let restored = Receipt::from(&job).restored().unwrap();
        assert_eq!(restored.href(), job.href());
        assert_eq!(
            restored.state.lock().unwrap().container,
            Some("a".repeat(64))
        );
    }
}
