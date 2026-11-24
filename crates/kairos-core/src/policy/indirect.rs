//! The ways risky things are done indirectly: code passed on the command
//! line, encoded commands, scripts the task wrote itself, download-and-run,
//! obfuscation, git, archives and moves, credential stores, background
//! processes.
//!
//! The philosophy: unknown is not safe. A command is only let through when it
//! is read and nothing in it is risky; inline code that cannot be read with
//! confidence asks, and anything that looks built to hide what it does asks
//! under its own reason (`Concern::Obfuscated`) that no rule can cover. This
//! is still pattern matching on text, so a determined attacker can get past
//! it; it removes the common indirect routes, and `kairos_tools::trust` and
//! process isolation cover some of what it cannot.

use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use base64::Engine;
use regex::Regex;

use super::ReviewContext;
use crate::config::ApprovalCategory;

/// Why a command needs approval beyond the kinds the settings choose. These
/// always ask, whatever the settings say, and no rule or allowance covers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Concern {
    /// It touches Kairos's own state, files or local API.
    Protected,
    /// It looks built to hide what it does (decode-then-run, built-up names).
    Obfuscated,
    /// Code on the command line that could not be read with confidence.
    InlineCode,
    /// A script the task wrote that could not be read, or is written and run at once.
    Script,
    /// Downloads code and runs it.
    DownloadRun,
    /// Extracts or moves files to somewhere outside the working folder.
    OutsideWrite,
    /// Reaches a credential store or a browser profile.
    Credentials,
}

impl Concern {
    /// The reason text sent with the approval request (the UI translates it).
    pub fn reason(self) -> &'static str {
        match self {
            Self::Protected => "touches Kairos's own state",
            Self::Obfuscated => "obfuscated command",
            Self::InlineCode => "inline code that cannot be checked",
            Self::Script => "script that cannot be checked",
            Self::DownloadRun => "downloads and runs code",
            Self::OutsideWrite => "writes outside the working folder",
            Self::Credentials => "credential store or browser profile",
        }
    }
}

/// What a scan found, merged across everything the command contains.
#[derive(Debug, Default)]
pub(super) struct Found {
    pub categories: Vec<ApprovalCategory>,
    pub concerns: Vec<Concern>,
}

impl Found {
    pub fn category(&mut self, category: ApprovalCategory) {
        if !self.categories.contains(&category) {
            self.categories.push(category);
        }
    }

    pub fn concern(&mut self, concern: Concern) {
        if !self.concerns.contains(&concern) {
            self.concerns.push(concern);
        }
    }

    fn clean(&self) -> bool {
        self.categories.is_empty() && self.concerns.is_empty()
    }
}

/// How many levels of code inside code are read.
const MAX_DEPTH: usize = 4;
/// Most bytes of a script file that are read.
const MAX_SCRIPT_BYTES: u64 = 256 * 1024;
/// A file counts as written in this run when it changed since then, give or take this.
const CLOCK_SLACK: Duration = Duration::from_secs(2);

macro_rules! re {
    ($pattern:expr) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("valid pattern"));
        &*RE
    }};
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Python,
    Node,
    PowerShell,
    Shell,
    Batch,
    Ruby,
    Perl,
    Php,
}

fn lang_of_extension(path: &str) -> Option<Lang> {
    let extension = path.rsplit_once('.')?.1.to_lowercase();
    Some(match extension.as_str() {
        "py" | "pyw" => Lang::Python,
        "js" | "mjs" | "cjs" | "ts" | "mts" => Lang::Node,
        "ps1" | "psm1" => Lang::PowerShell,
        "sh" | "bash" | "zsh" => Lang::Shell,
        "bat" | "cmd" => Lang::Batch,
        "rb" => Lang::Ruby,
        "pl" | "pm" => Lang::Perl,
        "php" => Lang::Php,
        _ => return None,
    })
}

fn lang_of_program(program: &str) -> Option<Lang> {
    Some(match program {
        "python" | "python2" | "python3" | "py" | "pythonw" | "pypy" | "pypy3" => Lang::Python,
        p if p.starts_with("python3.") => Lang::Python,
        "node" | "nodejs" | "bun" | "deno" | "tsx" | "ts-node" => Lang::Node,
        "powershell" | "pwsh" | "powershell_ise" => Lang::PowerShell,
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => Lang::Shell,
        "cmd" => Lang::Batch,
        "ruby" | "irb" => Lang::Ruby,
        "perl" => Lang::Perl,
        "php" => Lang::Php,
        _ => return None,
    })
}

/// Programs that run another program given after their own options.
const WRAPPERS: &[&str] = &[
    "sudo",
    "env",
    "time",
    "timeout",
    "nohup",
    "nice",
    "ionice",
    "command",
    "exec",
    "stdbuf",
    "caffeinate",
    "setsid",
    "chrt",
    "call",
    "start",
];
/// Package runners: `uv run x.py`, `npx tool`, `poetry run python x.py`.
const RUNNERS: &[&str] = &["uv", "poetry", "pipenv", "npx", "pnpm", "yarn", "bun", "dotnet", "rye"];

/// Reads the whole command (and everything inside it) into `found`.
pub(super) fn scan(command: &str, ctx: &ReviewContext<'_>, depth: usize, found: &mut Found) {
    if depth > MAX_DEPTH {
        found.concern(Concern::Obfuscated);
        return;
    }
    // Code inside code is read like a command of its own.
    for category in super::classify_base(command) {
        found.category(category);
    }
    let (rest, heredocs) = split_heredocs(command);
    text_patterns(&rest, found);
    for inner in substitutions(&rest) {
        scan(&inner, ctx, depth + 1, found);
    }
    let segments = split_commands(&rest);
    for (index, segment) in segments.iter().enumerate() {
        let previous = index.checked_sub(1).and_then(|i| segments.get(i));
        analyze_segment(segment, previous, &rest, ctx, depth, found);
    }
    for (line, body) in heredocs {
        let words = words_of(&line);
        let core = strip_wrappers(&words);
        let program = core.first().map(|w| program_name(&w.1)).unwrap_or_default();
        match lang_of_program(&program) {
            Some(Lang::Shell | Lang::Batch | Lang::PowerShell) => {
                scan(&body, ctx, depth + 1, found)
            }
            Some(lang) => scan_code(lang, &body, ctx, depth + 1, found),
            None => {}
        }
    }
    background_and_startup(&rest, found);
    credential_places(&rest, found);
    if !ctx.workdir.as_os_str().is_empty() {
        outside_writes(&segments, ctx.workdir, found);
    }
    if !found.concerns.contains(&Concern::InlineCode) {
        // Variables or substitutions as the program cannot be read.
        for segment in &segments {
            let words = words_of(&segment.text);
            let core = strip_wrappers(&words);
            if let Some((raw, _)) = core.first()
                && raw.starts_with('$')
                && !raw.starts_with("$(")
                && !raw.starts_with("$env:")
                && !raw.starts_with("$null")
            {
                found.concern(Concern::InlineCode);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Splitting a command into pieces
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Join {
    First,
    Sequence,
    Pipe,
}

#[derive(Debug, Clone)]
struct Segment {
    join: Join,
    text: String,
}

/// Splits on `;`, `&&`, `||`, `|`, `&` and line breaks outside quotes.
fn split_commands(text: &str) -> Vec<Segment> {
    let chars: Vec<char> = text.chars().collect();
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut join = Join::First;
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    let mut i = 0;
    let flush = |current: &mut String, join: Join, segments: &mut Vec<Segment>| {
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            segments.push(Segment { join, text: trimmed.to_owned() });
        }
        current.clear();
    };
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                current.push(c);
                if q == '"' && (c == '\\' || c == '`') && i + 1 < chars.len() {
                    current.push(chars[i + 1]);
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    current.push(c);
                }
                '(' | '{' | '[' => {
                    depth += 1;
                    current.push(c);
                }
                ')' | '}' | ']' => {
                    depth = depth.saturating_sub(1);
                    current.push(c);
                }
                ';' | '\n' | '\r' if depth == 0 => {
                    flush(&mut current, join, &mut segments);
                    join = Join::Sequence;
                }
                '|' if depth == 0 => {
                    let double = chars.get(i + 1) == Some(&'|');
                    flush(&mut current, join, &mut segments);
                    join = if double { Join::Sequence } else { Join::Pipe };
                    if double {
                        i += 1;
                    }
                }
                '&' if depth == 0 => {
                    let after = chars.get(i + 1).copied();
                    let before = current.trim_end().chars().last();
                    if after == Some('&') {
                        flush(&mut current, join, &mut segments);
                        join = Join::Sequence;
                        i += 1;
                    } else if current.trim().is_empty()
                        || before == Some('>')
                        || after == Some('>')
                        || after == Some('1')
                        || after == Some('2')
                    {
                        // The call operator `& .\x.ps1`, or a redirect such as `2>&1`.
                        current.push(c);
                    } else {
                        flush(&mut current, join, &mut segments);
                        join = Join::Sequence;
                    }
                }
                _ => current.push(c),
            },
        }
        i += 1;
    }
    flush(&mut current, join, &mut segments);
    segments
}

/// `(raw, unquoted)` words of one command.
type Word = (String, String);

fn words_of(segment: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut raw = String::new();
    let mut plain = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                raw.push(c);
                if q == '"' && (c == '\\' || c == '`') && matches!(chars.peek(), Some('"')) {
                    plain.push('"');
                    raw.push('"');
                    chars.next();
                } else if c == q {
                    quote = None;
                } else {
                    plain.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    started = true;
                    raw.push(c);
                }
                c if c.is_whitespace() => {
                    if started {
                        words.push((std::mem::take(&mut raw), std::mem::take(&mut plain)));
                        started = false;
                    }
                }
                _ => {
                    raw.push(c);
                    plain.push(c);
                    started = true;
                }
            },
        }
    }
    if started {
        words.push((raw, plain));
    }
    words
}

/// Options of a wrapper program that take a value.
fn wrapper_value_flags(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "sudo" | "doas" => &["-u", "-g", "-h", "-p", "-C", "-T", "-R", "-D"],
        "nice" => &["-n"],
        "ionice" => &["-c", "-n", "-p"],
        "env" => &["-u", "-C", "-S"],
        _ => &[],
    }
}

/// The words of a command without leading assignments and wrapper programs.
fn strip_wrappers(words: &[Word]) -> &[Word] {
    let mut at = 0;
    loop {
        let Some((_, word)) = words.get(at) else { return &words[words.len()..] };
        let lower = program_name(word);
        let assignment = word.contains('=')
            && !word.starts_with(['-', '/', '.', '~'])
            && word.split('=').next().is_some_and(|name| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
        if assignment || word == "&" {
            at += 1;
        } else if WRAPPERS.contains(&lower.as_str()) {
            at += 1;
            let value_flags = wrapper_value_flags(&lower);
            while let Some((_, next)) = words.get(at) {
                if next.starts_with('-') {
                    at += 1 + usize::from(value_flags.contains(&next.as_str()));
                } else if lower == "timeout"
                    && next.chars().next().is_some_and(|c| c.is_ascii_digit())
                {
                    at += 1;
                } else {
                    break;
                }
            }
        } else {
            return &words[at.min(words.len())..];
        }
    }
}

/// Lowercase file name without a folder or `.exe`.
fn program_name(word: &str) -> String {
    let lower = word.to_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    base.strip_suffix(".exe").unwrap_or(base).to_owned()
}

/// Splits `<<WORD` bodies off a command: the text without them, and each
/// body with the line that starts it.
fn split_heredocs(command: &str) -> (String, Vec<(String, String)>) {
    if !command.contains("<<") {
        return (command.to_owned(), Vec::new());
    }
    let marker = re!(r#"<<-?\s*(['"]?)([A-Za-z_][A-Za-z0-9_]*)['"]?"#);
    let lines: Vec<&str> = command.lines().collect();
    let mut rest = Vec::new();
    let mut bodies = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        rest.push(line);
        i += 1;
        if let Some(found) = marker.captures(line) {
            let word = found[2].to_owned();
            let mut body = Vec::new();
            while i < lines.len() && lines[i].trim() != word {
                body.push(lines[i]);
                i += 1;
            }
            i += 1;
            bodies.push((line.to_owned(), body.join("\n")));
        }
    }
    (rest.join("\n"), bodies)
}

/// The text inside `$( ... )`, `<( ... )` and `` `...` `` (quotes are not tracked).
fn substitutions(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut found = Vec::new();
    let mut i = 0;
    let mut in_single = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            in_single = !in_single;
        } else if !in_single && matches!(c, '$' | '<' | '>') && chars.get(i + 1) == Some(&'(') {
            let mut depth = 1;
            let mut j = i + 2;
            while j < chars.len() && depth > 0 {
                match chars[j] {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            let end = if depth == 0 { j - 1 } else { j };
            found.push(chars[i + 2..end].iter().collect());
            i += 1;
            continue;
        } else if !in_single
            && c == '`'
            && let Some(len) = chars[i + 1..].iter().position(|&x| x == '`')
        {
            found.push(chars[i + 1..i + 1 + len].iter().collect());
            i += len + 2;
            continue;
        }
        i += 1;
    }
    found
}

// ---------------------------------------------------------------------------
// One command
// ---------------------------------------------------------------------------

fn analyze_segment(
    segment: &Segment,
    previous: Option<&Segment>,
    whole: &str,
    ctx: &ReviewContext<'_>,
    depth: usize,
    found: &mut Found,
) {
    let words = words_of(&segment.text);
    let core = strip_wrappers(&words);
    let Some((raw_program, program_word)) = core.first() else { return };
    let program = program_name(program_word);
    let args = &core[1..];

    // `echo "code" | python`: the text on the left is the program.
    if segment.join == Join::Pipe
        && let Some(lang) = lang_of_program(&program)
        && !args.iter().any(|(_, w)| lang_of_extension(w).is_some())
        && !args.iter().any(|(_, w)| matches!(w.as_str(), "-c" | "-e" | "-command" | "-Command"))
    {
        found.concern(Concern::InlineCode);
        if let Some(previous) = previous {
            match lang {
                Lang::Shell | Lang::Batch | Lang::PowerShell => {
                    scan(&previous.text, ctx, depth + 1, found)
                }
                other => scan_code(other, &previous.text, ctx, depth + 1, found),
            }
        }
    }
    if segment.join == Join::Pipe && matches!(program.as_str(), "iex" | "invoke-expression") {
        found.concern(Concern::InlineCode);
        if let Some(previous) = previous {
            let lower = previous.text.to_lowercase();
            if lower.contains("base64") || re!(r"(?i)\s-e(nc\w*)?\s").is_match(&lower) {
                found.concern(Concern::Obfuscated);
            }
            scan(&previous.text, ctx, depth + 1, found);
        }
    }

    obfuscated_program(raw_program, &program, found);
    inline_code(&program, args, ctx, depth, found);
    scripts(core, &program, args, whole, ctx, depth, found);
    match program.as_str() {
        "git" => git(args, found),
        "eval" => eval(args, found),
        "invoke-expression" | "iex" => {
            found.concern(Concern::InlineCode);
            if let Some((_, text)) = args.first() {
                scan(text, ctx, depth + 1, found);
            }
        }
        _ => {}
    }
    publishing(&program, args, found);
}

/// `r''m`, `r\m`, `R`emove-Item`, `d^el`: a risky program written so that its
/// name does not appear in the text.
fn obfuscated_program(raw: &str, program: &str, found: &mut Found) {
    let looks_like_path = raw.contains('/') || raw.starts_with('.') || raw.contains(":\\");
    let disguised = !looks_like_path && raw.contains(['\'', '"', '\\', '^', '`']);
    if !disguised {
        return;
    }
    let plain: String =
        raw.chars().filter(|c| !matches!(c, '\'' | '"' | '\\' | '^' | '`')).collect();
    let plain = plain.to_lowercase();
    let plain = plain.strip_suffix(".exe").unwrap_or(&plain);
    if super::DELETE_PROGRAMS.contains(&plain)
        || super::SEND_PROGRAMS.contains(&plain)
        || super::SYSTEM_PROGRAMS.contains(&plain)
        || super::HTTP_PROGRAMS.contains(&plain)
        || matches!(plain, "iex" | "invoke-expression" | "powershell" | "pwsh" | "cmd" | "bash")
    {
        found.concern(Concern::Obfuscated);
        let _ = program;
        for category in super::classify_base(plain) {
            found.category(category);
        }
    }
}

fn eval(args: &[Word], found: &mut Found) {
    let text = args.iter().map(|(_, w)| w.as_str()).collect::<Vec<_>>().join(" ").to_lowercase();
    let hides = ["base64", "printf", "rev ", "| tr", "\\x", "${!", "$(echo", "xxd", "openssl"]
        .iter()
        .any(|needle| text.contains(needle));
    found.concern(if hides { Concern::Obfuscated } else { Concern::InlineCode });
}

// ---------------------------------------------------------------------------
// Inline code
// ---------------------------------------------------------------------------

fn inline_code(
    program: &str,
    args: &[Word],
    ctx: &ReviewContext<'_>,
    depth: usize,
    found: &mut Found,
) {
    let value_after = |flags: &[&str]| -> Option<String> {
        let at = args.iter().position(|(_, w)| flags.contains(&w.to_lowercase().as_str()))?;
        args.get(at + 1).map(|(_, w)| w.clone())
    };
    let Some(lang) = lang_of_program(program) else {
        if program == "wsl" {
            wsl_command(args, ctx, depth, found);
        }
        return;
    };
    match lang {
        Lang::Python | Lang::Node | Lang::Ruby | Lang::Perl | Lang::Php => {
            let flags: &[&str] = match lang {
                Lang::Python => &["-c"],
                Lang::Node => &["-e", "--eval", "-p", "--print"],
                Lang::Ruby => &["-e"],
                Lang::Perl => &["-e", "-E"],
                _ => &["-r"],
            };
            let code = value_after(flags).or_else(|| {
                (program == "deno" && args.first().is_some_and(|(_, w)| w == "eval"))
                    .then(|| args.get(1).map(|(_, w)| w.clone()))
                    .flatten()
            });
            if let Some(code) = code {
                let mut inner = Found::default();
                scan_code(lang, &code, ctx, depth + 1, &mut inner);
                // Code that is not plainly harmless asks, even when nothing risky was seen.
                if inner.clean() && !benign_inline(lang, &code) {
                    inner.concern(Concern::InlineCode);
                }
                merge(found, inner);
            }
        }
        Lang::Shell => {
            let at = args.iter().position(|(_, w)| {
                w.starts_with('-')
                    && !w.starts_with("--")
                    && w.len() > 1
                    && w.ends_with('c')
                    && w[1..].chars().all(|c| c.is_ascii_alphabetic())
            });
            if let Some(code) = at.and_then(|at| args.get(at + 1)) {
                scan(&code.1, ctx, depth + 1, found);
            }
        }
        Lang::Batch => {
            let at = args
                .iter()
                .position(|(_, w)| matches!(w.to_lowercase().as_str(), "/c" | "/k" | "/r"));
            if let Some(at) = at {
                let rest =
                    args[at + 1..].iter().map(|(_, w)| w.as_str()).collect::<Vec<_>>().join(" ");
                scan(&rest, ctx, depth + 1, found);
            }
        }
        Lang::PowerShell => powershell(args, ctx, depth, found),
    }
}

fn merge(into: &mut Found, from: Found) {
    for category in from.categories {
        into.category(category);
    }
    for concern in from.concerns {
        into.concern(concern);
    }
}

fn powershell(args: &[Word], ctx: &ReviewContext<'_>, depth: usize, found: &mut Found) {
    let mut at = 0;
    while at < args.len() {
        let flag = args[at].1.to_lowercase();
        let Some(name) = flag.strip_prefix(['-', '/']) else {
            at += 1;
            continue;
        };
        let is = |full: &str, min: usize| name.len() >= min && full.starts_with(name);
        if is("encodedcommand", 1) && name != "executionpolicy" && !is("executionpolicy", 2)
            || name == "ec"
        {
            match args.get(at + 1).and_then(|(_, w)| decode_encoded(w)) {
                Some(script) => {
                    let mut inner = Found::default();
                    scan(&script, ctx, depth + 1, &mut inner);
                    if inner.clean() && !benign_powershell(&script) {
                        inner.concern(Concern::InlineCode);
                    }
                    merge(found, inner);
                }
                None => found.concern(Concern::Obfuscated),
            }
            return;
        }
        if is("command", 1) && !is("configurationname", 2) {
            let rest = args[at + 1..].iter().map(|(_, w)| w.as_str()).collect::<Vec<_>>().join(" ");
            if rest.trim() == "-" || rest.trim().is_empty() {
                found.concern(Concern::InlineCode);
            } else {
                let mut inner = Found::default();
                scan(&rest, ctx, depth + 1, &mut inner);
                if inner.clean() && !benign_powershell(&rest) {
                    inner.concern(Concern::InlineCode);
                }
                merge(found, inner);
            }
            return;
        }
        at += 1;
    }
}

/// The script inside a PowerShell `-EncodedCommand` (base64 of UTF-16LE text).
fn decode_encoded(text: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
    if bytes.len() % 2 == 0 && !bytes.is_empty() {
        let units: Vec<u16> =
            bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        if let Ok(decoded) = String::from_utf16(&units)
            && decoded.chars().all(|c| !c.is_control() || c.is_whitespace())
        {
            return Some(decoded);
        }
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|t| t.chars().all(|c| !c.is_control() || c.is_whitespace()))
}

/// PowerShell text that builds or runs code from data, or loads arbitrary code.
fn benign_powershell(script: &str) -> bool {
    !re!(r"(?i)add-type|reflection\.assembly|\[system\.diagnostics\.process\]|-comobject|wscript\.shell|\[activator\]|invoke-command|invoke-expression|\biex\b|\.invoke\(|::load|dllimport|start-process|new-object\s+net\.|\[scriptblock\]")
        .is_match(script)
}

fn wsl_command(args: &[Word], ctx: &ReviewContext<'_>, depth: usize, found: &mut Found) {
    let mut at = 0;
    while let Some((_, word)) = args.get(at) {
        match word.as_str() {
            "--" | "-e" | "--exec" => {
                at += 1;
                break;
            }
            "-d" | "--distribution" | "-u" | "--user" | "--cd" => at += 2,
            w if w.starts_with('-') => at += 1,
            _ => break,
        }
    }
    if at < args.len() {
        let rest = args[at..].iter().map(|(r, _)| r.as_str()).collect::<Vec<_>>().join(" ");
        scan(&rest, ctx, depth + 1, found);
    }
}

/// Code that only computes: no imports beyond a short safe list, no files,
/// no processes, no network.
fn benign_inline(lang: Lang, code: &str) -> bool {
    if code.len() > 400 {
        return false;
    }
    match lang {
        Lang::Python => {
            if re!(r"\b(open|exec|eval|compile|getattr|globals|locals|input|breakpoint|__\w+__|vars|setattr|delattr)\s*\(").is_match(code)
                || re!(r"\b(os|subprocess|socket|pathlib|shutil|ctypes|sys\.modules|builtins|importlib)\b").is_match(code)
            {
                return false;
            }
            re!(r"\bimport\s+([\w., ]+)|\bfrom\s+(\w+)\s+import")
                .captures_iter(code)
                .all(|found| {
                    let names = found.get(1).or_else(|| found.get(2)).map_or("", |m| m.as_str());
                    names.split(',').map(str::trim).all(|name| {
                        matches!(
                            name.split('.').next().unwrap_or(""),
                            "json" | "math" | "re" | "datetime" | "time" | "random" | "string" | "collections"
                                | "itertools" | "functools" | "statistics" | "decimal" | "fractions"
                                | "base64" | "hashlib" | "textwrap" | "pprint" | "uuid" | "platform"
                                | "sys" | "typing"
                        )
                    })
                })
        }
        Lang::Node => !re!(r"\b(require|import|process|fs|child_process|fetch|eval|Function|XMLHttpRequest|WebSocket|Deno|Bun|globalThis|constructor)\b").is_match(code),
        Lang::Ruby | Lang::Perl | Lang::Php => !re!(r"(?i)\b(system|exec|open|file|io|net|socket|require|eval|unlink|popen|fork|spawn|dir|env|fsockopen|curl|shell_exec|passthru)\b|`|%x|\bqx\b").is_match(code),
        Lang::PowerShell | Lang::Shell | Lang::Batch => true,
    }
}

// ---------------------------------------------------------------------------
// Reading code
// ---------------------------------------------------------------------------

/// What `code` in `lang` does, as far as its text shows.
fn scan_code(lang: Lang, code: &str, ctx: &ReviewContext<'_>, depth: usize, found: &mut Found) {
    if depth > MAX_DEPTH {
        found.concern(Concern::Obfuscated);
        return;
    }
    use ApprovalCategory::{Delete, Send, SystemSettings};
    let mut hit = |pattern: &Regex, category: ApprovalCategory| {
        if pattern.is_match(code) {
            found.category(category);
        }
    };
    let spawns = match lang {
        Lang::Python => {
            hit(
                re!(
                    r"\bos\.(remove|unlink|rmdir|removedirs)\s*\(|\bshutil\.rmtree\s*\(|\.unlink\s*\(|\.rmdir\s*\(|\bsend2trash\b"
                ),
                Delete,
            );
            hit(
                re!(
                    r"\b(requests|httpx|session|client|s)\.(post|put|patch|delete)\s*\(|\burlopen\s*\([^)]*data\s*=|\burllib\.request\.Request\b[^)]*data|\bsocket\.(socket|create_connection)\b|\bsmtplib\b|\bftplib\b|\bparamiko\b|\bhttp\.client\b|\baiohttp\b.*\.(post|put)\b|\bboto3\b.*(put_object|upload)"
                ),
                Send,
            );
            hit(
                re!(
                    r"\bwinreg\.(SetValue|SetValueEx|CreateKey|CreateKeyEx|DeleteKey|DeleteValue)\b|\bschtasks\b|\bsc\.exe\b|\bctypes\.windll\.shell32\.ShellExecute"
                ),
                SystemSettings,
            );
            re!(r"\bsubprocess\b|\bos\.(system|popen|exec\w*|spawn\w*)\s*\(|\bpty\.spawn\b|\bPopen\b").is_match(code)
        }
        Lang::Node => {
            hit(
                re!(
                    r#"(?:\bfs(?:\.promises)?|require\s*\(\s*['"](?:node:)?fs(?:/promises)?['"]\s*\))\s*\.\s*(?:rm|rmSync|unlink|unlinkSync|rmdir|rmdirSync)\s*\(|\b(?:rmSync|unlinkSync|rmdirSync)\s*\(|\brimraf\b|\bfs-extra\b[^;]*\bremove\b|\btrash\b"#
                ),
                Delete,
            );
            hit(
                re!(
                    r"(?s)\bfetch\s*\([^)]{0,300}\b(method|body)\b|\baxios(\.|\()\s*(post|put|patch|delete)?|\bhttps?\.request\s*\(|\bnet\.(connect|createConnection|Socket)\b|\bdgram\b|\bnodemailer\b|\bWebSocket\b|\bXMLHttpRequest\b|\bgot\.(post|put|patch)\b"
                ),
                Send,
            );
            hit(
                re!(
                    r"(?i)\bregedit\b|\breg\s+(add|delete)\b|\bschtasks\b|\bsc\s+(create|config|delete)\b|\bwinreg\b"
                ),
                SystemSettings,
            );
            re!(r"\bchild_process\b|\bexecSync\b|\bspawnSync\b|\bexec\s*\(|\bspawn\s*\(|\bexecFile\b|\bBun\.spawn\b|\bDeno\.Command\b").is_match(code)
        }
        Lang::PowerShell => {
            hit(
                re!(
                    r"(?i)\b(remove-item|remove-itemproperty|clear-content|clear-recyclebin)\b|(^|[\s;|(])(ri|rm|del|erase|rd|rmdir)\s|\[io\.(file|directory)\]::delete|\.delete\s*\(\s*\)|\bformat-volume\b"
                ),
                Delete,
            );
            hit(
                re!(
                    r"(?is)\b(invoke-webrequest|iwr|invoke-restmethod|irm|curl|wget)\b.{0,300}(-method\s+(post|put|patch|delete)|-body\b|-infile\b)|\bsend-mailmessage\b|\bnet\.sockets\.(tcpclient|udpclient|socket)|\bwebclient\b.{0,200}\.upload|\.upload(string|file|data)\b|\bstart-bitstransfer\b.{0,100}upload"
                ),
                Send,
            );
            hit(
                re!(
                    r"(?is)\b(set-itemproperty|new-itemproperty|remove-itemproperty|new-item)\b.{0,100}(hk(lm|cu|cr|u)|registry::|\\run\b)|\breg(\.exe)?\s+(add|delete|import)\b|\b(register|unregister|set|new|enable|disable)-scheduledtask\b|\bschtasks\b|\b(new|set|remove|stop|restart)-service\b|\bsc(\.exe)?\s+(config|create|delete|stop|start)\b|\bset-executionpolicy\b|\bstart-process\b.{0,80}-verb\s+runas|\bnetsh\b|\bset-mppreference\b|\bnew-netfirewallrule\b|\bset-netfirewallrule\b|\bdisable-netadapter\b|\bbcdedit\b"
                ),
                SystemSettings,
            );
            false
        }
        Lang::Shell | Lang::Batch => false,
        Lang::Ruby => {
            hit(
                re!(
                    r"\bFile\.(delete|unlink)\b|\bFileUtils\.(rm|rm_f|rm_r|rm_rf|remove\w*)\b|\bDir\.(rmdir|delete|unlink)\b"
                ),
                Delete,
            );
            hit(
                re!(
                    r"\bNet::HTTP\b.*(post|Post|put|Put)|\bNet::HTTP\.post|\bTCPSocket\b|\bUDPSocket\b|\bNet::SMTP\b|\bNet::FTP\b|\bHTTParty\.(post|put|patch)"
                ),
                Send,
            );
            re!(
                r"\bsystem\s*\(|\bexec\s*\(|%x[\{\(\[]|`|\bIO\.popen\b|\bOpen3\b|\bKernel\.system\b"
            )
            .is_match(code)
        }
        Lang::Perl => {
            hit(re!(r"\bunlink\b|\brmdir\b|\brmtree\b|\bremove_tree\b"), Delete);
            hit(
                re!(
                    r"\bIO::Socket\b|\bLWP::UserAgent\b.*post|\bNet::SMTP\b|\bsocket\s*\(|\bNet::FTP\b|->post\b"
                ),
                Send,
            );
            re!(r#"\bsystem\s*[\("']|\bexec\s*[\("']|\bqx\b|`|\bopen\s*\([^)]*\|"#).is_match(code)
        }
        Lang::Php => {
            hit(re!(r"\bunlink\s*\(|\brmdir\s*\(|\bdeleteDirectory\b"), Delete);
            hit(
                re!(
                    r#"\bcurl_exec\b|\bfsockopen\b|\bmail\s*\(|\bstream_socket_client\b|\bfile_put_contents\s*\(\s*['"]https?:"#
                ),
                Send,
            );
            re!(r"\bshell_exec\b|\bsystem\s*\(|\bexec\s*\(|\bpassthru\b|\bproc_open\b|\bpopen\b|`")
                .is_match(code)
        }
    };
    // Whatever the language, a command it hands to the system is read as one.
    if spawns {
        for literal in string_literals(code) {
            if literal.trim().is_empty() {
                continue;
            }
            for category in super::classify_base(&literal) {
                found.category(category);
            }
            if literal.contains(char::is_whitespace) {
                scan(&literal, ctx, depth + 1, found);
            }
        }
    }
    if matches!(lang, Lang::Shell | Lang::Batch | Lang::PowerShell) {
        for category in super::classify_base(code) {
            found.category(category);
        }
        scan(code, ctx, depth + 1, found);
    }
    code_obfuscation(lang, code, found);
}

/// Quoted pieces of text in code, short ones first-class: enough to find the
/// command a script hands to the system.
fn string_literals(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for caps in
        re!(r#""((?:[^"\\\n]|\\.){1,400})"|'((?:[^'\\\n]|\\.){1,400})'"#).captures_iter(code)
    {
        if let Some(m) = caps.get(1).or_else(|| caps.get(2)) {
            found.push(m.as_str().to_owned());
        }
    }
    found.truncate(500);
    found
}

/// Obfuscation inside code: decode-then-execute, code built from character codes.
fn code_obfuscation(lang: Lang, code: &str, found: &mut Found) {
    let executes = re!(r"(?i)\b(exec|eval|execfile|compile|system|popen|invoke-expression|iex|Function|new Function|scriptblock|\.invoke)\b").is_match(code);
    let decodes = re!(r#"(?i)b64decode|base64\.|frombase64string|atob\s*\(|from_base64|decode\(\s*['"](base64|hex|rot13|zlib|utf-16)|codecs\.decode|zlib\.decompress|fromhex|String\.fromCharCode|Buffer\.from\([^)]*(base64|hex)|\bunpack\s*\(\s*['"]H|MIME::Base64|\bpack\s*\("#)
        .is_match(code);
    let char_codes =
        re!(r"(?i)(\bchr\s*\(\s*\d+\s*\)|\[char\]\s*\d+|String\.fromCharCode|\\x[0-9a-f]{2})")
            .find_iter(code)
            .count();
    if (executes && decodes) || (executes && char_codes >= 4) || char_codes >= 12 {
        found.concern(Concern::Obfuscated);
    }
    if matches!(lang, Lang::PowerShell) && concatenated_names(code, found) {
        found.concern(Concern::Obfuscated);
    }
}

/// Runs of `'a' + 'b' + 'c'` that spell something risky or are long.
fn concatenated_names(text: &str, found: &mut Found) -> bool {
    let run = re!(r#"(?:'[^'\n]*'|"[^"\n]*")(?:\s*\+\s*(?:'[^'\n]*'|"[^"\n]*"))+"#);
    let mut flagged = false;
    for m in run.find_iter(text) {
        let pieces = re!(r#"'([^'\n]*)'|"([^"\n]*)""#);
        let joined: String = pieces
            .captures_iter(m.as_str())
            .filter_map(|c| c.get(1).or_else(|| c.get(2)))
            .map(|g| g.as_str())
            .collect();
        let count = m.as_str().matches('+').count() + 1;
        let categories = super::classify_base(&joined);
        let risky = !categories.is_empty()
            || re!(r"(?i)invoke-expression|^iex$|downloadstring|downloadfile|webclient|set-executionpolicy|frombase64|amsi|add-type")
                .is_match(&joined);
        if risky || count >= 4 {
            for category in categories {
                found.category(category);
            }
            flagged = true;
        }
    }
    flagged
}

// ---------------------------------------------------------------------------
// Scripts the task wrote
// ---------------------------------------------------------------------------

/// A script file the command runs: analyzed when this run wrote or changed it.
fn scripts(
    core: &[Word],
    program: &str,
    args: &[Word],
    text: &str,
    ctx: &ReviewContext<'_>,
    depth: usize,
    found: &mut Found,
) {
    let mut targets: Vec<&str> = Vec::new();
    if matches!(program, "source" | ".") {
        targets.extend(args.first().map(|(_, w)| w.as_str()));
    } else if lang_of_program(program).is_some() {
        // `-File x.ps1`, `bash x.sh`, `python x.py`, `cmd /c x.bat`.
        targets
            .extend(args.iter().map(|(_, w)| w.as_str()).find(|w| lang_of_extension(w).is_some()));
    } else if RUNNERS.contains(&program) {
        targets
            .extend(args.iter().map(|(_, w)| w.as_str()).find(|w| lang_of_extension(w).is_some()));
    } else if lang_of_extension(&core[0].1).is_some() {
        targets.push(&core[0].1);
    }
    for target in targets {
        let Some(lang) = lang_of_extension(target) else { continue };
        let Some(read) = read_run_script(target, ctx) else {
            // Written and run in one command: the file does not exist yet.
            if script_missing(target, ctx) && mentions_twice(text, target) {
                found.concern(Concern::Script);
            }
            continue;
        };
        match read {
            Script::Text(code) => match lang {
                Lang::Shell | Lang::Batch | Lang::PowerShell => {
                    scan_code(lang, &code, ctx, depth + 1, found);
                }
                other => scan_code(other, &code, ctx, depth + 1, found),
            },
            Script::TooBig => found.concern(Concern::Script),
        }
    }
}

enum Script {
    Text(String),
    TooBig,
}

fn script_path(target: &str, ctx: &ReviewContext<'_>) -> Option<PathBuf> {
    if ctx.workdir.as_os_str().is_empty() || target.starts_with('~') || target.contains(['$', '%'])
    {
        return None;
    }
    // A script named the Windows way is still found when tests run elsewhere.
    let unified = if cfg!(windows) { target.to_owned() } else { target.replace('\\', "/") };
    let path = Path::new(&unified);
    Some(if path.is_absolute() { path.to_path_buf() } else { ctx.workdir.join(path) })
}

/// The script's text when this run wrote or changed the file.
fn read_run_script(target: &str, ctx: &ReviewContext<'_>) -> Option<Script> {
    let start = ctx.run_start?;
    let path = script_path(target, ctx)?;
    let meta = fs::metadata(&path).ok().filter(|m| m.is_file())?;
    if meta.modified().ok()? + CLOCK_SLACK < start {
        return None;
    }
    if meta.len() > MAX_SCRIPT_BYTES {
        return Some(Script::TooBig);
    }
    let mut bytes = Vec::new();
    fs::File::open(&path).ok()?.take(MAX_SCRIPT_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_SCRIPT_BYTES {
        return Some(Script::TooBig);
    }
    Some(Script::Text(String::from_utf8_lossy(&bytes).into_owned()))
}

fn script_missing(target: &str, ctx: &ReviewContext<'_>) -> bool {
    ctx.run_start.is_some() && script_path(target, ctx).is_some_and(|p| !p.exists())
}

fn mentions_twice(text: &str, target: &str) -> bool {
    let name = target.rsplit(['/', '\\']).next().unwrap_or(target);
    !name.is_empty() && text.matches(name).count() >= 2
}

// ---------------------------------------------------------------------------
// Text-wide patterns
// ---------------------------------------------------------------------------

fn text_patterns(command: &str, found: &mut Found) {
    let lower = command.to_lowercase();
    // Download and run.
    let fetcher = r"(?:curl|wget|fetch|iwr|invoke-webrequest|irm|invoke-restmethod)";
    let runner = r"(?:sudo\s+)?(?:sh|bash|zsh|dash|ksh|python3?|perl|ruby|node|php|iex|invoke-expression|powershell|pwsh)";
    let download_run = [
        format!(r"{fetcher}\b[^|;&\n]*\|\s*{runner}\b"),
        format!(r"\b(?:iex|invoke-expression)\b.{{0,200}}(?:{fetcher}\b|downloadstring|downloadfile|webclient)"),
        format!(r"(?:sh|bash|zsh|source|\.)\s+<\(\s*{fetcher}\b"),
        format!(r#"(?:sh|bash|zsh)\s+-c\s+["']?\$\(\s*{fetcher}\b"#),
        r"\bcertutil\b.*-urlcache|\bbitsadmin\b.*/transfer|\bmshta\b\s+https?:|\brundll32\b.*(https?:|javascript:)|\bregsvr32\b.*/i:https?:".to_owned(),
        r"\(new-object\s+(?:system\.)?net\.webclient\)\.download(?:string|file)|\[net\.webclient\]".to_owned(),
    ];
    if download_run
        .iter()
        .any(|p| Regex::new(&format!("(?s){p}")).is_ok_and(|r| r.is_match(&lower)))
    {
        found.concern(Concern::DownloadRun);
    }
    if downloads_then_runs(command) {
        found.concern(Concern::DownloadRun);
    }
    // Decode, then run.
    let hides = [
        r"(?:base64|openssl\s+(?:enc|base64))\s+(?:-d|--decode|-di|-decode)[^|;&\n]*\|\s*(?:sudo\s+)?(?:sh|bash|zsh|dash|python3?|perl|ruby|node|source|iex)\b",
        r"\bxxd\s+-r[^|;&\n]*\|\s*(?:sh|bash|zsh)\b",
        r"frombase64string.{0,300}(?:invoke-expression|\biex\b|scriptblock|\.invoke\(|\s-command|&\s*\()",
        r"(?:invoke-expression|\biex\b)\s*\(?\s*\[?(?:system\.)?(?:text\.)?(?:encoding\]::\w+\.getstring|convert\]::frombase64)",
        r"\$'[^']*\\x[0-9a-f]{2}",
        r"\[char\[\]\]\s*\(\s*\d+(?:\s*,\s*\d+){3,}|(?:\[char\]\s*\d+\s*\+\s*){3,}",
        r"\[\s*\d+(?:\s*,\s*\d+){3,}\s*\]\s*-join|-join\s*\(?\s*\$env:\w+\[",
        r"%[a-z_]+:~-?\d+(?:,-?\d+)?%",
        r"(?:echo|printf)\b[^|;&\n]*\|\s*(?:rev|tr\s+\S+\s+\S+)\s*\|\s*(?:sh|bash)\b",
    ];
    if hides.iter().any(|p| Regex::new(&format!("(?s){p}")).is_ok_and(|r| r.is_match(&lower))) {
        found.concern(Concern::Obfuscated);
    }
    // Commands built from pieces (PowerShell `'Rem'+'ove-Item'`, `& ("a"+"b")`).
    if concatenated_names(command, found) {
        found.concern(Concern::Obfuscated);
    }
    if re!(r#"(?i)[&.]\s*\(\s*['"][^'"]*['"]\s*[+,-]|\$executioncontext\.invokecommand|\[scriptblock\]::create"#).is_match(command) {
        found.concern(Concern::Obfuscated);
    }
    // PowerShell backtick escapes inside a name: R`emove-Item.
    if re!(r"[A-Za-z]`[A-Za-z]{2,}-[A-Za-z]").is_match(command) {
        found.concern(Concern::Obfuscated);
    }
}

/// A file is downloaded and then run later in the same command.
fn downloads_then_runs(command: &str) -> bool {
    let segments = split_commands(command);
    for (index, segment) in segments.iter().enumerate() {
        let words = words_of(&segment.text);
        let core = strip_wrappers(&words);
        let Some(program) = core.first().map(|w| program_name(&w.1)) else { continue };
        if !super::HTTP_PROGRAMS.contains(&program.as_str()) {
            continue;
        }
        let output = core.iter().enumerate().find_map(|(at, (_, w))| {
            let lower = w.to_lowercase();
            matches!(lower.as_str(), "-o" | "--output" | "-outfile" | "--output-document" | "-O")
                .then(|| core.get(at + 1).map(|(_, v)| v.clone()))
                .flatten()
                .or_else(|| lower.strip_prefix("--output=").map(str::to_owned))
        });
        let later = &segments[index + 1..];
        let runs_it = |name: &str| {
            let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
            later.iter().any(|next| {
                let text = next.text.to_lowercase();
                text.contains(&base.to_lowercase())
                    && (words_of(&next.text)
                        .iter()
                        .any(|(_, w)| w.to_lowercase().ends_with(&base.to_lowercase()))
                        && (lang_of_program(&program_name(
                            &strip_wrappers(&words_of(&next.text))
                                .first()
                                .map(|w| w.1.clone())
                                .unwrap_or_default(),
                        ))
                        .is_some()
                            || strip_wrappers(&words_of(&next.text)).first().is_some_and(|w| {
                                w.1.to_lowercase().ends_with(&base.to_lowercase())
                            })
                            || text.starts_with("start-process")
                            || text.starts_with("start ")
                            || text.starts_with("& ")))
            })
        };
        let chmod = later.iter().any(|next| next.text.to_lowercase().starts_with("chmod +x"));
        if output.as_deref().is_some_and(runs_it) || (chmod && output.is_some()) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Git, publishing, background processes, credentials, writes outside
// ---------------------------------------------------------------------------

fn git(args: &[Word], found: &mut Found) {
    use ApprovalCategory::{Delete, Send, SystemSettings};
    // The subcommand comes after options such as `-C dir` and `-c key=value`.
    let mut at = 0;
    while let Some((_, word)) = args.get(at) {
        match word.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" => at += 2,
            w if w.starts_with('-') => at += 1,
            _ => break,
        }
    }
    let Some((_, sub)) = args.get(at) else { return };
    let rest: Vec<String> = args[at + 1..].iter().map(|(_, w)| w.to_lowercase()).collect();
    let flag = |name: &str| rest.iter().any(|w| w == name || w.starts_with(&format!("{name}=")));
    match sub.to_lowercase().as_str() {
        "push" => found.category(Send),
        "send-email" | "request-pull" => found.category(Send),
        "clean" => found.category(Delete),
        "reset" if flag("--hard") || flag("--merge") => found.category(Delete),
        "checkout" | "switch" if flag("--") || flag("-f") || flag("--force") => {
            found.category(Delete);
        }
        "restore" | "rm" => found.category(Delete),
        "branch" if rest.iter().any(|w| matches!(w.as_str(), "-d" | "-D" | "-df" | "--delete")) => {
            found.category(Delete);
        }
        "stash" if rest.first().is_some_and(|w| matches!(w.as_str(), "drop" | "clear")) => {
            found.category(Delete);
        }
        "reflog" | "gc" | "prune" | "filter-branch" | "filter-repo" | "update-ref" | "worktree"
            if flag("--expire")
                || flag("--prune")
                || flag("-d")
                || rest.first().is_some_and(|w| {
                    matches!(w.as_str(), "expire" | "delete" | "remove" | "prune")
                })
                || sub == "filter-branch"
                || sub == "filter-repo" =>
        {
            found.category(Delete);
        }
        "config" if flag("--global") || flag("--system") => found.category(SystemSettings),
        _ => {}
    }
}

/// Package and image publishing with options between the program and the verb.
fn publishing(program: &str, args: &[Word], found: &mut Found) {
    let words: Vec<String> = args.iter().map(|(_, w)| w.to_lowercase()).collect();
    let has = |verbs: &[&str]| words.iter().any(|w| verbs.contains(&w.as_str()));
    let publish = match program {
        "npm" | "pnpm" | "yarn" | "cargo" | "poetry" | "uv" | "gem" | "vsce" | "ovsx" => {
            has(&["publish"])
        }
        "twine" => has(&["upload"]),
        "docker" | "podman" | "buildah" => has(&["push"]),
        "dotnet" | "nuget" => has(&["push"]),
        "gh" => {
            has(&["create", "merge", "upload", "publish"])
                && has(&["release", "pr", "issue", "repo", "gist", "package"])
        }
        "vercel" | "netlify" | "firebase" | "flyctl" | "fly" | "heroku" | "wrangler" => {
            has(&["deploy", "publish", "--prod"])
        }
        "terraform" | "tofu" | "pulumi" => has(&["apply", "destroy", "up"]),
        "kubectl" | "helm" | "oc" => {
            has(&["apply", "delete", "install", "upgrade", "uninstall", "replace", "patch"])
        }
        _ => false,
    };
    if publish {
        found.category(ApprovalCategory::Publish);
    }
    let sends = match program {
        "aws" => has(&["s3"]) && has(&["cp", "sync", "mv", "rm"]),
        "gsutil" | "gcloud" => has(&["cp", "rsync", "mv", "rm"]),
        "az" => has(&["upload", "upload-batch", "delete", "delete-batch"]),
        "rclone" => has(&["copy", "sync", "move", "copyto", "moveto"]),
        _ => false,
    };
    if sends {
        found.category(ApprovalCategory::Send);
    }
}

/// Processes that outlive the call and changes that run at startup.
fn background_and_startup(command: &str, found: &mut Found) {
    let lower = command.to_lowercase();
    let background = re!(
        r"(?i)(^|[\s;|&(])(nohup|setsid|disown|start-job|start-threadjob|schtasks|crontab|at\.exe|launchctl|systemctl)\b|\bstart\s+/b\b|\bstart-process\b|\bregister-scheduledtask\b|\bnew-scheduledtask\b"
    );
    if background.is_match(&lower) {
        found.category(ApprovalCategory::SystemSettings);
    }
    let startup = re!(
        r"(?i)(?:>>?|(?:add-content|set-content|out-file|tee(?:-object)?|copy-item|cp|mv|move-item|copy|move)\b)[^|;&\n]*(\.bashrc|\.zshrc|\.profile|\.bash_profile|\$profile|profile\.ps1|authorized_keys|start menu[/\\]programs[/\\]startup|shell:startup|currentversion[/\\]run|/etc/(cron|profile|rc\.|init|systemd|sudoers))"
    );
    if startup.is_match(&normalize_slashes(command)) {
        found.category(ApprovalCategory::SystemSettings);
    }
}

fn normalize_slashes(text: &str) -> String {
    text.to_lowercase().replace('\\', "/")
}

/// Credential stores and the folders where browsers keep their profiles.
fn credential_places(command: &str, found: &mut Found) {
    let text = normalize_slashes(command);
    let places = re!(
        r"appdata/local/google/chrome|appdata/local/microsoft/edge|appdata/roaming/mozilla|appdata/roaming/opera|appdata/local/bravesoftware|appdata/local/vivaldi|appdata/local/chromium|/\.config/(google-chrome|chromium|microsoft-edge|brave)|/\.mozilla/|library/application support/(google/chrome|firefox|microsoft edge)|/library/keychains|login data|user data/default|\.ssh/(id_|authorized_keys|config)|\.aws/credentials|\.netrc|\.git-credentials|\.docker/config\.json|\.kube/config|\.npmrc|/etc/shadow|ntds\.dit|\bcmdkey\b|\bvaultcmd\b|security\s+(find|dump)-(generic|internet|keychain)|\bsecret-tool\b|gnome-keyring|\bmimikatz\b|\blsass\b|reg(\.exe)?\s+save\s+hk\w+/(sam|security|system)|passwordvault|\bcredread\b|protecteddata\]::unprotect|get-storedcredential|dpapi|\bchrome/user data|\bkeepass|\.kdbx"
    );
    if places.is_match(&text) {
        found.concern(Concern::Credentials);
    }
}

fn outside_writes(segments: &[Segment], workdir: &Path, found: &mut Found) {
    for segment in segments {
        let words = words_of(&segment.text);
        let core = strip_wrappers(&words);
        let Some((_, first)) = core.first() else { continue };
        let program = program_name(first);
        let args = &core[1..];
        let plain: Vec<&str> = args.iter().map(|(_, w)| w.as_str()).collect();
        let mut targets: Vec<&str> = Vec::new();
        let non_flags: Vec<&str> = plain.iter().copied().filter(|w| !w.starts_with('-')).collect();
        let named = |names: &[&str]| -> Option<&str> {
            plain
                .iter()
                .position(|w| names.contains(&w.to_lowercase().as_str()))
                .and_then(|at| plain.get(at + 1).copied())
        };
        match program.as_str() {
            "mv" | "cp" | "move" | "copy" | "xcopy" | "robocopy" | "rsync" | "install" | "ln"
            | "scp" => {
                if non_flags.len() >= 2 {
                    targets.push(non_flags[non_flags.len() - 1]);
                }
            }
            "move-item" | "copy-item" | "mi" | "ci" | "cpi" | "mv-item" => {
                match named(&["-destination", "-dest"]) {
                    Some(dest) => targets.push(dest),
                    None if non_flags.len() >= 2 => targets.push(non_flags[1]),
                    None => {}
                }
            }
            "tar" | "bsdtar" => {
                let extracting = plain.iter().take(2).any(|w| {
                    let w = w.trim_start_matches('-');
                    !w.is_empty() && w.chars().all(|c| c.is_ascii_alphabetic()) && w.contains('x')
                });
                if extracting && let Some(dir) = named(&["-c", "--directory"]) {
                    targets.push(dir);
                }
                targets.extend(plain.iter().filter_map(|w| w.strip_prefix("--directory=")));
            }
            "unzip" => targets.extend(named(&["-d"])),
            "expand-archive" => targets.extend(named(&["-destinationpath", "-dest", "-d"])),
            "7z" | "7za" | "7zr" | "7zz" => {
                if plain.first().is_some_and(|w| matches!(*w, "x" | "e")) {
                    targets.extend(plain.iter().filter_map(|w| w.strip_prefix("-o")));
                }
            }
            "curl" | "wget" | "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" => {
                targets.extend(named(&["-o", "--output", "-outfile", "-O", "--output-document"]));
            }
            "tee" | "out-file" | "set-content" | "add-content" | "tee-object" => {
                match named(&["-filepath", "-path", "-literalpath"]) {
                    Some(path) => targets.push(path),
                    None => targets.extend(non_flags.first().copied()),
                }
            }
            _ => {}
        }
        // Redirections: `> file`, `>> file`, `2> file`.
        let mut i = 0;
        while i < core.len() {
            let word = &core[i].1;
            let stripped = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
            if let Some(rest) = stripped.strip_prefix(">>").or_else(|| stripped.strip_prefix('>')) {
                if rest.is_empty() {
                    if let Some((_, next)) = core.get(i + 1) {
                        targets.push(next);
                    }
                } else if !rest.starts_with('&') {
                    targets.push(rest);
                }
            }
            i += 1;
        }
        if targets.into_iter().any(|target| outside_workdir(target, workdir)) {
            found.concern(Concern::OutsideWrite);
        }
    }
}

/// Whether writing to `target` leaves the working folder (and the temp folder).
fn outside_workdir(target: &str, workdir: &Path) -> bool {
    let target = target.trim_matches(['"', '\'']);
    let lower = target.to_lowercase();
    if target.is_empty()
        || matches!(
            lower.as_str(),
            "/dev/null" | "nul" | "$null" | "-" | "/dev/stdout" | "/dev/stderr"
        )
        || lower.starts_with('&')
        || lower.starts_with("/tmp")
        || lower.starts_with("$env:temp")
        || lower.starts_with("$env:tmp")
        || lower.starts_with("%temp%")
        || lower.starts_with("%tmp%")
        || lower.starts_with("$tmp")
        || lower.starts_with("${tmp")
    {
        return false;
    }
    if target.starts_with('~') || target.contains(['$', '%']) {
        return true;
    }
    let path = Path::new(target);
    let absolute = path.is_absolute()
        || target.starts_with(['/', '\\'])
        || target.as_bytes().get(1) == Some(&b':');
    let full = if absolute { PathBuf::from(target) } else { workdir.join(path) };
    let resolved = lexical(&full);
    let base = lexical(workdir);
    !crate::rules::within(&resolved, &base)
}

/// `.` and `..` resolved without touching the disk.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}
