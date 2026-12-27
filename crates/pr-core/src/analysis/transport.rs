//! Rust-only, no C# counterpart: what is sent to the analysis API, what comes back and what an error means. The
//! connection itself is made elsewhere, behind [`MessagesTransport`].
//!
//! An [`AuthorizedRequest`] comes only from [`AnalysisConsent`](super::consent::AnalysisConsent), so nothing can be
//! built outside this crate:
//!
//! ```
//! fn named<T>() {}
//! named::<pr_core::analysis::transport::AuthorizedRequest>();
//! ```
//!
//! ```compile_fail
//! use pr_core::analysis::transport::AuthorizedRequest;
//! let request = AuthorizedRequest { key: String::new(), body: Vec::new() };
//! ```
//!
//! ```compile_fail
//! use pr_core::analysis::transport::AuthorizedRequest;
//! let request = AuthorizedRequest::new(String::new(), Vec::new());
//! ```

use std::fmt;
use std::time::Duration;

use serde_json::Value;

use crate::sync::CancelToken;

pub const HOST: &str = "api.anthropic.com";
pub const MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages";
pub const API_VERSION: &str = "2026-10-21";
/// A transport reads no more of an answer than this.
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

const MAX_RETRIES: u32 = 2;
const MAX_WAIT_SECONDS: u64 = 60;
const MAX_REQUEST_ID_CHARS: usize = 100;

/// A request the user said yes to. `Debug` shows neither the key nor the pictures.
pub struct AuthorizedRequest {
    key: String,
    workspace: Option<String>,
    body: Vec<u8>,
}

impl AuthorizedRequest {
    pub(crate) fn new(key: String, body: Vec<u8>) -> Self {
        Self {
            key,
            workspace: None,
            body,
        }
    }

    pub(crate) fn in_workspace(mut self, workspace: Option<&str>) -> Self {
        self.workspace = workspace.map(str::to_owned);
        self
    }

    pub fn url(&self) -> &str {
        MESSAGES_URL
    }

    pub fn headers(&self) -> Vec<(&'static str, &str)> {
        let mut headers = vec![
            ("x-api-key", self.key.as_str()),
            ("anthropic-version", API_VERSION),
            ("content-type", "application/json"),
        ];
        if let Some(workspace) = &self.workspace {
            headers.push(("anthropic-workspace-id", workspace.as_str()));
        }
        headers
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

impl fmt::Debug for AuthorizedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizedRequest")
            .field("body_length", &self.body.len())
            .finish_non_exhaustive()
    }
}

pub struct ApiResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The body is an answer about photos, so `Debug` shows its length only.
impl fmt::Debug for ApiResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiResponse")
            .field("status", &self.status)
            .field("body_length", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// Why there is no response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendFailure {
    Canceled { maybe_sent: bool },
    NotSent,
    MaybeSent,
    TooLarge,
}

/// Sends nothing but what the user said yes to.
pub trait MessagesTransport: Send + Sync {
    fn send(&self, request: &AuthorizedRequest, cancel: &CancelToken) -> Result<ApiResponse, SendFailure>;
}

/// What to do after a response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Answer,
    /// Send the same request again after this wait.
    Retry {
        after: Duration,
    },
    /// Give this request up and go on. After [`ApiProblem::ServerTimeout`] it is unknown whether it is billed; see
    /// also [`may_be_billed`].
    SkipPhoto(ApiProblem),
    /// Send nothing more.
    Stop(ApiProblem),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiProblem {
    SignIn,
    Billing,
    SpendLimit,
    Permission,
    ModelMissing,
    BadRequest,
    TooLarge,
    Busy,
    ServerTimeout,
    Other(u16),
}

/// Judges a response by its status, headers and error codes, never by a message text. `attempt` counts the
/// responses to this request before this one.
pub fn judge(response: &ApiResponse, attempt: u32) -> Verdict {
    if response.status == 200 {
        return Verdict::Answer;
    }
    let body = serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
    let holds = |pointer: &str, value: &str| body.pointer(pointer).and_then(Value::as_str) == Some(value);
    if holds("/error/details/error_code", "enforced_spend_limit_reached") {
        return Verdict::Stop(ApiProblem::SpendLimit);
    }
    // 520, 522 and 524 come from a gateway that gave up on the server, as 504 does.
    if matches!(response.status, 504 | 520 | 522 | 524) || holds("/error/type", "timeout_error") {
        return Verdict::SkipPhoto(ApiProblem::ServerTimeout);
    }
    match response.status {
        400 => Verdict::Stop(ApiProblem::BadRequest),
        401 => Verdict::Stop(ApiProblem::SignIn),
        402 => Verdict::Stop(ApiProblem::Billing),
        403 => Verdict::Stop(ApiProblem::Permission),
        404 => Verdict::Stop(ApiProblem::ModelMissing),
        413 => Verdict::SkipPhoto(ApiProblem::TooLarge),
        // As the official SDKs do: these, and every server error not judged above.
        408 | 409 | 429 | 500.. => again(response, attempt),
        other => Verdict::Stop(ApiProblem::Other(other)),
    }
}

/// Whether a request answered with this status may have been billed all the same: a server error, except the two that
/// say the request was turned away for load. An assumption on the safe side, not a documented rule.
pub fn may_be_billed(status: u16) -> bool {
    status >= 500 && !matches!(status, 503 | 529)
}

fn again(response: &ApiResponse, attempt: u32) -> Verdict {
    let refused = header(response, "x-should-retry").is_some_and(|value| value.eq_ignore_ascii_case("false"));
    if refused || attempt >= MAX_RETRIES {
        return if matches!(response.status, 429 | 529) {
            Verdict::Stop(ApiProblem::Busy)
        } else {
            Verdict::SkipPhoto(ApiProblem::Busy)
        };
    }
    let asked = header(response, "retry-after")
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()));
    let seconds = match asked {
        // Digits that do not fit are a very long wait.
        Some(digits) => digits.parse().unwrap_or(u64::MAX),
        None if attempt == 0 => 2,
        None => 8,
    };
    if seconds > MAX_WAIT_SECONDS {
        Verdict::Stop(ApiProblem::Busy)
    } else {
        Verdict::Retry {
            after: Duration::from_secs(seconds),
        }
    }
}

/// The id to give to support, when the header holds a plain one.
pub fn request_id(response: &ApiResponse) -> Option<String> {
    header(response, "request-id")
        .filter(|id| !id.is_empty() && id.len() <= MAX_REQUEST_ID_CHARS)
        .filter(|id| id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .map(str::to_owned)
}

fn header<'a>(response: &'a ApiResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16, headers: &[(&str, &str)], body: &str) -> ApiResponse {
        ApiResponse {
            status,
            headers: headers
                .iter()
                .map(|&(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    /// The documented error shape.
    fn error(kind: &str) -> String {
        format!(
            r#"{{"type":"error","error":{{"type":"{kind}","message":"m"}},"request_id":"req_011CSHoEeqs5C35K2UUqR7Fy"}}"#
        )
    }

    const SPEND_LIMIT: &str = r#"{"type":"error","error":{"type":"rate_limit_error","message":"You have reached your API usage limits","details":{"error_code":"enforced_spend_limit_reached"}},"request_id":"req_018EeWyXxfu5pfWkrYcMdjWG"}"#;

    fn retry(seconds: u64) -> Verdict {
        Verdict::Retry {
            after: Duration::from_secs(seconds),
        }
    }

    #[test]
    fn each_status_has_its_verdict_at_any_attempt() {
        let stop = Verdict::Stop;
        for (status, kind, verdict) in [
            (200, "", Verdict::Answer),
            (400, "invalid_request_error", stop(ApiProblem::BadRequest)),
            (401, "authentication_error", stop(ApiProblem::SignIn)),
            (402, "billing_error", stop(ApiProblem::Billing)),
            (403, "permission_error", stop(ApiProblem::Permission)),
            (404, "not_found_error", stop(ApiProblem::ModelMissing)),
            (413, "request_too_large", Verdict::SkipPhoto(ApiProblem::TooLarge)),
            (504, "timeout_error", Verdict::SkipPhoto(ApiProblem::ServerTimeout)),
            (500, "timeout_error", Verdict::SkipPhoto(ApiProblem::ServerTimeout)),
            (520, "api_error", Verdict::SkipPhoto(ApiProblem::ServerTimeout)),
            (522, "api_error", Verdict::SkipPhoto(ApiProblem::ServerTimeout)),
            (524, "", Verdict::SkipPhoto(ApiProblem::ServerTimeout)),
            (418, "invalid_request_error", stop(ApiProblem::Other(418))),
            (201, "", stop(ApiProblem::Other(201))),
        ] {
            for attempt in [0, 2] {
                let got = judge(&response(status, &[], &error(kind)), attempt);
                assert_eq!(got, verdict, "{status} {kind} {attempt}");
            }
        }
    }

    #[test]
    fn a_busy_server_is_asked_twice_more() {
        for (status, kind, last) in [
            (408, "api_error", Verdict::SkipPhoto(ApiProblem::Busy)),
            (409, "conflict_error", Verdict::SkipPhoto(ApiProblem::Busy)),
            (429, "rate_limit_error", Verdict::Stop(ApiProblem::Busy)),
            (500, "api_error", Verdict::SkipPhoto(ApiProblem::Busy)),
            (502, "api_error", Verdict::SkipPhoto(ApiProblem::Busy)),
            (503, "overloaded_error", Verdict::SkipPhoto(ApiProblem::Busy)),
            (529, "overloaded_error", Verdict::Stop(ApiProblem::Busy)),
        ] {
            let busy = response(status, &[], &error(kind));
            assert_eq!(judge(&busy, 0), retry(2), "{status}");
            assert_eq!(judge(&busy, 1), retry(8), "{status}");
            assert_eq!(judge(&busy, 2), last, "{status}");
            assert_eq!(judge(&busy, u32::MAX), last, "{status}");
            let told_no = response(status, &[("X-Should-Retry", "false")], &error(kind));
            assert_eq!(judge(&told_no, 0), last, "{status}");
            let told_yes = response(status, &[("x-should-retry", "true")], &error(kind));
            assert_eq!(judge(&told_yes, 0), retry(2), "{status}");
        }
    }

    #[test]
    fn the_wait_the_server_asks_for_is_kept_up_to_a_minute() {
        let after = |value| response(429, &[("Retry-After", value)], "");
        assert_eq!(judge(&after("0"), 0), retry(0));
        assert_eq!(judge(&after("60"), 1), retry(60));
        assert_eq!(judge(&after("61"), 0), Verdict::Stop(ApiProblem::Busy));
        assert_eq!(
            judge(&after("99999999999999999999"), 0),
            Verdict::Stop(ApiProblem::Busy)
        );
        // Not whole seconds: the usual wait.
        assert_eq!(judge(&after("1.5"), 0), retry(2));
        assert_eq!(judge(&after("Wed, 21 Oct 2026 07:28:00 GMT"), 1), retry(8));
    }

    #[test]
    fn a_server_error_that_is_not_about_load_may_have_been_billed() {
        for status in [500, 501, 502, 504, 520, 524, 599] {
            assert!(may_be_billed(status), "{status}");
        }
        for status in [200, 400, 408, 409, 429, 499, 503, 529] {
            assert!(!may_be_billed(status), "{status}");
        }
    }

    #[test]
    fn a_spend_limit_stops_the_run() {
        for status in [429, 400] {
            let got = judge(&response(status, &[], SPEND_LIMIT), 0);
            assert_eq!(got, Verdict::Stop(ApiProblem::SpendLimit), "{status}");
        }
    }

    #[test]
    fn a_body_that_is_not_json_is_judged_by_the_status() {
        let got = judge(&response(401, &[], "<html>timeout_error</html>"), 0);
        assert_eq!(got, Verdict::Stop(ApiProblem::SignIn));
    }

    #[test]
    fn request_id_takes_a_plain_id_only() {
        let with = |value: &str| request_id(&response(200, &[("Request-Id", value)], ""));
        assert_eq!(with("req_018EeWyXxfu"), Some("req_018EeWyXxfu".to_owned()));
        assert_eq!(with(&"a".repeat(100)), Some("a".repeat(100)));
        for value in [&*"a".repeat(101), "", "req-1", "req 1", "req_\u{e9}"] {
            assert_eq!(with(value), None, "{value:?}");
        }
        assert_eq!(request_id(&response(200, &[], "")), None);
    }

    #[test]
    fn a_request_names_the_host_and_three_headers() {
        let request = AuthorizedRequest::new("sk-test-SENTINEL".to_owned(), b"{}".to_vec());
        assert_eq!(request.url(), MESSAGES_URL);
        assert_eq!(request.url(), format!("https://{HOST}/v1/messages"));
        assert_eq!(
            request.headers(),
            [
                ("x-api-key", "sk-test-SENTINEL"),
                ("anthropic-version", "2026-10-21"),
                ("content-type", "application/json"),
            ]
        );
        assert_eq!(request.body(), b"{}");
        assert_eq!(format!("{request:?}"), "AuthorizedRequest { body_length: 2, .. }");

        let request = request.in_workspace(Some("wrkspc_01AbC"));
        assert_eq!(request.headers().len(), 4);
        assert_eq!(
            request.headers().last(),
            Some(&("anthropic-workspace-id", "wrkspc_01AbC"))
        );
        assert_eq!(format!("{request:?}"), "AuthorizedRequest { body_length: 2, .. }");
    }
}
