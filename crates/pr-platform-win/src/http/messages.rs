//! Rust-only, no C# counterpart: the POST of the photo analysis over WinHTTP. Proxy settings, TLS and the refusal of
//! redirects and automatic logon are those of the update check. Nothing is logged here.

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use pr_core::analysis::transport::{
    ApiResponse, AuthorizedRequest, MAX_RESPONSE_BYTES, MESSAGES_URL, MessagesTransport, SendFailure,
};
use pr_core::sync::CancelToken;
use pr_core::updates::checker::{HttpError, HttpRequest, HttpRequestError};

use super::transport::{Progress, post_once};

/// The longest wait for the server.
const STEP: Duration = Duration::from_secs(300);
/// The longest whole exchange.
const TOTAL: Duration = Duration::from_secs(600);
const MAX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

/// Inert until [`MessagesTransport::send`] is called.
#[derive(Debug, Default)]
pub struct WinHttpMessagesTransport {
    /// Set by tests only: the port of a server on 127.0.0.1 that stands in for the API.
    loopback: Option<u16>,
}

impl WinHttpMessagesTransport {
    /// Sends to `http://127.0.0.1:<port>/v1/messages` instead of the API.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_loopback(port: u16) -> Self {
        Self { loopback: Some(port) }
    }
}

impl MessagesTransport for WinHttpMessagesTransport {
    fn send(&self, request: &AuthorizedRequest, cancel: &CancelToken) -> Result<ApiResponse, SendFailure> {
        if request.url() != MESSAGES_URL || request.body().len() > MAX_UPLOAD_BYTES {
            return Err(SendFailure::NotSent);
        }
        let headers = header_block(&request.headers()).ok_or(SendFailure::NotSent)?;
        let target = HttpRequest {
            url: match self.loopback {
                Some(port) => format!("http://127.0.0.1:{port}/v1/messages"),
                None => request.url().to_owned(),
            },
            user_agent: "PhotoReviewRs".to_owned(),
            accept: "application/json".to_owned(),
        };
        let progress = Cell::new(Progress::NotCalled);
        let body: Arc<[u8]> = Arc::from(request.body());
        let mut response = post_once(&target, &headers, body, STEP, TOTAL, cancel, &progress)
            .map_err(|error| failure(&error, progress.get()))?;
        let mut answer = Vec::new();
        let mut buffer = [0; 16 * 1024];
        loop {
            let count = response
                .body
                .read(&mut buffer)
                .map_err(|error| failure(&error, progress.get()))?;
            if count == 0 {
                break;
            }
            if count > MAX_RESPONSE_BYTES.saturating_sub(answer.len()) {
                return Err(SendFailure::TooLarge);
            }
            answer.extend_from_slice(&buffer[..count]);
        }
        Ok(ApiResponse {
            status: response.status,
            headers: response.headers,
            body: answer,
        })
    }
}

/// CRLF lines of the request's headers. `None` for anything that could end a line early or is not ASCII.
fn header_block(headers: &[(&str, &str)]) -> Option<String> {
    let plain = |text: &str| text.is_ascii() && !text.contains(['\r', '\n', '\0']);
    let mut block = String::new();
    for &(name, value) in headers {
        if !plain(name) || !plain(value) {
            return None;
        }
        for part in [name, ": ", value, "\r\n"] {
            block.push_str(part);
        }
    }
    Some(block)
}

/// `NotSent` only when nothing can have reached the server: before the send, or a send that failed at the name, the
/// connection or TLS. A timeout or a cancel during the send may have delivered the request.
fn failure(error: &HttpError, progress: Progress) -> SendFailure {
    let unreached = match progress {
        Progress::NotCalled => true,
        Progress::Sending => matches!(
            error,
            HttpError::Request(
                HttpRequestError::NameResolutionError
                    | HttpRequestError::ConnectionError
                    | HttpRequestError::SecureConnectionError
            )
        ),
        Progress::Sent => false,
    };
    match error {
        HttpError::Canceled => SendFailure::Canceled { maybe_sent: !unreached },
        _ if unreached => SendFailure::NotSent,
        _ => SendFailure::MaybeSent,
    }
}

// The fixture also serves the integration tests, which use more of it.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../tests/common/http_loopback_fixture.rs"]
mod loopback;

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    use pr_core::abstractions::FileStat;
    use pr_core::analysis::AnswerLanguage;
    use pr_core::analysis::consent::{AnalysisConsent, AnalysisItem, AnalysisJob, PreparedPicture};
    use pr_core::analysis::models::{AnalysisKind, AnalysisModel};
    use pr_core::analysis::secret::{Secret, SecretKind};
    use pr_core::time::DateTimeUtc;

    use super::loopback::{GUARD, Server};
    use super::*;
    use crate::http::policy::classify_winhttp_error;

    const KEY: &str = "sk-test-SENTINEL-0123";

    /// A request the way the app gets one, its body a little over 3 MB.
    fn request() -> AuthorizedRequest {
        let stat = FileStat {
            length: 100,
            last_write_utc: DateTimeUtc::MIN,
        };
        let path = r"D:\Photos\p.jpg".to_owned();
        let job = AnalysisJob {
            kind: AnalysisKind::Describe,
            model: AnalysisModel::Opus56,
            language: AnswerLanguage::English,
            secret: SecretKind::Environment,
            items: vec![AnalysisItem {
                path: path.clone(),
                stat,
            }],
            limit: u64::MAX,
        };
        // APP0, a table, the frame header of 1092 by 728 and the start of the scan, then the "pixels".
        let mut jpeg = vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x03, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08,
            0x02, 0xD8, 0x04, 0x44, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xDA, 0x00, 0x02,
        ];
        jpeg.resize(2_250_000, 0x5A);
        let picture = PreparedPicture {
            path,
            stat,
            jpeg,
            width: 1092,
            height: 728,
        };
        AnalysisConsent::ask(job, |_| true)
            .expect("a good job")
            .expect("a yes")
            .authorize(0, vec![picture], &Secret::from_text(KEY).expect("a key"))
            .expect("a request")
    }

    /// Reads the whole body of `length` bytes, hands it over and writes `response`.
    fn server(length: usize, response: Vec<u8>) -> (Server, mpsc::Receiver<Vec<u8>>) {
        let (sender, bodies) = mpsc::channel();
        let server = Server::new(move |_, stream| {
            let mut body = vec![0; length];
            if stream.read_exact(&mut body).is_ok() {
                let _ = sender.send(body);
                let _ = stream.write_all(&response);
            }
        });
        (server, bodies)
    }

    fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
            body.len()
        );
        [head.as_bytes(), body].concat()
    }

    fn port(server: &Server) -> u16 {
        let url = server.url();
        let port = url.trim_start_matches("http://127.0.0.1:").split('/').next();
        port.and_then(|port| port.parse().ok()).expect("a port")
    }

    fn send(server: &Server, request: &AuthorizedRequest) -> Result<ApiResponse, SendFailure> {
        WinHttpMessagesTransport::for_loopback(port(server)).send(request, &CancelToken::new())
    }

    #[test]
    fn the_post_arrives_with_its_headers_and_its_whole_body() {
        let request = request();
        assert!(request.body().len() > 3_000_000);
        let (server, bodies) = server(request.body().len(), response("200 OK", "request-id: req_1\r\n", b"{}"));
        let got = send(&server, &request).expect("an answer");
        assert_eq!((got.status, got.body.as_slice()), (200, b"{}".as_slice()));
        assert_eq!(pr_core::analysis::transport::request_id(&got), Some("req_1".to_owned()));
        let head = server.requests.recv_timeout(GUARD).expect("headers");
        assert!(head.starts_with("POST /v1/messages HTTP/1.1\r\n"), "{head}");
        let head = head.to_ascii_lowercase();
        for line in [
            "x-api-key: sk-test-sentinel-0123",
            "anthropic-version: 2026-10-21",
            "content-type: application/json",
            "accept: application/json",
            "user-agent: photoreviewrs",
        ] {
            assert!(head.contains(&format!("\r\n{line}\r\n")), "{line} in {head}");
        }
        assert!(!head.contains("cookie:") && !head.contains("authorization:"), "{head}");
        assert!(bodies.recv_timeout(GUARD).expect("a body") == request.body());
    }

    #[test]
    fn an_error_status_is_returned_with_its_headers_and_body() {
        let request = request();
        for (status, line) in [(400, "400 Bad Request"), (529, "529 Overloaded")] {
            let (server, _bodies) = server(request.body().len(), response(line, "retry-after: 7\r\n", b"why"));
            let got = send(&server, &request).expect("an answer");
            assert_eq!((got.status, got.body.as_slice()), (status, b"why".as_slice()));
            assert!(
                got.headers
                    .iter()
                    .any(|(name, value)| name.eq_ignore_ascii_case("retry-after") && value == "7")
            );
        }
    }

    #[test]
    fn a_redirect_is_returned_and_not_followed() {
        let request = request();
        let other = Server::bytes(response("200 OK", "", b""));
        let location = format!("Location: http://127.0.0.1:{}/v1/messages\r\n", port(&other));
        let (server, _bodies) = server(request.body().len(), response("307 Temporary Redirect", &location, b""));
        assert_eq!(send(&server, &request).expect("an answer").status, 307);
        assert!(other.requests.try_recv().is_err());
    }

    #[test]
    fn an_answer_is_read_up_to_the_limit_and_no_further() {
        let request = request();
        for (length, fits) in [(MAX_RESPONSE_BYTES, true), (MAX_RESPONSE_BYTES + 1, false)] {
            let answer = response("200 OK", "", &vec![b'a'; length]);
            let (server, _bodies) = server(request.body().len(), answer);
            match send(&server, &request) {
                Ok(got) => assert!(fits && got.body.len() == length, "{length}"),
                Err(failure) => assert!(!fits && failure == SendFailure::TooLarge, "{length} {failure:?}"),
            }
        }
    }

    #[test]
    fn a_server_that_closes_without_an_answer_may_have_the_request() {
        let request = request();
        let (server, _bodies) = server(request.body().len(), Vec::new());
        assert_eq!(send(&server, &request).err(), Some(SendFailure::MaybeSent));
    }

    #[test]
    fn a_refused_connection_sent_nothing() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("an address").port();
        drop(listener);
        let got = WinHttpMessagesTransport::for_loopback(port).send(&request(), &CancelToken::new());
        assert_eq!(got.err(), Some(SendFailure::NotSent));
    }

    #[test]
    fn a_cancel_ends_the_wait_for_a_silent_server() {
        let request = request();
        let length = request.body().len();
        let (arrived, arrival) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        // The server holds the connection until the test is done; a transport that ignored the cancel would see
        // it close after the guard and report another failure.
        let server = Server::new(move |_, stream| {
            let mut body = vec![0; length];
            if stream.read_exact(&mut body).is_ok() {
                let _ = arrived.send(());
                let _ = held.recv_timeout(GUARD);
            }
        });
        let cancel = CancelToken::new();
        let got = std::thread::scope(|scope| {
            let canceller = cancel.clone();
            scope.spawn(move || {
                let _ = arrival.recv_timeout(GUARD);
                canceller.cancel();
            });
            WinHttpMessagesTransport::for_loopback(port(&server)).send(&request, &cancel)
        });
        let _ = release.send(());
        assert_eq!(got.err(), Some(SendFailure::Canceled { maybe_sent: true }));
        // A token cancelled beforehand sends nothing at all.
        let got = WinHttpMessagesTransport::for_loopback(port(&server)).send(&request, &cancel);
        assert_eq!(got.err(), Some(SendFailure::Canceled { maybe_sent: false }));
    }

    #[test]
    fn a_failure_is_not_sent_only_when_nothing_can_have_arrived() {
        // Name, connection and certificate errors of WinHttp.h; then a reset, a bad response and a timeout.
        let unreached = [12007, 12029, 12175, 12045];
        let reached = [12030, 12152, 12002, 0];
        for (codes, during_send) in [(unreached, SendFailure::NotSent), (reached, SendFailure::MaybeSent)] {
            for code in codes {
                let error = match code {
                    12002 => HttpError::Timeout,
                    _ => HttpError::Request(classify_winhttp_error(code)),
                };
                assert_eq!(failure(&error, Progress::NotCalled), SendFailure::NotSent, "{code}");
                assert_eq!(failure(&error, Progress::Sending), during_send, "{code}");
                assert_eq!(failure(&error, Progress::Sent), SendFailure::MaybeSent, "{code}");
            }
        }
        for (progress, maybe_sent) in [
            (Progress::NotCalled, false),
            (Progress::Sending, true),
            (Progress::Sent, true),
        ] {
            let got = failure(&HttpError::Canceled, progress);
            assert_eq!(got, SendFailure::Canceled { maybe_sent }, "{progress:?}");
        }
    }

    #[test]
    fn a_header_that_could_end_its_line_is_refused() {
        assert_eq!(
            header_block(&[("x-api-key", "k"), ("content-type", "application/json")]),
            Some("x-api-key: k\r\ncontent-type: application/json\r\n".to_owned())
        );
        for bad in ["a\rb", "a\nb", "a\0b", "a\u{e9}"] {
            assert_eq!(header_block(&[("x-api-key", bad)]), None, "{bad:?}");
            assert_eq!(header_block(&[(bad, "k")]), None, "{bad:?}");
        }
    }
}
