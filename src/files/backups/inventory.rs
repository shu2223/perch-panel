use super::*;

/// Read-only inventory. Leave a busy operation alone and never return file
/// names, schedule sources, local paths or file contents to the summary.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Inventory {
    pub files: Result<Option<usize>>,
    pub vault: Result<Option<VaultInfo>>,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct VaultInfo {
    pub count: usize,
    pub limit: usize,
    pub daily: Result<Option<Schedule>>,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Schedule {
    pub next: u64,
    pub failed: bool,
    pub source_available: Option<bool>,
}
fn inspect_vault(vault: &dyn Store, files: Option<&dyn Store>) -> Result<VaultInfo> {
    if !vault.private() {
        return Err("备份目录权限已变化。请核对所有者和 0700 权限。");
    }
    let count = storage::list(vault)?.len();
    let daily = schedule::State::read(vault).map(|plan| {
        plan.daily.map(|day| Schedule {
            next: day.next,
            failed: plan.last.is_some_and(|(_, ok)| !ok),
            source_available: files.map(|s| s.info(&day.source).is_ok()),
        })
    });
    Ok(VaultInfo {
        count,
        limit: storage::MAX_COPIES,
        daily,
    })
}
pub(crate) fn inventory(root: &Files) -> Inventory {
    if let Workspace::Invalid(msg) = root.workspace() {
        return Inventory {
            files: Err(msg),
            vault: Err(msg),
        };
    }
    let files = root
        .backend()
        .map(|b| b.try_lock().map_err(|_| BUSY))
        .transpose();
    let directory = match &files {
        Ok(Some(f)) => f.list("").map(|list| Some(list.entries.len())),
        Ok(None) => Ok(None),
        Err(msg) => Err(*msg),
    };
    let vault = root.vault().and_then(|v| {
        v.map(|v| {
            let store = v.try_lock().map_err(|_| BUSY)?;
            let source = files
                .as_ref()
                .ok()
                .and_then(|f| f.as_ref())
                .map(|f| f.as_ref());
            inspect_vault(store.as_ref(), source)
        })
        .transpose()
    });
    Inventory {
        files: directory,
        vault,
    }
}

#[cfg(test)]
mod inventory_tests {
    use super::*;
    #[test]
    fn checks_only_inventory_and_reports_contention_without_blocking() {
        let root = Files::new(true).unwrap();
        let initial = inventory(&root);
        assert!(matches!(initial.files, Ok(Some(n)) if n > 0));
        assert_eq!(initial.vault.as_ref().unwrap().as_ref().unwrap().count, 0);
        let held = root.vault().unwrap().unwrap().lock().unwrap();
        assert_eq!(inventory(&root).vault, Err(BUSY));
        drop(held);
        assert_eq!(inventory(&root), initial);
    }
    #[test]
    fn distinguishes_missing_source_failed_run_and_unreadable_plan() {
        let files = setup(true).unwrap().unwrap();
        let mut vault = crate::files::store::vault(true).unwrap().unwrap();
        let plan = schedule::State {
            daily: Some(schedule::Daily {
                source: "absent".into(),
                next: 86400,
            }),
            last: Some((500, false)),
            ..Default::default()
        };
        plan.write(vault.as_mut()).unwrap();
        let result = inspect_vault(vault.as_ref(), Some(files.as_ref())).unwrap();
        assert_eq!(
            result.daily,
            Ok(Some(Schedule {
                next: 86400,
                failed: true,
                source_available: Some(false)
            }))
        );
        let name = "perch-daily-v1.json";
        let stamp = vault.info(name).unwrap().stamp;
        vault
            .write(name, b"not a plan".to_vec(), Some(&stamp))
            .unwrap();
        assert!(
            inspect_vault(vault.as_ref(), Some(files.as_ref()))
                .unwrap()
                .daily
                .is_err()
        );
    }
}
