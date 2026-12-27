//! Rust-only, no C# counterpart: `PhotoReviewMcp.exe`, the assistant server as a console program over stdio. It has no
//! window and writes nothing but its answers (stdout) and one short line per tool call (stderr).

use std::io::{self, Write};
use std::process::ExitCode;

/// A line on stderr. A client that closed it does not end the server.
fn say(line: &str) {
    let _ = writeln!(io::stderr().lock(), "{line}");
}

#[cfg(windows)]
fn main() -> ExitCode {
    program::run()
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    say("PhotoReviewMcp runs on Windows only");
    ExitCode::from(2)
}

#[cfg(windows)]
mod program {
    use std::error::Error;
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::thread::{Builder, JoinHandle};
    use std::time::Duration;

    use pr_app::misc::app_log::{AppLog, AppLogTarget};
    use pr_core::abstractions::Log;
    use pr_core::app_paths::AppPaths;
    use pr_mcp::{Server, compose, serve};

    use super::say;

    const USAGE: &str = "usage: PhotoReviewMcp [check]";
    /// Decoders use deep stacks.
    const STACK_BYTES: usize = 8 << 20;

    /// The default target writes the app's `app.log`, whose rotation is not made for a second process, and its lines
    /// hold paths.
    struct SilentLog;

    impl Log for SilentLog {
        fn enabled(&self) -> bool {
            false
        }
        fn info(&self, _: &str) {}
        fn warn(&self, _: &str) {}
        fn error(&self, _: &str, _: Option<&(dyn Error + 'static)>) {}
    }

    impl AppLogTarget for SilentLog {
        fn set_enabled(&self, _: bool) {}
        fn flush(&self) {}
        fn shutdown(&self) {}
        fn file_path(&self) -> PathBuf {
            PathBuf::new()
        }
    }

    #[derive(Clone, Copy)]
    enum Mode {
        Serve,
        Check,
    }

    pub(super) fn run() -> ExitCode {
        AppLog::global().set_instance(Some(Arc::new(SilentLog)));
        // The default hook prints file paths and values.
        std::panic::set_hook(Box::new(|_| {}));
        let mut arguments = std::env::args_os().skip(1);
        let mode = match (arguments.next(), arguments.next()) {
            (None, _) => Mode::Serve,
            (Some(first), None) if first == "check" => Mode::Check,
            _ => {
                say(USAGE);
                return ExitCode::from(2);
            }
        };
        let server = Builder::new()
            .name("mcp-server".to_owned())
            .stack_size(STACK_BYTES)
            .spawn(move || start(mode));
        match server.map(JoinHandle::join) {
            Ok(Ok(code)) => code,
            Ok(Err(_)) => {
                say("internal error");
                ExitCode::FAILURE
            }
            Err(_) => {
                say("cannot start");
                ExitCode::FAILURE
            }
        }
    }

    fn start(mode: Mode) -> ExitCode {
        // No DLL and no file is taken from the client's working directory.
        let folder = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
            .filter(|folder| std::env::set_current_dir(folder).is_ok());
        let Some(folder) = folder else {
            say("cannot start");
            return ExitCode::FAILURE;
        };
        let services = match compose::services(AppPaths::from_environment(), folder) {
            Ok(services) => services,
            Err(message) => {
                say(&message);
                return ExitCode::FAILURE;
            }
        };
        let server = Server::new(services)
            .on_call(call_line)
            .system_vietnamese(compose::system_is_vietnamese());
        match mode {
            Mode::Check => {
                say(&format!("PhotoReviewMcp {}: ok", env!("CARGO_PKG_VERSION")));
                ExitCode::SUCCESS
            }
            Mode::Serve => serve_stdio(server),
        }
    }

    fn call_line(tool: &'static str, outcome: &'static str, took: Duration) {
        say(&format!("{tool} {outcome} {} ms", took.as_millis()));
    }

    /// Notes a failed write, which means that the client is gone.
    struct Answers<W> {
        inner: W,
        broken: bool,
    }

    impl<W: Write> Write for Answers<W> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let written = self.inner.write(bytes);
            self.broken |= written
                .as_ref()
                .is_err_and(|error| error.kind() != io::ErrorKind::Interrupted);
            written
        }

        fn flush(&mut self) -> io::Result<()> {
            let flushed = self.inner.flush();
            self.broken |= flushed.is_err();
            flushed
        }
    }

    fn serve_stdio(mut server: Server) -> ExitCode {
        let mut input = io::stdin().lock();
        let mut output = Answers {
            inner: io::stdout().lock(),
            broken: false,
        };
        match serve(&mut input, &mut output, &mut server) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) if output.broken => ExitCode::SUCCESS,
            Err(_) => {
                say("cannot read the input");
                ExitCode::FAILURE
            }
        }
    }
}
