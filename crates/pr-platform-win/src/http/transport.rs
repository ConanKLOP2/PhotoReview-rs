//! Port of `src/PhotoReview.Core/Updates/UpdateChecker.cs` default HttpClient transport.
//! Async WinHTTP behind the blocking trait. Event waits sample CancelToken (which has no
//! registration API) every 10 ms. Callback state and read storage survive until HANDLE_CLOSING.
//! Native .NET proxy/PAC/trust equivalence remains unverified.

use super::policy::{
    ProxySource, RedirectDecision, classify_winhttp_error, proxy_source, redirect_decision, remaining_timeout,
};
use pr_core::sync::CancelToken;
use pr_core::updates::checker::{HttpBody, HttpError, HttpRequest, HttpRequestError, HttpResponse, HttpTransport};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::UI::Shell::UrlCombineW;
use windows::core::{PCWSTR, PWSTR, w};

/// Inert adapter: no handle, thread, proxy lookup or socket is created before `get`.
#[derive(Debug, Default)]
pub struct WinHttpTransport;
const READ_SIZE: usize = 16 * 1024;
const HEADER_CAP: u32 = 64 * 1024;
/// DWORD options set on every request handle. AUTOLOGON_POLICY=HIGH: never send the current
/// Windows credentials (NTLM/Negotiate) automatically to a proxy or Intranet server, e.g. one
/// named by a hostile PAC/WPAD. The C# `new HttpClient()` sends none (no Credentials, no
/// UseDefaultCredentials), whereas the WinHTTP default (MEDIUM) would for Intranet hosts.
const REQUEST_OPTIONS: [(u32, u32); 3] = [
    (WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER),
    (WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, HEADER_CAP),
    (WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH),
];
fn other(message: &str) -> HttpError {
    HttpError::Other(message.to_owned())
}
fn wide(value: &str) -> Result<Vec<u16>, HttpError> {
    if value.contains('\0') {
        return Err(other("embedded NUL in HTTP parameter"));
    }
    Ok(value.encode_utf16().chain(Some(0)).collect())
}
/// The URL text without its trailing NUL terminator (`wide` always appends exactly one). Identical to the former `&text[..text.len() - 1]` for every
/// non-empty buffer; an empty buffer (unreachable, `wide` never returns one) used to panic on the subtraction and now stays empty.
fn without_terminator(text: &[u16]) -> &[u16] {
    text.split_last().map_or(text, |(_, rest)| rest)
}
/// `WinHttpSetStatusCallback` reports failure as `WINHTTP_INVALID_STATUS_CALLBACK` (`-1`, i.e. `usize::MAX`); `None` (no previous callback) and any
/// real address are success. `previous` is the returned callback pointer as an address.
fn callback_registration_failed(previous: Option<usize>) -> bool {
    previous == Some(usize::MAX)
}
/// `cap` is a parameter so a test can use a small one (production passes `HEADER_CAP`); the size query counts the NUL.
fn header_block_too_large(bytes: u32, cap: u32) -> bool {
    bytes > 2 * cap + 2
}
/// A read completion is accepted only when it carries at most the `count` bytes asked for.
fn read_completion(event: Event, count: usize) -> Result<Vec<u8>, HttpError> {
    match event {
        Event::Read(bytes) if bytes.len() <= count => Ok(bytes),
        _ => Err(other("unexpected read completion")),
    }
}
fn os_error(code: u32) -> HttpError {
    if code == ERROR_WINHTTP_TIMEOUT {
        HttpError::Timeout
    } else {
        HttpError::Request(classify_winhttp_error(code))
    }
}
fn win_error(error: windows::core::Error) -> HttpError {
    os_error(error.code().0 as u32 & 0xffff)
}

// Exclusive opaque handle ownership; WinHTTP permits moving handles between threads.
// Operations are serialized by the Exchange owner; the numeric value is never dereferenced.
struct Handle(usize);
impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, HttpError> {
        if raw.is_null() {
            // SAFETY: no preconditions, immediately after failed WinHTTP creation.
            Err(os_error(unsafe { GetLastError() }.0))
        } else {
            Ok(Self(raw as usize))
        }
    }
    fn raw(&self) -> *mut c_void {
        self.0 as *mut c_void
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: unique owner, closes the live handle exactly once.
        let _ = unsafe { WinHttpCloseHandle(self.raw()) };
    }
}
enum Event {
    Sent,
    Headers,
    Read(Vec<u8>),
    Error(u32),
}
struct CallbackState {
    tx: mpsc::Sender<Event>,
    // Stable buffer owned by the callback's Arc through final close, even after a timed-out read.
    buffer: Mutex<Box<[u8; READ_SIZE]>>,
    // The body of a POST: WinHTTP may read it until the send completes or the handle is closed.
    upload: Option<Arc<[u8]>>,
}
// SAFETY: WinHTTP supplies the registered Arc context and status-specific buffers. Its last
// HANDLE_CLOSING notification is serialized after all other callbacks for the same request.
unsafe extern "system" fn callback(_handle: *mut c_void, context: usize, status: u32, info: *mut c_void, length: u32) {
    if context == 0 {
        return;
    }
    // SAFETY: context is an Arc::into_raw reference; only HANDLE_CLOSING releases it.
    let state = unsafe { &*(context as *const CallbackState) };
    let event = match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => Some(Event::Sent),
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => Some(Event::Headers),
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE => {
            let bytes = if length == 0 {
                Vec::new()
            } else {
                // SAFETY: READ_COMPLETE supplies initialized bytes of the completed buffer; no
                // next read starts until this callback has copied and sent the event.
                unsafe { std::slice::from_raw_parts(info.cast::<u8>(), length as usize) }.to_vec()
            };
            Some(Event::Read(bytes))
        }
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
            // SAFETY: REQUEST_ERROR supplies a valid WINHTTP_ASYNC_RESULT for this notification.
            Some(Event::Error(unsafe { (*info.cast::<WINHTTP_ASYNC_RESULT>()).dwError }))
        }
        WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING => {
            // SAFETY: final notification consumes exactly the one raw callback Arc reference.
            // The SDK guarantees HANDLE_CLOSING does not overlap other callbacks for this request.
            drop(unsafe { Arc::from_raw(context as *const CallbackState) });
            return;
        }
        _ => None,
    };
    if let Some(event) = event {
        let _ = state.tx.send(event);
    }
}
struct Deadline {
    started: Instant,
    total: Duration,
    cancel: CancelToken,
    /// Longest single wait for the server; `None` bounds only the whole exchange.
    step: Option<Duration>,
}
impl Deadline {
    fn remaining(&self) -> Result<Duration, HttpError> {
        if self.cancel.is_canceled() {
            return Err(HttpError::Canceled);
        }
        remaining_timeout(self.total, self.started.elapsed()).ok_or(HttpError::Timeout)
    }
    fn wait(&self, rx: &mpsc::Receiver<Event>) -> Result<Event, HttpError> {
        let waiting = Instant::now();
        loop {
            let remaining = self.remaining()?;
            match rx.recv_timeout(remaining.min(Duration::from_millis(10))) {
                Ok(event) => {
                    self.remaining()?;
                    return match event {
                        Event::Error(code) => Err(os_error(code)),
                        _ => Ok(event),
                    };
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.step.is_some_and(|step| waiting.elapsed() >= step) {
                        return Err(HttpError::Timeout);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(other("WinHTTP callback disconnected")),
            }
        }
    }
}
struct Url {
    host: Vec<u16>,
    path: Vec<u16>,
    port: u16,
    https: bool,
    loopback: bool,
}
impl Url {
    fn parse(url: &str) -> Result<Self, HttpError> {
        let text = wide(url)?;
        let mut parts = URL_COMPONENTS {
            dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
            dwHostNameLength: u32::MAX,
            dwUrlPathLength: u32::MAX,
            dwExtraInfoLength: u32::MAX,
            dwUserNameLength: u32::MAX,
            dwPasswordLength: u32::MAX,
            ..Default::default()
        };
        // SAFETY: initialized structure; returned ranges borrow text and are copied before it drops.
        unsafe { WinHttpCrackUrl(without_terminator(&text), 0, &mut parts) }.map_err(win_error)?;
        if parts.dwUserNameLength != 0 || parts.dwPasswordLength != 0 {
            return Err(other("credentials in update URL"));
        }
        let component = |pointer: PWSTR, count: u32| -> String {
            if count == 0 {
                String::new()
            } else {
                // SAFETY: WinHttpCrackUrl validated each range inside the still-live URL buffer.
                String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pointer.0, count as usize) })
            }
        };
        let host = component(parts.lpszHostName, parts.dwHostNameLength);
        let loopback = host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
        let https = parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;
        if !https && parts.nScheme != WINHTTP_INTERNET_SCHEME_HTTP {
            return Err(other("unsupported update URL scheme"));
        }
        let mut path = component(parts.lpszUrlPath, parts.dwUrlPathLength);
        if path.is_empty() {
            path.push('/');
        }
        let extra = component(parts.lpszExtraInfo, parts.dwExtraInfoLength);
        path.push_str(extra.split('#').next().unwrap_or_default());
        Ok(Self {
            host: wide(&host)?,
            path: wide(&path)?,
            port: parts.nPort,
            https,
            loopback,
        })
    }
}
fn redirect_target(base: &str, location: &str) -> Option<String> {
    let location = location.trim();
    // Reject control characters (incl. lone CR, TAB, DEL) and inner spaces: they would reach the request line.
    if location.is_empty() || location.chars().any(|c| c.is_control() || c == ' ') {
        return None;
    }
    let base = wide(base).ok()?;
    let relative = wide(location).ok()?;
    let mut buffer = vec![0u16; 32 * 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: terminated inputs, writable output of size UTF-16 elements.
    unsafe {
        UrlCombineW(
            PCWSTR(base.as_ptr()),
            PCWSTR(relative.as_ptr()),
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut size,
            0,
        )
    }
    .ok()?;
    let target = String::from_utf16(&buffer[..size as usize]).ok()?;
    // Validate downgrades too, without opening them: H1 returns the original response.
    Url::parse(&target).ok().map(|_| target)
}
// .NET NO_PROXY syntax is not WinINet syntax: exact names or leading-dot subdomains,
// comma-separated, without wildcard expansion. See HttpClient.DefaultProxy documentation.
fn bypass_environment_proxy(host: &str, list: &str) -> bool {
    let host = host.to_ascii_lowercase();
    list.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            let entry = entry.to_ascii_lowercase();
            if entry.starts_with('.') {
                host.len() > entry.len() && host.ends_with(&entry)
            } else {
                host == entry
            }
        })
}
fn environment_proxy(value: &str) -> Result<String, HttpError> {
    // WinHTTP named proxy syntax is not a credential-bearing URI. Fail unsupported settings
    // explicitly rather than bypassing the proxy. Authenticated/TLS proxies remain a parity gap.
    let authority = value
        .trim()
        .strip_prefix("http://")
        .unwrap_or(value.trim())
        .trim_end_matches('/');
    if authority.is_empty()
        || authority.contains(['/', '?', '#', '@', ';', '=', '\\'])
        || authority.chars().any(char::is_whitespace)
    {
        return Err(other("unsupported environment proxy URI"));
    }
    Ok(authority.to_owned())
}

struct Exchange {
    // Request closes before parents; the final close callback independently owns read storage.
    request: Handle,
    _connection: Handle,
    _session: Arc<Handle>,
    state: Arc<CallbackState>,
    rx: mpsc::Receiver<Event>,
    deadline: Arc<Deadline>,
}
/// What is sent. A POST carries no cookies; `headers` are complete CRLF lines.
enum Call<'a> {
    Get {
        download_headers: Option<&'a str>,
    },
    Post {
        headers: &'a str,
        body: Arc<[u8]>,
        progress: &'a Cell<Progress>,
    },
}
/// How far a POST got; what its failure means depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Progress {
    /// `WinHttpSendRequest` was not called.
    NotCalled,
    /// The send was started and has not completed.
    Sending,
    /// The whole request was handed to the connection.
    Sent,
}
// One cookie container per exchange and proxy configuration, retained over redirects. A new
// manual check starts with an empty pool, like the C# using(new HttpClient()) scope.
type SessionPool = BTreeMap<(u32, Option<Vec<u16>>), Arc<Handle>>;
impl Exchange {
    fn open(
        url: &Url,
        input: &HttpRequest,
        deadline: Arc<Deadline>,
        sessions: &mut SessionPool,
        call: Call<'_>,
    ) -> Result<Self, HttpError> {
        let remaining = deadline.remaining()?;
        let agent = wide(&input.user_agent)?;
        if input.accept.contains(['\r', '\n']) || input.user_agent.contains(['\r', '\n']) {
            return Err(other("invalid HTTP header"));
        }
        // Numeric loopback is direct: tests never consult a proxy/PAC. AUTOMATIC_PROXY uses
        // current-user settings (PAC/WPAD included), rather than machine DEFAULT_PROXY.
        let setting = |name| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let https = setting("HTTPS_PROXY");
        let all = setting("ALL_PROXY");
        let proxy = match proxy_source(https.is_some(), all.is_some(), true) {
            ProxySource::HttpsEnvironment => https,
            ProxySource::AllEnvironment => all,
            _ => None,
        };
        let host = String::from_utf16_lossy(&url.host[..url.host.len() - 1]);
        let bypass = url.loopback
            || (proxy.is_some() && setting("NO_PROXY").is_some_and(|list| bypass_environment_proxy(&host, &list)));
        let proxy_wide = if bypass {
            None
        } else {
            proxy
                .as_deref()
                .map(environment_proxy)
                .transpose()?
                .as_deref()
                .map(wide)
                .transpose()?
        };
        let access = if bypass {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        } else if proxy_wide.is_some() {
            WINHTTP_ACCESS_TYPE_NAMED_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        };
        let key = (access.0, proxy_wide.clone());
        let session = if let Some(session) = sessions.get(&key) {
            session.clone()
        } else {
            // SAFETY: terminated strings live throughout the call, which copies configuration.
            let session = Arc::new(Handle::new(unsafe {
                WinHttpOpen(
                    PCWSTR(agent.as_ptr()),
                    access,
                    proxy_wide.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
                    PCWSTR::null(),
                    WINHTTP_FLAG_ASYNC,
                )
            })?);
            sessions.insert(key, session.clone());
            session
        };
        let phase = deadline.step.map_or(remaining, |step| step.min(remaining));
        let milliseconds = phase.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: live session, positive per-phase bounds supplement whole-exchange deadline.
        unsafe { WinHttpSetTimeouts(session.raw(), milliseconds, milliseconds, milliseconds, milliseconds) }
            .map_err(win_error)?;
        // SAFETY: live session and terminated copied host component.
        let connection = Handle::new(unsafe { WinHttpConnect(session.raw(), PCWSTR(url.host.as_ptr()), url.port, 0) })?;
        // SAFETY: live connection, terminated request strings, no referrer or extra accept types.
        let request = Handle::new(unsafe {
            WinHttpOpenRequest(
                connection.raw(),
                match call {
                    Call::Get { .. } => w!("GET"),
                    Call::Post { .. } => w!("POST"),
                },
                PCWSTR(url.path.as_ptr()),
                w!("HTTP/1.1"),
                PCWSTR::null(),
                null(),
                if url.https {
                    WINHTTP_FLAG_SECURE
                } else {
                    WINHTTP_OPEN_REQUEST_FLAGS(0)
                },
            )
        })?;
        for (option, value) in REQUEST_OPTIONS {
            // SAFETY: live request, option expects and copies one DWORD.
            unsafe { WinHttpSetOption(Some(request.raw()), option, Some(&value.to_ne_bytes())) }.map_err(win_error)?;
        }
        if !matches!(call, Call::Get { download_headers: None }) {
            // SAFETY: live request, option expects and copies one DWORD.
            unsafe {
                WinHttpSetOption(
                    Some(request.raw()),
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    Some(&WINHTTP_DISABLE_COOKIES.to_ne_bytes()),
                )
            }
            .map_err(win_error)?;
        }
        if matches!(call, Call::Post { .. }) {
            // The wait for the response headers has a limit of its own, 90 s unless set.
            // SAFETY: live request, option expects and copies one DWORD.
            unsafe {
                WinHttpSetOption(
                    Some(request.raw()),
                    WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
                    Some(&milliseconds.unsigned_abs().to_ne_bytes()),
                )
            }
            .map_err(win_error)?;
        }
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(CallbackState {
            tx,
            buffer: Mutex::new(Box::new([0; READ_SIZE])),
            upload: match &call {
                Call::Get { .. } => None,
                Call::Post { body, .. } => Some(body.clone()),
            },
        });
        // SAFETY: SDK callback signature; callback never unwinds, context is initially absent.
        let previous = unsafe {
            WinHttpSetStatusCallback(
                request.raw(),
                Some(callback),
                WINHTTP_CALLBACK_FLAG_ALL_NOTIFICATIONS,
                0,
            )
        };
        if callback_registration_failed(previous.map(|f| f as usize)) {
            return Err(other("WinHTTP callback registration failed"));
        }
        let context = Arc::into_raw(state.clone()) as usize;
        // SAFETY: copies pointer-sized context; callback owns this raw Arc through HANDLE_CLOSING.
        if let Err(error) = unsafe {
            WinHttpSetOption(
                Some(request.raw()),
                WINHTTP_OPTION_CONTEXT_VALUE,
                Some(&context.to_ne_bytes()),
            )
        } {
            // SAFETY: context installation failed, so ownership never passed to the callback.
            drop(unsafe { Arc::from_raw(context as *const CallbackState) });
            return Err(win_error(error));
        }
        let exchange = Self {
            request,
            _connection: connection,
            _session: session,
            state,
            rx,
            deadline,
        };
        exchange.deadline.remaining()?;
        let (more, progress) = match call {
            Call::Get { download_headers } => (download_headers.unwrap_or_default(), None),
            Call::Post { headers, progress, .. } => (headers, Some(progress)),
        };
        let headers = wide(&format!("Accept: {}\r\n{more}", input.accept))?;
        let upload = exchange.state.upload.as_deref().unwrap_or_default();
        let length = u32::try_from(upload.len()).map_err(|_| other("HTTP request body too large"))?;
        let optional = (!upload.is_empty()).then(|| upload.as_ptr().cast::<c_void>());
        if let Some(progress) = progress {
            progress.set(Progress::Sending);
        }
        // SAFETY: live request; header slice is copied. The upload buffer of `length` bytes belongs to the callback
        // state, which lives until HANDLE_CLOSING, so it outlasts the send even after a timeout; context stays live.
        unsafe {
            WinHttpSendRequest(
                exchange.request.raw(),
                Some(&headers[..headers.len() - 1]),
                optional,
                length,
                length,
                context,
            )
        }
        .map_err(win_error)?;
        if !matches!(exchange.deadline.wait(&exchange.rx)?, Event::Sent) {
            return Err(other("unexpected send completion"));
        }
        if let Some(progress) = progress {
            progress.set(Progress::Sent);
        }
        // SAFETY: send completed, request live, reserved parameter null.
        unsafe { WinHttpReceiveResponse(exchange.request.raw(), null_mut()) }.map_err(win_error)?;
        if !matches!(exchange.deadline.wait(&exchange.rx)?, Event::Headers) {
            return Err(other("unexpected headers completion"));
        }
        Ok(exchange)
    }
    fn headers(&self) -> Result<(u16, Vec<(String, String)>), HttpError> {
        let mut bytes = 0u32;
        // SAFETY: headers complete, null buffer asks for required size.
        let result = unsafe {
            WinHttpQueryHeaders(
                self.request.raw(),
                WINHTTP_QUERY_RAW_HEADERS_CRLF,
                PCWSTR::null(),
                None,
                &mut bytes,
                null_mut(),
            )
        };
        if let Err(error) = result {
            if error.code().0 as u32 & 0xffff != 122 {
                return Err(win_error(error));
            }
        }
        if header_block_too_large(bytes, HEADER_CAP) {
            return Err(HttpError::Request(HttpRequestError::ConfigurationLimitExceeded));
        }
        let mut raw = vec![0u16; bytes as usize / 2 + 1];
        // SAFETY: buffer contains at least bytes writable bytes, handle has completed headers.
        unsafe {
            WinHttpQueryHeaders(
                self.request.raw(),
                WINHTTP_QUERY_RAW_HEADERS_CRLF,
                PCWSTR::null(),
                Some(raw.as_mut_ptr().cast()),
                &mut bytes,
                null_mut(),
            )
        }
        .map_err(win_error)?;
        let text = String::from_utf16_lossy(&raw[..bytes as usize / 2]);
        let mut lines = text.trim_end_matches('\0').split("\r\n");
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|status| status.parse().ok())
            .ok_or(HttpError::Request(HttpRequestError::InvalidResponse))?;
        let mut headers = Vec::new();
        for line in lines.filter(|line| !line.is_empty()) {
            let Some((name, value)) = line.split_once(':') else {
                return Err(HttpError::Request(HttpRequestError::InvalidResponse));
            };
            headers.push((name.to_owned(), value.trim().to_owned()));
        }
        Ok((status, headers))
    }
}
struct Body {
    exchange: Option<Exchange>,
}
impl HttpBody for Body {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, HttpError> {
        if buf.is_empty() {
            return Ok(0);
        }
        let Some(exchange) = &self.exchange else {
            return Ok(0);
        };
        let result = (|| {
            exchange.deadline.remaining()?;
            let count = buf.len().min(READ_SIZE);
            let pointer = exchange
                .state
                .buffer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut_ptr();
            // SAFETY: stable callback-owned storage survives until HANDLE_CLOSING even on timeout.
            // Reads never overlap; the callback copies the data before reporting completion.
            unsafe { WinHttpReadData(exchange.request.raw(), pointer.cast(), count as u32, null_mut()) }
                .map_err(win_error)?;
            let bytes = read_completion(exchange.deadline.wait(&exchange.rx)?, count)?;
            buf[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        })();
        if !matches!(result, Ok(n) if n > 0) {
            self.exchange.take();
        }
        result
    }
}
impl HttpTransport for WinHttpTransport {
    fn get(&self, request: &HttpRequest, timeout: Duration, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        let deadline = Arc::new(Deadline {
            started: Instant::now(),
            total: timeout,
            cancel: cancel.clone(),
            step: None,
        });
        deadline.remaining()?;
        let mut target = request.url.clone();
        let mut sessions = SessionPool::new();
        for followed in 0..=50 {
            let url = Url::parse(&target)?;
            if !url.https && !url.loopback {
                return Err(other("HTTPS required; HTTP allowed only for numeric loopback tests"));
            }
            let call = Call::Get { download_headers: None };
            let exchange = Exchange::open(&url, request, deadline.clone(), &mut sessions, call)?;
            let (status, headers) = exchange.headers()?;
            let next = headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("Location"))
                .and_then(|(_, location)| redirect_target(&target, location));
            let to_https = next
                .as_ref()
                .is_some_and(|next| next.to_ascii_lowercase().starts_with("https://"));
            if redirect_decision(status, url.https, to_https, next.is_some(), followed) == RedirectDecision::Follow {
                if let Some(next) = next {
                    target = next;
                    continue;
                }
            }
            let content_length = headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("Content-Length"))
                .and_then(|(_, value)| value.parse::<u64>().ok());
            return Ok(HttpResponse {
                status,
                headers,
                content_length,
                body: Box::new(Body {
                    exchange: Some(exchange),
                }),
            });
        }
        Err(other("redirect loop exceeded policy"))
    }
}

/// One GET for a download: no redirect followed (a usable `Location` is made absolute, another one is dropped), no
/// cookies, `headers` (complete CRLF lines) added, and `stall` bounding each wait instead of the whole transfer.
pub(super) fn get_once(
    request: &HttpRequest,
    headers: &str,
    stall: Duration,
    cancel: &CancelToken,
) -> Result<HttpResponse, HttpError> {
    const WHOLE_TRANSFER: Duration = Duration::from_secs(7 * 24 * 60 * 60);
    let deadline = Arc::new(Deadline {
        started: Instant::now(),
        total: WHOLE_TRANSFER,
        cancel: cancel.clone(),
        step: Some(stall),
    });
    deadline.remaining()?;
    let url = Url::parse(&request.url)?;
    if !url.https && !url.loopback {
        return Err(other("HTTPS required; HTTP allowed only for numeric loopback tests"));
    }
    let call = Call::Get {
        download_headers: Some(headers),
    };
    let exchange = Exchange::open(&url, request, deadline, &mut SessionPool::new(), call)?;
    let (status, received) = exchange.headers()?;
    let headers: Vec<(String, String)> = received
        .into_iter()
        .filter_map(|(name, value)| {
            if name.eq_ignore_ascii_case("Location") {
                redirect_target(&request.url, &value).map(|absolute| (name, absolute))
            } else {
                Some((name, value))
            }
        })
        .collect();
    let content_length = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("Content-Length"))
        .and_then(|(_, value)| value.parse::<u64>().ok());
    Ok(HttpResponse {
        status,
        headers,
        content_length,
        body: Box::new(Body {
            exchange: Some(exchange),
        }),
    })
}

/// One POST: no redirect followed, no cookies, `headers` (complete CRLF lines) added; `step` bounds each wait and
/// `total` the whole exchange, the reading of the body included. `progress` says how far the send got.
pub(super) fn post_once(
    request: &HttpRequest,
    headers: &str,
    body: Arc<[u8]>,
    step: Duration,
    total: Duration,
    cancel: &CancelToken,
    progress: &Cell<Progress>,
) -> Result<HttpResponse, HttpError> {
    let deadline = Arc::new(Deadline {
        started: Instant::now(),
        total,
        cancel: cancel.clone(),
        step: Some(step),
    });
    deadline.remaining()?;
    let url = Url::parse(&request.url)?;
    if !url.https && !url.loopback {
        return Err(other("HTTPS required; HTTP allowed only for numeric loopback tests"));
    }
    let call = Call::Post {
        headers,
        body,
        progress,
    };
    let exchange = Exchange::open(&url, request, deadline, &mut SessionPool::new(), call)?;
    let (status, headers) = exchange.headers()?;
    Ok(HttpResponse {
        status,
        headers,
        content_length: None,
        body: Box::new(Body {
            exchange: Some(exchange),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn without_terminator_matches_the_old_slice_for_every_wide_buffer() {
        // Old formula `&text[..text.len() - 1]` over every buffer `wide` can produce (always >= 1 unit, ends in NUL).
        fn old(text: &[u16]) -> &[u16] {
            &text[..text.len() - 1]
        }
        for url in ["", "a", "http://127.0.0.1:1/x", "\u{1F600}", "https://h/p?q=1#f"] {
            let text = wide(url).unwrap();
            assert_eq!(without_terminator(&text), old(&text), "{url:?}");
            assert_eq!(without_terminator(&text).len(), text.len() - 1);
            assert!(!without_terminator(&text).contains(&0));
        }
        // Empty buffer: unreachable through `wide`; the seam stays empty instead of underflowing.
        assert_eq!(without_terminator(&[]), &[] as &[u16]);
        assert_eq!(without_terminator(&[0]), &[] as &[u16]);
        assert_eq!(without_terminator(&[7, 8, 0]), &[7u16, 8][..]);
    }

    #[test]
    fn callback_registration_fails_only_for_the_invalid_sentinel() {
        // None = no previous callback (success), a real address = success, usize::MAX = WINHTTP_INVALID_STATUS_CALLBACK.
        assert!(!callback_registration_failed(None));
        assert!(callback_registration_failed(Some(usize::MAX)));
        for address in [0usize, 1, 0x1000, usize::MAX - 1] {
            assert!(!callback_registration_failed(Some(address)), "{address:#x}");
        }
    }

    #[test]
    fn parse_cracks_a_loopback_url_through_the_terminator_seam() {
        // Url::parse feeds the NUL-less text to WinHttpCrackUrl (no network); a wrongly cut buffer changes host/path.
        let url = Url::parse("http://127.0.0.1:8080/a/b?x=1").unwrap();
        assert!(url.loopback && !url.https);
        assert_eq!(url.port, 8080);
        assert_eq!(url.host, wide("127.0.0.1").unwrap());
        assert_eq!(url.path, wide("/a/b?x=1").unwrap());
    }

    #[test]
    fn no_proxy_leading_dot_entry_requires_a_longer_host() {
        // C#: default HttpClient proxy grammar seam; no direct C# unit-test twin.
        assert!(!bypass_environment_proxy(".example.com", ".example.com"));
    }

    #[test]
    fn no_proxy_names_subdomains_and_wildcards_follow_documented_dotnet_grammar() {
        // New: HttpClient.DefaultProxy documented environment grammar; runtime probe pending.
        for (host, list, expected) in [
            ("example.com", "example.com", true),
            ("www.example.com", "example.com", false),
            ("www.example.com", ".example.com", true),
            ("example.com", ".example.com", false),
            ("badexample.com", ".example.com", false),
            ("www.example.com", "*.example.com", false),
            ("api.github.com", "*, invalid, API.GITHUB.COM ", true),
            ("api.github.com", "", false),
        ] {
            assert_eq!(bypass_environment_proxy(host, list), expected, "{host} {list}");
        }
    }
    #[test]
    fn proxy_authority_is_normalized_and_unsupported_credentials_fail_explicitly() {
        // New: adapter syntax seam, no C# twin and no environment mutations.
        assert_eq!(
            environment_proxy(" http://proxy.example:8080/ ").unwrap(),
            "proxy.example:8080"
        );
        assert_eq!(environment_proxy("proxy.example:8080").unwrap(), "proxy.example:8080");
        for value in [
            "",
            "http://user:secret@proxy.example",
            "https://proxy.example",
            "http://proxy/a",
            "a;b",
        ] {
            assert!(environment_proxy(value).is_err(), "{value}");
        }
    }
    #[test]
    fn redirect_target_validates_uri_and_combines_relative_paths() {
        // New: URI seam; .NET malformed-Location behavior still needs a loopback probe.
        let base = "https://example.com/a/b";
        assert_eq!(
            redirect_target(base, "../c?x=1"),
            Some("https://example.com/c?x=1".into())
        );
        assert_eq!(
            redirect_target(base, "http://example.com/down"),
            Some("http://example.com/down".into())
        );
        for target in ["", "file:///a", "https://user:secret@example.com", "\0"] {
            assert_eq!(redirect_target(base, target), None, "{target}");
        }
    }

    #[test]
    fn redirect_target_rejects_control_characters_and_inner_spaces() {
        // Nothing that could alter the request line may follow a redirect.
        let base = "https://example.com/a/b";
        for target in [
            "/x\ry",
            "/x\ty",
            "/x y",
            "/x\u{7f}",
            "/x\u{1}",
            "/x\ny",
            "https://example.com/a\rb",
        ] {
            assert_eq!(redirect_target(base, target), None, "{target:?}");
        }
        // Surrounding whitespace is still trimmed (unchanged behavior).
        assert_eq!(redirect_target(base, "  /c \r\n"), Some("https://example.com/c".into()));
    }

    #[test]
    fn a_wait_ends_after_its_step_long_before_the_whole_deadline() {
        let deadline = Deadline {
            started: Instant::now(),
            total: Duration::from_secs(60),
            cancel: CancelToken::new(),
            step: Some(Duration::ZERO),
        };
        // The sender stays alive: nothing arrives and nothing disconnects.
        let (_tx, rx) = mpsc::channel();
        assert!(matches!(deadline.wait(&rx), Err(HttpError::Timeout)));
        assert!(deadline.started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn request_options_disable_automatic_windows_logon() {
        // HIGH = never auto-send current credentials (C# HttpClient sends none).
        assert!(REQUEST_OPTIONS.contains(&(WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH)));
        assert_eq!(WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH, 2);
        assert!(REQUEST_OPTIONS.contains(&(WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER)));
    }

    #[test]
    fn get_rejects_non_loopback_http_before_opening_any_socket() {
        // Plain HTTP to a non-loopback host fails closed at the policy check.
        for url in ["http://example.invalid/", "http://203.0.113.5/x", "http://localhost/"] {
            let request = HttpRequest {
                url: url.to_owned(),
                user_agent: "t".into(),
                accept: "*/*".into(),
            };
            let result = WinHttpTransport.get(&request, Duration::from_secs(1), &CancelToken::new());
            assert!(
                matches!(&result, Err(HttpError::Other(m)) if m.starts_with("HTTPS required")),
                "{url}: {:?}",
                result.map(|r| r.status)
            );
        }
    }

    #[test]
    fn wide_appends_one_nul_terminator_and_encodes_utf16() {
        // New: adapter seam, no C# twin.
        assert_eq!(wide("").unwrap(), vec![0u16]);
        assert_eq!(wide("ab").unwrap(), vec![b'a' as u16, b'b' as u16, 0]);
        // A supplementary-plane char is a surrogate pair in UTF-16, not one unit.
        assert_eq!(wide("\u{1F600}").unwrap(), vec![0xD83D, 0xDE00, 0]);
    }

    #[test]
    fn wide_rejects_an_embedded_nul_anywhere_as_other() {
        // New: a NUL would truncate the parameter at the WinHTTP boundary (header/URL smuggling), so it fails closed.
        for value in ["\0", "a\0", "\0a", "a\0b"] {
            assert_eq!(
                wide(value),
                Err(HttpError::Other("embedded NUL in HTTP parameter".to_owned())),
                "{value:?}"
            );
        }
    }

    #[test]
    fn os_error_maps_only_the_winhttp_timeout_code_to_timeout() {
        // New: ERROR_WINHTTP_TIMEOUT = 12002.
        assert_eq!(os_error(12002), HttpError::Timeout);
        assert_eq!(
            os_error(12007),
            HttpError::Request(HttpRequestError::NameResolutionError)
        );
        assert_eq!(os_error(12029), HttpError::Request(HttpRequestError::ConnectionError));
        assert_eq!(os_error(12001), HttpError::Request(HttpRequestError::Unknown));
        assert_eq!(os_error(0), HttpError::Request(HttpRequestError::Unknown));
    }

    #[test]
    fn win_error_keeps_only_the_low_16_bits_of_the_hresult() {
        // New: HRESULT_FROM_WIN32(12002) = 0x80072EE2; the facility/severity bits must not reach the classifier.
        let timeout = windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_2EE2_u32 as i32));
        assert_eq!(win_error(timeout), HttpError::Timeout);
        let dns = windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_2EE7_u32 as i32));
        assert_eq!(
            win_error(dns),
            HttpError::Request(HttpRequestError::NameResolutionError)
        );
    }

    #[test]
    fn header_block_size_check_fires_exactly_above_twice_the_cap_plus_two() {
        // A small injected cap makes the boundary reachable.
        // Whole domain of the small caps 0..=16 and sizes 0..=64, against an independent wide-integer statement of the rule.
        for cap in 0u32..=16 {
            for bytes in 0u32..=64 {
                let expected = u64::from(bytes) > 2 * u64::from(cap) + 2;
                assert_eq!(header_block_too_large(bytes, cap), expected, "cap {cap} bytes {bytes}");
            }
        }
        assert!(!header_block_too_large(10, 4) && header_block_too_large(11, 4));
        // The production cap: 64 Ki characters = 131 072 bytes + 2 for the NUL the size query counts.
        assert!(!header_block_too_large(131_074, HEADER_CAP) && header_block_too_large(131_075, HEADER_CAP));
    }

    #[test]
    fn read_completion_accepts_at_most_the_requested_count_and_only_a_read_event() {
        // A completion with MORE bytes than asked for is refused.
        for count in 0usize..=8 {
            for len in 0usize..=12 {
                let result = read_completion(Event::Read(vec![7; len]), count);
                if len <= count {
                    assert_eq!(result, Ok(vec![7; len]), "count {count} len {len}");
                } else {
                    assert_eq!(
                        result,
                        Err(HttpError::Other("unexpected read completion".to_owned())),
                        "count {count} len {len}"
                    );
                }
            }
        }
        for event in [Event::Sent, Event::Headers, Event::Error(12002)] {
            assert!(read_completion(event, 4).is_err());
        }
    }
}
