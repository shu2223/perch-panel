//! Only compiled for the separate Windows demo build. The browser target is
//! always a loopback listener already owned by this instance.
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    },
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

pub fn open(port: u16) {
    std::thread::spawn(move || {
        let url: Vec<u16> = format!("http://127.0.0.1:{port}/\0")
            .encode_utf16()
            .collect();
        // SAFETY: This thread owns its COM apartment. The only non-null
        // argument is a live, NUL-terminated URL containing a numeric port.
        let ok = unsafe {
            let result = CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            if result < 0 {
                false
            } else {
                let launched = ShellExecuteW(
                    null_mut(),
                    null(),
                    url.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                );
                CoUninitialize();
                launched as isize > 32
            }
        };
        if !ok {
            eprintln!("未能打开默认浏览器，请使用上方的本机地址。");
        }
    });
}
