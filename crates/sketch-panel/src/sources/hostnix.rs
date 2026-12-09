//! Edits `hosts/<host>/panel.nix` in the user's configuration repository: the
//! NixOS settings the panel changes for the user. The writers change only what
//! they manage and keep everything else in the file as it is.
//!
//! `set_bool` handles one `option = true|false;` line. `set` is a general
//! editor: it reads strings (with their interpolations), comments, brackets
//! and attribute-set bindings, and sets one attribute path to a value. Both
//! return an error instead of guessing when the file has a form they cannot
//! edit safely.

use std::path::{Path, PathBuf};

use super::{read, short_err};

const HOST_JSON: &str = "/etc/sketch/vpn.json";

/// A new `panel.nix`, before any setting is in it.
pub const TEMPLATE: &str =
    "# Settings changed from the Sketch Control Panel. You can edit this file;
# the panel changes only the lines that it manages.
{
}
";

/// The value of `option = true|false;` in `text`, if a line sets it.
pub fn get_bool(text: &str, option: &str) -> Option<bool> {
    code_lines(text).find_map(|(_, line)| assignment(line, option).map(|a| a.value))
}

/// Sets `option = value;` in a Nix module, keeping the other settings.
///
/// Fails, rather than guess, when the option is set in a form the panel does
/// not write itself (for example nested in an attribute set, or with `mkForce`).
pub fn set_bool(text: &str, option: &str, value: bool) -> Result<String, String> {
    let text = if text.trim().is_empty() {
        TEMPLATE
    } else {
        text
    };
    let leaf = option.rsplit('.').next().unwrap_or(option);
    let mut found = None;
    for (start, line) in code_lines(text) {
        if let Some(a) = assignment(line, option) {
            if found.is_some() {
                return Err(format!("{option} is set more than once; remove one line."));
            }
            found = Some((start + a.value_at, a.value_len));
        } else if code_part(line).contains(leaf) {
            return Err(format!(
                "{option} is set in a form the panel cannot change; edit the file by hand."
            ));
        }
    }
    let v = if value { "true" } else { "false" };
    if let Some((at, len)) = found {
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..at]);
        out.push_str(v);
        out.push_str(&text[at + len..]);
        return Ok(out);
    }
    let close = last_close_brace(text)
        .ok_or_else(|| "the file is not a Nix attribute set ({ … }).".to_owned())?;
    let line_start = text[..close].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let mut out = String::with_capacity(text.len() + 48);
    if text[line_start..close].trim().is_empty() {
        out.push_str(&text[..line_start]);
        out.push_str(&format!("  {option} = {v};\n"));
        out.push_str(&text[line_start..]);
    } else {
        out.push_str(text[..close].trim_end());
        out.push_str(&format!(" {option} = {v}; "));
        out.push_str(&text[close..]);
    }
    Ok(out)
}

/// Configuration repository and host, as the NixOS module describes them.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostConfig {
    pub flake: String,
    pub host: String,
    pub kill_switch: Option<bool>,
}

pub fn host_config() -> HostConfig {
    let path = std::env::var("SKETCH_HOST_JSON").unwrap_or_else(|_| HOST_JSON.into());
    if let Ok(text) = std::fs::read_to_string(path)
        && let Ok(c) = serde_json::from_str::<HostConfig>(&text)
    {
        return c;
    }
    let flake = std::env::var("SKETCH_FLAKE_LOCK")
        .ok()
        .and_then(|l| {
            Path::new(&l)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "/etc/nixos".into());
    HostConfig {
        flake,
        host: read("/proc/sys/kernel/hostname").unwrap_or_default(),
        kill_switch: None,
    }
}

/// `hosts/<host>/panel.nix` under the flake, after checking that the host exists.
pub fn panel_nix(c: &HostConfig) -> Result<PathBuf, String> {
    if c.host.is_empty() || c.host.contains('/') || c.host.starts_with('.') {
        return Err("the host name is not known".into());
    }
    // `/etc/nixos` is often a link to the repository; resolve it so git sees the real path.
    let flake =
        std::fs::canonicalize(&c.flake).map_err(|e| format!("{}: {}", c.flake, short_err(e)))?;
    let dir = flake.join("hosts").join(&c.host);
    if !dir.join("default.nix").exists() {
        return Err(format!(
            "{} has no hosts/{}/default.nix",
            flake.display(),
            c.host
        ));
    }
    Ok(dir.join("panel.nix"))
}

/// A flake in git sees only tracked files, so a new `panel.nix` is added to the index.
pub fn track_in_git(file: &Path) {
    let Some(dir) = file.parent() else { return };
    let _ = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "--intent-to-add", "--"])
        .arg(file)
        .output();
}

/// Replaces `file` with `text` after `nix-instantiate --parse` accepts it,
/// keeping the file's permissions; a new file is added to git.
pub fn write(file: &Path, text: &str, new: bool) -> Result<(), String> {
    check_parses(text)?;
    let tmp = file.with_extension("nix.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| {
            if let Ok(m) = std::fs::metadata(file) {
                std::fs::set_permissions(&tmp, m.permissions())?;
            }
            std::fs::rename(&tmp, file)
        })
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("{}: {}", file.display(), short_err(e))
        })?;
    if new {
        track_in_git(file);
    }
    Ok(())
}

/// Parses `text` with nix-instantiate, which also finds names set twice.
fn check_parses(text: &str) -> Result<(), String> {
    let out = std::process::Command::new(super::backup::system_tool("nix-instantiate"))
        .args(["--parse", "-E", text])
        .stdout(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot check panel.nix: nix-instantiate: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.contains("error"))
        .unwrap_or("parse error");
    Err(format!(
        "the edited panel.nix would not be valid Nix: {}",
        line.trim()
    ))
}

struct Assignment {
    value: bool,
    /// Byte offset and length of `true`/`false` within the line.
    value_at: usize,
    value_len: usize,
}

/// Recognises `option = true;` or `option = false;`, with an optional comment after it.
fn assignment(line: &str, option: &str) -> Option<Assignment> {
    let rest = line.trim_start().strip_prefix(option)?;
    let after_eq = rest.trim_start().strip_prefix('=')?;
    let value_at = line.len() - after_eq.trim_start().len();
    let after_eq = after_eq.trim_start();
    let (value, value_len) = if after_eq.starts_with("true") {
        (true, 4)
    } else if after_eq.starts_with("false") {
        (false, 5)
    } else {
        return None;
    };
    let tail = after_eq[value_len..].trim_start();
    if !tail.starts_with(';') || !code_part(&tail[1..]).trim().is_empty() {
        return None;
    }
    Some(Assignment {
        value,
        value_at,
        value_len,
    })
}

/// The part of a line before a `#` comment.
fn code_part(line: &str) -> &str {
    line.split('#').next().unwrap_or("")
}

/// Lines with their byte offsets, without lines that are only a comment.
fn code_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut start = 0;
    text.split_inclusive('\n').filter_map(move |raw| {
        let at = start;
        start += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        (!line.trim_start().starts_with('#')).then_some((at, line))
    })
}

/// Byte offset of the last `}` that is code, not inside a comment or a string.
fn last_close_brace(text: &str) -> Option<usize> {
    let b = text.as_bytes();
    let mut last = None;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\'' if b.get(i + 1) == Some(&b'\'') => {
                i += 2;
                while i + 1 < b.len() {
                    if b[i] == b'\'' && b[i + 1] == b'\'' {
                        // '''  ''$  ''\ are escapes inside an indented string.
                        if matches!(b.get(i + 2), Some(b'\'' | b'$' | b'\\')) {
                            i += 3;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'}' => last = Some(i),
            _ => {}
        }
        i += 1;
    }
    last
}

// ------------------------------------------------------- general editor

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ident,
    Str,
    Path,
    Open(u8),
    Close(u8),
    Semi,
    Eq,
    Dot,
    Colon,
    At,
    Comma,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct Tok {
    kind: Kind,
    start: usize,
    end: usize,
}

fn line_of(text: &str, at: usize) -> usize {
    text.as_bytes()[..at.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

fn unterminated(text: &str, at: usize, what: &str) -> String {
    format!("unterminated {what} from line {}", line_of(text, at))
}

/// Skips a `"…"` string; `i` is at the opening quote. Returns the index after it.
fn skip_dq(text: &str, mut i: usize) -> Result<usize, String> {
    let b = text.as_bytes();
    let start = i;
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Ok(i + 1),
            b'$' if b.get(i + 1) == Some(&b'{') => i = skip_interp(text, i + 2)?,
            _ => i += 1,
        }
    }
    Err(unterminated(text, start, "string"))
}

/// Skips a `''…''` string; `i` is at the first quote.
fn skip_ind(text: &str, mut i: usize) -> Result<usize, String> {
    let b = text.as_bytes();
    let start = i;
    i += 2;
    while i < b.len() {
        if b[i] == b'\'' && b.get(i + 1) == Some(&b'\'') {
            match b.get(i + 2) {
                Some(b'\'') | Some(b'$') => i += 3,
                Some(b'\\') => i += 4,
                _ => return Ok(i + 2),
            }
        } else if b[i] == b'$' && b.get(i + 1) == Some(&b'{') {
            i = skip_interp(text, i + 2)?;
        } else {
            i += 1;
        }
    }
    Err(unterminated(text, start, "string"))
}

/// Skips to the end of a comment that starts at `i`, if one does.
fn skip_comment(text: &str, i: usize) -> Result<Option<usize>, String> {
    let b = text.as_bytes();
    if b[i] == b'#' {
        return Ok(Some(
            text[i..].find('\n').map(|n| i + n + 1).unwrap_or(b.len()),
        ));
    }
    if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
        return match text[i + 2..].find("*/") {
            Some(n) => Ok(Some(i + 2 + n + 2)),
            None => Err(unterminated(text, i, "comment")),
        };
    }
    Ok(None)
}

/// Skips the body of `${…}`; `i` is just after the `{`.
fn skip_interp(text: &str, mut i: usize) -> Result<usize, String> {
    let b = text.as_bytes();
    let start = i;
    let mut depth = 1;
    while i < b.len() {
        if let Some(n) = skip_comment(text, i)? {
            i = n;
            continue;
        }
        match b[i] {
            b'"' => i = skip_dq(text, i)?,
            b'\'' if b.get(i + 1) == Some(&b'\'') => i = skip_ind(text, i)?,
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => i += 1,
        }
    }
    Err(unterminated(text, start, "interpolation"))
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'\'' | b'-')
}

fn is_path(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+' | b'/')
}

fn lex(text: &str) -> Result<Vec<Tok>, String> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if let Some(n) = skip_comment(text, i)? {
            i = n;
            continue;
        }
        let start = i;
        let rest = &b[i..];
        let kind = if c == b'"' {
            i = skip_dq(text, i)?;
            Kind::Str
        } else if rest.starts_with(b"''") {
            i = skip_ind(text, i)?;
            Kind::Str
        } else if rest.starts_with(b"${") {
            i += 2;
            Kind::Open(b'{')
        } else if rest.starts_with(b"./") || rest.starts_with(b"../") || rest.starts_with(b"~/") {
            while i < b.len() && (is_path(b[i]) || b[i] == b'~') {
                i += 1;
            }
            Kind::Path
        } else if is_ident_start(c) {
            while i < b.len() && is_ident(b[i]) {
                i += 1;
            }
            Kind::Ident
        } else if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
            Kind::Other
        } else if rest.starts_with(b"==")
            || rest.starts_with(b"!=")
            || rest.starts_with(b"<=")
            || rest.starts_with(b">=")
            || rest.starts_with(b"//")
            || rest.starts_with(b"->")
            || rest.starts_with(b"++")
        {
            i += 2;
            Kind::Other
        } else {
            i += 1;
            match c {
                b'{' | b'[' | b'(' => Kind::Open(c),
                b'}' | b']' | b')' => Kind::Close(c),
                b';' => Kind::Semi,
                b'=' => Kind::Eq,
                b'.' => Kind::Dot,
                b':' => Kind::Colon,
                b'@' => Kind::At,
                b',' => Kind::Comma,
                _ => {
                    // Skip the rest of a multi-byte character.
                    while i < b.len() && (b[i] & 0xC0) == 0x80 {
                        i += 1;
                    }
                    Kind::Other
                }
            }
        };
        out.push(Tok {
            kind,
            start,
            end: i,
        });
    }
    Ok(out)
}

/// One parsed file: its text and tokens.
struct Doc<'a> {
    text: &'a str,
    toks: Vec<Tok>,
}

/// One `path = value;` binding of an attribute set (token indices).
struct Binding {
    /// Attribute names; `None` for a name computed with `${…}`.
    path: Vec<Option<String>>,
    first: usize,
    eq: usize,
    semi: usize,
}

/// Where the module's attribute set and function arguments are.
struct Shape {
    /// Token range of `{ … }` in `{ … }:` or `{ … } @ x:` / `x @ { … }:`.
    formals: Option<(usize, usize)>,
    /// True when the file starts with `x:`.
    plain_arg: bool,
    body: (usize, usize),
}

impl<'a> Doc<'a> {
    fn new(text: &'a str) -> Result<Self, String> {
        Ok(Self {
            text,
            toks: lex(text)?,
        })
    }

    fn s(&self, i: usize) -> &'a str {
        let t = self.toks[i];
        &self.text[t.start..t.end]
    }

    fn kind(&self, i: usize) -> Option<Kind> {
        self.toks.get(i).map(|t| t.kind)
    }

    fn is_word(&self, i: usize, w: &str) -> bool {
        self.kind(i) == Some(Kind::Ident) && self.s(i) == w
    }

    fn line(&self, i: usize) -> usize {
        self.toks.get(i).map_or(0, |t| line_of(self.text, t.start))
    }

    /// Index of the bracket that closes the one at `i`.
    fn matching(&self, i: usize) -> Result<usize, String> {
        let mut depth = 0usize;
        for k in i..self.toks.len() {
            match self.toks[k].kind {
                Kind::Open(_) => depth += 1,
                Kind::Close(_) => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        let want = match self.toks[i].kind {
                            Kind::Open(b'{') => b'}',
                            Kind::Open(b'[') => b']',
                            _ => b')',
                        };
                        if self.toks[k].kind != Kind::Close(want) {
                            return Err(format!("mismatched bracket on line {}", self.line(k)));
                        }
                        return Ok(k);
                    }
                }
                _ => {}
            }
        }
        Err(format!("unclosed bracket from line {}", self.line(i)))
    }

    fn shape(&self) -> Result<Shape, String> {
        let unsupported =
            || "the file is not of the form `{ … }: { … }`; the panel cannot edit it".to_owned();
        let mut pos = 0;
        let mut formals = None;
        let mut plain_arg = false;
        match self.kind(0) {
            Some(Kind::Open(b'{')) => {
                let j = self.matching(0)?;
                match self.kind(j + 1) {
                    Some(Kind::Colon) => {
                        formals = Some((0, j));
                        pos = j + 2;
                    }
                    Some(Kind::At)
                        if self.kind(j + 2) == Some(Kind::Ident)
                            && self.kind(j + 3) == Some(Kind::Colon) =>
                    {
                        formals = Some((0, j));
                        pos = j + 4;
                    }
                    _ => {}
                }
            }
            Some(Kind::Ident) => match (self.kind(1), self.kind(2)) {
                (Some(Kind::Colon), _) => {
                    plain_arg = true;
                    pos = 2;
                }
                (Some(Kind::At), Some(Kind::Open(b'{'))) => {
                    let j = self.matching(2)?;
                    if self.kind(j + 1) != Some(Kind::Colon) {
                        return Err(unsupported());
                    }
                    formals = Some((2, j));
                    pos = j + 2;
                }
                _ => return Err(unsupported()),
            },
            _ => return Err(unsupported()),
        }
        if self.is_word(pos, "let") {
            let mut lets = 0usize;
            let mut k = pos;
            loop {
                match self.kind(k) {
                    None => return Err(unsupported()),
                    Some(Kind::Open(_)) => k = self.matching(k)?,
                    Some(Kind::Ident) if self.s(k) == "let" => lets += 1,
                    Some(Kind::Ident) if self.s(k) == "in" => {
                        lets -= 1;
                        if lets == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                k += 1;
            }
            pos = k + 1;
        }
        if self.is_word(pos, "rec") {
            pos += 1;
        }
        if self.kind(pos) != Some(Kind::Open(b'{')) {
            return Err(unsupported());
        }
        let end = self.matching(pos)?;
        if end + 1 != self.toks.len() {
            return Err(unsupported());
        }
        Ok(Shape {
            formals,
            plain_arg,
            body: (pos, end),
        })
    }

    /// The name an attribute token stands for, if it is a plain name.
    fn attr_name(&self, i: usize) -> Option<String> {
        let s = self.s(i);
        match self.toks[i].kind {
            Kind::Ident => Some(s.to_owned()),
            Kind::Str if s.starts_with('"') && !s.contains("${") && !s.contains('\\') => {
                Some(s[1..s.len() - 1].to_owned())
            }
            _ => None,
        }
    }

    /// The bindings between the braces at `open` and `close`.
    fn bindings(&self, open: usize, close: usize) -> Result<Vec<Binding>, String> {
        let bad = |k: usize| format!("cannot read the binding on line {}", self.line(k));
        let mut out = Vec::new();
        let mut i = open + 1;
        while i < close {
            if self.is_word(i, "inherit") {
                let mut k = i + 1;
                while k < close && self.kind(k) != Some(Kind::Semi) {
                    if let Some(Kind::Open(_)) = self.kind(k) {
                        k = self.matching(k)?;
                    }
                    k += 1;
                }
                i = k + 1;
                continue;
            }
            let first = i;
            let mut path = Vec::new();
            loop {
                match self.kind(i) {
                    Some(Kind::Ident) | Some(Kind::Str) => {
                        path.push(self.attr_name(i));
                        i += 1;
                    }
                    Some(Kind::Open(b'{')) if self.s(i) == "${" => {
                        path.push(None);
                        i = self.matching(i)? + 1;
                    }
                    _ => return Err(bad(i)),
                }
                match self.kind(i) {
                    Some(Kind::Dot) => i += 1,
                    Some(Kind::Eq) => break,
                    _ => return Err(bad(i)),
                }
            }
            let eq = i;
            let semi = self.value_end(eq + 1, close)?;
            out.push(Binding {
                path,
                first,
                eq,
                semi,
            });
            i = semi + 1;
        }
        Ok(out)
    }

    /// The `;` that ends the value starting at `i`.
    fn value_end(&self, mut i: usize, close: usize) -> Result<usize, String> {
        let start = i;
        let (mut lets, mut pending) = (0usize, 0usize);
        while i < close {
            match self.kind(i) {
                Some(Kind::Open(_)) => i = self.matching(i)?,
                Some(Kind::Ident) => match self.s(i) {
                    "let" => lets += 1,
                    "in" => lets = lets.saturating_sub(1),
                    "with" | "assert" => pending += 1,
                    _ => {}
                },
                Some(Kind::Semi) => {
                    if lets == 0 && pending == 0 {
                        return Ok(i);
                    }
                    if lets == 0 {
                        pending -= 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        Err(format!(
            "the binding on line {} has no closing `;`",
            self.line(start)
        ))
    }

    /// Spaces before the token at `i` on its line, when it starts the line.
    fn indent_of(&self, i: usize) -> Option<&'a str> {
        let start = self.toks[i].start;
        let line_start = self.text[..start].rfind('\n').map_or(0, |n| n + 1);
        let lead = &self.text[line_start..start];
        lead.chars().all(|c| c == ' ' || c == '\t').then_some(lead)
    }
}

/// `path` as Nix: plain names bare, anything else quoted.
fn render_path(path: &[&str]) -> String {
    path.iter()
        .map(|p| {
            let keyword = matches!(
                *p,
                "if" | "then"
                    | "else"
                    | "let"
                    | "in"
                    | "with"
                    | "rec"
                    | "inherit"
                    | "assert"
                    | "or"
            );
            let plain = p.bytes().next().is_some_and(is_ident_start) && p.bytes().all(is_ident);
            if plain && !keyword {
                (*p).to_owned()
            } else {
                string(p)
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// A Nix string literal for `s`.
pub fn string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '$' if chars.peek() == Some(&'{') => out.push_str("\\$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `value` with its second and later lines moved right by `indent`.
fn reindent(value: &str, indent: &str) -> String {
    value.replace('\n', &format!("\n{indent}"))
}

/// Inserts `line` (without a final newline) as the last entry before the
/// closing bracket at token `close`, indented like `sibling` or one step past
/// the bracket.
fn insert_before_close(doc: &Doc<'_>, close: usize, sibling: Option<usize>, line: &str) -> String {
    let text = doc.text;
    let at = doc.toks[close].start;
    match doc.indent_of(close) {
        Some(close_indent) => {
            let indent = sibling
                .and_then(|s| doc.indent_of(s))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{close_indent}  "));
            let line_start = at - close_indent.len();
            format!(
                "{}{indent}{}\n{}",
                &text[..line_start],
                reindent(line, &indent),
                &text[line_start..]
            )
        }
        None => {
            let before = text[..at].trim_end_matches([' ', '\t']);
            format!("{before} {line} {}", &text[at..])
        }
    }
}

/// Sets `path` to `value` (Nix source) in the module's attribute set: replaces
/// the value where the path is already bound, else adds a binding, inside an
/// attribute set already bound to a prefix of the path when there is one.
pub fn set(text: &str, path: &[&str], value: &str) -> Result<String, String> {
    let doc = Doc::new(text)?;
    let shape = doc.shape()?;
    set_in(&doc, shape.body, path, value)
}

fn set_in(
    doc: &Doc<'_>,
    body: (usize, usize),
    path: &[&str],
    value: &str,
) -> Result<String, String> {
    let text = doc.text;
    let binds = doc.bindings(body.0, body.1)?;
    for b in &binds {
        let n = b.path.len().min(path.len());
        let same = b.path[..n]
            .iter()
            .zip(&path[..n])
            .all(|(a, p)| a.as_deref() == Some(*p));
        if !same {
            continue;
        }
        let name = b
            .path
            .iter()
            .map(|p| p.as_deref().unwrap_or("${…}"))
            .collect::<Vec<_>>()
            .join(".");
        if b.path.len() == path.len() {
            let from = doc.toks[b.eq].end;
            let to = doc.toks[b.semi].start;
            let value = reindent(value, doc.indent_of(b.first).unwrap_or(""));
            return Ok(format!("{} {value}{}", &text[..from], &text[to..]));
        }
        if b.path.len() > path.len() {
            return Err(format!(
                "line {} sets {name} on its own; change or remove it by hand",
                doc.line(b.first)
            ));
        }
        // A prefix: go into its attribute set when it is written out.
        let mut v = b.eq + 1;
        if doc.is_word(v, "rec") {
            v += 1;
        }
        if doc.kind(v) == Some(Kind::Open(b'{')) && doc.matching(v)? + 1 == b.semi {
            return set_in(doc, (v, b.semi - 1), &path[n..], value);
        }
        return Err(format!(
            "line {} sets {name} to an expression the panel cannot edit",
            doc.line(b.first)
        ));
    }
    let line = format!("{} = {value};", render_path(path));
    Ok(insert_before_close(
        doc,
        body.1,
        binds.first().map(|b| b.first),
        &line,
    ))
}

/// Makes sure the module function takes `lib`.
pub fn ensure_lib(text: &str) -> Result<String, String> {
    let doc = Doc::new(text)?;
    let shape = doc.shape()?;
    if shape.plain_arg {
        return Err("the file takes its arguments as one name; add `lib` by hand".into());
    }
    let Some((open, close)) = shape.formals else {
        let at = doc.toks[shape.body.0].start;
        return Ok(format!("{}{{ lib, ... }}:\n{}", &text[..at], &text[at..]));
    };
    // Formal names sit right after `{` or a `,`.
    let has = (open + 1..close).any(|k| {
        doc.is_word(k, "lib") && matches!(doc.kind(k - 1), Some(Kind::Open(_)) | Some(Kind::Comma))
    });
    if has {
        return Ok(text.to_owned());
    }
    let at = doc.toks[open].end;
    let insert = if open + 1 == close {
        " lib, ... "
    } else {
        " lib,"
    };
    Ok(format!("{}{insert}{}", &text[..at], &text[at..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPT: &str = "sketch.vpn.killSwitch";

    /// Checks the text with `nix-instantiate --parse` where Nix is installed.
    fn assert_parses(text: &str) {
        let dir = std::env::temp_dir().join(format!("sketch-hostnix-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("{}.nix", text.len()));
        if std::fs::write(&file, text).is_err() {
            return;
        }
        let out = std::process::Command::new("nix-instantiate")
            .arg("--parse")
            .arg(&file)
            .output();
        let _ = std::fs::remove_file(&file);
        match out {
            Ok(o) => assert!(
                o.status.success(),
                "not valid Nix:\n{text}\n{}",
                String::from_utf8_lossy(&o.stderr)
            ),
            Err(_) => eprintln!("nix-instantiate not found; syntax not checked"),
        }
    }

    #[test]
    fn creates_a_new_file() {
        let out = set_bool("", OPT, true).unwrap_or_default();
        assert!(out.contains("  sketch.vpn.killSwitch = true;\n}"), "{out}");
        assert_eq!(get_bool(&out, OPT), Some(true));
        assert_parses(&out);
    }

    #[test]
    fn changes_the_value_in_place_and_keeps_the_rest() {
        let text = "{ pkgs, ... }:\n{\n  # kill switch below\n  services.foo.enable = true;\n  sketch.vpn.killSwitch = true; # chosen at install\n  environment.etc.\"x\".text = ''\n    } not code\n  '';\n}\n";
        let out = set_bool(text, OPT, false).unwrap_or_default();
        assert_eq!(
            out,
            text.replace("killSwitch = true;", "killSwitch = false;")
        );
        assert_eq!(get_bool(&out, OPT), Some(false));
        assert_parses(&out);
    }

    #[test]
    fn adds_the_line_before_the_closing_brace() {
        let text = "{ ... }:\n{\n  services.foo.enable = true;\n  # sketch.vpn.killSwitch = true;\n  x = \"}\";\n} # end\n";
        let out = set_bool(text, OPT, true).unwrap_or_default();
        assert_eq!(
            out,
            "{ ... }:\n{\n  services.foo.enable = true;\n  # sketch.vpn.killSwitch = true;\n  x = \"}\";\n  sketch.vpn.killSwitch = true;\n} # end\n"
        );
        assert_parses(&out);
    }

    #[test]
    fn adds_to_a_one_line_set() {
        let out = set_bool("{ a = 1; }", OPT, false).unwrap_or_default();
        assert_eq!(out, "{ a = 1; sketch.vpn.killSwitch = false; }");
        assert_parses(&out);
    }

    #[test]
    fn refuses_forms_it_does_not_write() {
        assert!(set_bool("{ sketch.vpn = { killSwitch = true; }; }", OPT, false).is_err());
        assert!(set_bool("{ sketch.vpn.killSwitch = lib.mkForce true; }", OPT, false).is_err());
        assert!(
            set_bool(
                "{\n  sketch.vpn.killSwitch = true;\n  sketch.vpn.killSwitch = false;\n}",
                OPT,
                true
            )
            .is_err()
        );
        assert!(set_bool("# only a comment\n", OPT, true).is_err());
    }
}

#[cfg(test)]
mod edit_tests {
    use super::*;

    const KEEP: &[&str] = &["sketch", "snapshots", "keep"];

    #[test]
    fn adds_to_a_new_file() {
        let out = set(
            &ensure_lib(TEMPLATE).unwrap_or_default(),
            KEEP,
            "lib.mkForce { hourly = 24; }",
        )
        .unwrap_or_default();
        assert!(out.ends_with(
            "{ lib, ... }:\n{\n  sketch.snapshots.keep = lib.mkForce { hourly = 24; };\n}\n"
        ));
    }

    #[test]
    fn replaces_and_keeps_everything_else() {
        let src = "{ lib, ... }:\n{\n  # mine\n  networking.firewall.enable = true;\n  sketch.snapshots.keep = { hourly = 1; }; # old\n  x = \"a;b}\";\n}\n";
        let out = set(src, KEEP, "{ hourly = 2; }").unwrap_or_default();
        assert_eq!(
            out,
            src.replace("{ hourly = 1; }", "{ hourly = 2; }"),
            "only the value changes"
        );
    }

    #[test]
    fn goes_into_nested_sets_and_quoted_names() {
        let src =
            "{ ... }:\n{\n  services.\"sketch-backup\" = {\n    targets.nas.keep = [ ];\n  };\n}\n";
        let out = set(
            src,
            &["services", "sketch-backup", "targets", "nas", "keep"],
            "[ \"--keep-daily 3\" ]",
        )
        .unwrap_or_default();
        assert!(out.contains("targets.nas.keep = [ \"--keep-daily 3\" ];"));
        let out = set(
            src,
            &["services", "sketch-backup", "targets", "usb", "keep"],
            "[ ]",
        )
        .unwrap_or_default();
        assert!(out.contains("    targets.nas.keep = [ ];\n    targets.usb.keep = [ ];\n  };"));
    }

    #[test]
    fn skips_strings_comments_and_let() {
        let src = "{ lib, ... }:\nlet\n  a = ''\n    }} ''${x} '''\n  '';\nin\n{\n  /* sketch.snapshots.keep = 1; */\n  y = let z = \"${a + \"}\"}\"; in z;\n  w = with lib; assert true; 1;\n}\n";
        let out = set(src, KEEP, "{ }").unwrap_or_default();
        assert!(
            out.ends_with("  w = with lib; assert true; 1;\n  sketch.snapshots.keep = { };\n}\n")
        );
    }

    #[test]
    fn refuses_what_it_cannot_edit() {
        assert!(
            set(
                "{ ... }: { sketch.snapshots.keep.hourly = 3; }",
                KEEP,
                "{ }"
            )
            .is_err()
        );
        assert!(set("{ ... }: { sketch = lib.mkIf true { }; }", KEEP, "{ }").is_err());
        assert!(set("{ ... }: lib.mkMerge [ ]", KEEP, "{ }").is_err());
        assert!(set("{ ... }: { a = \"open; }", KEEP, "{ }").is_err());
        assert!(set("{ ... }: { a = 1 }", KEEP, "{ }").is_err());
    }

    #[test]
    fn indents_values_of_several_lines() {
        let out = set("{ ... }:\n{\n}\n", &["t"], "{\n  a = 1;\n}").unwrap_or_default();
        assert!(out.ends_with("{\n  t = {\n    a = 1;\n  };\n}\n"));
        let again = set(&out, &["t"], "{\n  a = 2;\n}").unwrap_or_default();
        assert_eq!(again, out.replace("a = 1", "a = 2"));
    }

    #[test]
    fn one_line_sets() {
        let out = set("{ config, ... }: { a = 1; }", &["b"], "2").unwrap_or_default();
        assert_eq!(out, "{ config, ... }: { a = 1; b = 2; }");
    }

    #[test]
    fn adds_lib_once() {
        assert_eq!(
            ensure_lib("{ config, ... }:\n{ }").unwrap_or_default(),
            "{ lib, config, ... }:\n{ }"
        );
        let has = "{ pkgs, lib ? null, ... }: { }";
        assert_eq!(ensure_lib(has).unwrap_or_default(), has);
        assert_eq!(
            ensure_lib("# c\n{ a = 1; }").unwrap_or_default(),
            "# c\n{ lib, ... }:\n{ a = 1; }"
        );
        assert!(ensure_lib("args: { }").is_err());
    }

    #[test]
    fn quotes_strings() {
        assert_eq!(string("a\"b\\c${d}$e"), "\"a\\\"b\\\\c\\${d}$e\"");
    }
}
