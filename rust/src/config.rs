// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! A plugin's settings, from a `.env` file and the environment.
//!
//! ```ignore
//! let config = Config::for_plugin()?;            // plugins/mysql.env, if there is one
//! let host = config.get_or("MYSQL_HOST", "localhost");
//! let port: u16 = config.parsed("MYSQL_PORT")?.unwrap_or(3306);
//! ```
//!
//! The file holds one `KEY=value` a line. `#` starts a comment, on its own line or after an
//! unquoted value; `export KEY=value` is read as `KEY=value`. A value in double quotes keeps
//! its spaces and reads `\n`, `\t`, `\"` and `\\`; in single quotes it is taken as written.
//! A key is letters, digits, `_` and `.`, not starting with a digit.
//!
//! A variable of the same name in the environment wins over the file, so an operator can
//! change one setting without editing it, and a password need not be written down at all.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

/// Settings read from a `.env` file. See the [module](self).
#[derive(Debug, Clone, Default)]
pub struct Config {
    values: HashMap<String, String>,
}

/// What went wrong reading settings.
#[derive(Debug)]
pub enum ConfigError {
    /// The file could not be read.
    Io(std::io::Error),
    /// A line is not `KEY=value`; its number, counted from 1, and why.
    Syntax { line: usize, reason: &'static str },
    /// A value is not what [`Config::parsed`] was asked for.
    Value {
        key: String,
        value: String,
        reason: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "{e}"),
            ConfigError::Syntax { line, reason } => write!(f, "line {line}: {reason}"),
            ConfigError::Value { key, value, reason } => {
                write!(f, "{key}={value:?}: {reason}")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    /// Reads `path`.
    ///
    /// # Errors
    /// The file cannot be read, or a line is not `KEY=value`.
    pub fn load(path: impl AsRef<Path>) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(ConfigError::Io)?;
        Config::parse(&text)
    }

    /// Reads `plugins/<plugin>.env`, beside the plugin, named as its `Cargo.toml` names it;
    /// with no such file, only the environment is read.
    ///
    /// # Errors
    /// The file exists but cannot be read, or a line is not `KEY=value`.
    pub fn for_plugin() -> Result<Config, ConfigError> {
        let (name, _) = crate::safe::identity();
        let path = Path::new("plugins").join(format!("{name}.env"));
        match std::fs::read_to_string(&path) {
            Ok(text) => Config::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(ConfigError::Io(e)),
        }
    }

    /// Reads settings from `text`, a `.env` file's contents.
    ///
    /// # Errors
    /// A line is not `KEY=value`.
    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let mut values = HashMap::new();
        for (n, raw) in text.lines().enumerate() {
            let syntax = |reason| ConfigError::Syntax {
                line: n + 1,
                reason,
            };
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").map_or(line, str::trim_start);
            let (key, rest) = line.split_once('=').ok_or(syntax("no `=`"))?;
            let key = key.trim();
            let valid = key
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
            if !valid {
                return Err(syntax("a key is letters, digits, `_` and `.`"));
            }
            values.insert(key.to_owned(), value(rest.trim()).map_err(syntax)?);
        }
        Ok(Config { values })
    }

    /// The setting `key`: the environment's, or else the file's.
    pub fn get(&self, key: &str) -> Option<String> {
        std::env::var(key)
            .ok()
            .or_else(|| self.values.get(key).cloned())
    }

    /// [`get`](Self::get), or `default`.
    pub fn get_or(&self, key: &str, default: &str) -> String {
        self.get(key).unwrap_or_else(|| default.to_owned())
    }

    /// The setting `key` read as a `T` (a number, `true`/`false`, …); `Ok(None)` when it is
    /// not set.
    ///
    /// # Errors
    /// It is set, but not a `T`.
    pub fn parsed<T>(&self, key: &str) -> Result<Option<T>, ConfigError>
    where
        T: std::str::FromStr,
        T::Err: fmt::Display,
    {
        let Some(value) = self.get(key) else {
            return Ok(None);
        };
        value
            .trim()
            .parse()
            .map(Some)
            .map_err(|e: T::Err| ConfigError::Value {
                key: key.to_owned(),
                value,
                reason: e.to_string(),
            })
    }

    /// Every key the file set.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.values.keys().map(String::as_str)
    }
}

/// A value as written after `=`: quoted, or bare up to a comment.
fn value(rest: &str) -> Result<String, &'static str> {
    if let Some(inner) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    let after = chars.as_str().trim();
                    return if after.is_empty() || after.starts_with('#') {
                        Ok(out)
                    } else {
                        Err("text after the closing quote")
                    };
                }
                '\\' => out.push(match chars.next() {
                    Some('n') => '\n',
                    Some('t') => '\t',
                    Some('r') => '\r',
                    Some(other) => other,
                    None => return Err("a `\\` at the end"),
                }),
                c => out.push(c),
            }
        }
        Err("an unclosed `\"`")
    } else if let Some(inner) = rest.strip_prefix('\'') {
        let (inside, after) = inner.split_once('\'').ok_or("an unclosed `'`")?;
        let after = after.trim();
        if after.is_empty() || after.starts_with('#') {
            Ok(inside.to_owned())
        } else {
            Err("text after the closing quote")
        }
    } else {
        // A `#` starts a comment only after a space, so `color=#fff` keeps its value.
        let end = rest.find(" #").unwrap_or(rest.len());
        Ok(rest[..end].trim_end().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_reads_as_written() {
        let config = Config::parse(
            "# settings\n\
             HOX_TEST_HOST = db.local   # where\n\
             export HOX_TEST_PORT=3306\n\
             HOX_TEST_GREETING=\"two  spaces\\n\\\"quoted\\\"\"\n\
             HOX_TEST_RAW='a \\n stays'\n\
             HOX_TEST_COLOR=#fff\n\
             HOX_TEST_EMPTY=\n",
        )
        .unwrap();
        assert_eq!(config.get("HOX_TEST_HOST").as_deref(), Some("db.local"));
        assert_eq!(config.parsed::<u16>("HOX_TEST_PORT").unwrap(), Some(3306));
        assert_eq!(
            config.get("HOX_TEST_GREETING").as_deref(),
            Some("two  spaces\n\"quoted\"")
        );
        assert_eq!(config.get("HOX_TEST_RAW").as_deref(), Some("a \\n stays"));
        assert_eq!(config.get("HOX_TEST_COLOR").as_deref(), Some("#fff"));
        assert_eq!(config.get("HOX_TEST_EMPTY").as_deref(), Some(""));
        assert_eq!(config.get_or("HOX_TEST_MISSING", "x"), "x");
        assert_eq!(config.parsed::<u16>("HOX_TEST_MISSING").unwrap(), None);
    }

    #[test]
    fn a_wrong_value_or_line_is_an_error_with_its_place() {
        let config = Config::parse("HOX_TEST_N=many").unwrap();
        assert!(matches!(
            config.parsed::<u32>("HOX_TEST_N"),
            Err(ConfigError::Value { .. })
        ));
        for (text, line) in [
            ("A=1\nno equals", 2),
            ("1KEY=1", 1),
            ("A=\"open", 1),
            ("A=\"x\" y", 1),
        ] {
            match Config::parse(text) {
                Err(ConfigError::Syntax { line: l, .. }) => assert_eq!(l, line, "{text}"),
                other => panic!("{text}: {other:?}"),
            }
        }
    }
}
