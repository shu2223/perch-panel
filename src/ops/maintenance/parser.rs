//! Parse a small documented subset of C-locale APT simulations. All output
//! displayed to browsers is reconstructed from validated names and versions.
use super::*;
const SHAPE: &str = "无法核对 APT 模拟结果。请检查软件源、包管理状态与 APT 版本。";
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    #[default]
    Upgrade,
    Unused,
}
impl Mode {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Upgrade => "更新预览",
            Self::Unused => "清理预览",
        }
    }
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Upgrade => "upgrade",
            Self::Unused => "unused",
        }
    }
    #[cfg(target_os = "linux")]
    pub(super) fn operation(self) -> &'static str {
        match self {
            Self::Upgrade => "upgrade",
            Self::Unused => "autoremove",
        }
    }
}
pub(super) struct Package {
    pub name: String,
    pub old: String,
    pub next: Option<String>,
    pub security: bool,
}
pub(super) struct List {
    pub items: Vec<Package>,
    pub deferred: usize,
}
pub(super) fn package_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+-.:".contains(&b))
}
fn version(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":+-.~".contains(&b))
}
fn inventory(line: &str) -> Option<[usize; 4]> {
    let (upgrade, rest) = line.split_once(" upgraded, ")?;
    let (new, rest) = rest.split_once(" newly installed, ")?;
    let (remove, rest) = rest.split_once(" to remove and ")?;
    let held = rest.strip_suffix(" not upgraded.")?;
    Some([
        upgrade.parse().ok()?,
        new.parse().ok()?,
        remove.parse().ok()?,
        held.parse().ok()?,
    ])
}
fn package(s: &str, mode: Mode) -> Option<Package> {
    let mut parts = s.split_whitespace();
    let prefix = parts.next()?;
    let name = parts.next()?;
    let old = parts.next()?.strip_prefix('[')?.strip_suffix(']')?;
    if !package_name(name) || !version(old) {
        return None;
    }
    let mut security = false;
    let next = match (mode, prefix) {
        (Mode::Upgrade, "Inst") => {
            let v = parts.next()?.strip_prefix('(')?.trim_end_matches(')');
            if !version(v) {
                return None;
            }
            security = parts.any(|s| s.trim_end_matches([',', ')']).ends_with("-security"));
            Some(v.to_owned())
        }
        (Mode::Unused, "Remv") => None,
        _ => return None,
    };
    Some(Package {
        name: name.into(),
        old: old.into(),
        next,
        security,
    })
}
pub(super) fn parse(output: &str, mode: Mode) -> Result<List> {
    let mut summary = None;
    let mut items = Vec::new();
    for line in output.lines() {
        if let Some(counts) = inventory(line) {
            if summary.replace(counts).is_some() {
                return Err(SHAPE);
            }
        } else if line.starts_with("Inst ") || line.starts_with("Remv ") {
            if items.len() >= 4096 {
                return Err("软件包数量超过 4096，请在服务器上分批检查。");
            }
            items.push(package(line, mode).ok_or(SHAPE)?);
        } else if line.starts_with("Purg ") {
            return Err(SHAPE);
        }
    }
    let [upgraded, created, removed, deferred] = summary.ok_or(SHAPE)?;
    let (expected, other) = if mode == Mode::Upgrade {
        (upgraded, removed)
    } else {
        (removed, upgraded)
    };
    if expected != items.len() || created != 0 || other != 0 {
        return Err(SHAPE);
    }
    items.sort_unstable_by(|a, b| {
        b.security
            .cmp(&a.security)
            .then_with(|| a.name.cmp(&b.name))
    });
    if items.windows(2).any(|it| it[0].name == it[1].name) {
        return Err(SHAPE);
    }
    Ok(List { items, deferred })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_accept_complete_apt_results_and_do_not_reflect_sources() {
        let sample = "2 upgraded, 0 newly installed, 0 to remove and 1 not upgraded.\nInst example [4:2.3~0] (4:2.3+1 repo/private [amd64])\nInst dpkg [1.22.6ubuntu6.6] (1.22.6ubuntu6.7 Ubuntu:24.04/noble-updates, Ubuntu:24.04/noble-security [amd64])\nConf dpkg (1.22.6ubuntu6.7 Ubuntu:24.04/noble-updates [amd64])";
        let list = parse(sample, Mode::Upgrade).unwrap();
        assert_eq!((list.items.len(), list.deferred), (2, 1));
        assert!(list.items[0].security && !list.items[1].security);
        assert_eq!(list.items[0].next.as_deref(), Some("1.22.6ubuntu6.7"));
        assert_eq!(list.items[1].old, "4:2.3~0");
        assert!(parse(sample, Mode::Unused).is_err());
        for s in [
            "",
            "Inst bad [1] (2 repo)",
            "0 upgraded, 0 newly installed, 1 to remove and 0 not upgraded.",
            &sample.replace("2 upgraded", "3 upgraded"),
            &sample.replace("dpkg", "x<script>"),
            &sample.replace("4:2.3+1", "https://test/"),
            &sample.replace(" [4:2.3~0]", ""),
        ] {
            assert!(parse(s, Mode::Upgrade).is_err());
        }
    }
    #[test]
    fn unused_and_empty_previews_are_different() {
        let s = "0 upgraded, 0 newly installed, 1 to remove and 2 not upgraded.\nRemv old-lib:amd64 [2.2-1]";
        let list = parse(s, Mode::Unused).unwrap();
        assert!(list.items[0].next.is_none());
        assert_eq!(list.items[0].name, "old-lib:amd64");
        assert!(
            parse(
                "0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.",
                Mode::Upgrade
            )
            .unwrap()
            .items
            .is_empty()
        );
    }
}
