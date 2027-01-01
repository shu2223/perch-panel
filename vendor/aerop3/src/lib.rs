#![forbid(unsafe_code)]
//! AeroP/3. A new directional key and salt are required for every epoch.
mod control;
mod network;
mod vpn;
use anyhow::{Result, ensure};
pub use control::{Config, init, init_vpn};
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
pub use vpn::Mode;

pub const OVERHEAD: usize = 32;
pub const MAX_MTU: usize = 9000;
pub const LIMIT: u64 = 1 << 26;
#[repr(u8)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Cipher {
    Aes = 1,
    ChaCha = 2,
}

struct Key {
    key: LessSafeKey,
    salt: [u8; 4],
    prefix: [u8; 8],
}
impl Key {
    fn new(cipher: Cipher, epoch: u32, raw: &[u8; 36]) -> Result<Self> {
        ensure!(epoch != 0, "invalid epoch");
        let alg = match cipher {
            Cipher::Aes => &aead::AES_256_GCM,
            Cipher::ChaCha => &aead::CHACHA20_POLY1305,
        };
        let key =
            LessSafeKey::new(UnboundKey::new(alg, &raw[..32]).map_err(|_| anyhow::anyhow!("key"))?);
        let mut prefix = *b"AP\x03\0\0\0\0\0";
        prefix[3] = cipher as u8;
        prefix[4..].copy_from_slice(&epoch.to_be_bytes());
        Ok(Self {
            key,
            salt: raw[32..].try_into()?,
            prefix,
        })
    }
    fn nonce(&self, n: u64) -> Nonce {
        let mut iv = [0; 12];
        iv[..4].copy_from_slice(&self.salt);
        iv[4..].copy_from_slice(&n.to_be_bytes());
        Nonce::assume_unique_for_key(iv)
    }
}
pub struct Sender {
    key: Key,
    next: u64,
    expires: std::time::Instant,
}
impl Sender {
    /// Never recreate a sender with the same key, including after a restart.
    pub fn new(c: Cipher, e: u32, k: &[u8; 36]) -> Result<Self> {
        Ok(Self {
            key: Key::new(c, e, k)?,
            next: 1,
            expires: std::time::Instant::now() + std::time::Duration::from_secs(1800),
        })
    }
    pub fn count(&self) -> u64 {
        self.next - 1
    }
    /// Input is 16 spare bytes, payload, 16 spare bytes.
    pub fn seal(&mut self, f: &mut [u8]) -> Result<()> {
        ensure!(
            (33..=MAX_MTU + OVERHEAD).contains(&f.len()) && self.next <= LIMIT,
            "size or key limit"
        );
        ensure!(std::time::Instant::now() < self.expires, "expired");
        let seq = self.next;
        self.next += 1;
        let (h, b) = f.split_at_mut(16);
        h[..8].copy_from_slice(&self.key.prefix);
        h[8..].copy_from_slice(&seq.to_be_bytes());
        let (body, tag) = b.split_at_mut(b.len() - 16);
        tag.copy_from_slice(
            self.key
                .key
                .seal_in_place_separate_tag(self.key.nonce(seq), Aad::from(&*h), body)
                .map_err(|_| anyhow::anyhow!("seal"))?
                .as_ref(),
        );
        Ok(())
    }
}
pub struct Receiver {
    key: Key,
    top: u64,
    seen: Box<[u32]>,
}
impl Receiver {
    pub fn new(c: Cipher, e: u32, k: &[u8; 36]) -> Result<Self> {
        Ok(Self {
            key: Key::new(c, e, k)?,
            top: 0,
            seen: vec![0; 4096].into_boxed_slice(),
        })
    }
    pub fn open<'a>(&mut self, f: &'a mut [u8]) -> Result<&'a mut [u8]> {
        ensure!(
            (33..=MAX_MTU + OVERHEAD).contains(&f.len()) && f[..8] == self.key.prefix,
            "header"
        );
        let (h, b) = f.split_at_mut(16);
        let seq = u64::from_be_bytes(h[8..].try_into()?);
        let slot = seq as usize & 4095;
        ensure!(
            (1..=LIMIT).contains(&seq) && seq + 4096 > self.top && self.seen[slot] != seq as u32,
            "replay or limit"
        );
        let plain = self
            .key
            .key
            .open_in_place(self.key.nonce(seq), Aad::from(&*h), b)
            .map_err(|_| anyhow::anyhow!("authentication"))?;
        self.top = self.top.max(seq);
        self.seen[slot] = seq as u32;
        Ok(plain)
    }
}

mod session;
pub use session::{Channel, run, supervise, with_channel};
