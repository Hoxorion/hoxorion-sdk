// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! Bug reports to Sentry, behind the `sentry` feature.
//!
//! ```ignore
//! fn on_load(&mut self) {
//!     report::start(Report::new("https://key@o0.ingest.sentry.io/0"));
//! }
//! ```
//!
//! Once started, what goes wrong in the plugin reaches its author's Sentry project:
//!
//! - a **panic**, with its stack trace — and the plugin keeps running, as always;
//! - every **error line** the plugin logs (a native's `Err`, a missing argument), with the
//!   script's file and line when a native was running;
//! - the **warn and info lines** before it, as breadcrumbs, to show what led there.
//!
//! Each report carries the plugin's name and version, the SDK's version and the ABI, as
//! tags. Nothing that names the machine or a person is sent: no host name, no IP, no player
//! name the plugin did not write into a log line itself.
//!
//! The operator has the last word: `HOXORION_PLUGIN_REPORTS=off` turns reporting off for
//! every plugin, whatever its code says, and `HOXORION_SENTRY_DSN` points it at the
//! operator's own project instead of the author's.
//!
//! The reports go out on a thread of their own over HTTPS (the official transport, rustls
//! on aws-lc-rs), never on the script thread.

use crate::log_file::Record;
use crate::safe::log::{self, Level};
use sentry::ClientOptions;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The variable that turns every plugin's reporting off: `off`, `0` or `false`.
pub const ENV_OFF: &str = "HOXORION_PLUGIN_REPORTS";
/// The variable whose DSN replaces the one in the plugin's code.
pub const ENV_DSN: &str = "HOXORION_SENTRY_DSN";

/// Where reports go and how they are labelled.
#[derive(Debug, Clone)]
pub struct Report {
    dsn: String,
    environment: Option<String>,
    sample_rate: f32,
}

impl Report {
    /// Reports to the Sentry project of `dsn`.
    pub fn new(dsn: impl Into<String>) -> Self {
        Self {
            dsn: dsn.into(),
            environment: None,
            sample_rate: 1.0,
        }
    }

    /// Labels reports with an environment (`production`, `staging`, …).
    #[must_use]
    pub fn environment(mut self, name: impl Into<String>) -> Self {
        self.environment = Some(name.into());
        self
    }

    /// Sends only this share of the errors (0.0–1.0), for a plugin on many servers.
    #[must_use]
    pub fn sample_rate(mut self, rate: f32) -> Self {
        self.sample_rate = rate.clamp(0.0, 1.0);
        self
    }
}

/// Why [`start`] did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStarted {
    /// The operator turned reports off (`HOXORION_PLUGIN_REPORTS`).
    TurnedOff,
    /// The DSN is not one.
    BadDsn(String),
    /// Already started.
    Running,
}

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TurnedOff => write!(f, "the operator turned plugin reports off ({ENV_OFF})"),
            Self::BadDsn(e) => write!(f, "the Sentry DSN is not valid: {e}"),
            Self::Running => f.write_str("reports were already started"),
        }
    }
}

static GUARD: Mutex<Option<sentry::ClientInitGuard>> = Mutex::new(None);

thread_local! {
    /// A panic was just reported with its trace: the error line the SDK logs for it after
    /// catching it is the same event, not a second one.
    static JUST_PANICKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the operator turned reports off.
fn turned_off() -> bool {
    std::env::var(ENV_OFF).is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    })
}

/// Starts reporting. Said in the log either way.
///
/// # Errors
/// Reports are off, the DSN is bad, or they already run.
pub fn start(config: Report) -> Result<(), NotStarted> {
    let result = start_inner(config);
    match &result {
        Ok(()) => log::info("bug reports go to Sentry"),
        Err(NotStarted::TurnedOff) => log::info(&NotStarted::TurnedOff.to_string()),
        Err(e) => log::warn(&format!("bug reports not started: {e}")),
    }
    result
}

fn start_inner(config: Report) -> Result<(), NotStarted> {
    if turned_off() {
        return Err(NotStarted::TurnedOff);
    }
    let mut guard = GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_some() {
        return Err(NotStarted::Running);
    }
    let dsn_text = std::env::var(ENV_DSN)
        .ok()
        .filter(|d| !d.trim().is_empty())
        .unwrap_or(config.dsn);
    let dsn: sentry::types::Dsn = dsn_text
        .trim()
        .parse()
        .map_err(|e: sentry::types::ParseDsnError| NotStarted::BadDsn(e.to_string()))?;
    let (name, version) = crate::safe::identity();
    let mut options = ClientOptions::new().sample_rate(config.sample_rate);
    options.dsn = Some(dsn);
    options.release = Some(format!("{name}@{version}").into());
    options.environment = config.environment.map(Into::into);
    options.send_default_pii = false;
    options.attach_stacktrace = true;
    // Nothing that names the machine, whatever filled it.
    options.server_name = None;
    options.before_send = Some(Arc::new(|mut event| {
        event.server_name = None;
        event.user = None;
        Some(event)
    }));
    let client = sentry::init(options);
    sentry::configure_scope(|scope| {
        scope.set_tag("plugin", name);
        scope.set_tag("plugin.version", version);
        scope.set_tag("hoxorion.sdk", crate::VERSION);
        scope.set_tag("hoxorion.abi", crate::ABI_VERSION);
        scope.set_user(None);
    });
    // Before sentry's panic hook: mark the thread, so the error logged after the catch is
    // not sent twice.
    let sentry_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        JUST_PANICKED.with(|p| p.set(true));
        // Where the script called the native that panicked: the stack trace shows the
        // plugin's frames, this the script's line to look at.
        let at = crate::safe::script_location();
        if at.is_empty() {
            sentry_hook(info);
        } else {
            sentry::with_scope(
                |scope| {
                    scope.set_tag("script.at", at.first().cloned().unwrap_or_default());
                    scope.set_extra("script.trace", at.join("\n").into());
                },
                || sentry_hook(info),
            );
        }
    }));
    *guard = Some(client);
    drop(guard);
    log::add_sink(ToSentry);
    Ok(())
}

/// Whether reports are running.
pub fn running() -> bool {
    GUARD.lock().is_ok_and(|g| g.is_some())
}

/// Sends `text` as a report of its own, at `level`.
pub fn capture(level: Level, text: &str) {
    if running() {
        sentry::capture_message(text, sentry_level(level));
    }
}

/// Waits up to `timeout` for the reports still queued to go out; called at unload.
pub fn flush(timeout: Duration) {
    if let Some(client) = sentry::Hub::current().client() {
        client.flush(Some(timeout));
    }
}

fn sentry_level(level: Level) -> sentry::Level {
    match level {
        Level::Error => sentry::Level::Error,
        Level::Warn => sentry::Level::Warning,
        Level::Info => sentry::Level::Info,
        Level::Debug => sentry::Level::Debug,
    }
}

/// Error lines become reports; the others breadcrumbs.
struct ToSentry;

impl log::Sink for ToSentry {
    fn write(&mut self, record: &Record<'_>) -> std::io::Result<()> {
        if record.level == Level::Error {
            if !JUST_PANICKED.with(|p| p.replace(false)) {
                sentry::capture_message(record.text, sentry::Level::Error);
            }
        } else if record.level != Level::Debug {
            sentry::add_breadcrumb(sentry::Breadcrumb {
                message: Some(record.text.to_owned()),
                level: sentry_level(record.level),
                category: Some("log".into()),
                ..Default::default()
            });
        }
        Ok(())
    }

    fn name(&self) -> String {
        "the Sentry reporter".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_dsn_is_said_and_nothing_starts() {
        assert!(matches!(
            start_inner(Report::new("not a dsn")),
            Err(NotStarted::BadDsn(_)) | Err(NotStarted::TurnedOff)
        ));
        assert!(!running());
    }

    #[test]
    fn errors_and_panics_reach_the_server_once() {
        // A local server stands in for Sentry: every envelope it receives is counted.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&bodies);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                use std::io::{Read, Write};
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
            }
        });
        // http, not https, for the stand-in: the DSN's scheme decides.
        let dsn = format!("http://key@127.0.0.1:{port}/42");
        if turned_off() {
            return;
        }
        start_inner(Report::new(dsn)).unwrap();
        log::warn("report-test step one");
        log::error("report-test went wrong");
        let _ = crate::safe::catch_logged("report-test", || panic!("report-test panic"));
        // A panic inside a native: its report carries where the script called it.
        let server = crate::testing::Server::start();
        unsafe { crate::safe::set_host(server.table()) };
        let script = server.script(32);
        script.set_caller("in native Boom, called at gm.pwn:42");
        {
            let _in = crate::safe::enter_native(script.amx());
            let _ = crate::safe::catch(|| panic!("report-test native panic"));
        }
        flush(Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(500));
        let all = bodies.lock().unwrap().join("\n");
        assert_eq!(all.matches("report-test went wrong").count(), 1, "{all}");
        assert_eq!(
            all.matches("report-test panic").count(),
            1,
            "the panic once, not twice: {all}"
        );
        assert!(all.contains("report-test step one"), "breadcrumb");
        assert!(all.contains("report-test native panic"), "{all}");
        assert!(
            all.contains("gm.pwn:42"),
            "the script's line rides with the panic: {all}"
        );
        assert!(all.contains("\"plugin\""), "tagged");
        assert!(!all.contains("server_name"), "no host name");
    }
}
