//! Offline, fixed QR Model 2 version 6-L, byte mode, mask 0. Never send
//! credentials to a QR service. Longer URIs retain the text import option.
use maud::{Html as Markup, html};
use std::fmt::Write;
const N: usize = 41;
const DATA: usize = 136;
const ECC: usize = 18;

fn mul(mut x: u8, mut y: u8) -> u8 {
    let mut z = 0;
    while y != 0 {
        if y & 1 != 0 {
            z ^= x;
        }
        y >>= 1;
        x = (x << 1) ^ if x >= 128 { 0x1d } else { 0 };
    }
    z
}

fn parity(data: &[u8]) -> [u8; ECC] {
    let mut poly = [0u8; ECC + 1];
    poly[0] = 1;
    let mut root = 1;
    for n in 1..=ECC {
        for j in (1..=n).rev() {
            poly[j] ^= mul(poly[j - 1], root);
        }
        root = mul(root, 2);
    }
    let mut rem = [0u8; ECC];
    for &v in data {
        let factor = v ^ rem[0];
        rem.rotate_left(1);
        rem[ECC - 1] = 0;
        for i in 0..ECC {
            rem[i] ^= mul(factor, poly[i + 1]);
        }
    }
    rem
}

fn words(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() > DATA - 2 {
        return None;
    }
    let len = data.len() as u8;
    let mut buf = vec![0x40 | (len >> 4)];
    let mut tail = len << 4;
    for &b in data {
        buf.push(tail | (b >> 4));
        tail = b << 4;
    }
    buf.push(tail);
    buf.extend([0xec, 0x11].into_iter().cycle().take(DATA - buf.len()));
    let (a, b) = buf.split_at(DATA / 2);
    let mut out = Vec::new();
    for (x, y) in a
        .iter()
        .zip(b)
        .chain(parity(a).iter().zip(parity(b).iter()))
    {
        out.extend([*x, *y]);
    }
    Some(out)
}

fn matrix(data: &[u8]) -> Option<[[Option<bool>; N]; N]> {
    let bits = words(data)?;
    let mut m = [[None; N]; N];
    m[6] = std::array::from_fn(|i| Some(i % 2 == 0));
    for (i, row) in m.iter_mut().enumerate() {
        row[6] = Some(i % 2 == 0);
    }
    for (x, y) in [(3, 3), (N - 4, 3), (3, N - 4), (N - 7, N - 7)] {
        let align = x == N - 7;
        for (j, row) in m.iter_mut().enumerate() {
            for (i, cell) in row.iter_mut().enumerate() {
                let r = i.abs_diff(x).max(j.abs_diff(y));
                if align && r <= 2 {
                    *cell = Some(r != 1)
                }
                if !align && r <= 4 {
                    *cell = Some(r != 2 && r != 4)
                }
            }
        }
    }
    // Error correction L and mask 000, including BCH and standard XOR mask.
    for i in 0..15 {
        let bit = Some(0x77c4 & (1 << i) != 0);
        match i {
            0..=5 => m[i][8] = bit,
            6..=7 => m[i + 1][8] = bit,
            8 => m[8][7] = bit,
            _ => m[8][14 - i] = bit,
        }
        if i < 8 {
            m[8][N - 1 - i] = bit
        } else {
            m[N - 15 + i][8] = bit
        }
    }
    m[N - 8][8] = Some(true);
    let mut col = N - 1;
    let mut up = true;
    let mut index = 0;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        for step in 0..N {
            let y = if up { N - 1 - step } else { step };
            for x in [col, col - 1] {
                if m[y][x].is_some() {
                    continue;
                }
                let bit = bits
                    .get(index / 8)
                    .is_some_and(|b| b & (128 >> (index % 8)) != 0);
                m[y][x] = Some(bit ^ ((x + y) % 2 == 0));
                index += 1;
            }
        }
        up = !up;
        col = col.saturating_sub(2);
    }
    debug_assert_eq!(index, bits.len() * 8 + 7);
    Some(m)
}

pub(super) fn render(uri: &str) -> Option<Markup> {
    let mut d = String::new();
    for (y, row) in matrix(uri.as_bytes())?.iter().enumerate() {
        for (x, cell) in row.iter().enumerate() {
            if *cell == Some(true) {
                write!(d, "M{x} {y}h1v1h-1z").ok()?;
            }
        }
    }
    Some(
        html! {svg.vpn-qr role="img" aria-label="Shadowrocket 导入二维码" viewBox="-4 -4 49 49"{
            path fill="currentColor" d=(d){}
        }},
    )
}
