//! Worker process that runs the local AI models.
//!
//! Commands: `serve`, `check` (the runtime beside the executable loads), `measure`, `adapters`, `score`. The runtime is loaded from the folder of the executable only.
//! The exit code of a handled failure names the step. A crash (a GPU driver can take the process down) has no such
//! code: the last line of the log names the step then.

mod measure;
mod score;
mod serve;
mod session;

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

pub(crate) const EXIT_USAGE: u8 = 2;
pub(crate) const EXIT_RUNTIME_MISSING: u8 = 10;
pub(crate) const EXIT_RUNTIME_LOAD: u8 = 11;
pub(crate) const EXIT_MODEL: u8 = 12;
pub(crate) const EXIT_RUN: u8 = 13;
pub(crate) const EXIT_OUTPUT: u8 = 14;
pub(crate) const EXIT_SCORE: u8 = 15;

const SWITCHES: [&str; 3] = ["cpu", "optimized", "lean"];
const OPTIONS: [&str; 14] = [
    "model",
    "out",
    "log",
    "manifest",
    "id",
    "input",
    "adapter",
    "threads",
    "dump",
    "compare",
    "reference",
    "a",
    "b",
    "png",
];

#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) code: u8,
    pub(crate) message: String,
}

impl Failure {
    pub(crate) fn new(code: u8, message: impl std::fmt::Display) -> Self {
        Self {
            code,
            message: message.to_string(),
        }
    }
}

/// One line is written before every step that can take the process down.
#[derive(Debug)]
pub(crate) struct Log(Option<File>);

impl Log {
    pub(crate) fn create(path: &Path) -> Result<Self, Failure> {
        File::create(path)
            .map(|file| Self(Some(file)))
            .map_err(|e| Failure::new(EXIT_OUTPUT, format!("cannot create the log: {e}")))
    }

    /// For `serve`, which writes no file: the app keeps the end of stderr.
    pub(crate) fn stderr() -> Self {
        Self(None)
    }

    pub(crate) fn step(&mut self, text: &str) {
        // Unbuffered, so the line survives a crash of the process; a failed write must not stop the work.
        let line = format!("{text}\n");
        let _ = match &mut self.0 {
            Some(file) => file.write_all(line.as_bytes()),
            None => std::io::stderr().write_all(line.as_bytes()),
        };
    }
}

/// `--name value` pairs and the switches.
#[derive(Debug)]
pub(crate) struct Args(Vec<(String, String)>);

impl Args {
    fn parse(raw: &[String]) -> Result<Self, Failure> {
        let usage = |text: String| Failure::new(EXIT_USAGE, text);
        let mut pairs = Vec::new();
        let mut rest = raw.iter();
        while let Some(word) = rest.next() {
            let name = word
                .strip_prefix("--")
                .ok_or_else(|| usage(format!("unexpected '{word}'")))?;
            let value = if SWITCHES.contains(&name) {
                String::new()
            } else if OPTIONS.contains(&name) {
                rest.next()
                    .ok_or_else(|| usage(format!("--{name} needs a value")))?
                    .clone()
            } else {
                return Err(usage(format!("unknown option --{name}")));
            };
            pairs.push((name.to_owned(), value));
        }
        Ok(Self(pairs))
    }

    pub(crate) fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.0.iter().filter(move |(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub(crate) fn get<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        self.all(name).last()
    }

    pub(crate) fn require<'a>(&'a self, name: &'a str) -> Result<&'a str, Failure> {
        self.get(name)
            .ok_or_else(|| Failure::new(EXIT_USAGE, format!("--{name} is required")))
    }
}

fn run(raw: &[String], exe_dir: &Path) -> Result<(), Failure> {
    let (command, rest) = raw.split_first().ok_or_else(|| {
        Failure::new(
            EXIT_USAGE,
            "usage: PhotoReviewAi serve|check|measure|adapters|score [options]",
        )
    })?;
    let args = Args::parse(rest)?;
    match command.as_str() {
        "serve" => serve::run(exe_dir),
        "check" => {
            session::check_runtime(exe_dir)?;
            session::load_runtime(exe_dir, &mut Log::stderr()).map(drop)
        }
        "measure" => measure::run(&args, exe_dir),
        "adapters" => measure::adapters(&args),
        "score" => score::run(&args),
        other => Err(Failure::new(EXIT_USAGE, format!("unknown command '{other}'"))),
    }
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let exe = std::env::current_exe().ok();
    let result = match exe.as_deref().and_then(Path::parent) {
        Some(dir) => run(&raw, dir),
        None => Err(Failure::new(
            EXIT_RUNTIME_MISSING,
            "runtime missing: no executable folder",
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("{}", failure.message);
            ExitCode::from(failure.code)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Args, EXIT_RUNTIME_MISSING, EXIT_USAGE, run};

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn measure_without_the_runtime_answers_runtime_missing() {
        // The folder does not exist, so nothing is loaded and nothing is written.
        let failure = run(
            &words("measure --model m.onnx --out o.json"),
            Path::new("no-such-folder"),
        )
        .unwrap_err();
        assert_eq!(failure.code, EXIT_RUNTIME_MISSING);
        assert!(failure.message.starts_with("runtime missing"), "{}", failure.message);
    }

    #[test]
    fn check_without_the_runtime_answers_runtime_missing() {
        let failure = run(&words("check"), Path::new("no-such-folder")).unwrap_err();
        assert_eq!(failure.code, EXIT_RUNTIME_MISSING);
    }

    #[test]
    fn options_are_checked() {
        let args = Args::parse(&words("--cpu --input a=1 --input b=2")).unwrap();
        assert_eq!(args.all("input").collect::<Vec<_>>(), ["a=1", "b=2"]);
        assert_eq!(args.get("cpu"), Some(""));
        assert_eq!(args.require("out").unwrap_err().code, EXIT_USAGE);
        for bad in ["--what 1", "--out", "out.json"] {
            assert_eq!(Args::parse(&words(bad)).unwrap_err().code, EXIT_USAGE, "{bad}");
        }
    }
}
