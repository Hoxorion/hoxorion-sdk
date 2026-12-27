// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! A plugin's own log file, beside the server's log, rotated by size.
//!
//! Every line a plugin writes goes to the server's log under the plugin's name. A plugin
//! with a lot to say — every query, every request — can also keep a file of its own, so the
//! server's log stays readable and its own history stays whole:
//!
//! ```ignore
//! log::to_file(LogFile::new("logs/plugins/mysql.log").rotate_at(20 << 20).keep(3));
//! ```
//!
//! Past `rotate_at` bytes the file becomes `mysql.log.1`, the `.1` before it `.2`, and so on;
//! the oldest past `keep` is deleted. With the `gzip` feature, `.compress()` keeps the rotated
//! copies as `mysql.log.1.gz`, …, compressed on a thread of their own so no log call waits.
//! The file itself is written on a thread of its own too: a log call only queues the line,
//! and `log::flush()` waits until what was logged is in the file (the SDK does at unload).
//! Lines carry the time in UTC, so files from servers in different zones line up; `.format`
//! changes how a line is written ([`plain`], the default, or [`json`], or a function of the
//! plugin's own), and `.template("{time} | {level:>5} | {text}")` from a template
//! ([`Template`]). A file that cannot be written stops being written, says so once in the
//! server's log, and the server's log keeps everything.

use crate::safe::log::Level;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// One line, as a format or a [`Sink`](crate::safe::log::Sink) gets it.
#[derive(Debug, Clone, Copy)]
pub struct Record<'a> {
    pub level: Level,
    pub text: &'a str,
    pub time: SystemTime,
}

impl Record<'_> {
    /// The time as `YYYY-MM-DD HH:MM:SS`, in UTC.
    pub fn utc(&self) -> String {
        utc(self.time)
    }
}

impl Level {
    /// `ERROR`, `WARN`, `INFO` or `DEBUG`.
    pub const fn name(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }
}

/// How a line is written: one record in, one line out (without the newline).
pub type Format = fn(&Record<'_>) -> String;

/// `[2026-12-25 03:00:00] [INFO] text` — the default.
pub fn plain(r: &Record<'_>) -> String {
    format!("[{}] [{}] {}", r.utc(), r.level.name(), r.text)
}

/// `{"time":"2026-12-25T03:00:00Z","level":"info","text":"…"}` — one JSON object per line,
/// for a tool that reads logs.
pub fn json(r: &Record<'_>) -> String {
    let mut text = String::with_capacity(r.text.len() + 2);
    for c in r.text.chars() {
        match c {
            '"' => text.push_str("\\\""),
            '\\' => text.push_str("\\\\"),
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            '\t' => text.push_str("\\t"),
            c if (c as u32) < 0x20 => text.push_str(&format!("\\u{:04x}", c as u32)),
            c => text.push(c),
        }
    }
    format!(
        "{{\"time\":\"{}Z\",\"level\":\"{}\",\"text\":\"{text}\"}}",
        r.utc().replace(' ', "T"),
        r.level.name().to_ascii_lowercase()
    )
}

/// A line written from a template: `"{time} | {level:>5} | {text}"`.
///
/// | field      | value                                         |
/// |------------|-----------------------------------------------|
/// | `{time}`   | `YYYY-MM-DD HH:MM:SS`, UTC                    |
/// | `{level}`  | `ERROR`, `WARN`, `INFO`, `DEBUG`              |
/// | `{text}`   | the line                                      |
/// | `{plugin}` | the plugin's crate name                       |
///
/// Each takes an optional width, `:<5` (left), `:>5` (right) or `:^5` (centred); padding
/// never cuts a longer value. `{{` and `}}` write a brace. A field not in the table is
/// written as it stands, so a typo shows in the file instead of vanishing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template(Vec<Part>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    Field(Field, Align, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Time,
    Level,
    Text,
    Plugin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Right,
    Center,
}

impl Template {
    /// Reads `template` once; lines are then written without reading it again.
    pub fn new(template: &str) -> Self {
        let mut parts = Vec::new();
        let mut text = String::new();
        let mut rest = template;
        while let Some(i) = rest.find(['{', '}']) {
            text.push_str(&rest[..i]);
            let tail = &rest[i..];
            if tail.starts_with("{{") || tail.starts_with("}}") {
                text.push_str(&tail[..1]);
                rest = &tail[2..];
                continue;
            }
            if tail.starts_with('{')
                && let Some(end) = tail.find('}')
                && let Some(part) = Self::field(&tail[1..end])
            {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                parts.push(part);
                rest = &tail[end + 1..];
                continue;
            }
            // Not a field: written as it stands.
            text.push_str(&tail[..1]);
            rest = &tail[1..];
        }
        text.push_str(rest);
        if !text.is_empty() {
            parts.push(Part::Text(text));
        }
        Self(parts)
    }

    fn field(spec: &str) -> Option<Part> {
        let (name, width) = spec.split_once(':').unwrap_or((spec, ""));
        let field = match name {
            "time" => Field::Time,
            "level" => Field::Level,
            "text" => Field::Text,
            "plugin" => Field::Plugin,
            _ => return None,
        };
        let (align, digits) = match width.chars().next() {
            None => (Align::Left, "0"),
            Some('<') => (Align::Left, &width[1..]),
            Some('>') => (Align::Right, &width[1..]),
            Some('^') => (Align::Center, &width[1..]),
            Some(_) => return None,
        };
        // A width past a line's sense is a mistake, not a request for megabytes of spaces.
        let width = digits.parse::<usize>().ok().filter(|w| *w <= 256)?;
        Some(Part::Field(field, align, width))
    }

    /// `record` written by the template.
    pub fn render(&self, record: &Record<'_>) -> String {
        let mut out = String::with_capacity(record.text.len() + 32);
        for part in &self.0 {
            match part {
                Part::Text(t) => out.push_str(t),
                Part::Field(field, align, width) => {
                    let time;
                    let value = match field {
                        Field::Time => {
                            time = record.utc();
                            time.as_str()
                        }
                        Field::Level => record.level.name(),
                        Field::Text => record.text,
                        Field::Plugin => crate::safe::identity().0,
                    };
                    let pad = width.saturating_sub(value.chars().count());
                    let (before, after) = match align {
                        Align::Left => (0, pad),
                        Align::Right => (pad, 0),
                        Align::Center => (pad / 2, pad - pad / 2),
                    };
                    out.extend(std::iter::repeat_n(' ', before));
                    out.push_str(value);
                    out.extend(std::iter::repeat_n(' ', after));
                }
            }
        }
        out
    }
}

/// How lines are written: a function, or a [`Template`].
#[derive(Debug, Clone)]
enum LineFormat {
    Function(Format),
    Template(Template),
}

impl LineFormat {
    fn line(&self, record: &Record<'_>) -> String {
        match self {
            Self::Function(f) => f(record),
            Self::Template(t) => t.render(record),
        }
    }
}

/// Where a plugin's file goes, how it rotates and how its lines read.
#[derive(Debug, Clone)]
pub struct LogFile {
    path: PathBuf,
    rotate_at: u64,
    keep: u32,
    format: LineFormat,
    compress: bool,
}

impl LogFile {
    /// Default size at which the file rotates: 10 MiB.
    pub const DEFAULT_ROTATE_AT: u64 = 10 << 20;
    /// Default rotated copies kept.
    pub const DEFAULT_KEEP: u32 = 5;

    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            rotate_at: Self::DEFAULT_ROTATE_AT,
            keep: Self::DEFAULT_KEEP,
            format: LineFormat::Function(plain),
            compress: false,
        }
    }

    /// Rotates once the file would pass `bytes` (at least 4 KiB).
    #[must_use]
    pub fn rotate_at(mut self, bytes: u64) -> Self {
        self.rotate_at = bytes.max(4096);
        self
    }

    /// Keeps `copies` rotated files; 0 keeps none (the file starts over).
    #[must_use]
    pub fn keep(mut self, copies: u32) -> Self {
        self.keep = copies;
        self
    }

    /// Writes each line with `format` ([`plain`] by default).
    #[must_use]
    pub fn format(mut self, format: Format) -> Self {
        self.format = LineFormat::Function(format);
        self
    }

    /// Writes each line from a template ([`Template`]): `"{time} | {level:>5} | {text}"`.
    #[must_use]
    pub fn template(mut self, template: &str) -> Self {
        self.format = LineFormat::Template(Template::new(template));
        self
    }

    /// Keeps the rotated copies gzip-compressed (`.1.gz`, `.2.gz`, …).
    #[cfg(feature = "gzip")]
    #[must_use]
    pub fn compress(mut self) -> Self {
        self.compress = true;
        self
    }
}

/// The open file and how much it holds. Lines collect in a buffer, written out by [`flush`]
/// (or when the buffer fills), so a burst of lines costs one write, not one each.
///
/// [`flush`]: Writer::flush
pub(crate) struct Writer {
    config: LogFile,
    file: BufWriter<File>,
    size: u64,
    /// The copy being compressed, finished before the next rotation renames it.
    #[cfg(feature = "gzip")]
    compressing: Option<std::thread::JoinHandle<()>>,
}

impl Writer {
    pub(crate) fn open(config: LogFile) -> std::io::Result<Self> {
        if let Some(dir) = config.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&config.path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            config,
            file: BufWriter::new(file),
            size,
            #[cfg(feature = "gzip")]
            compressing: None,
        })
    }

    /// Writes one record, rotating first when it would not fit.
    pub(crate) fn write(&mut self, record: &Record<'_>) -> std::io::Result<()> {
        let mut line = self.config.format.line(record);
        line.push('\n');
        if self.size > 0 && self.size + line.len() as u64 > self.config.rotate_at {
            self.rotate()?;
        }
        self.file.write_all(line.as_bytes())?;
        self.size += line.len() as u64;
        Ok(())
    }

    /// `path.n`, with `.gz` when the copies are compressed.
    fn numbered(&self, n: u32, compressed: bool) -> PathBuf {
        let mut name = self.config.path.as_os_str().to_owned();
        name.push(format!(".{n}"));
        if compressed {
            name.push(".gz");
        }
        PathBuf::from(name)
    }

    /// Writes out what the buffer holds.
    pub(crate) fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        // What the buffer holds belongs to the file being rotated out.
        self.file.flush()?;
        let path = self.config.path.clone();
        if self.config.keep == 0 {
            // Nothing kept: the same file, emptied.
            self.file = BufWriter::new(File::create(&path)?);
            self.size = 0;
            return Ok(());
        }
        #[cfg(feature = "gzip")]
        if let Some(previous) = self.compressing.take() {
            let _ = previous.join();
        }
        let gz = self.config.compress;
        let _ = fs::remove_file(self.numbered(self.config.keep, gz));
        for n in (1..self.config.keep).rev() {
            let from = self.numbered(n, gz);
            if from.exists() {
                fs::rename(&from, self.numbered(n + 1, gz))?;
            }
        }
        let first = self.numbered(1, false);
        fs::rename(&path, &first)?;
        self.file = BufWriter::new(OpenOptions::new().create(true).append(true).open(&path)?);
        self.size = 0;
        #[cfg(feature = "gzip")]
        if gz {
            let to = self.numbered(1, true);
            self.compressing = Some(std::thread::spawn(move || {
                if compress(&first, &to).is_ok() {
                    let _ = fs::remove_file(&first);
                }
            }));
        }
        Ok(())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.config.path
    }

    /// Waits for a compression still running.
    #[cfg(all(test, feature = "gzip"))]
    fn settle(&mut self) {
        if let Some(c) = self.compressing.take() {
            let _ = c.join();
        }
    }
}

/// What the file's thread is handed.
enum Message {
    Line {
        level: Level,
        text: String,
        time: SystemTime,
    },
    /// Write out everything before this, then answer.
    Flush(std::sync::mpsc::SyncSender<()>),
}

/// The plugin's file, written on a thread of its own: logging only queues the line, so a
/// slow disk or a burst of lines never holds up the thread that logged — the script thread
/// above all. The queue is bounded; when full, logging waits for room rather than losing a
/// line. Dropping it writes out what is queued and ends the thread.
pub(crate) struct FileQueue {
    sender: Option<std::sync::mpsc::SyncSender<Message>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FileQueue {
    /// Lines waiting at most; past it, logging waits.
    const CAPACITY: usize = 4096;

    /// Opens the file here, so a path that cannot be written is refused at once, and starts
    /// its thread.
    pub(crate) fn start(config: LogFile) -> std::io::Result<Self> {
        let writer = Writer::open(config)?;
        let (sender, receiver) = std::sync::mpsc::sync_channel(Self::CAPACITY);
        let thread = std::thread::Builder::new()
            .name("hoxorion-log-file".to_owned())
            .spawn(move || run(writer, &receiver))?;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
        })
    }

    /// Queues a line; `false` once the file stopped being written (said already).
    pub(crate) fn send(&self, level: Level, text: &str, time: SystemTime) -> bool {
        self.sender.as_ref().is_some_and(|s| {
            s.send(Message::Line {
                level,
                text: text.to_owned(),
                time,
            })
            .is_ok()
        })
    }

    /// Waits until every line queued so far is in the file.
    pub(crate) fn flush(&self) {
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        if self
            .sender
            .as_ref()
            .is_some_and(|s| s.send(Message::Flush(done)).is_ok())
        {
            let _ = wait.recv();
        }
    }
}

impl Drop for FileQueue {
    fn drop(&mut self) {
        // Closing the queue lets the thread write out the rest and end.
        drop(self.sender.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The file's thread: takes what is queued, writes it, and writes the buffer out each time
/// the queue runs dry. A write that fails stops the file, said once in the server's log.
fn run(mut writer: Writer, receiver: &std::sync::mpsc::Receiver<Message>) {
    let name = format!("the plugin's log file {}", writer.path().display());
    let fail = |e: &std::io::Error| {
        crate::safe::log::stopped(&format!("{name} stopped being written: {e}"))
    };
    while let Ok(first) = receiver.recv() {
        let mut next = Some(first);
        while let Some(message) = next {
            let done = match message {
                Message::Line { level, text, time } => writer
                    .write(&Record {
                        level,
                        text: &text,
                        time,
                    })
                    .map(|()| None),
                Message::Flush(done) => writer.flush().map(|()| Some(done)),
            };
            match done {
                Ok(Some(done)) => {
                    let _ = done.send(());
                }
                Ok(None) => {}
                Err(e) => return fail(&e),
            }
            next = receiver.try_recv().ok();
        }
        if let Err(e) = writer.flush() {
            return fail(&e);
        }
    }
    let _ = writer.flush();
}

/// `from` gzip-compressed into `to`, through a temporary name so a half-written copy never
/// carries the final one.
#[cfg(feature = "gzip")]
fn compress(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tmp = to.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut input = File::open(from)?;
    let mut encoder =
        flate2::write::GzEncoder::new(File::create(&tmp)?, flate2::Compression::default());
    std::io::copy(&mut input, &mut encoder)?;
    encoder.finish()?.sync_all()?;
    fs::rename(&tmp, to)
}

/// `now` as `YYYY-MM-DD HH:MM:SS` in UTC.
pub(crate) fn utc(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rest = secs % 86_400;
    // Days since 1970-01-01 to a civil date (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_template_writes_its_fields_aligned_and_keeps_what_it_does_not_know() {
        let record = Record {
            level: Level::Warn,
            text: "retry",
            time: UNIX_EPOCH,
        };
        let line = |t: &str| Template::new(t).render(&record);
        assert_eq!(
            line("{time} | {level:>5} | {text}"),
            "1970-01-01 00:00:00 |  WARN | retry"
        );
        assert_eq!(line("[{level:<6}]"), "[WARN  ]");
        assert_eq!(line("[{level:^8}]"), "[  WARN  ]");
        assert_eq!(line("{text:>2}"), "retry", "padding never cuts");
        assert_eq!(
            line("{{{text}}} {lvl} {level:x9} {"),
            "{retry} {lvl} {level:x9} {"
        );
        assert_eq!(
            line("{level:>999999}"),
            "{level:>999999}",
            "a width past reason is no field"
        );
        assert_eq!(line("{plugin}: {text}"), "plugin: retry");
    }
    use super::*;
    use std::time::Duration;

    fn rec(level: Level, text: &str) -> Record<'_> {
        Record {
            level,
            text,
            time: UNIX_EPOCH,
        }
    }

    #[test]
    fn json_lines_escape_what_json_needs() {
        let line = json(&rec(Level::Warn, "a \"b\"\\\n\u{1}é"));
        assert_eq!(
            line,
            r#"{"time":"1970-01-01T00:00:00Z","level":"warn","text":"a \"b\"\\\n\u0001é"}"#
        );
    }

    #[test]
    fn a_format_of_the_plugins_own_is_used() {
        let d = dir();
        let path = d.join("plugin.log");
        let mut sink =
            Writer::open(LogFile::new(&path).format(|r| format!("{} {}", r.level.name(), r.text)))
                .unwrap();
        sink.write(&rec(Level::Debug, "hi")).unwrap();
        sink.flush().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "DEBUG hi\n");
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(feature = "gzip")]
    #[test]
    fn rotated_copies_are_compressed() {
        use std::io::Read;
        let d = dir();
        let path = d.join("plugin.log");
        let mut sink =
            Writer::open(LogFile::new(&path).rotate_at(4096).keep(2).compress()).unwrap();
        for i in 0..30 {
            sink.write(&rec(Level::Info, &format!("{i:04} {}", "z".repeat(995))))
                .unwrap();
        }
        sink.settle();
        let numbered = |n: u32, ext: &str| PathBuf::from(format!("{}.{n}{ext}", path.display()));
        assert!(
            !numbered(1, "").exists() && !numbered(2, "").exists(),
            "no plain copy left"
        );
        assert!(!numbered(3, ".gz").exists(), "only two kept");
        let mut text = String::new();
        flate2::read::GzDecoder::new(File::open(numbered(1, ".gz")).unwrap())
            .read_to_string(&mut text)
            .unwrap();
        assert!(
            text.starts_with("[1970-01-01 00:00:00] [INFO] 00"),
            "{}",
            &text[..40]
        );
        assert!(
            fs::metadata(numbered(1, ".gz")).unwrap().len() < 1000,
            "compressed"
        );
        assert!(numbered(2, ".gz").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn utc_reads_as_the_calendar() {
        assert_eq!(utc(UNIX_EPOCH), "1970-01-01 00:00:00");
        // 2000-02-29 12:34:56, a leap day in a century leap year.
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(951_827_696)),
            "2000-02-29 12:34:56"
        );
        // 2026-12-24 23:59:59.
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(1_798_156_799)),
            "2026-12-24 23:59:59"
        );
    }

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "hoxorion-sdk-log-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn the_file_rotates_by_size_and_keeps_as_many_as_asked() {
        let d = dir();
        let path = d.join("nested/plugin.log");
        let mut sink = Writer::open(LogFile::new(&path).rotate_at(4096).keep(2)).unwrap();
        let line = "x".repeat(1000);
        for _ in 0..20 {
            sink.write(&rec(Level::Info, &line)).unwrap();
        }
        sink.flush().unwrap();
        let size = |p: &Path| fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let numbered = |n: u32| PathBuf::from(format!("{}.{n}", path.display()));
        assert!(size(&path) <= 4096 && size(&path) > 0);
        assert!(size(&numbered(1)) > 0 && size(&numbered(2)) > 0);
        assert!(!numbered(3).exists(), "only two kept");
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("[1970-01-01 00:00:00] [INFO] xxx"),
            "{}",
            &text[..40]
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn keeping_none_starts_the_file_over() {
        let d = dir();
        let path = d.join("plugin.log");
        let mut sink = Writer::open(LogFile::new(&path).rotate_at(4096).keep(0)).unwrap();
        for _ in 0..10 {
            sink.write(&rec(Level::Warn, &"y".repeat(1000))).unwrap();
        }
        sink.flush().unwrap();
        assert!(fs::metadata(&path).unwrap().len() <= 4096);
        assert!(!PathBuf::from(format!("{}.1", path.display())).exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn an_existing_file_is_appended_to_and_counted() {
        let d = dir();
        let path = d.join("plugin.log");
        fs::create_dir_all(&d).unwrap();
        fs::write(&path, "z".repeat(4080)).unwrap();
        let mut sink = Writer::open(LogFile::new(&path).rotate_at(4096).keep(1)).unwrap();
        sink.write(&rec(Level::Info, "after")).unwrap();
        sink.flush().unwrap();
        // 4080 bytes already there + this line pass 4096: the old content rotated out.
        assert_eq!(
            fs::read_to_string(PathBuf::from(format!("{}.1", path.display())))
                .unwrap()
                .len(),
            4080
        );
        assert!(fs::read_to_string(&path).unwrap().ends_with("after\n"));
        let _ = fs::remove_dir_all(&d);
    }
}
