//! Render locally. Never submit enrollment material to an external service.
use maud::{Html as Markup, html};
use qrcode::{Color, QrCode};
use std::fmt::Write;

pub(super) fn render(uri: &str) -> Option<Markup> {
    let qr = QrCode::with_error_correction_level(uri.as_bytes(), qrcode::EcLevel::L).ok()?;
    let width = qr.width();
    let mut d = String::new();
    for y in 0..width {
        for x in 0..width {
            if qr[(x, y)] == Color::Dark {
                write!(d, "M{x} {y}h1v1h-1z").ok()?;
            }
        }
    }
    let size = width + 8;
    Some(html! {
        svg.vpn-qr width=(size*6) role="img" aria-label="AeroP 3.1 节点二维码" viewBox=(format!("-4 -4 {size} {size}")){
            path fill="currentColor" d=(d){}
        }
    })
}
