//! Replicated resource samples have their own bounded database. Management
//! identities and operation receipts never compete with telemetry for pages.
use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Sample {
    pub seq: i64,
    pub id: String,
    pub ts: i64,
    pub data: Value,
}

pub(super) struct History {
    db: Connection,
    days: i64,
    mib: i64,
}
impl History {
    pub fn open(root: &Path) -> Result<Self> {
        let db = Connection::open(root.join("metrics.sqlite"))?;
        db.execute_batch("PRAGMA auto_vacuum=FULL;
   CREATE TABLE IF NOT EXISTS history(seq INTEGER PRIMARY KEY AUTOINCREMENT,host TEXT,ts INTEGER,data TEXT,pending INTEGER,tier INTEGER DEFAULT 15,UNIQUE(host,ts));
   CREATE INDEX IF NOT EXISTS pending ON history(pending,seq);
   CREATE INDEX IF NOT EXISTS aging ON history(tier,ts);
   CREATE INDEX IF NOT EXISTS timestamp ON history(ts);
   CREATE TABLE IF NOT EXISTS policy(days INTEGER,mib INTEGER,lost INTEGER DEFAULT 0);
   INSERT INTO policy(days,mib) SELECT 7,256 WHERE NOT EXISTS(SELECT 1 FROM policy);
   CREATE TABLE IF NOT EXISTS cursor(source TEXT PRIMARY KEY,seq INTEGER);")?;
        let (days, mib) = db.query_row("SELECT days,mib FROM policy", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        let mut h = Self { db, days, mib };
        h.set(days, mib)?;
        Ok(h)
    }
    pub fn set(&mut self, days: i64, mib: i64) -> Result<()> {
        ensure!(
            (1..=3650).contains(&days) && (4..=1048576).contains(&mib),
            "保留期 1–3650 天，容量 4–1048576 MiB"
        );
        self.db
            .execute("UPDATE policy SET days=?,mib=?", params![days, mib])?;
        self.days = days;
        self.mib = mib;
        self.trim(now() as i64)?;
        let pages = self.cap() / self.page_size()?;
        self.db.pragma_update(None, "max_page_count", pages)?;
        Ok(())
    }
    fn cap(&self) -> i64 {
        self.mib * 1024 * 1024
    }
    fn page_size(&self) -> Result<i64> {
        Ok(self.db.query_row("PRAGMA page_size", [], |r| r.get(0))?)
    }
    fn size(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))?
            * self.page_size()?)
    }
    pub fn latest(&self, id: &str) -> Result<Option<Value>> {
        let data: Option<String> = self
            .db
            .query_row(
                "SELECT data FROM history WHERE host=? ORDER BY ts DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(data.map(|s| serde_json::from_str(&s)).transpose()?)
    }
    pub fn stats(&self) -> Result<Value> {
        let lost: i64 = self
            .db
            .query_row("SELECT lost FROM policy", [], |r| r.get(0))?;
        let pending: i64 =
            self.db
                .query_row("SELECT count(*) FROM history WHERE pending=1", [], |r| {
                    r.get(0)
                })?;
        Ok(
            json!({"days":self.days,"limit":self.cap(),"used":self.size()?,"pending":pending,"dropped":lost}),
        )
    }
    fn trim(&self, time: i64) -> Result<()> {
        // Keep the latest actual observation per time bucket. Never invent averages
        // across gaps. Bucket widths are measured in seconds.
        let oldest = time - self.days * 86400;
        self.db.execute(
            "UPDATE policy SET lost=lost+(SELECT count(*) FROM history WHERE ts<? AND pending=1)",
            [oldest],
        )?;
        self.db
            .execute("DELETE FROM history WHERE ts<?", [oldest])?;
        for (days, from, to) in [(1, 15, 60), (7, 60, 300), (30, 300, 3600)] {
            let edge = time - days * 86400;
            let end = edge - edge % to;
            if !self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM history WHERE tier=? AND ts<?)",
                params![from, end],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            self.db.execute("DELETE FROM history AS a WHERE a.tier=?1 AND a.ts<?2 AND EXISTS(SELECT 1 FROM history AS b WHERE b.host=a.host AND b.ts>a.ts AND b.ts<(a.ts/?3+1)*?3)",params![from,end,to])?;
            self.db.execute(
                "UPDATE history SET tier=? WHERE tier=? AND ts<?",
                params![to, from, end],
            )?;
        }
        while self.size()? > self.cap() - 256 * 1024 {
            let n=self.db.execute("UPDATE policy SET lost=lost+(SELECT coalesce(sum(pending),0) FROM (SELECT pending FROM history ORDER BY ts LIMIT 256))",[])?;
            if n==0 || self.db.execute("DELETE FROM history WHERE seq IN(SELECT seq FROM history ORDER BY ts LIMIT 256)",[])?==0{break}
        }
        Ok(())
    }
    pub fn save(&self, rows: &[Sample], pending: bool, source: Option<&str>) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        ensure!(rows.len() <= 64, "样本批次过大");
        self.trim(now() as i64)?;
        let tx = self.db.unchecked_transaction()?;
        for row in rows {
            ensure!(
                row.data.to_string().len() <= 2048
                    && row.ts <= now() as i64 + 60
                    && row.ts >= 0
                    && row.id.len() <= 64,
                "采样无效"
            );
            if row.ts >= now() as i64 - self.days * 86400 {
                tx.execute(
                    "INSERT OR IGNORE INTO history(host,ts,data,pending) VALUES(?,?,?,?)",
                    params![row.id, row.ts, row.data.to_string(), pending],
                )?;
            }
        }
        if let Some(key) = source {
            tx.execute(
                "INSERT OR REPLACE INTO cursor(source,seq) VALUES(?,?)",
                params![key, rows.last().unwrap().seq],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn cursor(&self, key: &str) -> Result<i64> {
        Ok(self
            .db
            .query_row("SELECT seq FROM cursor WHERE source=?", [key], |r| r.get(0))
            .optional()?
            .unwrap_or(0))
    }
    pub fn ack(&self, seq: i64) -> Result<()> {
        if seq > 0 {
            self.db.execute(
                "UPDATE history SET pending=0 WHERE pending=1 AND seq<=?",
                [seq],
            )?;
        }
        Ok(())
    }
    pub fn page(&self, id: Option<&str>, after: i64, pending: bool) -> Result<Vec<Sample>> {
        let query = if id.is_some() {
            "SELECT seq,host,ts,data FROM history WHERE host=? AND ts>? ORDER BY ts LIMIT 1024"
        } else if pending {
            "SELECT seq,host,ts,data FROM history WHERE pending=1 AND ?1 IS NULL AND seq>?2 ORDER BY seq LIMIT 64"
        } else {
            "SELECT seq,host,ts,data FROM history WHERE ?1 IS NULL AND seq>?2 ORDER BY seq LIMIT 64"
        };
        let mut stmt = self.db.prepare(query)?;
        let mut rows = stmt.query(params![id, after])?;
        let mut result = vec![];
        while let Some(row) = rows.next()? {
            result.push(Sample {
                seq: row.get(0)?,
                id: row.get(1)?,
                ts: row.get(2)?,
                data: serde_json::from_str(&row.get::<_, String>(3)?)?,
            })
        }
        Ok(result)
    }
}

pub(super) async fn sample(shared: Shared, app: App) {
    loop {
        {
            let db = shared.lock().unwrap();
            let row = Sample {
                seq: 0,
                id: db.state.id.clone(),
                ts: now() as i64,
                data: wire::info(&app),
            };
            if let Err(e) = db.history.save(&[row], !db.state.primary(), None) {
                eprintln!("监控存储失败 {e}");
            }
        }
        sleep(Duration::from_secs(15)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_expires_rolls_up_and_caps_pending_samples() -> Result<()> {
        let root = std::env::temp_dir().join(format!("perch-history-{}", random()));
        std::fs::create_dir(&root)?;
        let mut history = History::open(&root)?;
        history.set(365, 4)?;
        let hour = now() as i64 / 3600 * 3600;
        let mk = |ts: i64| Sample {
            seq: 0,
            id: "test".into(),
            ts,
            data: json!({"used":ts}),
        };
        for days in [2, 8, 31] {
            let base = hour - 86400 * days;
            history.save(
                &[mk(base), mk(base + 15), mk(base + 60), mk(base + 300)],
                false,
                None,
            )?;
        }
        history.set(365, 4)?;
        let times = history
            .page(Some("test"), 0, false)?
            .into_iter()
            .map(|s| s.ts)
            .collect::<Vec<_>>();
        assert_eq!(
            times,
            [
                hour - 31 * 86400 + 300,
                hour - 8 * 86400 + 60,
                hour - 8 * 86400 + 300,
                hour - 2 * 86400 + 15,
                hour - 2 * 86400 + 60,
                hour - 2 * 86400 + 300
            ]
        );
        history.set(1, 4)?;
        assert!(history.page(Some("test"), 0, false)?.is_empty());
        for i in 0..44 {
            let batch = (0..64)
                .map(|n| Sample {
                    data: json!("x".repeat(1800)),
                    ..mk(hour - 3600 + i * 64 + n)
                })
                .collect::<Vec<_>>();
            history.save(&batch, true, None)?;
        }
        assert!(history.size()? <= 4194304);
        assert!(history.stats()?["dropped"].as_i64().unwrap() > 0);
        let next = history.page(None, 0, true)?;
        assert!(next[0].ts > hour - 3600);
        history.ack(next.last().unwrap().seq)?;
        assert!(history.page(None, 0, true)?[0].ts > next.last().unwrap().ts);
        drop(history);
        std::fs::remove_file(root.join("metrics.sqlite"))?;
        std::fs::remove_dir(root)?;
        Ok(())
    }
}
