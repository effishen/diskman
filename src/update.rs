// SPDX-License-Identifier: GPL-3.0-or-later
//! Self-update from GitHub releases.
//!
//! 1. `latest_release()` asks the GitHub API for the newest release and its
//!    `diskman.exe` asset (plus its SHA-256, from GitHub's asset digest or a
//!    `diskman.exe.sha256` asset published by CI).
//! 2. `install()` downloads it next to the running exe, verifies size and
//!    SHA-256, then swaps it in: the running exe is renamed to `*.old`
//!    (Windows allows renaming a running program) and the new file takes its
//!    name. If anything fails, the original is put back.
//! 3. `restart()` starts the new version; `cleanup_old()` removes the `*.old`
//!    file on the next start.
//!
//! Uses the built-in WinHTTP on Windows (system proxy and certificates).

use crate::ext4::Reporter;
use anyhow::{Context, Result, anyhow, bail};
use md5::Digest;
use std::path::{Path, PathBuf};

pub const REPO: &str = "effishen/diskman";
const ASSET: &str = "diskman.exe";

/// The running version (overridable for testing the updater).
pub fn current_version() -> String {
    std::env::var("DISKMAN_FAKE_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string())
}

/// Compare dotted versions ("v0.2.1" > "0.1.9").
pub fn newer(latest: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim_start_matches(['v', 'V'])
            .split(['.', '-', '+'])
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    parse(latest) > parse(current)
}

#[derive(Clone, Debug)]
pub struct Release {
    pub tag: String,
    pub name: String,
    pub notes: String,
    pub page_url: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub sha256: Option<String>,
    pub sha256_url: Option<String>,
}

impl Release {
    pub fn version(&self) -> &str {
        self.tag.trim_start_matches(['v', 'V'])
    }
}

/// The latest published release, whether or not it is newer.
pub fn latest_release() -> Result<Release> {
    let mut body = Vec::new();
    let status = http::get(
        &format!("https://api.github.com/repos/{REPO}/releases/latest"),
        &mut |_| {},
        &mut |chunk| {
            body.extend_from_slice(chunk);
            body.len() < (4 << 20)
        },
    )?;
    if status == 404 {
        bail!("no releases have been published yet");
    }
    if status != 200 {
        bail!("GitHub answered HTTP {status}");
    }
    let j: serde_json::Value =
        serde_json::from_slice(&body).context("unexpected answer from GitHub")?;
    let tag = j["tag_name"].as_str().unwrap_or_default().to_string();
    let assets = j["assets"].as_array().cloned().unwrap_or_default();
    let exe = assets
        .iter()
        .find(|a| {
            a["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(ASSET))
        })
        .ok_or_else(|| anyhow!("release {tag} has no {ASSET}"))?;
    let sha256 = exe["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(|s| s.to_ascii_lowercase());
    let sha256_url = assets
        .iter()
        .find(|a| {
            a["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("diskman.exe.sha256"))
        })
        .and_then(|a| a["browser_download_url"].as_str())
        .map(String::from);
    Ok(Release {
        name: j["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&tag)
            .to_string(),
        notes: j["body"].as_str().unwrap_or_default().to_string(),
        page_url: j["html_url"].as_str().unwrap_or_default().to_string(),
        asset_url: exe["browser_download_url"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        asset_size: exe["size"].as_u64().unwrap_or(0),
        sha256,
        sha256_url,
        tag,
    })
}

/// A newer release, if there is one.
pub fn check() -> Result<Option<Release>> {
    // Test hook: DISKMAN_UPDATE_TEST="tag|https-url|sha256" pretends that release exists.
    if let Ok(t) = std::env::var("DISKMAN_UPDATE_TEST") {
        let mut it = t.splitn(3, '|');
        let (tag, url, sha) = (
            it.next().unwrap_or("v9.9.9"),
            it.next().unwrap_or(""),
            it.next().unwrap_or(""),
        );
        return Ok(Some(Release {
            tag: tag.into(),
            name: tag.into(),
            notes: String::new(),
            page_url: format!("https://github.com/{REPO}/releases"),
            asset_url: url.into(),
            asset_size: 0,
            sha256: Some(sha.to_ascii_lowercase()),
            sha256_url: None,
        }));
    }
    let r = latest_release()?;
    Ok(newer(&r.tag, &current_version()).then_some(r))
}

/// One-line notice for the command line (silent on any failure).
pub fn check_message() -> Option<String> {
    let r = check().ok()??;
    Some(format!(
        "diskman {} is available (you have {}). Run `diskman update` to install it.",
        r.version(),
        current_version()
    ))
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut s = exe.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn running_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("finding the running program")?;
    // canonicalize() on Windows gives a \\?\ path; keep the plain one if it works.
    Ok(exe)
}

/// Download, verify and swap in the new version. Returns the exe path.
pub fn install(rel: &Release, log: &dyn Reporter) -> Result<PathBuf> {
    if !cfg!(windows) {
        bail!("self-update is only available in the Windows build");
    }
    let exe = running_exe()?;
    let new = sibling(&exe, ".new");
    let old = sibling(&exe, ".old");

    // Expected checksum
    let want = match (&rel.sha256, &rel.sha256_url) {
        (Some(h), _) => h.clone(),
        (None, Some(u)) => {
            let mut b = Vec::new();
            let st = http::get(u, &mut |_| {}, &mut |c| {
                b.extend_from_slice(c);
                b.len() < 4096
            })?;
            if st != 200 {
                bail!("could not download the checksum (HTTP {st})");
            }
            String::from_utf8_lossy(&b)
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .trim_start_matches('\\')
                .to_ascii_lowercase()
        }
        (None, None) => bail!(
            "release {} has no SHA-256 checksum; refusing to install it",
            rel.tag
        ),
    };
    if want.len() != 64 || !want.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("release {} has an invalid checksum", rel.tag);
    }

    log.stage("Downloading");
    log.info(&format!(
        "Downloading {} ({})",
        rel.asset_url,
        crate::report::human(rel.asset_size)
    ));
    let mut f =
        std::fs::File::create(&new).with_context(|| format!("creating {}", new.display()))?;
    let mut hasher = sha2::Sha256::new();
    let mut got = 0u64;
    let total = std::cell::Cell::new(rel.asset_size);
    let mut werr: Option<std::io::Error> = None;
    let status = http::get(
        &rel.asset_url,
        &mut |len| {
            if let Some(l) = len {
                total.set(l);
            }
        },
        &mut |chunk| {
            use std::io::Write;
            if let Err(e) = f.write_all(chunk) {
                werr = Some(e);
                return false;
            }
            hasher.update(chunk);
            got += chunk.len() as u64;
            log.progress(got, total.get().max(1));
            !log.cancelled()
        },
    );
    drop(f);
    let fail = |e: anyhow::Error| -> anyhow::Error {
        let _ = std::fs::remove_file(&new);
        e
    };
    let status = status.map_err(fail)?;
    if let Some(e) = werr {
        return Err(fail(anyhow!("writing the download: {e}")));
    }
    if log.cancelled() {
        return Err(fail(anyhow!("cancelled")));
    }
    if status != 200 {
        return Err(fail(anyhow!("download failed (HTTP {status})")));
    }
    log.stage("Verifying");
    let have: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if have != want {
        return Err(fail(anyhow!(
            "the download is corrupt (SHA-256 mismatch); nothing was changed"
        )));
    }
    if rel.asset_size > 0 && got != rel.asset_size {
        return Err(fail(anyhow!(
            "the download is incomplete; nothing was changed"
        )));
    }
    log.info(&format!("SHA-256 verified: {have}"));

    log.stage("Installing");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old)
        .map_err(|e| fail(anyhow!("cannot move the running program aside: {e}")))?;
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(fail(anyhow!("cannot put the new version in place: {e}")));
    }
    log.info(&format!(
        "Installed diskman {} at {}",
        rel.version(),
        exe.display()
    ));
    Ok(exe)
}

/// Start the (new) program and exit this one.
pub fn restart(exe: &Path) -> ! {
    let _ = std::process::Command::new(exe).spawn();
    std::process::exit(0);
}

/// Remove the previous version left behind by an update.
pub fn cleanup_old() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = sibling(&exe, ".old");
    if !old.exists() {
        return;
    }
    std::thread::spawn(move || {
        // The old process may still be exiting.
        for _ in 0..30 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

#[cfg(not(windows))]
mod http {
    use anyhow::{Result, bail};
    pub fn get(
        _url: &str,
        _len: &mut dyn FnMut(Option<u64>),
        _sink: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<u32> {
        bail!("update checks are only available in the Windows build")
    }
}

#[cfg(windows)]
mod http {
    use anyhow::{Result, anyhow, bail};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Networking::WinHttp::*;

    fn w(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn last() -> anyhow::Error {
        anyhow!("network error ({})", std::io::Error::last_os_error())
    }

    /// HTTPS GET following redirects. `len` gets the Content-Length, `sink`
    /// receives the body (return false to stop). Returns the HTTP status.
    pub fn get(
        url: &str,
        len: &mut dyn FnMut(Option<u64>),
        sink: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<u32> {
        let rest = url
            .strip_prefix("https://")
            .ok_or_else(|| anyhow!("only https URLs are supported"))?;
        let (host, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let ua = w(concat!(
            "diskman/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/effishen/diskman)"
        ));
        // DISKMAN_PROXY=host:port forces a specific proxy (otherwise the system's is used).
        let named = std::env::var("DISKMAN_PROXY")
            .ok()
            .filter(|p| !p.is_empty());
        let s = match &named {
            Some(p) => {
                let pw = w(p.trim_start_matches("http://").trim_end_matches('/'));
                unsafe {
                    WinHttpOpen(
                        ua.as_ptr(),
                        WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                        pw.as_ptr(),
                        null(),
                        0,
                    )
                }
            }
            None => unsafe {
                WinHttpOpen(
                    ua.as_ptr(),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    null(),
                    null(),
                    0,
                )
            },
        };
        let s = if s.is_null() {
            // Windows before 8.1 has no automatic proxy mode.
            unsafe {
                WinHttpOpen(
                    ua.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    null(),
                    null(),
                    0,
                )
            }
        } else {
            s
        };
        if s.is_null() {
            return Err(last());
        }
        let s = H(s);
        unsafe {
            WinHttpSetTimeouts(s.0, 10_000, 10_000, 15_000, 30_000);
            let hostw = w(host);
            let c = H(WinHttpConnect(s.0, hostw.as_ptr(), 443, 0));
            if c.0.is_null() {
                return Err(last());
            }
            let verb = w("GET");
            let pathw = w(path);
            let r = H(WinHttpOpenRequest(
                c.0,
                verb.as_ptr(),
                pathw.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ));
            if r.0.is_null() {
                return Err(last());
            }
            let hdr = w("Accept: application/vnd.github+json, application/octet-stream\r\n");
            WinHttpAddRequestHeaders(r.0, hdr.as_ptr(), u32::MAX, WINHTTP_ADDREQ_FLAG_ADD);
            if WinHttpSendRequest(r.0, null(), 0, null(), 0, 0, 0) == 0
                || WinHttpReceiveResponse(r.0, null_mut()) == 0
            {
                return Err(last());
            }
            let mut status: u32 = 0;
            let mut sz = 4u32;
            WinHttpQueryHeaders(
                r.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                &mut status as *mut u32 as *mut _,
                &mut sz,
                null_mut(),
            );
            let mut clen: u32 = 0;
            let mut sz = 4u32;
            let have_len = WinHttpQueryHeaders(
                r.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                &mut clen as *mut u32 as *mut _,
                &mut sz,
                null_mut(),
            ) != 0;
            len(have_len.then_some(clen as u64));
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut n = 0u32;
                if WinHttpReadData(r.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n) == 0 {
                    return Err(last());
                }
                if n == 0 || !sink(&buf[..n as usize]) {
                    break;
                }
            }
            if status == 0 {
                bail!("no response");
            }
            Ok(status)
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
        assert!(super::newer("v0.1.1", "0.1.0"));
    }
}
