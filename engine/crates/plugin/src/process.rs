//! One plugin process and the line protocol over its pipes.
//!
//! Each message is one JSON object on one line, UTF-8, newline-terminated. The host
//! writes requests (`id`, `method`, `params`) and notifications (`method`, `params`); the
//! plugin answers a request with `id` and either `result` or `error: {message}`. Stdout
//! carries nothing else; stderr goes to a log file.
//!
//! A reader thread and a writer thread keep the caller from ever blocking on a pipe: a
//! call waits on a channel with a deadline, and a process that misses it is killed.

use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::manifest::Manifest;

/// Longest line read from a plugin, in bytes; a longer one fails the call.
pub const REPLY_MAX: usize = 64 * 1024;
/// Longest line written to a plugin, in bytes; the host shortens its texts to fit.
pub const REQUEST_MAX: usize = 48 * 1024;
/// How long a starting plugin has to answer `initialize`.
pub const START_TIMEOUT: Duration = Duration::from_millis(3000);

/// Keep both pipe queues bounded even if a child stalls or writes unsolicited replies.
const PIPE_QUEUE: usize = 16;

/// Environment variables a plugin inherits. Everything else, API keys included, is
/// withheld; keys live in the system keychain, which a plugin is never handed.
const ENV_KEEP: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SystemRoot",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "TMPDIR",
    "LANG",
    "LC_ALL",
];

/// Why a call to a plugin did not give an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// The process could not be started.
    Spawn(String),
    /// No answer by the deadline.
    Timeout,
    /// The process ended, or its pipe closed.
    Exited,
    /// The reply was not the protocol's.
    BadReply(String),
    /// A request exceeded the host-side limit before any bytes were written.
    RequestTooLong,
    /// A reply was longer than the limit.
    TooLong,
    /// The plugin answered with an error of its own. The process is fine.
    Plugin(String),
    /// Failed too often in a row; not called again until it is turned off and on.
    Stopped,
    /// Not enabled, or not there.
    Off,
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Spawn(e) => write!(f, "could not start: {e}"),
            Fail::Timeout => f.write_str("timed out"),
            Fail::Exited => f.write_str("the process ended"),
            Fail::BadReply(e) => write!(f, "bad reply: {e}"),
            Fail::RequestTooLong => f.write_str("request over the size limit"),
            Fail::TooLong => f.write_str("a line was over the size limit"),
            Fail::Plugin(e) => write!(f, "plugin error: {e}"),
            Fail::Stopped => f.write_str("stopped after repeated failures"),
            Fail::Off => f.write_str("not enabled"),
        }
    }
}

enum Line {
    Text(String),
    TooLong,
    BadEncoding,
    Eof,
}

/// A running plugin.
pub struct Proc {
    manifest: Arc<Manifest>,
    child: Child,
    out: crate::queue::Sender<Vec<u8>>,
    lines: Receiver<Line>,
    next: u64,
}

impl Proc {
    pub(crate) fn manifest(&self) -> &Arc<Manifest> {
        &self.manifest
    }

    /// Start the plugin and complete the handshake.
    pub fn start(
        manifest: &Manifest,
        dir: &Path,
        log: Option<&Path>,
        app_version: &str,
    ) -> Result<Self, Fail> {
        Self::start_until(
            &Arc::new(manifest.clone()),
            dir,
            log,
            app_version,
            Instant::now() + START_TIMEOUT,
        )
    }

    pub(crate) fn start_until(
        manifest: &Arc<Manifest>,
        dir: &Path,
        log: Option<&Path>,
        app_version: &str,
        deadline: Instant,
    ) -> Result<Self, Fail> {
        let deadline = deadline.min(Instant::now() + START_TIMEOUT);
        let program = manifest.program(dir).map_err(Fail::Spawn)?;
        let mut cmd = Command::new(program);
        cmd.args(&manifest.command[1..])
            .current_dir(dir)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        for key in ENV_KEEP {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        cmd.env("SERMO_PLUGIN_DIR", dir)
            .env("SERMO_PLUGIN_NAME", &manifest.name)
            .env("DRAMATIS_PLUGIN_DIR", dir)
            .env("DRAMATIS_PLUGIN_NAME", &manifest.name);
        // The log is truncated at each start, so it never grows without bound across runs.
        let stderr = log
            .and_then(|p| {
                std::fs::create_dir_all(p.parent()?).ok()?;
                File::create(p).ok()
            })
            .map_or_else(Stdio::null, Stdio::from);
        cmd.stderr(stderr);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // No console window.
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = {
            // On macOS a concurrent fork can inherit another launch's error pipe
            // before close-on-exec is set, blocking spawn until that child exits.
            // Serialize plugin spawns only, never the handshake or subsequent I/O.
            #[cfg(target_os = "macos")]
            static LAUNCH: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
            #[cfg(target_os = "macos")]
            let _launch = LAUNCH.try_lock_until(deadline).ok_or(Fail::Timeout)?;
            cmd.spawn().map_err(|e| Fail::Spawn(e.to_string()))?
        };
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Fail::Spawn("no pipes".into()));
        };
        let (out, out_rx) = crate::queue::bounded::<Vec<u8>>(PIPE_QUEUE);
        let (line_tx, lines) = mpsc::sync_channel(PIPE_QUEUE);
        // From here on any failure (including thread creation) reaps the child.
        let mut proc = Self {
            manifest: manifest.clone(),
            child,
            out,
            lines,
            next: 0,
        };
        let failed = |e: std::io::Error| Fail::Spawn(e.to_string());
        thread::Builder::new()
            .spawn(move || {
                for bytes in out_rx {
                    if stdin.write_all(&bytes).and_then(|_| stdin.flush()).is_err() {
                        break;
                    }
                }
            })
            .map_err(failed)?;
        thread::Builder::new()
            .spawn(move || read_lines(BufReader::new(stdout), line_tx))
            .map_err(failed)?;
        proc.call_until(
            "initialize",
            json!({
                "protocol": crate::manifest::PROTOCOL,
                "app": "sermo",
                "version": app_version,
                "plugin": manifest.name,
                "client": if manifest.capabilities.terminal {"terminal"}else{"desktop"},
                "capabilities": manifest.capabilities.supported(),
                "granted":manifest.requested(),
            }),
            deadline,
        )?;
        Ok(proc)
    }

    /// Send a request and wait for its answer.
    pub fn call(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, Fail> {
        self.call_until(method, params, Instant::now() + timeout)
    }

    pub(crate) fn call_until(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Value, Fail> {
        let id = self.begin_call(method, params, deadline)?;
        self.wait_reply(id, deadline)
    }

    /// Separate nonblocking enqueue from waiting for IPC so authorization
    /// can be revoked immediately after the handoff.
    pub(crate) fn begin_call(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<u64, Fail> {
        if Instant::now() >= deadline {
            return Err(Fail::Timeout);
        }
        self.next += 1;
        let id = self.next;
        let line = json!({"id": id, "method": method, "params": params});
        self.send(&line, false)?;
        Ok(id)
    }

    pub(crate) fn wait_reply(&mut self, id: u64, deadline: Instant) -> Result<Value, Fail> {
        self.exchange(id, deadline, |_, _, _| {
            Err(Fail::BadReply("unexpected callback".into()))
        })
    }

    /// No additional threads or independent deadlines for nested calls. Only a
    /// child handling this request may ask the host for data.
    pub(crate) fn exchange(
        &mut self,
        id: u64,
        deadline: Instant,
        mut call: impl FnMut(&mut Self, &str, &Value) -> Result<(), Fail>,
    ) -> Result<Value, Fail> {
        let mut remaining = 8;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Fail::Timeout);
            }
            let text = match self.lines.recv_timeout(left) {
                Ok(Line::Text(t)) => t,
                Ok(Line::TooLong) => return Err(Fail::TooLong),
                Ok(Line::BadEncoding) => return Err(Fail::BadReply("invalid UTF-8".into())),
                Ok(Line::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Fail::Exited);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(Fail::Timeout),
            };
            if text.trim().is_empty() {
                continue;
            }
            if let Ok(frame) = serde_json::from_str::<Value>(&text)
                && let Some(method) = frame.get("call").and_then(Value::as_str)
            {
                if remaining == 0
                    || frame["id"].as_u64() != Some(id)
                    || frame.get("result").is_some()
                    || frame.get("error").is_some()
                    || !frame["args"].is_object()
                {
                    return Err(Fail::BadReply("invalid or excessive callback".into()));
                }
                remaining -= 1;
                call(self, method, &frame["args"])?;
                continue;
            }
            return parse_reply(&text, id);
        }
    }

    /// Send a notification: no answer is read.
    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), Fail> {
        self.send(
            &json!({"method": method, "params": params}),
            method == "message_delta",
        )
    }

    pub(crate) fn send(&mut self, value: &Value, delta: bool) -> Result<(), Fail> {
        let mut bytes = value.to_string().into_bytes();
        if bytes.len() > REQUEST_MAX {
            return Err(Fail::RequestTooLong);
        }
        bytes.push(b'\n');
        self.out.send(bytes, delta).map_err(|e| match e {
            TrySendError::Full(_) => Fail::Timeout,
            TrySendError::Disconnected(_) => Fail::Exited,
        })
    }
}

/// Validate the response envelope before a request counts as successful.
fn parse_reply(text: &str, id: u64) -> Result<Value, Fail> {
    let mut reply: serde_json::Map<String, Value> =
        serde_json::from_str(text).map_err(|e| Fail::BadReply(e.to_string()))?;
    if reply.get("id").and_then(Value::as_u64) != Some(id) {
        return Err(Fail::BadReply("the id does not match the request".into()));
    }
    match (reply.remove("result"), reply.remove("error")) {
        (Some(result @ Value::Object(_)), None) => Ok(result),
        (None, Some(error)) => match error.get("message").and_then(Value::as_str) {
            Some(message) => Err(Fail::Plugin(plugin_api::clip(message, 300))),
            None => Err(Fail::BadReply("missing error message".into())),
        },
        _ => Err(Fail::BadReply("expected a result or error object".into())),
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Read newline-terminated lines of at most [`REPLY_MAX`] bytes.
fn read_lines(mut input: impl BufRead, tx: SyncSender<Line>) {
    loop {
        let mut buf = Vec::new();
        let n = (&mut input)
            .take(REPLY_MAX as u64 + 1)
            .read_until(b'\n', &mut buf)
            .unwrap_or_default();
        if n == 0 {
            let _ = tx.send(Line::Eof);
            return;
        }
        let complete = buf.last() == Some(&b'\n');
        if !complete && buf.len() > REPLY_MAX {
            let _ = tx.send(Line::TooLong);
            return;
        }
        let Ok(text) = String::from_utf8(buf) else {
            let _ = tx.send(Line::BadEncoding);
            return;
        };
        if tx.send(Line::Text(text)).is_err() {
            return;
        }
        if !complete {
            let _ = tx.send(Line::Eof);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: &[u8]) -> Vec<String> {
        let (tx, rx) = mpsc::sync_channel(PIPE_QUEUE);
        read_lines(input, tx);
        rx.iter()
            .map(|l| match l {
                Line::Text(t) => t,
                Line::TooLong => "<long>".into(),
                Line::BadEncoding => "<bad UTF-8>".into(),
                Line::Eof => "<eof>".into(),
            })
            .collect()
    }

    #[test]
    fn replies_need_the_request_id_and_one_outcome() {
        for invalid in [
            json!({"id": 1}),
            json!({"id": 1, "error": {}}),
            json!({"id": 1, "result": [], "error": {"message": "no"}}),
            json!({"id": 1, "result": null}),
            json!({"id": 2, "result": {}}),
        ] {
            assert!(matches!(
                parse_reply(&invalid.to_string(), 1),
                Err(Fail::BadReply(_))
            ));
        }
        assert_eq!(
            parse_reply(r#"{"id":1,"result":{"output":"ok"}}"#, 1),
            Ok(json!({"output": "ok"}))
        );
        assert_eq!(
            parse_reply(r#"{"id":1,"error":{"message":"no"}}"#, 1),
            Err(Fail::Plugin("no".into()))
        );
    }

    #[test]
    fn splits_lines_and_marks_the_end() {
        assert_eq!(lines(b"a\nb\n"), vec!["a\n", "b\n", "<eof>"]);
        assert_eq!(lines(b"a\nb"), vec!["a\n", "b", "<eof>"]);
        assert_eq!(lines(b""), vec!["<eof>"]);
        assert_eq!(lines(b"\xff\n"), vec!["<bad UTF-8>"]);
    }

    #[test]
    fn stops_at_an_over_long_line() {
        let mut big = vec![b'x'; REPLY_MAX + 10];
        big.push(b'\n');
        assert_eq!(lines(&big), vec!["<long>"]);
        let mut exact = vec![b'x'; REPLY_MAX - 1];
        exact.push(b'\n');
        assert_eq!(lines(&exact).len(), 2);
    }
}
