use std::ffi::OsString;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ai_usagebar::cache::{Cache, acquire_lock, atomic_write, home_dir};
use ai_usagebar::error::Result;
use serde::Serialize;
use serde_json::{Number, Value};

const MAX_INPUT_BYTES: usize = 1024 * 1024;
const CACHE_DIR: &str = "Library/Caches/org.thenets.ai-usagebar-macos";
const CACHE_FILE: &str = "claude-statusline.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Standalone,
    Passthrough,
}

impl Mode {
    pub(super) fn from_args(mut args: impl Iterator<Item = OsString>) -> Option<Self> {
        let flag = args.next()?;
        if args.next().is_some() {
            return None;
        }
        match flag.to_str()? {
            "--claude-statusline" => Some(Self::Standalone),
            "--claude-statusline-passthrough" => Some(Self::Passthrough),
            _ => None,
        }
    }
}

pub(super) fn run(mode: Mode) {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return;
    }
    capture(
        mode,
        stdin.lock(),
        io::stdout().lock(),
        || Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs()),
        || Some(home_dir().ok()?.join(CACHE_DIR)),
    );
}

fn capture(
    mode: Mode,
    mut input: impl Read,
    mut output: impl Write,
    now: impl FnOnce() -> Option<u64>,
    cache_dir: impl FnOnce() -> Option<PathBuf>,
) {
    let mut data = Vec::new();
    let result = match mode {
        Mode::Standalone => input
            .take(MAX_INPUT_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map(|_| ()),
        Mode::Passthrough => forward(&mut input, &mut output, &mut data),
    };
    if result.is_err() || data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Some(sample) = now().and_then(|now| Sample::parse(&data, now)) else {
        return;
    };

    if mode == Mode::Standalone {
        let _ = sample.print(&mut output).and_then(|()| output.flush());
    }
    if let Some(dir) = cache_dir() {
        let _ = sample.persist(&dir);
    }
}

/// Pass through each chunk as it arrives. Retain at most one byte beyond
/// the capture limit so an oversized stream can never become a sample.
fn forward(input: &mut impl Read, output: &mut impl Write, data: &mut Vec<u8>) -> io::Result<()> {
    let mut buffer = [0; 8192];
    let mut downstream_open = true;
    loop {
        let count = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if downstream_open {
            downstream_open = output.write_all(&buffer[..count]).is_ok();
        }
        let remaining = MAX_INPUT_BYTES + 1 - data.len();
        data.extend_from_slice(&buffer[..count.min(remaining)]);
        if !downstream_open && data.len() > MAX_INPUT_BYTES {
            break;
        }
    }
    let _ = output.flush();
    Ok(())
}

#[derive(Serialize)]
struct Sample {
    observed_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    seven_day: Option<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    five_hour: Option<Window>,
}

impl Sample {
    fn parse(data: &[u8], observed_at: u64) -> Option<Self> {
        let payload: Value = serde_json::from_slice(data).ok()?;
        let limits = payload.get("rate_limits")?;
        let seven_day = Window::parse(limits.get("seven_day"), observed_at);
        let five_hour = Window::parse(limits.get("five_hour"), observed_at);
        if seven_day.is_none() && five_hour.is_none() {
            return None;
        }
        Some(Self {
            observed_at,
            seven_day,
            five_hour,
        })
    }

    fn print(&self, output: &mut impl Write) -> io::Result<()> {
        match (&self.seven_day, &self.five_hour) {
            (Some(week), Some(short)) => writeln!(
                output,
                "Claude 7d {}% · 5h {}%",
                week.used_percentage, short.used_percentage
            ),
            (Some(week), None) => writeln!(output, "Claude 7d {}%", week.used_percentage),
            (None, Some(short)) => writeln!(output, "Claude 5h {}%", short.used_percentage),
            (None, None) => Ok(()),
        }
    }

    fn persist(&self, dir: &Path) -> Result<()> {
        Cache::at(dir.to_owned()).ensure_dir()?;
        #[cfg(unix)]
        {
            use ai_usagebar::error::AppError;
            use std::os::unix::fs::PermissionsExt;

            let meta = std::fs::symlink_metadata(dir).map_err(|err| AppError::io_at(dir, err))?;
            if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
                return Err(AppError::Other(
                    "Claude status line cache directory is not private".into(),
                ));
            }
        }
        let _guard = acquire_lock(
            &dir.join(".claude-statusline.lock"),
            Duration::from_millis(100),
        )?;
        atomic_write(&dir.join(CACHE_FILE), &serde_json::to_vec(self)?)
    }
}

#[derive(Serialize)]
struct Window {
    used_percentage: Number,
    resets_at: u64,
}

impl Window {
    fn parse(value: Option<&Value>, observed_at: u64) -> Option<Self> {
        let value = value?;
        let used_percentage = value.get("used_percentage")?.as_number()?;
        let resets_at = value.get("resets_at")?.as_u64()?;
        if !(0.0..=100.0).contains(&used_percentage.as_f64()?) || resets_at <= observed_at {
            return None;
        }
        Some(Self {
            used_percentage: used_percentage.clone(),
            resets_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const BOTH_WINDOWS: &[u8] = br#"{
        "workspace": {"current_dir": "synthetic private data"},
        "rate_limits": {
            "seven_day": {"used_percentage": 41.25, "resets_at": 900, "extra": true},
            "five_hour": {"used_percentage": 12, "resets_at": 300},
            "spend_limit": {"used_percentage": 1, "resets_at": 500}
        }
    }"#;

    fn run_capture(mode: Mode, input: &[u8], output: impl Write, dir: &Path) {
        capture(mode, input, output, || Some(100), || Some(dir.to_owned()));
    }

    #[test]
    fn dispatches_only_exact_single_arguments() {
        let mode = |args: &[&str]| Mode::from_args(args.iter().map(OsString::from));
        assert_eq!(mode(&["--claude-statusline"]), Some(Mode::Standalone));
        assert_eq!(
            mode(&["--claude-statusline-passthrough"]),
            Some(Mode::Passthrough)
        );
        assert_eq!(mode(&[]), None);
        assert_eq!(mode(&["--claude-statusline", "--help"]), None);
        assert_eq!(mode(&["--", "--claude-statusline-passthrough"]), None);
        assert_eq!(mode(&["--claude-statusline=true"]), None);
    }

    #[test]
    fn standalone_prints_percentages_and_persists_only_sanitized_fields() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("cache");
        let mut stdout = Vec::new();
        run_capture(Mode::Standalone, BOTH_WINDOWS, &mut stdout, &dir);
        assert_eq!(stdout, "Claude 7d 41.25% · 5h 12%\n".as_bytes());
        let path = dir.join(CACHE_FILE);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"observed_at":100,"seven_day":{"used_percentage":41.25,"resets_at":900},"five_hour":{"used_percentage":12,"resets_at":300}}"#
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            assert_eq!(
                fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn accepts_each_window_independently_and_rejects_invalid_values() {
        let temp = tempfile::tempdir().unwrap();
        let dir = &temp.path().join("cache");
        for (key, other, label, percentage) in [
            ("seven_day", "five_hour", "7d", 0),
            ("five_hour", "seven_day", "5h", 100),
        ] {
            for invalid in [
                r#"{"used_percentage":"30","resets_at":200}"#,
                r#"{"used_percentage":-1,"resets_at":200}"#,
                r#"{"used_percentage":100.01,"resets_at":200}"#,
                r#"{"used_percentage":true,"resets_at":200}"#,
                r#"{"used_percentage":30,"resets_at":"200"}"#,
                r#"{"used_percentage":30,"resets_at":200.0}"#,
                r#"{"used_percentage":30,"resets_at":100}"#,
                r#"{"used_percentage":30}"#,
                "null",
                "[]",
            ] {
                let input = format!(
                    r#"{{"rate_limits":{{"{key}":{{"used_percentage":{percentage},"resets_at":200}},"{other}":{invalid}}}}}"#
                );
                let mut stdout = Vec::new();
                run_capture(Mode::Standalone, input.as_bytes(), &mut stdout, dir);
                assert_eq!(stdout, format!("Claude {label} {percentage}%\n").as_bytes());
                let cache: Value =
                    serde_json::from_slice(&fs::read(dir.join(CACHE_FILE)).unwrap()).unwrap();
                assert_eq!(cache[key]["used_percentage"], percentage);
                assert!(cache.get(other).is_none());
            }
        }
    }

    #[test]
    fn unusable_input_leaves_previous_sample_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let dir = &temp.path().join("cache");
        run_capture(Mode::Standalone, BOTH_WINDOWS, io::sink(), dir);
        let path = dir.join(CACHE_FILE);
        let previous = fs::read(&path).unwrap();
        for input in [
            &b""[..],
            &b"invalid \xff input"[..],
            &b"{\"rate_limits\":{}}"[..],
            &b"{\"rate_limits\":{\"five_hour\":{\"used_percentage\":20,\"resets_at\":99}}}"[..],
            &b"{\"rate_limits\":{\"five_hour\":{\"used_percentage\":20,\"resets_at\":200}}} {}"[..],
        ] {
            let mut stdout = Vec::new();
            run_capture(Mode::Standalone, input, &mut stdout, dir);
            assert!(stdout.is_empty());
            assert_eq!(fs::read(&path).unwrap(), previous);
        }
    }

    #[test]
    fn passthrough_forwards_invalid_bytes_and_oversized_streams_byte_exactly() {
        let temp = tempfile::tempdir().unwrap();
        let dir = &temp.path().join("cache");
        let mut oversized = BOTH_WINDOWS.to_vec();
        oversized.resize(MAX_INPUT_BYTES + 123, b' ');
        for input in [&b"not JSON\xff\0\n  "[..], &oversized[..]] {
            let mut stdout = Vec::new();
            run_capture(Mode::Passthrough, input, &mut stdout, dir);
            assert_eq!(stdout, input);
            assert!(!dir.join(CACHE_FILE).exists());
        }

        let mut stdout = Vec::new();
        run_capture(Mode::Standalone, &oversized, &mut stdout, dir);
        assert!(stdout.is_empty());
        assert!(!dir.join(CACHE_FILE).exists());
    }

    #[test]
    fn passthrough_forwards_when_cache_write_fails() {
        let temp = tempfile::tempdir().unwrap();
        let dir = &temp.path().join("cache");
        Cache::at(dir.clone()).ensure_dir().unwrap();
        fs::create_dir(dir.join(CACHE_FILE)).unwrap();
        let mut stdout = Vec::new();
        run_capture(Mode::Passthrough, BOTH_WINDOWS, &mut stdout, dir);
        assert_eq!(stdout, BOTH_WINDOWS);
        assert!(dir.join(CACHE_FILE).is_dir());
    }

    #[test]
    fn passthrough_captures_when_downstream_closes_early() {
        struct Closed;

        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let dir = &temp.path().join("cache");
        let mut input = vec![b' '; 16384];
        input.extend_from_slice(BOTH_WINDOWS);
        run_capture(Mode::Passthrough, &input, Closed, dir);
        assert!(dir.join(CACHE_FILE).is_file());
    }
}
