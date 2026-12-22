use regex::Regex;
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

static SECRET_QUERY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)([?&](?:pass(?:word)?|token|user(?:name)?|api_?key|auth)=)([^&\s#]+)")
        .expect("valid secret query regex")
});

static BASIC_AUTH_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(https?://)([^:@/\s]+):([^@/\s]+)@")
        .expect("valid basic auth url regex")
});

static XTREAM_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(/(?:live|movie|series)/)([^/\s]+)/([^/\s]+)/")
        .expect("valid xtream path regex")
});

/// Scrub sensitive query parameters (`pass`, `password`, `token`, `user`, `username`, `api_key`, `auth`),
/// HTTP Basic Auth credentials (`user:pass@host`), and Xtream path credentials (`/live/u/p/`) from any log line.
pub fn scrub_secrets(input: &str) -> String {
    let step1 = SECRET_QUERY_RE.replace_all(input, "${1}[REDACTED]");
    let step2 = BASIC_AUTH_URL_RE.replace_all(&step1, "${1}[REDACTED]:[REDACTED]@");
    let step3 = XTREAM_PATH_RE.replace_all(&step2, "${1}[REDACTED]/[REDACTED]/");
    step3.into_owned()
}

/// Thread-safe ring buffer of scrubbed log lines for the Diagnostics viewer,
/// with optional scrubbed file logging when verbose mode is enabled.
#[derive(Clone, Default)]
pub struct LogBuffer {
    inner: Arc<Mutex<VecDeque<String>>>,
    max_lines: usize,
    verbose: Arc<AtomicBool>,
    log_file: Arc<Mutex<Option<PathBuf>>>,
}

impl LogBuffer {
    pub fn new(max_lines: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(max_lines))),
            max_lines,
            verbose: Arc::new(AtomicBool::new(false)),
            log_file: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_verbose(&self, enabled: bool) {
        self.verbose.store(enabled, Ordering::Release);
    }

    pub fn is_verbose(&self) -> bool {
        self.verbose.load(Ordering::Acquire)
    }

    pub fn set_log_file(&self, path: Option<PathBuf>) {
        if let Ok(mut guard) = self.log_file.lock() {
            *guard = path;
        }
    }

    pub fn log_file_path(&self) -> Option<PathBuf> {
        self.log_file.lock().ok().and_then(|g| g.clone())
    }

    pub fn push(&self, line: &str) {
        let scrubbed = scrub_secrets(line);
        if let Ok(mut guard) = self.inner.lock() {
            if guard.len() >= self.max_lines {
                guard.pop_front();
            }
            guard.push_back(scrubbed.clone());
        }
        if self.is_verbose() {
            if let Some(path) = self.log_file_path() {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
                    let _ = writeln!(f, "{}", scrubbed);
                }
            }
        }
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_query_params_and_basic_auth() {
        let url = "https://alice:s3cr3t@iptv.example.com/player_api.php?username=alice&password=my_pass&token=abc123&action=get_live_streams&user=bob&pass=xyz";
        let scrubbed = scrub_secrets(url);
        assert!(!scrubbed.contains("s3cr3t"));
        assert!(!scrubbed.contains("my_pass"));
        assert!(!scrubbed.contains("abc123"));
        assert!(!scrubbed.contains("bob"));
        assert!(!scrubbed.contains("xyz"));
        assert!(scrubbed.contains("action=get_live_streams"));
        assert!(scrubbed.contains("[REDACTED]"));
    }
}
