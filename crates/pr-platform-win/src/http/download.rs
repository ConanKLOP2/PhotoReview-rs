//! Rust-only: the Windows side of `pr_core::ai::models`: one WinHTTP GET per call (no redirect followed, no
//! cookies, no automatic logon; proxy settings as for the update check) and the free space of a folder.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use pr_core::ai::models::{DiskSpace, DownloadRequest, ModelTransport, Resume};
use pr_core::sync::CancelToken;
use pr_core::updates::checker::{HttpError, HttpRequest, HttpResponse};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::PCWSTR;

/// Inert until [`ModelTransport::get`] is called.
#[derive(Debug, Default)]
pub struct WinHttpModelTransport;

impl ModelTransport for WinHttpModelTransport {
    fn get(&self, request: &DownloadRequest, stall: Duration, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        let headers = range_headers(request.resume.as_ref())?;
        let request = HttpRequest {
            url: request.url.clone(),
            user_agent: request.user_agent.clone(),
            accept: "*/*".to_owned(),
        };
        super::transport::get_once(&request, &headers, stall, cancel)
    }
}

fn range_headers(resume: Option<&Resume>) -> Result<String, HttpError> {
    let Some(resume) = resume else {
        return Ok(String::new());
    };
    if resume.etag.contains(['\r', '\n']) {
        return Err(HttpError::Other("invalid HTTP header".to_owned()));
    }
    Ok(format!(
        "Range: bytes={}-\r\nIf-Range: {}\r\n",
        resume.offset, resume.etag
    ))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsDiskSpace;

impl DiskSpace for WindowsDiskSpace {
    fn available_bytes(&self, folder: &Path) -> io::Result<u64> {
        // A UNC folder must end with a backslash; a local one may.
        let folder: Vec<u16> = folder.join("").as_os_str().encode_wide().chain(Some(0)).collect();
        let mut available = 0u64;
        // SAFETY: `folder` is NUL-terminated and outlives the call; `available` is a live out parameter.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(folder.as_ptr()), Some(&mut available), None, None) }
            .map_err(io::Error::other)?;
        Ok(available)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resume_sends_the_range_only_together_with_its_condition() {
        assert_eq!(range_headers(None), Ok(String::new()));
        let resume = |etag: &str| Resume {
            offset: 4,
            etag: etag.to_owned(),
        };
        assert_eq!(
            range_headers(Some(&resume("\"a\""))),
            Ok("Range: bytes=4-\r\nIf-Range: \"a\"\r\n".to_owned())
        );
        assert!(range_headers(Some(&resume("\"a\"\r\nCookie: x"))).is_err());
    }
}
