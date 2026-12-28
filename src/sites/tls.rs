//! Certificate-only checks of the dedicated local listener. Do not resolve a
//! remote address or issue a request to the proxied application.
use super::{Backend, Mode};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

const OPENSSL: &str = "/usr/bin/openssl";
const OUTPUT_LIMIT: u64 = 128 * 1024;

fn expiry(line: &str) -> Option<u64> {
    // openssl x509 -noout -enddate -dateopt iso_8601
    let raw = line.trim().strip_prefix("notAfter=")?.strip_suffix('Z')?;
    if raw.len() != 19 || !raw.is_ascii() {
        return None;
    }
    let bytes = raw.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if !match i {
            4 | 7 => *b == b'-',
            10 => *b == b' ',
            13 | 16 => *b == b':',
            _ => b.is_ascii_digit(),
        } {
            return None;
        }
    }
    let date = time::Date::from_calendar_date(
        raw[..4].parse().ok()?,
        time::Month::try_from(raw[5..7].parse::<u8>().ok()?).ok()?,
        raw[8..10].parse().ok()?,
    )
    .ok()?;
    let datetime = date
        .with_hms(
            raw[11..13].parse().ok()?,
            raw[14..16].parse().ok()?,
            raw[17..].parse().ok()?,
        )
        .ok()?;
    datetime.assume_utc().unix_timestamp().try_into().ok()
}

// Keep only the first PEM block from a verified handshake. Never forward
// session data or diagnostic output to the UI, the log or the notification.
fn leaf(output: &[u8]) -> Option<&[u8]> {
    let start = b"-----BEGIN CERTIFICATE-----\n";
    let end = b"-----END CERTIFICATE-----\n";
    let first = output.windows(start.len()).position(|w| w == start)?;
    if first > 0 && output[first - 1] != b'\n' {
        return None;
    }
    let rest = &output[first + start.len()..];
    let n = rest.windows(end.len()).position(|w| w == end)?;
    if n == 0
        || rest[n - 1] != b'\n'
        || !rest[..n]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=\n".contains(b))
    {
        return None;
    }
    Some(&output[first..first + start.len() + n + end.len()])
}

impl Backend {
    pub(super) async fn certificate(&self, mode: Mode, domain: &str) -> Option<u64> {
        timeout(Duration::from_secs(8), self.handshake(mode, domain))
            .await
            .ok()
            .flatten()
    }
    async fn handshake(&self, mode: Mode, domain: &str) -> Option<u64> {
        let mut connect = self.command(OPENSSL);
        connect.args([
            "s_client",
            "-connect",
            &format!("127.0.0.1:{}", mode.tls()),
            "-servername",
            domain,
            "-verify_hostname",
            domain,
            "-verify_return_error",
            "-verify",
            "8",
            "-no_ign_eof",
            "-showcerts",
        ]);
        if mode == Mode::Local {
            connect
                .arg("-verifyCAfile")
                .arg(self.dir.join("data/caddy/pki/authorities/local/root.crt"));
        }
        let mut check = connect.stdout(Stdio::piped()).spawn().ok()?;
        let mut data = Vec::new();
        check
            .stdout
            .take()?
            .take(OUTPUT_LIMIT + 1)
            .read_to_end(&mut data)
            .await
            .ok()?;
        if data.len() as u64 > OUTPUT_LIMIT || !check.wait().await.ok()?.success() {
            return None;
        }
        let certificate = leaf(&data)?;
        let mut decode = self
            .command(OPENSSL)
            .args(["x509", "-noout", "-enddate", "-dateopt", "iso_8601"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        decode.stdin.take()?.write_all(certificate).await.ok()?;
        let output = decode.wait_with_output().await.ok()?;
        if !output.status.success() {
            return None;
        }
        expiry(std::str::from_utf8(&output.stdout).ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamp_is_utc_and_checked_against_calendar_and_format() {
        assert_eq!(expiry("notAfter=1970-01-01 00:00:01Z\n"), Some(1));
        assert_eq!(expiry("notAfter=2024-02-29 00:00:00Z"), Some(1709164800));
        for invalid in [
            "notAfter=2025-02-29 00:00:00Z",
            "notAfter=2028-12-31 24:00:00Z",
            "notAfter=2028-12-31 23:59:60Z",
            "notAfter=2028-12-31 12:00:00",
            "notBefore=2028-12-31 12:00:00Z",
            "notAfter=2028-12-31 12:00:00Z\nx",
            "notAfter=2028-12-31 12:00:00+8",
            "notAfter=中028-12-31 11:00:00Z",
        ] {
            assert_eq!(expiry(invalid), None);
        }
    }
    #[test]
    fn only_the_first_certificate_is_passed_on() {
        let first = "-----BEGIN CERTIFICATE-----\nQUJD\n-----END CERTIFICATE-----\n";
        let all = format!("chain\n{first}other\n{first}secret\n");
        assert_eq!(leaf(all.as_bytes()), Some(first.as_bytes()));
        for wrong in [
            first.replace("QUJD", "private data"),
            first.replace("END", "OTHER"),
            format!("x{first}"),
        ] {
            assert!(leaf(wrong.as_bytes()).is_none());
        }
    }
}
