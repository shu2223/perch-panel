//! Small, private, versioned snapshots for an installed service. Memory remains
//! usable if storage is disabled, malformed or full. Never repair a bad file in place.
use crate::host::unix_seconds;
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};
const LIMIT: usize = 2 * 1024 * 1024;
const CORRUPT: &str =
    "无法保存或核对本机记录，现有文件保持原样。请检查配置目录下的 records、权限和可用空间。";

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum Status {
    #[default]
    Memory,
    Ready,
    Saved(u64),
    Invalid,
}
#[derive(Clone, Default)]
pub(crate) struct Record {
    path: Option<PathBuf>,
    previous: Arc<Mutex<Option<[u8; 32]>>>,
    state: Arc<Mutex<Status>>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot<T> {
    format: u8,
    saved: u64,
    contents: T,
}
fn encode<T: Serialize>(data: &T, saved: u64) -> Option<Vec<u8>> {
    let raw = serde_json::to_vec(&Snapshot {
        format: 1,
        saved,
        contents: data,
    })
    .ok()?;
    if raw.len() > LIMIT {
        return None;
    }
    let mut zipped = GzEncoder::new(Vec::new(), Compression::fast());
    zipped.write_all(&raw).ok()?;
    zipped.finish().ok().filter(|b| b.len() <= LIMIT)
}
fn decode<T: DeserializeOwned>(packed: &[u8]) -> Option<Snapshot<T>> {
    if packed.len() > LIMIT {
        return None;
    }
    let mut raw = Vec::new();
    MultiGzDecoder::new(packed)
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() > LIMIT {
        return None;
    }
    let snapshot: Snapshot<T> = serde_json::from_slice(&raw).ok()?;
    (snapshot.format == 1 && snapshot.saved > 0 && snapshot.saved <= 253_402_300_799)
        .then_some(snapshot)
}
#[cfg(target_os = "linux")]
fn directory() -> super::Result<Option<PathBuf>> {
    use super::linux;
    linux::records_directory()
}
#[cfg(not(target_os = "linux"))]
fn directory() -> super::Result<Option<PathBuf>> {
    Ok(None)
}
impl Record {
    pub(crate) fn note(&self) -> maud::Html {
        use maud::html;
        html! {
            @match self.status(){
                Status::Memory=>p.muted{"仅保留在内存中，重启后清空。"},
                Status::Ready=>p.muted{"已启用本机保存，等待首份记录。"},
                Status::Saved(t)=>p.muted{"最近保存 "(crate::ui::date(t))" · 重启后继续读取。"},
                Status::Invalid=>p.warn{(CORRUPT)},
            }
        }
    }
    fn open(base: &super::Result<Option<PathBuf>>, name: &str) -> Self {
        match base {
            Ok(Some(dir)) => Self {
                path: Some(dir.join(name)),
                previous: Default::default(),
                state: Arc::new(Mutex::new(Status::Ready)),
            },
            Err(_) => Self {
                path: None,
                previous: Default::default(),
                state: Arc::new(Mutex::new(Status::Invalid)),
            },
            _ => Self::default(),
        }
    }
    pub(crate) fn status(&self) -> Status {
        *self.state.lock().unwrap()
    }
    pub(crate) fn enabled(&self) -> bool {
        matches!(self.status(), Status::Ready | Status::Saved(_))
    }
    fn fault(&self) {
        let mut value = self.state.lock().unwrap();
        if *value != Status::Invalid {
            *value = Status::Invalid;
            eprintln!("{CORRUPT}");
        }
    }
    pub(crate) fn load<T: DeserializeOwned>(
        &self,
        valid: impl FnOnce(&T, u64) -> bool,
    ) -> Option<T> {
        let file = self.path.as_ref()?;
        #[cfg(target_os = "linux")]
        let read = super::linux::read_record(file, LIMIT);
        #[cfg(not(target_os = "linux"))]
        let read: super::Result<Option<Vec<u8>>> = {
            let _ = file;
            Ok(None)
        };
        let record = match read {
            Ok(None) => return None,
            Ok(Some(bytes)) => {
                *self.previous.lock().unwrap() = Some(Sha256::digest(&bytes).into());
                decode(&bytes)
            }
            Err(_) => None,
        };
        if let Some(Snapshot {
            saved, contents, ..
        }) = record
            && valid(&contents, saved)
        {
            *self.state.lock().unwrap() = Status::Saved(saved);
            Some(contents)
        } else {
            self.fault();
            None
        }
    }
    // Call from a worker, never while holding a sampler, queue or HTTP lock.
    pub(crate) fn persist<T: Serialize>(&self, data: &T) {
        let Some(file) = &self.path else {
            return;
        };
        if !self.enabled() {
            return;
        }
        let now = unix_seconds();
        let success = encode(data, now).is_some_and(|bytes| {
            #[cfg(target_os = "linux")]
            {
                let mut stamp = self.previous.lock().unwrap();
                if super::linux::write_record(file, &bytes, stamp.as_ref(), LIMIT).is_ok() {
                    *stamp = Some(Sha256::digest(&bytes).into());
                    true
                } else {
                    false
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (file, bytes);
                false
            }
        });
        if success {
            *self.state.lock().unwrap() = Status::Saved(now);
        } else {
            self.fault();
        }
    }
}
#[derive(Default)]
pub(crate) struct Records {
    pub metrics: Record,
    pub jobs: Record,
    pub notices: Record,
    pub certificates: Record,
    pub http: Record,
    pub rules: Record,
    pub access: Record,
}
impl Records {
    pub(crate) fn new(demo: bool) -> Self {
        if demo || std::env::var_os("PERCH_RECORDS").is_some_and(|v| v == "off") {
            return Self::default();
        }
        let dir = directory();
        if dir.is_err() {
            eprintln!("{CORRUPT}");
        }
        Self {
            metrics: Record::open(&dir, "metrics-v1.json.gz"),
            jobs: Record::open(&dir, "jobs-v1.json.gz"),
            notices: Record::open(&dir, "notices-v1.json.gz"),
            certificates: Record::open(&dir, "cert-alerts-v1.json.gz"),
            http: Record::open(&dir, "http-alerts-v1.json.gz"),
            rules: Record::open(&dir, "alert-rules-v1.json.gz"),
            access: Record::open(&dir, "access-v1.json.gz"),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_truncated_oversized_and_unknown_records_are_rejected() {
        let good = encode(&[3u64, 4], 10).unwrap();
        let data = decode::<Vec<u64>>(&good).unwrap();
        assert_eq!(data.contents, [3, 4]);
        assert_eq!(data.saved, 10);
        assert!(decode::<Vec<u64>>(&good[..good.len() - 1]).is_none());
        let mut invalid = good;
        invalid[10] ^= 255;
        assert!(decode::<Vec<u64>>(&invalid).is_none());
        assert!(encode(&"a".repeat(LIMIT + 1), 10).is_none());
        let mut stream = GzEncoder::new(Vec::new(), Compression::fast());
        stream
            .write_all(br#"{"format":2,"saved":1,"contents":17}"#)
            .unwrap();
        assert!(decode::<u64>(&stream.finish().unwrap()).is_none());
    }
}
