//! One opt-in daily job. Persist the next UTC slot only after checking the new archive.
use super::*;
use serde::Serialize;
const NAME: &str = "perch-daily-v1.json";
const INVALID: &str = "无法读取定时备份配置，请核查备份库中的 perch-daily-v1.json。";
const TIME: &str = "请选择有效的 UTC 时刻，精确到分钟。";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub daily: Option<Daily>,
    pub last: Option<(u64, bool)>,
    #[serde(skip)]
    pub stamp: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Daily {
    pub source: String,
    pub next: u64,
}
pub(super) fn next(now: u64, hour: &str) -> Result<u64> {
    let Some((h, m)) = hour.split_once(':') else {
        return Err(TIME);
    };
    if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return Err(TIME);
    }
    let h = h.parse::<u64>().map_err(|_| TIME)?;
    let m = m.parse::<u64>().map_err(|_| TIME)?;
    if h >= 24 || m >= 60 {
        return Err(TIME);
    }
    Ok(future(now, h * 3600 + m * 60))
}
fn future(now: u64, second: u64) -> u64 {
    let today = now / 86_400 * 86_400 + second;
    if today > now { today } else { today + 86_400 }
}
impl State {
    pub fn read(vault: &dyn Store) -> Result<Self> {
        let info = match vault.info(NAME) {
            Ok(e) if !e.dir => e,
            Err(MISSING) => return Ok(Self::default()),
            _ => return Err(INVALID),
        };
        let mut state: Self =
            serde_json::from_slice(&vault.read(NAME, 4096)?).map_err(|_| INVALID)?;
        if state.daily.as_ref().is_some_and(|d| {
            !storage::valid_source(&d.source)
                || d.next == 0
                || d.next > 253_402_300_799
                || d.next % 60 != 0
        }) {
            return Err(INVALID);
        }
        expected(vault, NAME, &info.stamp)?;
        state.stamp = info.stamp;
        Ok(state)
    }
    pub fn write(&self, vault: &mut dyn Store) -> Result<()> {
        let stamp = (!self.stamp.is_empty()).then_some(self.stamp.as_str());
        vault.write(NAME, serde_json::to_vec(self).map_err(|_| INVALID)?, stamp)
    }
}
pub(super) fn tick(files: &dyn Store, vault: &mut dyn Store, now: u64) -> Result<Option<bool>> {
    let mut state = State::read(vault)?;
    let Some(day) = &mut state.daily else {
        return Ok(None);
    };
    if day.next > now {
        return Ok(None);
    }
    let result = storage::create(files, vault, &day.source, Some(day.next), now);
    state.last = Some((now, result.is_ok()));
    // If the host was down, catch up once without filling the disk with duplicate copies.
    day.next = future(now, day.next % 86_400);
    state.write(vault)?;
    Ok(Some(result.is_ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn daily_slot_is_persistent_and_only_catches_up_once() {
        let now = 1_800_000_000;
        assert_eq!(next(86400, "00:00"), Ok(172800));
        assert_eq!(next(86400, "00:01"), Ok(86460));
        for time in ["25:00", "03:60", "3:66", "::", "00:00:00", "+1:00"] {
            assert!(next(now, time).is_err())
        }
        let files = setup(true).unwrap().unwrap();
        let mut vault = crate::files::store::vault(true).unwrap().unwrap();
        let vault = vault.as_mut();
        let source = files.as_ref();
        let plan = State {
            daily: Some(Daily {
                source: "website".into(),
                next: now,
            }),
            ..State::default()
        };
        plan.write(vault).unwrap();
        assert_eq!(tick(source, vault, now - 1), Ok(None));
        let late = now + 5 * 86400 + 3;
        assert_eq!(tick(source, vault, late), Ok(Some(true)));
        let mut loaded = State::read(vault).unwrap();
        assert_eq!(loaded.daily.as_ref().unwrap().next, now + 6 * 86400);
        assert!(plan.write(vault).is_err());
        assert_eq!(tick(source, vault, late), Ok(None));
        assert_eq!(storage::list(vault).unwrap().len(), 1);
        // A power loss between archive publication and saving the next slot is idempotent.
        loaded.daily = plan.daily.clone();
        loaded.write(vault).unwrap();
        assert_eq!(tick(source, vault, late), Ok(Some(true)));
        assert_eq!(storage::list(vault).unwrap().len(), 1);
        let mut loaded = State::read(vault).unwrap();
        loaded.daily.as_mut().unwrap().source = "missing".into();
        loaded.write(vault).unwrap();
        assert_eq!(tick(source, vault, now + 6 * 86400), Ok(Some(false)));
        assert_eq!(
            State::read(vault).unwrap().last,
            Some((now + 6 * 86400, false))
        );
    }
}
