//! HTTPS downloads with WinHTTP. Only the updater uses the network, and no CLI mode does.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpQueryOption, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, INTERNET_DEFAULT_HTTPS_PORT,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_URL,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

pub trait Download {
    /// Returns the body, or an error if it is larger than `max_bytes`. `on_progress` gets the
    /// received bytes and the full size if the server sends it.
    fn get(
        &self,
        url: &str,
        max_bytes: usize,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(usize, Option<usize>),
    ) -> Result<Vec<u8>, String>;
}

pub struct WinHttp;

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, String> {
        if raw.is_null() {
            Err(network_error())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

fn network_error() -> String {
    let code = unsafe { GetLastError() };
    format!("GitHub cannot be reached (network error {code}). Check your internet connection")
}

fn check(ok: i32) -> Result<(), String> {
    if ok == 0 {
        Err(network_error())
    } else {
        Ok(())
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Splits `https://host/path`. Every other scheme is refused.
fn split_https(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let slash = rest.find('/')?;
    Some((&rest[..slash], &rest[slash..]))
}

fn is_github_host(host: &str) -> bool {
    ["github.com", "githubusercontent.com"]
        .iter()
        .any(|known| host == *known || host.ends_with(&format!(".{known}")))
}

fn status_error(status: u32) -> String {
    match status {
        403 | 429 => "GitHub accepts no more requests from this network now. Try again in one hour",
        404 => "GitHub has no such file",
        _ => return format!("GitHub answered with the error {status}. Try again later"),
    }
    .to_string()
}

unsafe fn query_number(request: &Handle, kind: u32) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let ok = WinHttpQueryHeaders(
        request.0,
        kind | WINHTTP_QUERY_FLAG_NUMBER,
        null(),
        &mut value as *mut u32 as *mut c_void,
        &mut size,
        null_mut(),
    );
    (ok != 0).then_some(value)
}

/// The address after all redirects.
unsafe fn final_url(request: &Handle) -> Option<String> {
    let mut buffer = vec![0u16; 8 * 1024];
    let mut size = (buffer.len() * 2) as u32;
    let ok = WinHttpQueryOption(
        request.0,
        WINHTTP_OPTION_URL,
        buffer.as_mut_ptr() as *mut c_void,
        &mut size,
    );
    let len = buffer.iter().position(|&c| c == 0)?;
    (ok != 0).then(|| String::from_utf16_lossy(&buffer[..len]))
}

impl Download for WinHttp {
    fn get(
        &self,
        url: &str,
        max_bytes: usize,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(usize, Option<usize>),
    ) -> Result<Vec<u8>, String> {
        const TIMEOUT_MS: i32 = 15_000;
        const TOO_LARGE: &str = "The download is larger than expected, so it was stopped";
        let (host, path) = split_https(url)
            .filter(|(host, _)| is_github_host(host))
            .ok_or("Only HTTPS addresses of GitHub are allowed")?;
        let agent = wide(concat!("wgd/", env!("CARGO_PKG_VERSION")));
        let (host, path) = (wide(host), wide(path));
        unsafe {
            let session = Handle::new(WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            ))?;
            check(WinHttpSetTimeouts(
                session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS,
            ))?;
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
            check(WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                &policy as *const u32 as *const c_void,
                size_of::<u32>() as u32,
            ))?;
            let connection = Handle::new(WinHttpConnect(
                session.0,
                host.as_ptr(),
                INTERNET_DEFAULT_HTTPS_PORT,
                0,
            ))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                wide("GET").as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            check(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
            check(WinHttpReceiveResponse(request.0, null_mut()))?;

            match query_number(&request, WINHTTP_QUERY_STATUS_CODE) {
                Some(200) => {}
                status => return Err(status_error(status.unwrap_or(0))),
            }
            let source = final_url(&request).unwrap_or_default();
            if !split_https(&source).is_some_and(|(host, _)| is_github_host(host)) {
                return Err("GitHub sent the download to an unknown server".to_string());
            }
            let total = query_number(&request, WINHTTP_QUERY_CONTENT_LENGTH).map(|n| n as usize);
            if total.is_some_and(|n| n > max_bytes) {
                return Err(TOO_LARGE.to_string());
            }

            let mut body = Vec::new();
            let mut chunk = vec![0u8; 32 * 1024];
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("The download was stopped".to_string());
                }
                let mut read = 0u32;
                check(WinHttpReadData(
                    request.0,
                    chunk.as_mut_ptr() as *mut c_void,
                    chunk.len() as u32,
                    &mut read,
                ))?;
                if read == 0 {
                    return Ok(body);
                }
                body.extend_from_slice(&chunk[..read as usize]);
                if body.len() > max_bytes {
                    return Err(TOO_LARGE.to_string());
                }
                on_progress(body.len(), total);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_addresses_of_github_are_accepted() {
        let host = |url| split_https(url).filter(|(h, _)| is_github_host(h));
        assert_eq!(host("https://github.com/a/b"), Some(("github.com", "/a/b")));
        assert!(host("https://release-assets.githubusercontent.com/x").is_some());
        for bad in [
            "http://github.com/a",
            "https://github.com.example.org/a",
            "https://notgithub.com/a",
            "https://github.com@example.org/a",
            "https://github.com",
            "",
        ] {
            assert!(host(bad).is_none(), "{bad}");
        }
    }
}
