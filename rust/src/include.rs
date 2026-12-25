// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! A plugin's Pawn include: written from the natives it registers, or checked against one
//! written by hand.
//!
//! [`hoxorion_plugin!`](crate::prelude::hoxorion_plugin) lists every native with the types
//! of its arguments, and puts that list in the plugin crate as `HOXORION_NATIVES`. From it,
//! [`declarations`] writes an `.inc` a script can use as it is.
//!
//! An include kept by hand says what the Rust side cannot — default values, documentation,
//! tags of its own — and pays for it with drift: a native renamed in Rust and forgotten in
//! the include fails only when a script calls it. [`compare`] finds that drift; a test in the
//! plugin's crate makes it a build that fails:
//!
//! ```ignore
//! #[test]
//! fn the_include_matches_the_natives() {
//!     let text = std::fs::read_to_string("hello.inc").unwrap();
//!     let found = hoxorion_sdk::include::compare(&text, HOXORION_NATIVES);
//!     assert!(found.is_empty(), "{found:#?}");
//! }
//! ```
//!
//! What is compared: the names, how many arguments each takes, and the shape of each — a
//! plain value, a `Float:`, an array or string, a reference. What a hand-written include is
//! entitled to add is not a difference: default values (`= 0`, `sizeof(out)`), `const`, tags
//! other than `Float:` on plain values, and comments.

use std::fmt;

/// How a native reads one argument (the types `hoxorion_plugin!` accepts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    /// `Cell`, `i64`, `i32`: a plain value.
    Int,
    /// `bool`.
    Bool,
    /// `f32`, `f64`: a `Float:`.
    Float,
    /// `AmxStr`: a string the native reads.
    Str,
    /// `AmxBuf`: a string the native writes, then its size.
    Buf,
    /// `AmxArray`: an array, then its length.
    Array,
    /// `AmxRef`: a value by reference.
    Ref,
}

impl ArgKind {
    /// Its letter in [`crate::NativeInfo::args`].
    pub const fn letter(self) -> u8 {
        match self {
            Self::Int => b'i',
            Self::Bool => b'b',
            Self::Float => b'f',
            Self::Str => b's',
            Self::Buf => b'B',
            Self::Array => b'a',
            Self::Ref => b'r',
        }
    }

    /// The kind of a letter; `None` for one that is not.
    pub const fn from_letter(letter: u8) -> Option<Self> {
        Some(match letter {
            b'i' => Self::Int,
            b'b' => Self::Bool,
            b'f' => Self::Float,
            b's' => Self::Str,
            b'B' => Self::Buf,
            b'a' => Self::Array,
            b'r' => Self::Ref,
            _ => return None,
        })
    }
}

/// The longest name the Pawn compiler keeps (`sNAMEMAX`).
pub const NAME_MAX: usize = 63;

/// Whether `name` can be a native's or a callback's name in Pawn: a letter, `_` or `@`
/// first, then letters, digits, `_` or `@`, at most [`NAME_MAX`] bytes. Anything else would
/// write an include the compiler cannot read, or one that says more than a name.
pub fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_' || b == b'@')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'@')
        && name.len() <= NAME_MAX
}

/// A native as any plugin describes it — in Rust, C or C++ — read back by the server.
/// `args` is `None` for a native that reads its own arguments and did not say how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    pub name: String,
    pub args: Option<Vec<ArgKind>>,
    /// The argument names, one per kind; empty when not given.
    pub params: Vec<String>,
    /// Its documentation, lines joined by `\n`; empty when none.
    pub doc: String,
}

impl Described {
    /// From a name and its letters; `None` when a letter is not one, or the name is not
    /// a Pawn name ([`is_identifier`]).
    pub fn from_letters(name: &str, letters: Option<&str>) -> Option<Self> {
        if !is_identifier(name) {
            return None;
        }
        let args = match letters {
            Some(l) => Some(
                l.bytes()
                    .map(ArgKind::from_letter)
                    .collect::<Option<Vec<_>>>()?,
            ),
            None => None,
        };
        Some(Self {
            name: name.to_owned(),
            args,
            params: Vec::new(),
            doc: String::new(),
        })
    }

    /// With argument names, comma-separated (ignored unless one per argument, each a Pawn
    /// name: a name is written into the include as is).
    #[must_use]
    pub fn with_params(mut self, params: &str) -> Self {
        let names: Vec<String> = params
            .split(',')
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect();
        if self.args.as_ref().is_some_and(|a| a.len() == names.len())
            && names.iter().all(|n| is_identifier(n))
        {
            self.params = names;
        }
        self
    }

    /// With documentation.
    #[must_use]
    pub fn with_doc(mut self, doc: &str) -> Self {
        doc.trim().clone_into(&mut self.doc);
        self
    }
}

impl From<&Native> for Described {
    fn from(n: &Native) -> Self {
        Self {
            name: n.name.to_owned(),
            args: Some(n.args.to_vec()),
            params: if n.params.len() == n.args.len() {
                n.params.iter().map(|p| (*p).to_owned()).collect()
            } else {
                Vec::new()
            },
            doc: n.doc.trim().to_owned(),
        }
    }
}

/// [`declarations`] for natives and callbacks read back from any plugin: a native not
/// described is declared without arguments, marked so.
pub fn declarations_described(
    guard: &str,
    natives: &[Described],
    callbacks: &[Described],
) -> String {
    let mut out = format!(
        "// Written from the plugin's natives.\n#if defined _inc_{guard}\n    #endinput\n#endif\n#define _inc_{guard}\n"
    );
    for n in natives {
        out.push('\n');
        push_doc(&mut out, &n.doc);
        match &n.args {
            Some(args) => out.push_str(&declaration_of(&n.name, args, &n.params)),
            None => {
                out.push_str(&format!(
                    "native {}(...); // arguments not described",
                    n.name
                ));
            }
        }
        out.push('\n');
    }
    if !callbacks.is_empty() {
        out.push_str("\n// Called by the plugin on the scripts.\n");
    }
    for c in callbacks {
        out.push('\n');
        push_doc(&mut out, &c.doc);
        out.push_str(&forward_of(
            &c.name,
            c.args.as_deref().unwrap_or(&[]),
            &c.params,
        ));
        out.push('\n');
    }
    out
}

fn push_doc(out: &mut String, doc: &str) {
    // A lone `\r` ends a line for the compiler too: what follows it must not leave the comment.
    for line in doc.split(['\n', '\r']) {
        let line = line.trim_end();
        if line.is_empty() {
            out.push_str("///\n");
        } else {
            out.push_str("/// ");
            out.push_str(line);
            out.push('\n');
        }
    }
}

/// [`compare`] for natives read back from any plugin: one not described is checked by name
/// only.
pub fn compare_described(
    include: &str,
    natives: &[Described],
    callbacks: &[Described],
) -> Vec<Finding> {
    let mut out = compare_entries(&parse(include, "native"), natives, shapes_for, true);
    out.extend(compare_entries(
        &parse(include, "forward"),
        callbacks,
        forward_shapes,
        false,
    ));
    out
}

fn compare_entries(
    declared: &[(String, Vec<Shape>)],
    natives: &[Described],
    shape_of: fn(&[ArgKind]) -> Vec<Shape>,
    extra_is_finding: bool,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for n in natives {
        let Some((_, shapes)) = declared.iter().find(|(name, _)| *name == n.name) else {
            out.push(Finding::NotDeclared(n.name.clone()));
            continue;
        };
        let Some(args) = &n.args else { continue };
        let registered = shape_of(args);
        if registered.len() != shapes.len() {
            out.push(Finding::ArgumentCount {
                native: n.name.clone(),
                registered: registered.len(),
                declared: shapes.len(),
            });
            continue;
        }
        for (i, (r, d)) in registered.iter().zip(shapes).enumerate() {
            if r != d {
                out.push(Finding::ArgumentShape {
                    native: n.name.clone(),
                    position: i + 1,
                    registered: *r,
                    declared: *d,
                });
            }
        }
    }
    // A forward the plugin does not call is the script's own callback: no finding.
    for (name, _) in declared.iter().filter(|_| extra_is_finding) {
        if !natives.iter().any(|n| n.name == *name) {
            out.push(Finding::NotRegistered(name.clone()));
        }
    }
    out
}

fn shapes_for(args: &[ArgKind]) -> Vec<Shape> {
    let mut out = Vec::new();
    for kind in args {
        match kind {
            ArgKind::Int | ArgKind::Bool => out.push(Shape::Value),
            ArgKind::Float => out.push(Shape::Float),
            ArgKind::Str => out.push(Shape::Array),
            ArgKind::Buf | ArgKind::Array => out.extend([Shape::Array, Shape::Value]),
            ArgKind::Ref => out.push(Shape::Reference),
        }
    }
    out
}

/// The name of argument `i` (from 0): the plugin's own, or a generic one.
fn param_name(params: &[String], i: usize, generic: &str) -> String {
    match params.get(i).map(|p| p.trim_start_matches('_')) {
        // `_1` trimmed is `1`, which Pawn cannot read as a name.
        Some(p) if is_identifier(p) => p.to_owned(),
        _ => format!("{generic}{}", i + 1),
    }
}

fn declaration_of(name: &str, args: &[ArgKind], params: &[String]) -> String {
    let args: Vec<String> = args
        .iter()
        .enumerate()
        .map(|(i, kind)| match kind {
            ArgKind::Int => param_name(params, i, "value"),
            ArgKind::Bool => format!("bool:{}", param_name(params, i, "value")),
            ArgKind::Float => format!("Float:{}", param_name(params, i, "value")),
            ArgKind::Str => format!("const {}[]", param_name(params, i, "text")),
            ArgKind::Buf => {
                let n = param_name(params, i, "out");
                format!("{n}[], {n}_size = sizeof({n})")
            }
            ArgKind::Array => {
                let n = param_name(params, i, "values");
                format!("{n}[], {n}_count = sizeof({n})")
            }
            ArgKind::Ref => format!("&{}", param_name(params, i, "value")),
        })
        .collect();
    format!("native {name}({});", args.join(", "))
}

/// A callback's arguments, as the public receives them: a string or an array is one.
fn forward_shapes(args: &[ArgKind]) -> Vec<Shape> {
    args.iter()
        .map(|kind| match kind {
            ArgKind::Int | ArgKind::Bool => Shape::Value,
            ArgKind::Float => Shape::Float,
            ArgKind::Str | ArgKind::Buf | ArgKind::Array => Shape::Array,
            ArgKind::Ref => Shape::Reference,
        })
        .collect()
}

fn forward_of(name: &str, args: &[ArgKind], params: &[String]) -> String {
    let args: Vec<String> = args
        .iter()
        .enumerate()
        .map(|(i, kind)| match kind {
            ArgKind::Int => param_name(params, i, "value"),
            ArgKind::Bool => format!("bool:{}", param_name(params, i, "value")),
            ArgKind::Float => format!("Float:{}", param_name(params, i, "value")),
            ArgKind::Str => format!("const {}[]", param_name(params, i, "text")),
            ArgKind::Buf => format!("{}[]", param_name(params, i, "out")),
            ArgKind::Array => format!("const {}[]", param_name(params, i, "values")),
            ArgKind::Ref => format!("&{}", param_name(params, i, "value")),
        })
        .collect();
    format!("forward {name}({});", args.join(", "))
}

/// One native, as the plugin registers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Native {
    pub name: &'static str,
    pub args: &'static [ArgKind],
    /// The argument names, as the Rust function has them.
    pub params: &'static [&'static str],
    /// The function's documentation comment.
    pub doc: &'static str,
}

/// A callback the plugin calls on the scripts — `#[callback]` describes it the same way.
pub type Callback = Native;

/// The shape of one argument in Pawn — what the comparison looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Value,
    Float,
    Array,
    Reference,
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Value => "a value",
            Self::Float => "a Float:",
            Self::Array => "an array or string",
            Self::Reference => "a reference",
        })
    }
}

impl Native {
    /// The Pawn arguments it takes: a buffer or an array is followed by its size.
    pub fn shapes(&self) -> Vec<Shape> {
        shapes_for(self.args)
    }

    /// Its declaration: `native Hello_Greet(const text1[], out2[], out2_size = sizeof(out2));`.
    pub fn declaration(&self) -> String {
        Described::from(self).declaration()
    }
}

impl Described {
    fn declaration(&self) -> String {
        declaration_of(
            &self.name,
            self.args.as_deref().unwrap_or(&[]),
            &self.params,
        )
    }
}

fn described(list: &[Native]) -> Vec<Described> {
    list.iter().map(Described::from).collect()
}

/// An include with every native declared and a `forward` for every callback, each with its
/// documentation, guarded against being included twice.
pub fn declarations(guard: &str, natives: &[Native], callbacks: &[Callback]) -> String {
    declarations_described(guard, &described(natives), &described(callbacks))
}

/// What an include and the plugin disagree on. `native` names the native or callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// Registered by the plugin, not declared: no script can call it.
    NotDeclared(String),
    /// Declared, not registered: a script calling it fails to load.
    NotRegistered(String),
    /// Declared with another number of arguments.
    ArgumentCount {
        native: String,
        registered: usize,
        declared: usize,
    },
    /// An argument of another shape (counted from 1).
    ArgumentShape {
        native: String,
        position: usize,
        registered: Shape,
        declared: Shape,
    },
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotDeclared(n) => {
                write!(f, "{n} is registered but the include does not declare it")
            }
            Self::NotRegistered(n) => {
                write!(f, "{n} is declared but the plugin does not register it")
            }
            Self::ArgumentCount {
                native,
                registered,
                declared,
            } => write!(
                f,
                "{native} takes {registered} argument(s), the include declares {declared}"
            ),
            Self::ArgumentShape {
                native,
                position,
                registered,
                declared,
            } => write!(
                f,
                "{native}, argument {position}: the plugin reads {registered}, the include declares {declared}"
            ),
        }
    }
}

/// Every way `include` (the text of an `.inc`) and `natives` disagree, in the order of the
/// plugin's natives, then the include's extra ones.
///
/// A callback the plugin calls must have its `forward`, of the same shapes; a `forward` the
/// plugin does not call is the script's own and no finding.
pub fn compare(include: &str, natives: &[Native], callbacks: &[Callback]) -> Vec<Finding> {
    compare_described(include, &described(natives), &described(callbacks))
}

/// `(name, argument shapes)` of every `keyword` (`native`, `forward`) declaration in `text`.
fn parse(text: &str, keyword: &str) -> Vec<(String, Vec<Shape>)> {
    let text = strip_comments(text);
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = find_word(rest, keyword) {
        rest = &rest[at + keyword.len()..];
        let Some(open) = rest.find('(') else { break };
        // The parenthesis that closes this one, not the first: a default value such as
        // `count = sizeof(values)` has its own.
        let Some(close) = matching_close(rest, open) else {
            break;
        };
        // `native Float:Name(...)` and `native Name(...) = Other;` alike: the name is the
        // last word before the parenthesis.
        let head = rest[..open].trim();
        let name = head.rsplit([':', ' ', '\t']).next().unwrap_or(head).trim();
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '@')
        {
            out.push((name.to_owned(), shapes_of(&rest[open + 1..close])));
        }
        rest = &rest[close..];
    }
    out
}

/// Where the `)` that closes the `(` at `open` is.
fn matching_close(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, b) in text.bytes().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn shapes_of(args: &str) -> Vec<Shape> {
    if args.trim().is_empty() {
        return Vec::new();
    }
    split_top_level(args)
        .iter()
        .map(|arg| {
            // What comes after a default value says nothing about the shape.
            let arg = arg.split('=').next().unwrap_or("").trim();
            if arg.contains('[') {
                Shape::Array
            } else if arg.contains('&') {
                Shape::Reference
            } else if arg
                .trim_start_matches("const ")
                .trim_start()
                .starts_with("Float:")
            {
                Shape::Float
            } else {
                Shape::Value
            }
        })
        .collect()
}

/// Splits on commas not inside brackets or parentheses (`sizeof(a)`, `{Float,_}:`).
fn split_top_level(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for c in args.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    out.push(current);
    out
}

fn find_word(text: &str, word: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = text[from..].find(word).map(|i| from + i) {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if boundary(before) && boundary(after) {
            return Some(i);
        }
        from = i + word.len();
    }
    None
}

fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn an_array_before_other_arguments_reads_back_as_written() {
        // The count's `sizeof(...)` once closed the argument list early.
        let natives = [Described::from_letters("F", Some("af")).unwrap()];
        let text = declarations_described("G", &natives, &[]);
        assert_eq!(compare_described(&text, &natives, &[]), vec![]);
    }

    #[test]
    fn a_name_pawn_cannot_write_is_no_native() {
        for bad in [
            "",
            "1abc",
            "a b",
            "a\nnative X()",
            "f(",
            &"a".repeat(NAME_MAX + 1),
        ] {
            assert!(Described::from_letters(bad, None).is_none(), "{bad:?}");
        }
        assert!(Described::from_letters("@On_Thing2", None).is_some());
    }
    use super::*;

    const NATIVES: &[Native] = &[
        Native {
            name: "Hello_Greet",
            args: &[ArgKind::Str, ArgKind::Buf],
            params: &[],
            doc: "",
        },
        Native {
            name: "Hello_Scale",
            args: &[ArgKind::Float, ArgKind::Float],
            params: &[],
            doc: "",
        },
        Native {
            name: "Hello_Store",
            args: &[ArgKind::Ref],
            params: &[],
            doc: "",
        },
    ];

    const CALLBACKS: &[Callback] = &[Callback {
        name: "OnHelloDone",
        args: &[ArgKind::Int, ArgKind::Str],
        params: &["value", "label"],
        doc: "The slow work finished.\n\nOnce per call.",
    }];

    #[test]
    fn names_documentation_and_forwards_are_written() {
        let greet = Native {
            name: "Hello_Greet",
            args: &[ArgKind::Str, ArgKind::Buf],
            params: &["name", "out"],
            doc: "Greets `name`.",
        };
        let inc = declarations("hello", &[greet], CALLBACKS);
        assert!(inc.contains("/// Greets `name`.\nnative Hello_Greet(const name[], out[], out_size = sizeof(out));"), "{inc}");
        assert!(inc.contains("/// The slow work finished.\n///\n/// Once per call.\nforward OnHelloDone(value, const label[]);"), "{inc}");
        assert_eq!(compare(&inc, &[greet], CALLBACKS), []);
        // A forward missing, or of other shapes, is drift; one the plugin does not call is not.
        let other = inc.replace(
            "forward OnHelloDone(value, const label[]);",
            "forward OnHelloDone(value, label);\nforward OnOwn();",
        );
        assert_eq!(
            compare(&other, &[greet], CALLBACKS),
            [Finding::ArgumentShape {
                native: "OnHelloDone".into(),
                position: 2,
                registered: Shape::Array,
                declared: Shape::Value
            }]
        );
        let none = inc.replace("forward OnHelloDone(value, const label[]);", "");
        assert_eq!(
            compare(&none, &[greet], CALLBACKS),
            [Finding::NotDeclared("OnHelloDone".into())]
        );
    }

    #[test]
    fn the_written_include_compares_clean() {
        let inc = declarations("hello", NATIVES, &[]);
        assert!(
            inc.contains("native Hello_Greet(const text1[], out2[], out2_size = sizeof(out2));")
        );
        assert_eq!(compare(&inc, NATIVES, &[]), []);
    }

    #[test]
    fn what_a_hand_written_include_may_add_is_not_a_difference() {
        let inc = r#"
            /** Greets. */
            native Hello_Greet(const name[], dest[], len = sizeof dest); // comment
            native Float:Hello_Scale(Float:value, const Float:factor = 1.0);
            native Hello_Store(&Float:into);
        "#;
        assert_eq!(compare(inc, NATIVES, &[]), []);
    }

    #[test]
    fn drift_is_named() {
        let inc = r#"
            native Hello_Greet(const name[]);
            native Hello_Scale(value, Float:factor);
            /* native Hello_Store(&into); */
            native Hello_Gone();
        "#;
        assert_eq!(
            compare(inc, NATIVES, &[]),
            [
                Finding::ArgumentCount {
                    native: "Hello_Greet".into(),
                    registered: 3,
                    declared: 1
                },
                Finding::ArgumentShape {
                    native: "Hello_Scale".into(),
                    position: 1,
                    registered: Shape::Float,
                    declared: Shape::Value
                },
                Finding::NotDeclared("Hello_Store".into()),
                Finding::NotRegistered("Hello_Gone".into()),
            ]
        );
    }
}
