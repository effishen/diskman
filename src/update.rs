// SPDX-License-Identifier: GPL-3.0-or-later
//! "Is there a newer version?" check against GitHub releases (PiShrink's -n
//! disables it). Uses the built-in WinHTTP on Windows; silent on failure.

pub const REPO: &str = "effishen/diskman";

/// Compare dotted versions ("v0.2.1" > "0.1.9").
pub fn newer(latest: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim_start_matches(['v', 'V'])
            .split(['.', '-'])
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    parse(latest) > parse(current)
}

pub fn check_message() -> Option<String> {
    let body = fetch_latest()?;
    let tag = body
        .split("\"tag_name\"")
        .nth(1)?
        .split('"')
        .nth(1)?
        .to_string();
    if newer(&tag, env!("CARGO_PKG_VERSION")) {
        Some(format!(
            "A newer diskman ({tag}) is available at https://github.com/{REPO}/releases"
        ))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn fetch_latest() -> Option<String> {
    None
}

#[cfg(windows)]
fn fetch_latest() -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Networking::WinHttp::*;
    let w = |s: &str| -> Vec<u16> { OsStr::new(s).encode_wide().chain(Some(0)).collect() };
    unsafe {
        let ua = w(concat!("diskman/", env!("CARGO_PKG_VERSION")));
        let s = WinHttpOpen(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        );
        if s.is_null() {
            return None;
        }
        WinHttpSetTimeouts(s, 3000, 3000, 3000, 5000);
        let host = w("api.github.com");
        let c = WinHttpConnect(s, host.as_ptr(), 443, 0);
        let path = w(&format!("/repos/{REPO}/releases/latest"));
        let verb = w("GET");
        let r = if c.is_null() {
            null_mut()
        } else {
            WinHttpOpenRequest(
                c,
                verb.as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        let mut out = Vec::new();
        let mut ok = !r.is_null()
            && WinHttpSendRequest(r, null(), 0, null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(r, null_mut()) != 0;
        if ok {
            let mut status: u32 = 0;
            let mut len = 4u32;
            WinHttpQueryHeaders(
                r,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                &mut status as *mut u32 as *mut _,
                &mut len,
                null_mut(),
            );
            ok = status == 200;
        }
        while ok {
            let mut buf = [0u8; 8192];
            let mut n = 0u32;
            if WinHttpReadData(r, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n) == 0
                || n == 0
            {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
            if out.len() > 1 << 20 {
                break;
            }
        }
        if !r.is_null() {
            WinHttpCloseHandle(r);
        }
        if !c.is_null() {
            WinHttpCloseHandle(c);
        }
        WinHttpCloseHandle(s);
        if ok {
            String::from_utf8(out).ok()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert!(super::newer("v0.2.0", "0.1.9"));
        assert!(!super::newer("v0.1.0", "0.1.0"));
        assert!(super::newer("1.0.0", "0.99.99"));
    }
}
