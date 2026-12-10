//! Faithful port of apt-sortpkgs (apt 2.8.x): sorts deb822 Packages/Sources
//! stanzas by (Package, Version, Architecture) case-insensitively and
//! rewrites each stanza's fields in the canonical apt order
//! (TFRewritePackageOrder / TFRewriteSourceOrder with -s/--source or
//! APT::SortPkgs::Source).
//!
//! Replicates: pkgTagFile/pkgTagSection streaming scanner (32KiB rotating
//! buffer, EOF newline padding, 1MiB section limit), pkgTagSection::Write
//! field ordering, apt CommandLine option parsing, apt.conf config files
//! (Dir::Etc::parts + Dir::Etc::main + APT_CONFIG), the apt configuration
//! tree (Lookup/Find*/Set/CndSet/MoveSubTree/Dump), GlobalError message
//! dump semantics, pkgInitConfig/pkgInitSystem, and FileFd read/write
//! error semantics.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Error/message system — port of apt-pkg/contrib/error.cc GlobalError
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum MsgType {
    Debug = 0,
    Notice = 10,
    Warning = 20,
    Error = 30,
    Fatal = 40,
}

#[derive(Clone)]
struct Msg {
    text: String,
    ty: MsgType,
}

struct Errors {
    messages: Vec<Msg>,
    pending: bool,
    stacks: Vec<(Vec<Msg>, bool)>,
    color: bool,
}

impl Errors {
    fn new() -> Self {
        Self {
            messages: Vec::new(),
            pending: false,
            stacks: Vec::new(),
            color: false,
        }
    }
    fn push(&mut self, ty: MsgType, text: String) {
        if ty == MsgType::Error || ty == MsgType::Fatal {
            self.pending = true;
        }
        if ty == MsgType::Fatal || ty == MsgType::Debug {
            eprintln!("{}", format_msg(ty, &text, self.color));
        }
        self.messages.push(Msg { text, ty });
    }
    fn error(&mut self, text: String) {
        self.push(MsgType::Error, text);
    }
    fn warning(&mut self, text: String) {
        self.push(MsgType::Warning, text);
    }
    fn notice(&mut self, text: String) {
        self.push(MsgType::Notice, text);
    }
    /// InsertErrno: "<desc> - <func> (<errno>: <strerror>)".
    fn errno_msg(&mut self, ty: MsgType, func: &str, desc: String, errsv: i32) {
        let text = format!("{} - {} ({}: {})", desc, func, errsv, errno_str(errsv));
        self.push(ty, text);
    }
    /// FileFdError: plain formatted error, no errno.
    fn fd_error(&mut self, text: String) {
        self.push(MsgType::Error, text);
    }
    /// FileFdErrno: InsertErrno(ERROR, func, desc, errno).
    fn fd_errno(&mut self, func: &str, desc: String, errsv: i32) {
        self.errno_msg(MsgType::Error, func, desc, errsv);
    }
    fn push_to_stack(&mut self) {
        let taken = std::mem::take(&mut self.messages);
        let pending = std::mem::replace(&mut self.pending, false);
        self.stacks.push((taken, pending));
    }
    fn merge_with_stack(&mut self) {
        if let Some((mut msgs, pend)) = self.stacks.pop() {
            msgs.append(&mut self.messages);
            self.messages = msgs;
            self.pending = self.pending || pend;
        }
    }
    fn pending(&self) -> bool {
        self.pending
    }
    /// DumpErrors(threshold): merges all stacks then prints messages with
    /// Type >= threshold, then discards Messages+PendingFlag.
    /// C++ iterates stacks top->bottom front_inserting each message, which
    /// nets out to: stacks bottom->top, each stack's messages REVERSED,
    /// followed by current messages in order.
    fn dump(&mut self, threshold: MsgType) {
        let mut merged: Vec<Msg> = Vec::new();
        for (msgs, _) in &self.stacks {
            merged.extend(msgs.iter().rev().cloned());
        }
        merged.append(&mut self.messages);
        for m in &merged {
            if m.ty >= threshold {
                eprintln!("{}", format_msg(m.ty, &m.text, self.color));
            }
        }
        self.messages.clear();
        self.pending = false;
    }
}

fn errno_str(e: i32) -> String {
    let s = std::io::Error::from_raw_os_error(e).to_string();
    match s.rsplit_once(" (os error ") {
        Some((msg, _)) => msg.to_string(),
        None => s,
    }
}

/// Port of GlobalError::Item::operator<<.
fn format_msg(ty: MsgType, text: &str, color: bool) -> String {
    const COLOR_RESET: &str = "\x1b[0m";
    const COLOR_NOTICE: &str = "\x1b[33m";
    const COLOR_WARN: &str = "\x1b[1;33m";
    const COLOR_ERROR: &str = "\x1b[1;31m";
    let mut out = String::new();
    if color {
        match ty {
            MsgType::Fatal | MsgType::Error => out.push_str(COLOR_ERROR),
            MsgType::Warning => out.push_str(COLOR_WARN),
            MsgType::Notice => out.push_str(COLOR_NOTICE),
            _ => {}
        }
    }
    match ty {
        MsgType::Fatal | MsgType::Error => out.push('E'),
        MsgType::Warning => out.push('W'),
        MsgType::Notice => out.push('N'),
        MsgType::Debug => out.push('D'),
    }
    out.push_str(": ");
    if color {
        match ty {
            MsgType::Fatal | MsgType::Error | MsgType::Warning | MsgType::Notice => {
                out.push_str(COLOR_RESET)
            }
            _ => {}
        }
    }
    let bytes = text.as_bytes();
    let mut line_start = 0usize;
    loop {
        let line_end = bytes[line_start..]
            .iter()
            .position(|&c| c == b'\n' || c == b'\r')
            .map(|p| line_start + p);
        let Some(le) = line_end else { break };
        if line_start != 0 {
            out.push('\n');
            out.push_str("   ");
        }
        out.push_str(&text[line_start..le]);
        line_start = bytes[le + 1..]
            .iter()
            .position(|&c| c != b'\n' && c != b'\r')
            .map(|p| le + 1 + p)
            .unwrap_or(usize::MAX);
        if line_start == usize::MAX {
            break;
        }
    }
    if line_start == 0 {
        out.push_str(text);
    } else if line_start != usize::MAX {
        out.push('\n');
        out.push_str("   ");
        out.push_str(&text[line_start..]);
    }
    if color {
        out.push_str(COLOR_RESET);
    }
    out
}

// ---------------------------------------------------------------------------
// Small string/file utilities — port of strutl.cc / fileutl.cc helpers
// ---------------------------------------------------------------------------

/// isspace_ascii: 9-13 and 32.
fn is_space_ascii(c: u8) -> bool {
    (9..=13).contains(&c) || c == b' '
}

/// C isspace (locale "C"): same set as isspace_ascii.
fn is_space(c: u8) -> bool {
    is_space_ascii(c)
}

fn tolower_ascii(c: u8) -> u8 {
    if c.is_ascii_uppercase() {
        c + 32
    } else {
        c
    }
}

/// stringcasecmp over byte ranges — ASCII case-insensitive compare with
/// "shorter range is greater" semantics.
fn stringcasecmp_range(a: &[u8], b: &[u8]) -> i32 {
    let n = a.len().min(b.len());
    for i in 0..n {
        let d = tolower_ascii(a[i]) as i32 - tolower_ascii(b[i]) as i32;
        if d != 0 {
            return d;
        }
    }
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Less => 1,
        std::cmp::Ordering::Greater => -1,
        std::cmp::Ordering::Equal => 0,
    }
}

fn strcasecmp_full(a: &[u8], b: &[u8]) -> i32 {
    stringcasecmp_range(a, b)
}

/// strtol base 0 (C locale): skips leading isspace, optional sign,
/// 0x/0X hex, leading 0 octal, else decimal. Saturates at i64 bounds.
/// Returns (value, end_offset) where end_offset is the first unparsed byte.
fn strtol_base0(s: &[u8]) -> (i64, usize) {
    let mut i = 0usize;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    let mut neg = false;
    if i < s.len() && (s[i] == b'-' || s[i] == b'+') {
        neg = s[i] == b'-';
        i += 1;
    }
    let mut radix = 10u32;
    let mut digits_start = i;
    if i + 1 < s.len() && s[i] == b'0' && (s[i + 1] == b'x' || s[i + 1] == b'X') {
        // hex only if a hex digit follows
        if i + 2 < s.len() && s[i + 2].is_ascii_hexdigit() {
            radix = 16;
            digits_start = i + 2;
        }
    } else if i < s.len() && s[i] == b'0' {
        radix = 8;
        digits_start = i;
    }
    let mut val: i64 = 0;
    let mut j = digits_start;
    let mut any = false;
    let mut overflow = false;
    while j < s.len() {
        let d = match (s[j] as char).to_digit(radix) {
            Some(d) => d as i64,
            None => break,
        };
        any = true;
        val = val
            .checked_mul(radix as i64)
            .and_then(|v| v.checked_add(d))
            .unwrap_or_else(|| {
                overflow = true;
                if neg {
                    i64::MIN
                } else {
                    i64::MAX
                }
            });
        if overflow {
            // keep consuming digits but stay saturated
            j += 1;
            continue;
        }
        j += 1;
    }
    if !any {
        // no digits: strtol returns 0 with end at start_digits (after ws+sign?)
        // glibc: no conversion -> end = original nptr (before ws skip? actually
        // end points at first char that couldn't convert = nptr).
        return (0, 0);
    }
    let v = if neg { val.wrapping_neg() } else { val };
    (v, j)
}

/// strtol base 10 with end position (IntLevel options).
fn strtol_base10(s: &[u8]) -> (i64, usize) {
    let mut i = 0usize;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    let mut neg = false;
    if i < s.len() && (s[i] == b'-' || s[i] == b'+') {
        neg = s[i] == b'-';
        i += 1;
    }
    let mut val: i64 = 0;
    let mut j = i;
    let mut any = false;
    let mut overflow = false;
    while j < s.len() && s[j].is_ascii_digit() {
        any = true;
        let d = (s[j] - b'0') as i64;
        val = val
            .checked_mul(10)
            .and_then(|v| v.checked_add(d))
            .unwrap_or_else(|| {
                overflow = true;
                if neg {
                    i64::MIN
                } else {
                    i64::MAX
                }
            });
        j += 1;
    }
    if !any {
        return (0, 0);
    }
    let _ = overflow;
    let v = if neg { val.wrapping_neg() } else { val };
    (v, j)
}

/// StringToBool — returns Some(0/1) or None (Default).
fn string_to_bool_opt(text: &[u8]) -> Option<i32> {
    let (res, end) = strtol_base0(text);
    if end == text.len() && (0..=1).contains(&res) {
        return Some(res as i32);
    }
    const NO: [&[u8]; 5] = [b"no", b"false", b"without", b"off", b"disable"];
    const YES: [&[u8]; 5] = [b"yes", b"true", b"with", b"on", b"enable"];
    if NO.iter().any(|w| strcasecmp_full(text, w) == 0) {
        return Some(0);
    }
    if YES.iter().any(|w| strcasecmp_full(text, w) == 0) {
        return Some(1);
    }
    None
}

fn string_to_bool(text: &[u8], default: bool) -> bool {
    string_to_bool_opt(text).map(|v| v == 1).unwrap_or(default)
}

/// VectorizeString — split on char; trailing empty pieces are dropped
/// (the do/while quirk), interior empties kept.
fn vectorize_string(haystack: &[u8], split: u8) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    if haystack.is_empty() {
        return out;
    }
    let mut start = 0usize;
    let mut end = 0usize;
    loop {
        while end < haystack.len() && haystack[end] != split {
            end += 1;
        }
        out.push(haystack[start..end].to_vec());
        start = end + 1;
        if end == haystack.len() {
            break;
        }
        end += 1;
        if end == haystack.len() {
            break;
        }
    }
    out
}

/// StringSplit — split on separator string, keep empty parts.
fn string_split(s: &[u8], sep: &[u8], maxsplit: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    if sep.is_empty() {
        return out;
    }
    let mut start = 0usize;
    let mut pos;
    loop {
        pos = find_sub(s, sep, start).unwrap_or(usize::MAX);
        if pos == usize::MAX {
            out.push(s[start..].to_vec());
            break;
        }
        out.push(s[start..pos].to_vec());
        if out.len() >= maxsplit {
            *out.last_mut().unwrap() = s[start..].to_vec();
            break;
        }
        start = pos + sep.len();
    }
    out
}

fn find_sub(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(hay.len()));
    }
    if from + needle.len() > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn subst_var(s: &[u8], sub: &[u8], contents: &[u8]) -> Vec<u8> {
    if sub.is_empty() {
        return s.to_vec();
    }
    let mut out = Vec::with_capacity(s.len());
    let mut old = 0usize;
    let mut found = false;
    while old < s.len() {
        let Some(pos) = find_sub(s, sub, old) else {
            break;
        };
        found = true;
        if old != pos {
            out.extend_from_slice(&s[old..pos]);
        }
        out.extend_from_slice(contents);
        old = pos + sub.len();
    }
    if !found {
        return s.to_vec();
    }
    if old >= s.len() {
        return out;
    }
    out.extend_from_slice(&s[old..]);
    out
}

/// QuoteString — %XX (lowercase hex) for Bad chars, non-print, '%',
/// <=0x20, >=0x7F.
fn quote_string(s: &[u8], bad: &[u8]) -> String {
    let mut out = String::new();
    for &c in s {
        if bad.contains(&c) || !(0x21..0x7f).contains(&c) || c == b'%' {
            out.push_str(&format!("%{:02x}", c));
        } else {
            out.push(c as char);
        }
    }
    out
}

/// _strstrip: leading ' '/\t only; trailing ' '/\t/\n/\r.
/// Operates on NUL-terminated semantics — returns trimmed slice.
fn str_strip(s: &[u8]) -> &[u8] {
    let mut a = 0usize;
    while a < s.len() && (s[a] == b' ' || s[a] == b'\t') {
        a += 1;
    }
    if a >= s.len() {
        return &s[a..a];
    }
    let mut z = s.len();
    while z > a && matches!(s[z - 1], b' ' | b'\t' | b'\n' | b'\r') {
        z -= 1;
    }
    &s[a..z]
}

/// APT::String::Strip — trim isspace both ends.
fn strip_ws(s: &[u8]) -> &[u8] {
    let mut a = 0usize;
    let mut z = s.len();
    while a < z && is_space(s[a]) {
        a += 1;
    }
    while z > a && is_space(s[z - 1]) {
        z -= 1;
    }
    &s[a..z]
}

fn is_xdigit(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

/// ParseQuoteWord — skips leading ' ' only; word = non-space run with
/// "..." and [...] spans allowed; de-quotes %XX and '"'. Returns
/// (word_bytes, consumed_incl_trailing_ws). NUL terminates.
fn parse_quote_word(s: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut c = 0usize;
    while c < s.len() && s[c] == b' ' {
        c += 1;
    }
    if c >= s.len() || s[c] == 0 {
        return None;
    }
    // Jump to next word end
    let mut wend = c;
    while wend < s.len() && s[wend] != 0 && !is_space(s[wend]) {
        if s[wend] == b'"' {
            // strchr for closing quote within NUL-terminated string
            let mut q = wend + 1;
            while q < s.len() && s[q] != 0 && s[q] != b'"' {
                q += 1;
            }
            if q >= s.len() || s[q] == 0 {
                return None;
            }
            wend = q;
        }
        if s[wend] == b'[' {
            let mut q = wend + 1;
            while q < s.len() && s[q] != 0 && s[q] != b']' {
                q += 1;
            }
            if q >= s.len() || s[q] == 0 {
                return None;
            }
            wend = q;
        }
        wend += 1;
    }
    // De-quote: Start = original String pointer (includes skipped spaces)
    let mut res = Vec::new();
    let mut k = 0usize; // index into s, from 0 (String) to wend (C)
    while k < wend {
        if s[k] == b'%' && k + 2 < wend && is_xdigit(s[k + 1]) && is_xdigit(s[k + 2]) {
            let v = u8::from_str_radix(std::str::from_utf8(&s[k + 1..k + 3]).ok()?, 16).ok()?;
            res.push(v);
            k += 3;
            continue;
        }
        if s[k] != b'"' {
            res.push(s[k]);
        }
        k += 1;
    }
    // Skip ending whitespace
    let mut e = wend;
    while e < s.len() && is_space(s[e]) {
        e += 1;
    }
    Some((res, e))
}

/// ParseCWord — series of "..." segments; concatenates content with ' '
/// for single whitespace gaps. Returns (word, consumed).
fn parse_c_word(s: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut c = 0usize;
    while c < s.len() && s[c] == b' ' {
        c += 1;
    }
    if c >= s.len() || s[c] == 0 {
        return None;
    }
    let string_start = c;
    let mut res = Vec::new();
    while c < s.len() && s[c] != 0 {
        if s[c] == b'"' {
            c += 1;
            while c < s.len() && s[c] != 0 && s[c] != b'"' {
                res.push(s[c]);
                c += 1;
            }
            if c >= s.len() || s[c] == 0 {
                return None;
            }
            c += 1;
            continue;
        }
        if c != string_start && is_space(s[c]) && is_space(s[c - 1]) {
            c += 1;
            continue;
        }
        if !is_space(s[c]) {
            return None;
        }
        res.push(b' ');
        c += 1;
    }
    Some((res, c))
}

// ---------------------------------------------------------------------------
// File helpers — port of fileutl.cc
// ---------------------------------------------------------------------------

fn file_exists(p: &[u8]) -> bool {
    std::fs::metadata(std::ffi::OsStr::from_bytes(p)).is_ok()
}

fn real_file_exists(p: &[u8]) -> bool {
    std::fs::metadata(std::ffi::OsStr::from_bytes(p))
        .map(|m| m.is_file())
        .unwrap_or(false)
}

fn directory_exists(p: &[u8]) -> bool {
    std::fs::metadata(std::ffi::OsStr::from_bytes(p))
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

fn fl_not_dir(file: &[u8]) -> Vec<u8> {
    match file.iter().rposition(|&c| c == b'/') {
        Some(p) => file[p + 1..].to_vec(),
        None => file.to_vec(),
    }
}

fn fl_extension(file: &[u8]) -> Vec<u8> {
    match file.iter().rposition(|&c| c == b'.') {
        Some(p) => file[p + 1..].to_vec(),
        None => file.to_vec(),
    }
}

fn fl_combine(dir: &[u8], file: &[u8]) -> Vec<u8> {
    if file.is_empty() {
        return Vec::new();
    }
    if file[0] == b'/' || dir.is_empty() {
        return file.to_vec();
    }
    if file.len() >= 2 && file[0] == b'.' && file[1] == b'/' {
        return file.to_vec();
    }
    let mut d = dir.to_vec();
    if !d.ends_with(b"/") {
        d.push(b'/');
    }
    d.extend_from_slice(file);
    d
}

fn fl_normalize(mut file: Vec<u8>) -> Vec<u8> {
    if file.is_empty() {
        return file;
    }
    while let Some(p) = find_sub(&file, b"/./", 0) {
        file.splice(p..p + 3, std::iter::once(b'/'));
    }
    while let Some(p) = find_sub(&file, b"//", 0) {
        file.splice(p..p + 2, std::iter::once(b'/'));
    }
    if file.starts_with(b"/dev/null") {
        file.truncate(9);
    }
    file
}

fn ends_with(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && &hay[hay.len() - needle.len()..] == needle
}

fn strcasestr(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

// ---------------------------------------------------------------------------
// Configuration — port of apt-pkg/contrib/configuration.{h,cc}
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ConfigType {
    Undefined,
    Int,
    Bool,
    String,
    StringOrBool,
    StringOrList,
    File,
    Dir,
    List,
    ProgramPath,
}

impl ConfigType {
    fn as_str(self) -> &'static str {
        match self {
            ConfigType::Undefined => "UNDEFINED",
            ConfigType::Int => "INT",
            ConfigType::Bool => "BOOL",
            ConfigType::String => "STRING",
            ConfigType::StringOrBool => "STRING_OR_BOOL",
            ConfigType::StringOrList => "STRING_OR_LIST",
            ConfigType::File => "FILE",
            ConfigType::Dir => "DIR",
            ConfigType::List => "LIST",
            ConfigType::ProgramPath => "FILE",
        }
    }
    fn from_index_value(v: &[u8]) -> ConfigType {
        match v {
            b"<INT>" => ConfigType::Int,
            b"<BOOL>" => ConfigType::Bool,
            b"<STRING>" => ConfigType::String,
            b"<STRING_OR_BOOL>" => ConfigType::StringOrBool,
            b"<FILE>" => ConfigType::File,
            b"<DIR>" => ConfigType::Dir,
            b"<LIST>" => ConfigType::List,
            b"<STRING_OR_LIST>" => ConfigType::StringOrList,
            b"<PROGRAM_PATH>" => ConfigType::ProgramPath,
            _ => ConfigType::Undefined,
        }
    }
}

thread_local! {
    static KNOWN_CONFIG: RefCell<HashMap<String, ConfigType>> = RefCell::new(HashMap::new());
}

fn known_config_empty() -> bool {
    KNOWN_CONFIG.with(|k| k.borrow().is_empty())
}

fn known_config_get(key: &[u8]) -> Option<ConfigType> {
    KNOWN_CONFIG.with(|k| {
        let key_str = String::from_utf8_lossy(key).into_owned();
        k.borrow().get(&key_str).copied()
    })
}

fn known_config_clear() {
    KNOWN_CONFIG.with(|k| k.borrow_mut().clear());
}

/// checkFindConfigOptionType — warns on unknown/mistyped options when the
/// configure index has been loaded.
fn check_find_config_option_type(name: &[u8], ty: ConfigType, errors: &mut Errors) {
    if known_config_empty() {
        return;
    }
    let lower: Vec<u8> = name.iter().map(|&c| tolower_ascii(c)).collect();
    let mut known: Option<ConfigType> = known_config_get(&lower);
    if known.is_none() {
        if let Some(rc) = lower.iter().rposition(|&c| c == b':') {
            let mut k2 = lower[..rc].to_vec();
            k2.extend_from_slice(b":*");
            known = known_config_get(&k2);
            if known.is_none() {
                let parts = string_split(&lower, b"::", usize::MAX);
                let psize = parts.len();
                if psize > 1 {
                    // loop 1: max = psize .. 2, os = parts[0..max] each + "::" + "**"
                    let mut max = psize;
                    while max != 1 {
                        let mut os = Vec::new();
                        for p in &parts[..max] {
                            os.extend_from_slice(p);
                            os.extend_from_slice(b"::");
                        }
                        os.extend_from_slice(b"**");
                        if let Some(k) = known_config_get(&os) {
                            if k == ConfigType::Undefined {
                                return;
                            }
                            known = Some(k);
                        } else {
                            known = None;
                        }
                        max -= 1;
                    }
                    // loop 2: max = psize-1 .. 2
                    let mut max = psize - 1;
                    while max != 1 {
                        let mut os = Vec::new();
                        for p in &parts[..max - 1] {
                            os.extend_from_slice(p);
                            os.extend_from_slice(b"::");
                        }
                        os.extend_from_slice(b"::*::");
                        // parts[max+1 .. len-1] each + "::"
                        if parts.len() > max + 1 {
                            for p in &parts[max + 1..parts.len() - 1] {
                                os.extend_from_slice(p);
                                os.extend_from_slice(b"::");
                            }
                        }
                        os.extend_from_slice(&parts[parts.len() - 1]);
                        match known_config_get(&os) {
                            Some(k) => {
                                known = Some(k);
                                break;
                            }
                            None => known = None,
                        }
                        max -= 1;
                    }
                }
            }
        }
    }
    let name_str = String::from_utf8_lossy(&lower).into_owned();
    match known {
        None => errors.warning(format!(
            "Using unknown config option »{}« of type {}",
            name_str,
            ty.as_str()
        )),
        Some(k) if k != ty => {
            let compatible = (k == ConfigType::Dir && ty == ConfigType::File)
                || (ty == ConfigType::String && (k == ConfigType::File || k == ConfigType::Dir))
                || (k == ConfigType::StringOrBool
                    && (ty == ConfigType::Bool || ty == ConfigType::String))
                || (k == ConfigType::StringOrList
                    && (ty == ConfigType::List || ty == ConfigType::String));
            if !compatible {
                errors.warning(format!(
                    "Using config option »{}« of type {} as a type {}",
                    name_str,
                    k.as_str(),
                    ty.as_str()
                ));
            }
        }
        _ => {}
    }
}

#[derive(Default)]
struct CItem {
    tag: String,
    value: String,
    children: Vec<CItem>,
}

#[derive(Default)]
pub struct Config {
    root: CItem,
}

/// Split a config name into segments per Configuration::Lookup.
fn lookup_segments(name: &[u8]) -> Vec<(usize, usize)> {
    let end = name.len();
    let mut segs = Vec::new();
    let mut start = 0usize;
    let mut tagend = 0usize;
    while end.wrapping_sub(tagend) >= 2 && tagend < end {
        if name[tagend] == b':' && name[tagend + 1] == b':' {
            segs.push((start, tagend));
            start = tagend + 2;
            tagend = start + 1;
            continue;
        }
        tagend += 1;
    }
    if end.wrapping_sub(start) == 0 {
        segs.push((start, start));
    } else {
        segs.push((start, end));
    }
    segs
}

fn child_matches(child: &CItem, tag: &[u8]) -> bool {
    child.tag.len() == tag.len()
        && child
            .tag
            .as_bytes()
            .iter()
            .zip(tag.iter())
            .all(|(a, b)| tolower_ascii(*a) == tolower_ascii(*b))
}

impl Config {
    /// Non-creating lookup. Any empty segment (trailing "::" or "::x"
    /// leading) makes the lookup fail, matching C++ Lookup(Create=false).
    fn lookup(&self, name: &[u8]) -> Option<&CItem> {
        let segs = lookup_segments(name);
        if segs.iter().any(|&(s, e)| s == e) {
            return None;
        }
        let mut item = &self.root;
        for &(s, e) in &segs {
            let tag = &name[s..e];
            let mut found = None;
            for child in &item.children {
                if child_matches(child, tag) {
                    found = Some(child);
                    break;
                }
            }
            item = found?;
        }
        Some(item)
    }

    /// Descend creating items as needed (Set/CndSet path).
    fn descend_create<'a>(
        item: &'a mut CItem,
        name: &[u8],
        segs: &[(usize, usize)],
        idx: usize,
    ) -> &'a mut CItem {
        if idx == segs.len() {
            return item;
        }
        let (s, e) = segs[idx];
        let tag = name[s..e].to_vec();
        if s == e {
            // Len==0 create: always append a new "" child at the end.
            item.children.push(CItem::default());
            let last = item.children.len() - 1;
            return Self::descend_create(&mut item.children[last], name, segs, idx + 1);
        }
        let pos = item.children.iter().position(|c| child_matches(c, &tag));
        let p = match pos {
            Some(p) => p,
            None => {
                item.children.push(CItem {
                    tag: String::from_utf8_lossy(&tag).into_owned(),
                    value: String::new(),
                    children: Vec::new(),
                });
                item.children.len() - 1
            }
        };
        Self::descend_create(&mut item.children[p], name, segs, idx + 1)
    }

    /// Non-creating mutable lookup for Clear.
    fn item_mut(&mut self, name: &[u8]) -> Option<&mut CItem> {
        let segs = lookup_segments(name);
        if segs.iter().any(|&(s, e)| s == e) {
            return None;
        }
        let mut item = &mut self.root;
        for &(s, e) in &segs {
            let tag = name[s..e].to_vec();
            let p = item.children.iter().position(|c| child_matches(c, &tag))?;
            item = &mut item.children[p];
        }
        Some(item)
    }

    fn find(&self, errors: &mut Errors, name: &[u8], default: &[u8]) -> Vec<u8> {
        check_find_config_option_type(name, ConfigType::String, errors);
        match self.lookup(name) {
            Some(it) if !it.value.is_empty() => it.value.clone().into_bytes(),
            _ => {
                if default.is_empty() {
                    Vec::new()
                } else {
                    default.to_vec()
                }
            }
        }
    }
    fn find_str(&self, errors: &mut Errors, name: &[u8], default: &str) -> String {
        String::from_utf8_lossy(&self.find(errors, name, default.as_bytes())).into_owned()
    }
    fn find_i(&self, errors: &mut Errors, name: &[u8], default: i32) -> i32 {
        check_find_config_option_type(name, ConfigType::Int, errors);
        match self.lookup(name) {
            Some(it) if !it.value.is_empty() => {
                let (v, end) = strtol_base0(it.value.as_bytes());
                if end == 0 {
                    default
                } else {
                    v as i32
                }
            }
            _ => default,
        }
    }
    fn find_b(&self, errors: &mut Errors, name: &[u8], default: bool) -> bool {
        check_find_config_option_type(name, ConfigType::Bool, errors);
        match self.lookup(name) {
            Some(it) if !it.value.is_empty() => string_to_bool(it.value.as_bytes(), default),
            _ => default,
        }
    }
    fn set(&mut self, name: &[u8], value: &[u8]) {
        let segs = lookup_segments(name);
        let item = Self::descend_create(&mut self.root, name, &segs, 0);
        item.value = String::from_utf8_lossy(value).into_owned();
    }
    fn cnd_set(&mut self, name: &[u8], value: &[u8]) {
        let segs = lookup_segments(name);
        let item = Self::descend_create(&mut self.root, name, &segs, 0);
        if item.value.is_empty() {
            item.value = String::from_utf8_lossy(value).into_owned();
        }
    }
    fn set_int(&mut self, name: &[u8], value: i32) {
        self.set(name, value.to_string().as_bytes());
    }
    fn exists(&self, name: &[u8]) -> bool {
        self.lookup(name).is_some()
    }

    /// Clear(Name) — clear value and detach all children.
    fn clear(&mut self, name: &[u8]) {
        if let Some(it) = self.item_mut(name) {
            it.value.clear();
            it.children.clear();
        }
    }
    /// Values of ancestor items along the lookup path (excluding the item),
    /// ordered root -> down.
    fn ancestor_values(&self, name: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let segs = lookup_segments(name);
        if segs.iter().any(|&(s, e)| s == e) {
            return out;
        }
        let mut item = &self.root;
        for &(s, e) in segs.iter().take(segs.len().saturating_sub(1)) {
            let tag = &name[s..e];
            let mut next = None;
            for child in &item.children {
                if child_matches(child, tag) {
                    next = Some(child);
                    break;
                }
            }
            match next {
                Some(c) => {
                    out.push(c.value.clone());
                    item = c;
                }
                None => break,
            }
        }
        out
    }

    /// FindFile — compose value with ancestor values, RootDir prefix,
    /// flNormalize.
    fn find_file(&self, errors: &mut Errors, name: &[u8], default: &[u8]) -> Vec<u8> {
        check_find_config_option_type(name, ConfigType::File, errors);
        let mut result: Vec<u8> = self
            .lookup(b"RootDir")
            .map(|i| i.value.clone().into_bytes())
            .unwrap_or_default();
        if !result.is_empty() && !result.ends_with(b"/") {
            result.push(b'/');
        }
        match self.lookup(name) {
            Some(it) if !it.value.is_empty() => {
                let mut val = it.value.clone().into_bytes();
                for pv in self.ancestor_values(name).iter().rev() {
                    let pvb = pv.as_bytes();
                    if pvb.is_empty() {
                        continue;
                    }
                    if !val.is_empty() && val[0] == b'/' {
                        if val.len() >= 9 && &val[..9] == b"/dev/null" {
                            val.drain(..9);
                        }
                        break;
                    }
                    if val.len() >= 2 && (val[0] == b'~' || val[0] == b'.') && val[1] == b'/' {
                        break;
                    }
                    if val.len() >= 3 && val[0] == b'.' && val[1] == b'.' && val[2] == b'/' {
                        break;
                    }
                    if !pvb.ends_with(b"/") {
                        val.insert(0, b'/');
                    }
                    val.splice(0..0, pvb.iter().copied());
                }
                result.extend_from_slice(&val);
            }
            _ => result.extend_from_slice(default),
        }
        fl_normalize(result)
    }
    fn find_file_str(&self, errors: &mut Errors, name: &[u8], default: &[u8]) -> Vec<u8> {
        self.find_file(errors, name, default)
    }
    fn find_dir(&self, errors: &mut Errors, name: &[u8], default: &[u8]) -> Vec<u8> {
        check_find_config_option_type(name, ConfigType::Dir, errors);
        let res = self.find_file(errors, name, default);
        if res.last() == Some(&b'/') {
            return res;
        }
        if let Some(pos) = find_sub(&res, b"/dev/null", 0) {
            if pos == res.len().saturating_sub(9) {
                return res;
            }
        }
        let mut r = res;
        r.push(b'/');
        r
    }
    fn find_dir_str(&self, errors: &mut Errors, name: &[u8], default: &[u8]) -> Vec<u8> {
        self.find_dir(errors, name, default)
    }

    /// FindVector — list values under Name.
    fn find_vector(
        &self,
        errors: &mut Errors,
        name: &[u8],
        default: &[u8],
        keys: bool,
    ) -> Vec<Vec<u8>> {
        check_find_config_option_type(name, ConfigType::List, errors);
        let Some(top) = self.lookup(name) else {
            return vectorize_string(default, b',');
        };
        if !top.value.is_empty() {
            return vectorize_string(top.value.as_bytes(), b',');
        }
        let vec: Vec<Vec<u8>> = top
            .children
            .iter()
            .map(|c| {
                if keys {
                    c.tag.clone().into_bytes()
                } else {
                    c.value.clone().into_bytes()
                }
            })
            .collect();
        if vec.is_empty() {
            return vectorize_string(default, b',');
        }
        vec
    }

    /// MoveSubTree — lift descendants of OldRoot to root (or NewRoot).
    /// Always uses Set (overwrite).
    fn move_sub_tree(&mut self, old_root: &[u8], new_root: Option<&[u8]>) {
        if old_root.is_empty() {
            return;
        }
        if let Some(nr) = new_root {
            if nr == old_root {
                return;
            }
            let mut oldroot = old_root.to_vec();
            oldroot.extend_from_slice(b"::");
            if strcasestr(nr, &oldroot) {
                return;
            }
        }
        // collect (relative fulltag, value) pairs for all descendants
        fn collect(item: &CItem, base: &mut Vec<String>, out: &mut Vec<(String, String)>) {
            for child in &item.children {
                base.push(child.tag.clone());
                out.push((base.join("::"), child.value.clone()));
                collect(child, base, out);
                base.pop();
            }
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        if let Some(old) = self.lookup(old_root) {
            let mut base = Vec::new();
            collect(old, &mut base, &mut pairs);
        } else {
            return;
        }
        // clear old root: value + children
        if let Some(it) = self.item_mut(old_root) {
            it.value.clear();
            it.children.clear();
        }
        let prefix: Vec<u8> = match new_root {
            Some(nr) => {
                let mut p = nr.to_vec();
                p.extend_from_slice(b"::");
                p
            }
            None => Vec::new(),
        };
        for (tag, val) in pairs {
            let mut dest = prefix.clone();
            dest.extend_from_slice(tag.as_bytes());
            self.set(&dest, val.as_bytes());
        }
    }

    /// DFS pre-order dump: "<quoted-fulltag> \"<value>\";\n" per node.
    fn dump(&self) {
        fn walk_path(item: &CItem, path: &mut Vec<String>, out: &mut String) {
            for child in &item.children {
                path.push(child.tag.clone());
                let ft = path.join("::");
                out.push_str(&quote_string(ft.as_bytes(), b"=\"\n"));
                out.push_str(" \"");
                out.push_str(&child.value);
                out.push_str("\";\n");
                walk_path(child, path, out);
                path.pop();
            }
        }
        let mut out = String::new();
        let mut path = Vec::new();
        walk_path(&self.root, &mut path, &mut out);
        print!("{}", out);
    }
}

// ---------------------------------------------------------------------------
// apt.conf parser — port of ReadConfigFile / ReadConfigDir
// ---------------------------------------------------------------------------

struct ConfigParser<'a> {
    config: &'a mut Config,
    errors: &'a mut Errors,
    fname: Vec<u8>,
}

impl<'a> ConfigParser<'a> {
    /// OpenConfigurationFileFd + parse. Returns false on open/parse failure.
    fn read_config_file(&mut self, fname: &[u8], as_sectional: bool, depth: u32) -> bool {
        self.fname = fname.to_vec();
        let path = std::ffi::OsStr::from_bytes(fname);
        let mut f = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) => {
                let eno = e.raw_os_error().unwrap_or(0);
                self.errors.errno_msg(
                    MsgType::Warning,
                    "open",
                    format!("Unable to read {}", String::from_utf8_lossy(fname)),
                    eno,
                );
                return false;
            }
        };
        let mut data = Vec::new();
        if let Err(e) = f.read_to_end(&mut data) {
            let eno = e.raw_os_error().unwrap_or(0);
            self.errors
                .errno_msg(MsgType::Error, "read", "Read error".to_string(), eno);
            return false;
        }
        let text = String::from_utf8_lossy(&data).into_owned();
        self.parse_lines(text.as_bytes(), as_sectional, depth)
    }

    fn read_config_dir(&mut self, dir: &[u8], as_sectional: bool, depth: u32) -> bool {
        self.errors.push_to_stack();
        let files = get_list_of_files_in_dir(dir, self.config, self.errors);
        let good_list = !self.errors.pending();
        self.errors.merge_with_stack();
        let mut good = good_list;
        for f in files {
            if !self.read_config_file(&f, as_sectional, depth) {
                good = false;
            }
        }
        good
    }

    fn fname_str(&self) -> String {
        String::from_utf8_lossy(&self.fname).into_owned()
    }

    /// LoadConfigurationIndex — parse index file into temp Config, walk it,
    /// fill the known-config map (first occurrence wins).
    fn load_configuration_index(&mut self, filename: &[u8]) -> bool {
        known_config_clear();
        if filename.is_empty() {
            return true;
        }
        // Parse into a temporary Configuration via ReadConfigFile.
        let mut idx = Config::default();
        let ok = {
            let mut p = ConfigParser {
                config: &mut idx,
                errors: self.errors,
                fname: Vec::new(),
            };
            p.read_config_file(filename, false, 0)
        };
        if !ok {
            return false;
        }
        // DFS over idx tree; FullTag = path joined "::".
        fn walk(item: &CItem, path: &mut Vec<String>) {
            for child in &item.children {
                path.push(child.tag.clone());
                if !child.value.is_empty() {
                    let ft = path.join("::");
                    let lower: Vec<u8> = ft.bytes().map(tolower_ascii).collect();
                    let ty = ConfigType::from_index_value(child.value.as_bytes());
                    // emplace: first wins
                    let key = String::from_utf8_lossy(&lower).into_owned();
                    KNOWN_CONFIG.with(|k| {
                        k.borrow_mut().entry(key).or_insert(ty);
                    });
                }
                walk(child, path);
                path.pop();
            }
        }
        // Tree(nullptr) == first child of root; empty -> Top==nullptr -> false
        if idx.root.children.is_empty() {
            return false;
        }
        let mut path = Vec::new();
        walk(&idx.root, &mut path);
        true
    }

    fn parse_lines(&mut self, content: &[u8], as_sectional: bool, depth: u32) -> bool {
        let mut stack: Vec<String> = Vec::new();
        let mut parent_tag = String::new();
        let mut line_buffer: Vec<u8> = Vec::new();
        let mut in_comment = false;
        let mut cur_line = 0u32;

        // getline-style iteration: split on '\n', drop trailing empty piece
        // when content ends with '\n' (or is empty). The C++ loop runs one
        // extra iteration after the last line when the file ends with a
        // newline: ReadLine hits EOF, Input is cleared, but CurLine++ still
        // runs — so errors report lines+1.
        let mut lines: Vec<&[u8]> = content.split(|&c| c == b'\n').collect();
        if content.is_empty() || content.last() == Some(&b'\n') {
            lines.pop();
            if !content.is_empty() {
                lines.push(&[]);
            }
        }

        for raw_line in lines {
            let expanded = subst_var(raw_line, b"\t", b"        ");
            let stripped = strip_ws(&expanded);
            cur_line += 1;
            let mut line: Vec<u8> = stripped.to_vec();

            if in_comment {
                match find_sub(&line, b"*/", 0) {
                    Some(end) => {
                        line = line[end + 2..].to_vec();
                        in_comment = false;
                    }
                    None => continue,
                }
            }

            // // comments: truncate at first // preceded by even # of '"'
            {
                let mut start = 0usize;
                while let Some(p) = find_sub(&line, b"//", start) {
                    let quotes = line[..p].iter().filter(|&&c| c == b'"').count();
                    if quotes % 2 != 0 {
                        start = p + 1;
                        continue;
                    }
                    line.truncate(p);
                    break;
                }
                const MAGIC: [&[u8]; 3] = [b"clear", b"include", b"x-apt-configure-index"];
                let mut start = 0usize;
                while let Some(p) = find_sub(&line, b"#", start) {
                    let quotes = line[..p].iter().filter(|&&c| c == b'"').count();
                    let after = &line[p + 1..];
                    let is_magic = MAGIC.iter().any(|m| after.starts_with(m));
                    if quotes % 2 != 0 || is_magic {
                        start = p + 1;
                        continue;
                    }
                    line.truncate(p);
                    break;
                }
            }

            // /* */ comments -> fragment
            let mut fragment: Vec<u8> = Vec::new();
            {
                let mut rest: &[u8] = &line;
                let mut start = 0usize;
                loop {
                    match find_sub(rest, b"/*", start) {
                        Some(p) => {
                            let quotes = rest[..p].iter().filter(|&&c| c == b'"').count();
                            if quotes % 2 != 0 {
                                start = p + 2;
                                continue;
                            }
                            fragment.extend_from_slice(&rest[..p]);
                            match find_sub(rest, b"*/", p + 2) {
                                Some(e) => {
                                    rest = &rest[e + 2..];
                                    start = 0;
                                }
                                None => {
                                    in_comment = true;
                                    break;
                                }
                            }
                        }
                        None => {
                            fragment.extend_from_slice(&rest[start..]);
                            break;
                        }
                    }
                }
            }

            if fragment.is_empty() {
                continue;
            }

            // Split fragment on { } ; outside quotes; process each piece.
            let fb = fragment.clone();
            let mut in_quote = false;
            let mut seg_start = 0usize;
            let mut i = 0usize;
            while i < fb.len() {
                if fb[i] == b'"' {
                    in_quote = !in_quote;
                }
                if !in_quote && (fb[i] == b'{' || fb[i] == b';' || fb[i] == b'}') {
                    let term = fb[i];
                    let seg = &fragment[seg_start..i];
                    let trimmed = strip_ws(seg);
                    if !line_buffer.is_empty() && !trimmed.is_empty() {
                        line_buffer.push(b' ');
                    }
                    line_buffer.extend_from_slice(trimmed);
                    seg_start = i + 1;

                    if term == b'{' && line_buffer.is_empty() {
                        self.errors.error(format!(
                            "Syntax error {}:{}: Block starts with no name.",
                            self.fname_str(),
                            cur_line
                        ));
                        return false;
                    }
                    if line_buffer.is_empty() {
                        if term == b'}' {
                            leave_scope(&mut stack, &mut parent_tag);
                        }
                        i += 1;
                        continue;
                    }

                    // Parse tag (ParseQuoteWord) then word (ParseCWord or
                    // ParseQuoteWord), exactly like the C++.
                    let lb = line_buffer.clone();
                    let mut consumed = 0usize;
                    let (mut tag, used) = match parse_quote_word(&lb) {
                        Some(x) => x,
                        None => {
                            self.errors.error(format!(
                                "Syntax error {}:{}: Malformed tag",
                                self.fname_str(),
                                cur_line
                            ));
                            return false;
                        }
                    };
                    consumed += used;
                    let rest = &lb[consumed..];
                    let mut word: Vec<u8> = Vec::new();
                    let mut no_word = false;
                    if let Some((w, u)) = parse_c_word(rest) {
                        word = w;
                        consumed += u;
                    } else if let Some((w, u)) = parse_quote_word(rest) {
                        word = w;
                        consumed += u;
                    } else if term != b'{' {
                        word = std::mem::take(&mut tag);
                    } else {
                        no_word = true;
                    }
                    if consumed < lb.len() {
                        // strlen(Pos) != 0 — trailing junk (NUL-terminated
                        // semantics: junk after a NUL is invisible, but our
                        // parser never produces interior NULs here).
                        self.errors.error(format!(
                            "Syntax error {}:{}: Extra junk after value",
                            self.fname_str(),
                            cur_line
                        ));
                        return false;
                    }

                    // Go down a level
                    if term == b'{' {
                        stack.push(parent_tag.clone());
                        if as_sectional && !word.is_empty() {
                            tag.extend_from_slice(b"::");
                            tag.extend_from_slice(&word);
                            word.clear();
                        }
                        if parent_tag.is_empty() {
                            parent_tag = String::from_utf8_lossy(&tag).into_owned();
                            tag.clear();
                        } else {
                            parent_tag.push_str("::");
                            parent_tag.push_str(&String::from_utf8_lossy(&tag));
                            tag.clear();
                        }
                    }

                    // Generate the item name
                    let item: Vec<u8> = if parent_tag.is_empty() {
                        tag.clone()
                    } else if term != b'{' || !tag.is_empty() {
                        let mut it = parent_tag.clone().into_bytes();
                        it.extend_from_slice(b"::");
                        it.extend_from_slice(&tag);
                        it
                    } else {
                        parent_tag.clone().into_bytes()
                    };

                    // Specials
                    if !tag.is_empty() && tag[0] == b'#' {
                        if !parent_tag.is_empty() {
                            self.errors.error(format!(
                                "Syntax error {}:{}: Directives can only be done at the top level",
                                self.fname_str(),
                                cur_line
                            ));
                            return false;
                        }
                        let directive = tag[1..].to_vec();
                        if directive == b"clear" {
                            self.config.clear(&word);
                        } else if directive == b"include" {
                            if depth > 10 {
                                self.errors.error(format!(
                                    "Syntax error {}:{}: Too many nested includes",
                                    self.fname_str(),
                                    cur_line
                                ));
                                return false;
                            }
                            let is_dir = word.len() > 2 && word.last() == Some(&b'/');
                            let ok = if is_dir {
                                self.read_config_dir(&word, as_sectional, depth + 1)
                            } else {
                                self.read_config_file(&word, as_sectional, depth + 1)
                            };
                            if !ok {
                                self.errors.error(format!(
                                    "Syntax error {}:{}: Included from here",
                                    self.fname_str(),
                                    cur_line
                                ));
                                return false;
                            }
                        } else if directive == b"x-apt-configure-index" {
                            if !self.load_configuration_index(&word) {
                                self.errors.warning(format!(
                                    "Loading the configure index {} in file {}:{} failed!",
                                    String::from_utf8_lossy(&word),
                                    self.fname_str(),
                                    cur_line
                                ));
                                return false;
                            }
                        } else {
                            self.errors.error(format!(
                                "Syntax error {}:{}: Unsupported directive '{}'",
                                self.fname_str(),
                                cur_line,
                                String::from_utf8_lossy(&directive)
                            ));
                            return false;
                        }
                    } else if tag.is_empty() && !no_word && word == b"#clear" {
                        self.errors.error(format!("Syntax error {}:{}: clear directive requires an option tree as argument", self.fname_str(), cur_line));
                        return false;
                    } else if !no_word {
                        self.config.set(&item, &word);
                    }

                    line_buffer.clear();
                    if term == b'}' {
                        leave_scope(&mut stack, &mut parent_tag);
                    }
                    i += 1;
                    continue;
                }
                i += 1;
            }
            // remainder of fragment -> line_buffer (_strstrip semantics)
            {
                let rest = str_strip(&fragment[seg_start..]);
                if !rest.is_empty() {
                    if !line_buffer.is_empty() {
                        line_buffer.push(b' ');
                    }
                    line_buffer.extend_from_slice(rest);
                }
            }
        }

        if !line_buffer.is_empty() {
            self.errors.error(format!(
                "Syntax error {}:{}: Extra junk at end of file",
                self.fname_str(),
                cur_line
            ));
            return false;
        }
        true
    }
}

fn leave_scope(stack: &mut Vec<String>, parent: &mut String) {
    match stack.pop() {
        Some(p) => *parent = p,
        None => parent.clear(),
    }
}

// ---------------------------------------------------------------------------
// GetListOfFilesInDir — port of fileutl.cc (ext-filtered variant)
// ---------------------------------------------------------------------------

/// MatchAgainstConfig — regex list from a config key.
struct MatchAgainstConfig {
    patterns: Vec<regex::Regex>,
}

impl MatchAgainstConfig {
    fn new(config: &Config, errors: &mut Errors, key: &[u8]) -> Self {
        let strings = config.find_vector(errors, key, b"", false);
        let mut patterns = Vec::new();
        for s in &strings {
            match regex::RegexBuilder::new(&String::from_utf8_lossy(s))
                .case_insensitive(true)
                .build()
            {
                Ok(re) => patterns.push(re),
                Err(_) => errors.warning(format!(
                    "Invalid regular expression '{}' in configuration option '{}' will be ignored.",
                    String::from_utf8_lossy(s),
                    String::from_utf8_lossy(key)
                )),
            }
        }
        MatchAgainstConfig { patterns }
    }
    /// regexec unanchored search; NULL pattern list (empty config) never
    /// matches — but a NULL *entry* also never matches, and if patterns
    /// list itself is just [NULL] Match returns false.
    fn is_match(&self, s: &[u8]) -> bool {
        let text = String::from_utf8_lossy(s);
        self.patterns.iter().any(|re| re.is_match(&text))
    }
}

/// GetListOfFilesInDir(Dir, "conf", SortList=true, AllowNoExt=true)
/// -> ext = ["conf", ""].
fn get_list_of_files_in_dir(dir: &[u8], config: &Config, errors: &mut Errors) -> Vec<Vec<u8>> {
    let mut list = Vec::new();
    let ext: Vec<Vec<u8>> = vec![b"conf".to_vec(), Vec::new()];
    let sort_list = true;

    let debug = config.find_b(errors, b"Debug::GetListOfFilesInDir", false);
    if debug {
        eprintln!(
            "Accept in {} only files with the following {} extensions:",
            String::from_utf8_lossy(dir),
            ext.len()
        );
        for e in &ext {
            if e.is_empty() {
                eprintln!("\tNO extension");
            } else {
                eprintln!("\t{} extension", String::from_utf8_lossy(e));
            }
        }
    }

    if !directory_exists(dir) {
        errors.error(format!(
            "List of files can't be created as '{}' is not a directory",
            String::from_utf8_lossy(dir)
        ));
        return list;
    }

    let silent_ignore = MatchAgainstConfig::new(config, errors, b"Dir::Ignore-Files-Silently");
    let rd = match std::fs::read_dir(std::ffi::OsStr::from_bytes(dir)) {
        Ok(r) => r,
        Err(e) => {
            let eno = e.raw_os_error().unwrap_or(0);
            if eno == 13 {
                errors.errno_msg(
                    MsgType::Warning,
                    "opendir",
                    format!("Unable to read {}", String::from_utf8_lossy(dir)),
                    eno,
                );
            } else {
                errors.errno_msg(
                    MsgType::Error,
                    "opendir",
                    format!("Unable to read {}", String::from_utf8_lossy(dir)),
                    eno,
                );
            }
            return list;
        }
    };

    let mut entries: Vec<(Vec<u8>, std::fs::DirEntry)> = Vec::new();
    for ent in rd.flatten() {
        entries.push((ent.file_name().as_bytes().to_vec(), ent));
    }
    // readdir order is arbitrary; C++ iterates readdir directly. We keep
    // readdir order (no sort until the end).
    for (name, ent) in entries {
        if name.first() == Some(&b'.') {
            continue;
        }
        let file = fl_combine(dir, &name);
        let ft = ent.file_type().ok();
        let d_is_reg = ft.map(|t| t.is_file()).unwrap_or(false);
        let d_is_dir = ft.map(|t| t.is_dir()).unwrap_or(false);
        if !d_is_reg && !real_file_exists(&file) {
            let d_ext = fl_extension(&name);
            let dirish = d_is_dir || directory_exists(&file);
            if dirish && (d_ext.is_empty() || !ext.contains(&d_ext)) {
                continue;
            }
            if !silent_ignore.is_match(&name) {
                errors.notice(format!(
                    "Ignoring '{}' in directory '{}' as it is not a regular file",
                    String::from_utf8_lossy(&name),
                    String::from_utf8_lossy(dir)
                ));
            }
            continue;
        }

        // extension check
        let d_ext = fl_extension(&name);
        if d_ext == name {
            // no extension
            if !ext.contains(&Vec::new()) {
                if debug {
                    eprintln!(
                        "Bad file: {} → no extension",
                        String::from_utf8_lossy(&name)
                    );
                }
                if !silent_ignore.is_match(&name) {
                    errors.notice(format!(
                        "Ignoring file '{}' in directory '{}' as it has no filename extension",
                        String::from_utf8_lossy(&name),
                        String::from_utf8_lossy(dir)
                    ));
                }
                continue;
            }
        } else if !ext.contains(&d_ext) {
            if debug {
                eprintln!(
                    "Bad file: {} → bad extension »{}«",
                    String::from_utf8_lossy(&name),
                    String::from_utf8_lossy(&fl_extension(&name))
                );
            }
            if !silent_ignore.is_match(&name) {
                errors.notice(format!(
                    "Ignoring file '{}' in directory '{}' as it has an invalid filename extension",
                    String::from_utf8_lossy(&name),
                    String::from_utf8_lossy(dir)
                ));
            }
            continue;
        }

        // bad-char check (run-parts style)
        let mut bad = false;
        for &c in &name {
            if !(c.is_ascii_alphabetic()
                || c.is_ascii_digit()
                || c == b'_'
                || c == b'-'
                || c == b':')
            {
                if c == b'.' && !ext.is_empty() {
                    continue;
                }
                bad = true;
                break;
            }
        }
        if bad {
            if debug {
                let c = name.iter().find(|&&c| {
                    !(c.is_ascii_alphabetic()
                        || c.is_ascii_digit()
                        || c == b'_'
                        || c == b'-'
                        || c == b':'
                        || (c == b'.' && !ext.is_empty()))
                });
                eprintln!(
                    "Bad file: {} → bad character »{}« in filename (period allowed: {})",
                    String::from_utf8_lossy(&name),
                    c.map(|&c| (c as char).to_string()).unwrap_or_default(),
                    if ext.is_empty() { "no" } else { "yes" }
                );
            }
            continue;
        }
        if name.last() == Some(&b'.') {
            if debug {
                eprintln!(
                    "Bad file: {} → Period as last character",
                    String::from_utf8_lossy(&name)
                );
            }
            continue;
        }

        if debug {
            eprintln!(
                "Accept file: {} in {}",
                String::from_utf8_lossy(&name),
                String::from_utf8_lossy(dir)
            );
        }
        list.push(file);
    }

    if sort_list {
        list.sort();
    }
    list
}

// ---------------------------------------------------------------------------
// CommandLine — port of apt-pkg/contrib/cmndline.cc + private-cmndline.cc
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum ArgFlags {
    HasArg = 1,
    IntLevel = 2,
    Boolean = 4,
    InvBoolean = 8,
    ConfigFile = 16 | 1,
    ArbItem = 32 | 1,
    None = 0,
}

impl ArgFlags {
    fn has(self, f: ArgFlags) -> bool {
        (self as u8) & (f as u8) == (f as u8)
    }
    fn is_boolean(self) -> bool {
        self == ArgFlags::None || self.has(ArgFlags::Boolean) || self.has(ArgFlags::InvBoolean)
    }
}

#[derive(Clone)]
struct Arg {
    short: u8,
    long: Option<&'static str>,
    conf_name: Option<&'static str>,
    flags: ArgFlags,
}

fn command_args(with_source: bool) -> Vec<Arg> {
    // getCommandArgs(APT_SORTPKG, CmdCalled): for CmdCalled=="help" the
    // program-specific args are skipped but the common args remain.
    let mut v = Vec::new();
    if with_source {
        v.push(Arg {
            short: b's',
            long: Some("source"),
            conf_name: Some("APT::SortPkgs::Source"),
            flags: ArgFlags::None,
        });
    }
    v.extend_from_slice(&[
        Arg {
            short: b'h',
            long: Some("help"),
            conf_name: Some("help"),
            flags: ArgFlags::None,
        },
        Arg {
            short: b'v',
            long: Some("version"),
            conf_name: Some("version"),
            flags: ArgFlags::None,
        },
        Arg {
            short: b'q',
            long: Some("quiet"),
            conf_name: Some("quiet"),
            flags: ArgFlags::IntLevel,
        },
        Arg {
            short: b'q',
            long: Some("silent"),
            conf_name: Some("quiet"),
            flags: ArgFlags::IntLevel,
        },
        Arg {
            short: b'c',
            long: Some("config-file"),
            conf_name: None,
            flags: ArgFlags::ConfigFile,
        },
        Arg {
            short: b'o',
            long: Some("option"),
            conf_name: None,
            flags: ArgFlags::ArbItem,
        },
    ]);
    v
}

/// long option name range compare: [name] vs literal, ci, equal length.
fn long_match(name: &[u8], long: &str) -> bool {
    name.len() == long.len() && name.eq_ignore_ascii_case(long.as_bytes())
}

struct ParseOutcome {
    files: Vec<Vec<u8>>,
    failed: bool,
}

/// HandleOpt — `opt_pos` is the byte index in argv[i] of the Opt pointer:
/// for short options the current option char, for long options the char
/// before OptEnd (last name char, or char before '=').
/// Returns Ok(ate) where ate means Opt reached NUL (cluster consumed).
#[allow(clippy::too_many_arguments)]
fn handle_opt(
    i: &mut usize,
    argc: usize,
    argv: &[Vec<u8>],
    opt_pos: usize,
    a: &Arg,
    preceed: bool,
    config: &mut Config,
    errors: &mut Errors,
) -> Result<bool, ()> {
    let token = &argv[*i];
    // Opt[1]: byte after the Opt char (0 if Opt is last)
    let next_b = token.get(opt_pos + 1).copied().unwrap_or(0);
    let mut argument: Option<Vec<u8>> = None;
    let mut certain_arg = false;
    let mut inc_i = 0usize;
    if next_b == 0 {
        if *i + 1 < argc && argv[*i + 1].first() != Some(&b'-') {
            argument = Some(argv[*i + 1].clone());
        }
        inc_i = 1;
    } else if next_b == b'=' {
        certain_arg = true;
        argument = Some(token[opt_pos + 2..].to_vec());
    } else {
        argument = Some(token[opt_pos + 1..].to_vec());
    }

    // Option is an argument set
    if a.flags.has(ArgFlags::HasArg) {
        let arg_str = match argument {
            Some(s) => s,
            None => {
                errors.error(format!(
                    "Option {} requires an argument.",
                    String::from_utf8_lossy(&argv[*i])
                ));
                return Err(());
            }
        };
        // Opt += strlen(Opt); I += IncI — before the dispatch, so error
        // messages see the *next* argv element.
        *i += inc_i;
        if a.flags.has(ArgFlags::ConfigFile) {
            let mut p = ConfigParser {
                config: &mut *config,
                errors: &mut *errors,
                fname: Vec::new(),
            };
            if !p.read_config_file(&arg_str, false, 0) {
                return Err(());
            }
        } else if a.flags.has(ArgFlags::ArbItem) {
            match arg_str.iter().position(|&c| c == b'=') {
                Some(j) => config.set(&arg_str[..j], &arg_str[j + 1..]),
                None => {
                    errors.error(format!(
                        "Option {}: Configuration item specification must have an =<val>.",
                        String::from_utf8_lossy(&argv[*i])
                    ));
                    return Err(());
                }
            }
        } else if let Some(cn) = a.conf_name {
            config.set(cn.as_bytes(), &arg_str);
        }
        return Ok(true);
    }

    // Option is an integer level
    if a.flags.has(ArgFlags::IntLevel) {
        if let Some(arg_str) = &argument {
            let (val, end) = strtol_base10(arg_str);
            // Conversion failed and the argument was specified with =
            if end == 0 && certain_arg {
                errors.error(format!(
                    "Option {} requires an integer argument, not '{}'",
                    String::from_utf8_lossy(&argv[*i]),
                    String::from_utf8_lossy(arg_str)
                ));
                return Err(());
            }
            // Conversion ok: digits parsed and fully consumed (*EndPtr==0)
            if end != 0 && end == arg_str.len() {
                if let Some(cn) = a.conf_name {
                    // strtol -> unsigned long -> %lu formatting
                    config.set(cn.as_bytes(), (val as u64).to_string().as_bytes());
                }
                *i += inc_i;
                return Ok(true);
            }
        }
        // Increase the level
        if let Some(cn) = a.conf_name {
            let cur = config.find_i(errors, cn.as_bytes(), 0);
            config.set_int(cn.as_bytes(), cur.wrapping_add(1));
        }
        return Ok(false);
    }

    // Option is a boolean
    let mut sense: i32 = -1;
    let mut ate = false;
    loop {
        let mut from_buffer = false;
        if argument.is_none() {
            if !preceed {
                break;
            }
            let av = &argv[*i];
            if av.len() >= 300 {
                errors.error(format!(
                    "Option '{}' is too long",
                    String::from_utf8_lossy(av)
                ));
                return Err(());
            }
            // Skip the leading dashes
            let mut j = 0usize;
            while j < av.len() && av[j] == b'-' {
                j += 1;
            }
            // JEnd = first '-' after the dashes
            match av[j..].iter().position(|&c| c == b'-') {
                Some(d) => {
                    argument = Some(av[j..j + d].to_vec());
                    from_buffer = true;
                    certain_arg = true;
                }
                None => break,
            }
        }
        let arg_str = argument.clone().unwrap();
        match string_to_bool_opt(&arg_str) {
            Some(sv) => {
                sense = sv;
                // Eat the argument unless it came from the preceed buffer
                if !from_buffer {
                    *i += inc_i;
                    ate = true;
                }
                break;
            }
            None => {
                if certain_arg {
                    errors.error(format!(
                        "Sense {} is not understood, try true or false.",
                        String::from_utf8_lossy(&arg_str)
                    ));
                    return Err(());
                }
                argument = None;
                continue;
            }
        }
    }

    if sense == -1 {
        sense = if a.flags.has(ArgFlags::InvBoolean) {
            0
        } else {
            1
        };
    }
    if let Some(cn) = a.conf_name {
        config.set_int(cn.as_bytes(), sense);
    }
    Ok(ate)
}

fn cmdl_parse(
    args: &[Arg],
    argv: &[Vec<u8>],
    config: &mut Config,
    errors: &mut Errors,
) -> ParseOutcome {
    let argc = argv.len();
    let mut files: Vec<Vec<u8>> = Vec::new();
    let mut i = 1usize;
    'outer: while i < argc {
        let opt = argv[i].clone();
        if opt.first() != Some(&b'-') {
            files.push(opt);
            i += 1;
            continue;
        }
        // Opt points past first '-'
        let mut opos = 1usize; // index into opt of current Opt char
        if opos >= opt.len() {
            // "-" alone: Opt="" -> short loop doesn't run
            i += 1;
            continue;
        }
        if opt[opos] == b'-' && opos + 1 == opt.len() {
            // "--": end of options
            i += 1;
            break 'outer;
        }
        if opt[opos] != b'-' {
            // short option cluster
            while opos < opt.len() {
                let ch = opt[opos];
                if ch == 0 {
                    break;
                }
                let aidx = match args.iter().position(|a| a.short == ch) {
                    Some(p) => p,
                    None => {
                        errors.error(format!(
                            "Command line option '{}' [from {}] is not understood in combination with the other options.",
                            ch as char,
                            String::from_utf8_lossy(&opt)
                        ));
                        return ParseOutcome {
                            files,
                            failed: true,
                        };
                    }
                };
                let a = &args[aidx];
                match handle_opt(&mut i, argc, argv, opos, a, false, config, errors) {
                    Ok(ate) => {
                        if ate {
                            opos = opt.len();
                        }
                    }
                    Err(()) => {
                        return ParseOutcome {
                            files,
                            failed: true,
                        }
                    }
                }
                if opos < opt.len() {
                    opos += 1;
                }
            }
            i += 1;
            continue;
        }

        // long option: Opt++ past second '-'
        opos += 1;
        let name_start = opos;
        let eq = opt[name_start..]
            .iter()
            .position(|&c| c == b'=')
            .map(|p| name_start + p)
            .unwrap_or(opt.len());
        let opt_end = eq; // OptEnd = strchrnul(Opt,'=')
        let name = &opt[name_start..opt_end];

        let mut aidx: Option<usize> = None;
        for (idx, a) in args.iter().enumerate() {
            if let Some(lo) = a.long {
                if long_match(name, lo) {
                    aidx = Some(idx);
                    break;
                }
            }
        }
        let mut preceed = false;
        if aidx.is_none() {
            // try no- prefix: first '-' within [name_start, opt_end)
            match opt[name_start..opt_end].iter().position(|&c| c == b'-') {
                Some(d) => {
                    let sub_start = name_start + d + 1;
                    let sub = &opt[sub_start..opt_end];
                    for (idx, a) in args.iter().enumerate() {
                        if let Some(lo) = a.long {
                            if long_match(sub, lo) {
                                aidx = Some(idx);
                                break;
                            }
                        }
                    }
                    if aidx.is_none() && opt_end - sub_start == 1 {
                        let ch = opt[sub_start];
                        for (idx, a) in args.iter().enumerate() {
                            if a.short == ch {
                                aidx = Some(idx);
                                break;
                            }
                        }
                    }
                    if aidx.is_none() {
                        errors.error(format!(
                            "Command line option {} is not understood in combination with the other options",
                            String::from_utf8_lossy(&opt)
                        ));
                        return ParseOutcome {
                            files,
                            failed: true,
                        };
                    }
                    let arg = &args[aidx.unwrap()];
                    if !arg.flags.is_boolean() {
                        errors.error(format!(
                            "Command line option {} is not boolean",
                            String::from_utf8_lossy(&opt)
                        ));
                        return ParseOutcome {
                            files,
                            failed: true,
                        };
                    }
                    preceed = true;
                }
                None => {
                    errors.error(format!(
                        "Command line option {} is not understood in combination with the other options",
                        String::from_utf8_lossy(&opt)
                    ));
                    return ParseOutcome {
                        files,
                        failed: true,
                    };
                }
            }
        }
        let a = &args[aidx.unwrap()];
        // OptEnd-- : Opt passed to HandleOpt is the char before OptEnd.
        if opt_end == 0 {
            // can't happen (name_start >= 2)
        }
        let opt_pos = opt_end - 1;
        match handle_opt(&mut i, argc, argv, opt_pos, a, preceed, config, errors) {
            Ok(_) => {}
            Err(()) => {
                return ParseOutcome {
                    files,
                    failed: true,
                }
            }
        }
        i += 1;
    }
    while i < argc {
        files.push(argv[i].clone());
        i += 1;
    }
    save_in_config(argc, argv, config);
    ParseOutcome {
        files,
        failed: false,
    }
}

/// SaveInConfig — builds CommandLine::AsString.
fn save_in_config(argc: usize, argv: &[Vec<u8>], config: &mut Config) {
    let cap = 100 + argc * 50;
    let mut cmdline: Vec<u8> = vec![0; cap];
    let mut length = 0usize;
    let mut last_was_option = false;
    let mut close_quote = false;
    let mut i = 0usize;
    while i < argc && length < cap {
        let arg = &argv[i];
        let mut j = 0usize;
        while j < arg.len() && arg[j] != 0 && length + 2 < cap {
            let c = arg[j];
            if c == b'"' || c == b'\'' || c == b'\r' || c == b'\n' {
                j += 1;
                continue;
            }
            cmdline[length] = c;
            length += 1;
            if last_was_option && c == b'=' {
                // possibly an option arg with spaces -> quote it
                if arg[j + 1..].contains(&b' ') {
                    cmdline[length] = b'\'';
                    length += 1;
                    close_quote = true;
                }
            }
            j += 1;
        }
        if close_quote {
            cmdline[length] = b'\'';
            length += 1;
            close_quote = false;
        }
        if length > 0 && cmdline[length - 1] == b'o' {
            last_was_option = true;
        }
        cmdline[length] = b' ';
        length += 1;
        i += 1;
    }
    length = length.saturating_sub(1);
    cmdline[length] = 0;
    let end = cmdline.iter().position(|&c| c == 0).unwrap_or(length);
    config.set(b"CommandLine::AsString", &cmdline[..end]);
}

/// CommandLine::GetCommand — returns "help" or None.
fn get_command(argc: usize, argv: &[Vec<u8>]) -> Option<&'static str> {
    // first "--"
    for (i, arg) in argv.iter().enumerate().take(argc).skip(1) {
        if *arg == b"--" {
            if argv.iter().take(i).skip(1).any(|a| *a == b"help") {
                return Some("help");
            }
            if argv.get(i + 1).map(|a| a.as_slice()) == Some(b"help".as_slice()) {
                return Some("help");
            }
            return None;
        }
    }
    for arg in argv.iter().take(argc).skip(1) {
        if arg.first() == Some(&b'-') {
            continue;
        }
        if *arg == b"help" {
            return Some("help");
        }
    }
    None
}

// ---------------------------------------------------------------------------
// pkgTagSection / pkgTagFile — port of tagfile.cc
// ---------------------------------------------------------------------------

const TAGFILE_SIZE: usize = 32 * 1024;

#[derive(Clone, Copy)]
struct TagData {
    start_tag: usize,
    end_tag: usize,
    start_value: usize,
}

/// pkgTagSection — operates on a byte slice [section_start, end).
/// TagData offsets are relative to section start. `buf` is the whole
/// backing buffer shared with the TagFile (Rc, no copy per step).
struct TagSection {
    tags: Vec<TagData>,
    section: usize,
    stop: usize,
    buf: Rc<Vec<u8>>,
}

impl TagSection {
    fn new() -> Self {
        Self {
            tags: Vec::new(),
            section: 0,
            stop: 0,
            buf: Rc::new(Vec::new()),
        }
    }

    fn size(&self) -> usize {
        self.stop - self.section
    }

    /// pkgTagSection::Scan(Start, MaxLength, Restart)
    /// `start`/`max_length` are absolute indices into `data`.
    fn scan(&mut self, data: &Rc<Vec<u8>>, start: usize, max_length: usize, restart: bool) -> bool {
        self.buf = data.clone();
        self.section = start;
        let end = start + max_length;

        let mut stop: usize;
        if !restart && !self.tags.is_empty() {
            // resume: Stop = Section + Tags.back().StartTag; find '\n' after
            let back = self.tags.last().unwrap().start_tag + self.section;
            if end <= back {
                return false;
            }
            match memchr(&self.buf, back, end, b'\n') {
                Some(p) => stop = p + 1,
                None => return false,
            }
        } else {
            stop = self.section;
            if !self.tags.is_empty() {
                self.tags.clear();
            }
        }

        // C++ checks `Stop == 0` which is a null-pointer test — Stop is a
        // pointer into the buffer and is never null here, so no check.

        let mut pending: Option<TagData> = None;
        while stop < end {
            // TrimRecord(true) is a no-op
            if stop == end {
                return true;
            }
            // Start a new tag?
            if !is_space_ascii(self.buf[stop]) {
                if let Some(td) = pending.take() {
                    if td.start_value != 0 {
                        self.tags.push(td);
                    }
                }
                let start_tag = stop - self.section;
                // find ':'
                let colon = match memchr(&self.buf, stop, end, b':') {
                    Some(p) => p,
                    None => return false,
                };
                // find end of tag name
                let mut end_tag = colon as isize - 1;
                while end_tag > stop as isize && is_space_ascii(self.buf[end_tag as usize]) {
                    end_tag -= 1;
                }
                end_tag += 1;
                // find beginning of value
                let mut vstart = colon + 1;
                while vstart < end && is_space_ascii(self.buf[vstart]) {
                    if self.buf[vstart] == b'\n'
                        && (vstart + 1 >= self.buf.len() || self.buf[vstart + 1] != b' ')
                    {
                        break;
                    }
                    vstart += 1;
                }
                if vstart >= end {
                    return false;
                }
                pending = Some(TagData {
                    start_tag,
                    end_tag: (end_tag as usize) - self.section,
                    start_value: vstart - self.section,
                });
                stop = match memchr(&self.buf, vstart, end, b'\n') {
                    Some(p) => p,
                    None => return false,
                };
            } else {
                stop = match memchr(&self.buf, stop, end, b'\n') {
                    Some(p) => p,
                    None => return false,
                };
            }

            // skip '\r's after the newline
            while stop + 1 < end && self.buf.get(stop + 1) == Some(&b'\r') {
                stop += 1;
            }

            // Double newline marks the end of the record
            if stop + 1 < end && self.buf.get(stop + 1) == Some(&b'\n') {
                if let Some(td) = pending.take() {
                    if td.start_value != 0 {
                        self.tags.push(td);
                    }
                }
                self.tags.push(TagData {
                    start_tag: stop - self.section,
                    end_tag: 0,
                    start_value: 0,
                });
                // TrimRecord(false): consume the \n\r run
                while stop < end && (self.buf[stop] == b'\n' || self.buf[stop] == b'\r') {
                    stop += 1;
                }
                self.stop = stop;
                return true;
            }
            stop += 1;
        }
        false
    }

    /// pkgTagSection::Trim — trim trailing newline garbage.
    fn trim(&mut self) {
        while self.stop > self.section + 2
            && (self.buf[self.stop - 2] == b'\n' || self.buf[self.stop - 2] == b'\r')
        {
            self.stop -= 1;
        }
    }

    fn is_sentinel(td: &TagData) -> bool {
        td.start_value == 0 && td.end_tag == 0
    }

    /// Find(StringView) — last occurrence, case-insensitive.
    fn find_pos(&self, tag: &[u8]) -> Option<usize> {
        for (idx, td) in self.tags.iter().enumerate().rev() {
            if Self::is_sentinel(td) {
                continue;
            }
            let name_start = self.section + td.start_tag;
            let name_end = self.section + td.end_tag;
            let name = &self.buf[name_start..name_end];
            if name.len() == tag.len() && name.eq_ignore_ascii_case(tag) {
                return Some(idx);
            }
        }
        None
    }

    /// FindInternal — value range [Start,End) for tag index.
    fn find_internal(&self, pos: usize) -> Option<(usize, usize)> {
        let td = *self.tags.get(pos)?;
        let next = *self.tags.get(pos + 1)?;
        let start = self.section + td.start_value;
        let mut end = self.section + next.start_tag;
        if start > end {
            return None;
        }
        while end > start && is_space_ascii(self.buf[end - 1]) {
            end -= 1;
        }
        Some((start, end))
    }

    /// Find(StringView) -> value bytes (leading ws skipped at scan time,
    /// trailing isspace stripped).
    fn find(&self, tag: &[u8]) -> Vec<u8> {
        match self.find_pos(tag).and_then(|p| self.find_internal(p)) {
            Some((s, e)) => self.buf[s..e].to_vec(),
            None => Vec::new(),
        }
    }

    /// FindRaw — value including leading whitespace after ':'.
    fn find_raw(&self, tag: &[u8]) -> Vec<u8> {
        let Some(pos) = self.find_pos(tag) else {
            return Vec::new();
        };
        let td = self.tags[pos];
        let next = match self.tags.get(pos + 1) {
            Some(n) => *n,
            None => return Vec::new(),
        };
        let colon_region_start = self.section + td.end_tag;
        let colon_region_end = self.section + td.start_value;
        let colon = match memchr_range(&self.buf, colon_region_start, colon_region_end, b':') {
            Some(p) => p + 1,
            None => return Vec::new(),
        };
        let mut end = self.section + next.start_tag;
        if colon > end {
            return Vec::new();
        }
        while end > colon && is_space_ascii(self.buf[end - 1]) {
            end -= 1;
        }
        self.buf[colon..end].to_vec()
    }

    /// Write — ordered pass over Order, then unordered tags in file order.
    fn write<W: Write>(&self, out: &mut W, order: &[&[u8]], errors: &mut Errors) -> bool {
        for name in order {
            if self.find_pos(name).is_some() {
                let val = self.find_raw(name);
                if !write_tag(out, name, &val, errors) {
                    return false;
                }
            }
        }
        for td in &self.tags {
            if Self::is_sentinel(td) {
                continue;
            }
            let name_start = self.section + td.start_tag;
            let name_end = self.section + td.end_tag;
            let fieldname = &self.buf[name_start..name_end];
            if order
                .iter()
                .any(|o| o.len() == fieldname.len() && fieldname.eq_ignore_ascii_case(o))
            {
                continue;
            }
            let name = fieldname.to_vec();
            let val = self.find_raw(&name);
            if !write_tag(out, &name, &val, errors) {
                return false;
            }
        }
        true
    }
}

fn memchr(buf: &[u8], start: usize, end: usize, c: u8) -> Option<usize> {
    if start >= end || end > buf.len() {
        return None;
    }
    buf[start..end]
        .iter()
        .position(|&b| b == c)
        .map(|p| start + p)
}

fn memchr_range(buf: &[u8], start: usize, end: usize, c: u8) -> Option<usize> {
    memchr(buf, start, end, c)
}

/// WriteTag — ": " unless value empty or starts with space, then ":".
fn write_tag<W: Write>(out: &mut W, tag: &[u8], value: &[u8], errors: &mut Errors) -> bool {
    let mut line = Vec::with_capacity(tag.len() + value.len() + 3);
    line.extend_from_slice(tag);
    if value.is_empty() || is_space_ascii(value[0]) {
        line.push(b':');
    } else {
        line.extend_from_slice(b": ");
    }
    line.extend_from_slice(value);
    line.push(b'\n');
    out_write_all(out, &line, errors)
}

/// stdout FileFd::Write — EPIPE exits 141 (SIGPIPE death), other errors
/// queue "Write error - write (errno: msg)".
fn out_write_all(out: &mut impl Write, data: &[u8], errors: &mut Errors) -> bool {
    match out.write_all(data) {
        Ok(()) => true,
        Err(e) => {
            if e.raw_os_error() == Some(32) {
                // EPIPE — real process dies of SIGPIPE before write() returns
                std::process::exit(141);
            }
            let eno = e.raw_os_error().unwrap_or(0);
            errors.fd_errno("write", "Write error".to_string(), eno);
            false
        }
    }
}

// ---------------------------------------------------------------------------
// pkgTagFile — streaming 32KiB rotating buffer port of tagfile.cc
// ---------------------------------------------------------------------------

struct TagFile {
    file: std::fs::File,
    name: String,
    buf: Rc<Vec<u8>>,
    start: usize,
    end: usize,
    done: bool,
    i_offset: u64,
    size: usize,
}

impl TagFile {
    fn new(file: std::fs::File, name: &[u8], errors: &mut Errors) -> Self {
        let size = TAGFILE_SIZE + 4;
        let mut tf = Self {
            file,
            name: String::from_utf8_lossy(name).into_owned(),
            buf: Rc::new(vec![0u8; size]),
            start: 0,
            end: 0,
            done: false,
            i_offset: 0,
            size,
        };
        tf.fill(errors);
        tf
    }

    fn offset(&self) -> u64 {
        self.i_offset
    }

    /// FillBuffer — read up to dataSize at End; partial -> Done.
    fn fill_buffer(&mut self, errors: &mut Errors) -> bool {
        let data_size = self.size - (self.end + 1);
        let mut actual = 0usize;
        loop {
            let buf = Rc::make_mut(&mut self.buf);
            match self
                .file
                .read(&mut buf[self.end + actual..self.end + data_size])
            {
                Ok(0) => break,
                Ok(n) => actual += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let eno = e.raw_os_error().unwrap_or(0);
                    errors.fd_errno("read", "Read error".to_string(), eno);
                    return false;
                }
            }
            if actual >= data_size {
                break;
            }
        }
        if actual != data_size {
            self.done = true;
        }
        self.end += actual;
        true
    }

    /// Resize — double the buffer (fails past 1MiB+1).
    fn resize(&mut self) -> bool {
        if self.size > 1024 * 1024 + 1 {
            return false;
        }
        self.resize_to(self.size * 2)
    }

    fn resize_to(&mut self, new_size: usize) -> bool {
        let end_size = self.end - self.start;
        let mut nb = vec![0u8; new_size];
        nb[..end_size].copy_from_slice(&self.buf[self.start..self.start + end_size]);
        self.buf = Rc::new(nb);
        self.size = new_size;
        self.start = 0;
        self.end = end_size;
        true
    }

    /// Fill — memmove tail to start, top up, EOF newline padding.
    fn fill(&mut self, errors: &mut Errors) -> bool {
        let end_size = self.end - self.start;
        if end_size != 0 {
            let buf = Rc::make_mut(&mut self.buf);
            buf.copy_within(self.start..self.end, 0);
            self.start = end_size;
            self.end = end_size;
        } else {
            self.start = 0;
            self.end = 0;
        }
        let mut actual = 0usize;
        while !self.done && self.size > actual + 1 {
            if !self.fill_buffer(errors) {
                return false;
            }
            actual = self.end;
        }
        self.start = 0;
        if self.done {
            if end_size <= 3 && actual == 0 {
                return false;
            }
            if self.size - self.end < 4 {
                return true;
            }
            // count '\n' scanning back from End while *E is \n or \r
            let mut line_count = 0usize;
            let mut e = self.end as isize - 1;
            while e >= 0 {
                let c = self.buf[e as usize];
                if c != b'\n' && c != b'\r' {
                    break;
                }
                if c == b'\n' {
                    line_count += 1;
                }
                e -= 1;
            }
            if line_count < 2 {
                if self.end >= self.size {
                    self.resize_to(self.size + 3);
                }
                let buf = Rc::make_mut(&mut self.buf);
                while line_count < 2 {
                    buf[self.end] = b'\n';
                    self.end += 1;
                    line_count += 1;
                }
            }
        }
        true
    }

    /// Step — scan next section; on failure fill/resize and retry.
    fn step(&mut self, section: &mut TagSection, errors: &mut Errors) -> bool {
        let avail = self.end - self.start;
        if !section.scan(&self.buf, self.start, avail, true) {
            loop {
                if !self.fill(errors) {
                    return false;
                }
                let avail = self.end - self.start;
                if section.scan(&self.buf, self.start, avail, false) {
                    break;
                }
                if !self.resize() {
                    errors.error(format!(
                        "Unable to parse package file {} ({})",
                        self.name, 1
                    ));
                    return false;
                }
                let avail = self.end - self.start;
                if !section.scan(&self.buf, self.start, avail, false) {
                    continue;
                }
                break;
            }
        }
        let tag_size = section.size();
        self.start += tag_size;
        self.i_offset += tag_size as u64;
        section.trim();
        true
    }
}

// ---------------------------------------------------------------------------
// Order arrays — port of tagfile-order.c
// ---------------------------------------------------------------------------

static TF_REWRITE_PACKAGE_ORDER: &[&[u8]] = &[
    b"Package",
    b"Package-Type",
    b"Architecture",
    b"Subarchitecture",
    b"Version",
    b"Kernel-Version",
    b"Built-Using",
    b"Static-Built-Using",
    b"Built-For-Profiles",
    b"Auto-Built-Package",
    b"Multi-Arch",
    b"Status",
    b"Priority",
    b"Build-Essential",
    b"Protected",
    b"Important",
    b"Essential",
    b"Installer-Menu-Item",
    b"Section",
    b"Source",
    b"Origin",
    b"Phased-Update-Percentage",
    b"Maintainer",
    b"Original-Maintainer",
    b"Bugs",
    b"Config-Version",
    b"Conffiles",
    b"Triggers-Awaited",
    b"Triggers-Pending",
    b"Installed-Size",
    b"Provides",
    b"Pre-Depends",
    b"Depends",
    b"Recommends",
    b"Suggests",
    b"Conflicts",
    b"Breaks",
    b"Replaces",
    b"Enhances",
    b"Filename",
    b"MSDOS-Filename",
    b"Size",
    b"MD5sum",
    b"SHA1",
    b"SHA256",
    b"SHA512",
    b"Homepage",
    b"Description",
    b"Description-md5",
    b"Tag",
    b"Task",
];

static TF_REWRITE_SOURCE_ORDER: &[&[u8]] = &[
    b"Package",
    b"Source",
    b"Format",
    b"Binary",
    b"Architecture",
    b"Version",
    b"Priority",
    b"Section",
    b"Origin",
    b"Maintainer",
    b"Original-Maintainer",
    b"Uploaders",
    b"Dm-Upload-Allowed",
    b"Standards-Version",
    b"Build-Depends",
    b"Build-Depends-Arch",
    b"Build-Depends-Indep",
    b"Build-Conflicts",
    b"Build-Conflicts-Arch",
    b"Build-Conflicts-Indep",
    b"Testsuite",
    b"Testsuite-Triggers",
    b"Homepage",
    b"Description",
    b"Vcs-Browser",
    b"Vcs-Browse",
    b"Vcs-Arch",
    b"Vcs-Bzr",
    b"Vcs-Cvs",
    b"Vcs-Darcs",
    b"Vcs-Git",
    b"Vcs-Hg",
    b"Vcs-Mtn",
    b"Vcs-Svn",
    b"Directory",
    b"Package-List",
    b"Files",
    b"Checksums-Md5",
    b"Checksums-Sha1",
    b"Checksums-Sha256",
    b"Checksums-Sha512",
];

// ---------------------------------------------------------------------------
// pkgInitConfig / BinarySpecificConfiguration / pkgInitSystem
// ---------------------------------------------------------------------------

fn pkg_init_config(config: &mut Config, errors: &mut Errors) -> bool {
    config.cnd_set(b"APT::Architecture", b"amd64");
    if !config.exists(b"APT::Build-Essential") {
        config.set(b"APT::Build-Essential::", b"build-essential");
    }
    config.cnd_set(b"APT::Install-Recommends", b"true");
    config.cnd_set(b"APT::Install-Suggests", b"false");
    config.cnd_set(
        b"APT::Key::Assert-Pubkey-Algo",
        b">=rsa2048,ed25519,ed448,nistp256,nistp384,nistp512,brainpoolP256r1,brainpoolP320r1,brainpoolP384r1,brainpoolP512r1,secp256k1",
    );
    config.cnd_set(
        b"APT::Key::Assert-Pubkey-Algo::Next",
        b">=rsa2048,ed25519,ed448,nistp256,nistp384,nistp512",
    );
    config.cnd_set(
        b"APT::Key::Assert-Pubkey-Algo::Future",
        b">=rsa3072,ed25519,ed448",
    );
    config.cnd_set(b"Dir", b"/");

    config.cnd_set(b"Dir::State", b"var/lib/apt");
    config.cnd_set(b"Dir::State::lists", b"lists/");
    config.cnd_set(b"Dir::State::cdroms", b"cdroms.list");

    config.cnd_set(b"Dir::Cache", b"var/cache/apt");
    config.cnd_set(b"Dir::Cache::archives", b"archives/");
    config.cnd_set(b"Dir::Cache::srcpkgcache", b"srcpkgcache.bin");
    config.cnd_set(b"Dir::Cache::pkgcache", b"pkgcache.bin");

    config.cnd_set(b"Dir::Etc", b"etc/apt");
    config.cnd_set(b"Dir::Etc::sourcelist", b"sources.list");
    config.cnd_set(b"Dir::Etc::sourceparts", b"sources.list.d");
    config.cnd_set(b"Dir::Etc::main", b"apt.conf");
    config.cnd_set(b"Dir::Etc::netrc", b"auth.conf");
    config.cnd_set(b"Dir::Etc::netrcparts", b"auth.conf.d");
    config.cnd_set(b"Dir::Etc::parts", b"apt.conf.d");
    config.cnd_set(b"Dir::Etc::preferences", b"preferences");
    config.cnd_set(b"Dir::Etc::preferencesparts", b"preferences.d");
    config.cnd_set(b"Dir::Etc::trusted", b"trusted.gpg");
    config.cnd_set(b"Dir::Etc::trustedparts", b"trusted.gpg.d");
    config.cnd_set(b"Dir::Bin::methods", b"/usr/lib/apt/methods");
    config.cnd_set(b"Dir::Bin::solvers::", b"/usr/lib/apt/solvers");
    config.cnd_set(b"Dir::Bin::planners::", b"/usr/lib/apt/planners");
    config.cnd_set(b"Dir::Media::MountPath", b"/media/apt");

    config.cnd_set(b"Dir::Log", b"var/log/apt");
    config.cnd_set(b"Dir::Log::Terminal", b"term.log");
    config.cnd_set(b"Dir::Log::History", b"history.log");
    config.cnd_set(b"Dir::Log::Planner", b"eipp.log.xz");

    config.set(b"Dir::Ignore-Files-Silently::", b"~$");
    config.set(b"Dir::Ignore-Files-Silently::", b"\\.disabled$");
    config.set(b"Dir::Ignore-Files-Silently::", b"\\.bak$");
    config.set(b"Dir::Ignore-Files-Silently::", b"\\.dpkg-[a-z]+$");
    config.set(b"Dir::Ignore-Files-Silently::", b"\\.ucf-[a-z]+$");
    config.set(b"Dir::Ignore-Files-Silently::", b"\\.save$");
    config.set(b"Dir::Ignore-Files-Silently::", b"\\.orig$");
    config.set(b"Dir::Ignore-Files-Silently::", b"\\.distUpgrade$");

    config.cnd_set(b"Acquire::AllowInsecureRepositories", b"false");
    config.cnd_set(b"Acquire::AllowWeakRepositories", b"false");
    config.cnd_set(b"Acquire::AllowDowngradeToInsecureRepositories", b"false");
    config.cnd_set(b"Acquire::cdrom::mount", b"/media/cdrom/");
    config.cnd_set(b"APT::Sandbox::User", b"_apt");
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Packages::MetaKey",
        b"$(COMPONENT)/binary-$(ARCHITECTURE)/Packages",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Packages::flatMetaKey",
        b"Packages",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Packages::ShortDescription",
        b"Packages",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Packages::Description",
        b"$(RELEASE)/$(COMPONENT) $(ARCHITECTURE) Packages",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Packages::flatDescription",
        b"$(RELEASE) Packages",
    );
    config.cnd_set(b"Acquire::IndexTargets::deb::Packages::Optional", b"false");
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Translations::MetaKey",
        b"$(COMPONENT)/i18n/Translation-$(LANGUAGE)",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Translations::flatMetaKey",
        b"$(LANGUAGE)",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Translations::ShortDescription",
        b"Translation-$(LANGUAGE)",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Translations::Description",
        b"$(RELEASE)/$(COMPONENT) Translation-$(LANGUAGE)",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb::Translations::flatDescription",
        b"$(RELEASE) Translation-$(LANGUAGE)",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb-src::Sources::MetaKey",
        b"$(COMPONENT)/source/Sources",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb-src::Sources::flatMetaKey",
        b"Sources",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb-src::Sources::ShortDescription",
        b"Sources",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb-src::Sources::Description",
        b"$(RELEASE)/$(COMPONENT) Sources",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb-src::Sources::flatDescription",
        b"$(RELEASE) Sources",
    );
    config.cnd_set(
        b"Acquire::IndexTargets::deb-src::Sources::Optional",
        b"false",
    );
    config.cnd_set(
        b"Acquire::Changelogs::URI::Origin::Debian",
        b"https://metadata.ftp-master.debian.org/changelogs/@CHANGEPATH@_changelog",
    );
    config.cnd_set(
        b"Acquire::Changelogs::URI::Origin::Ubuntu",
        b"https://changelogs.ubuntu.com/changelogs/pool/@CHANGEPATH@/changelog",
    );
    config.cnd_set(
        b"Acquire::Changelogs::AlwaysOnline::Origin::Ubuntu",
        b"true",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Origin::Debian",
        b"https://snapshot.debian.org/archive/debian/@SNAPSHOTID@/",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Override::Label::Debian-Security",
        b"https://snapshot.debian.org/archive/debian-security/@SNAPSHOTID@/",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Origin::Ubuntu",
        b"https://snapshot.ubuntu.com/ubuntu/@SNAPSHOTID@/",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Host::archive.ubuntu.com",
        b"https://snapshot.ubuntu.com/@PATH@/@SNAPSHOTID@/",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Host::deb.debian.org",
        b"https://snapshot.debian.org/archive/@PATH@/@SNAPSHOTID@/",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Host::.archive.ubuntu.com",
        b"https://snapshot.ubuntu.com/@PATH@/@SNAPSHOTID@/",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Host::security.ubuntu.com",
        b"https://snapshot.ubuntu.com/@PATH@/@SNAPSHOTID@/",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Host::ppa.launchpadcontent.net",
        b"https://snapshot.ppa.launchpadcontent.net/@PATH@/@SNAPSHOTID@/",
    );
    config.cnd_set(
        b"Acquire::Snapshots::URI::Host::ppa.launchpad.net",
        b"https://snapshot.ppa.launchpadcontent.net/@PATH@/@SNAPSHOTID@/",
    );
    config.cnd_set(b"DPkg::Path", b"/usr/sbin:/usr/bin:/sbin:/bin");

    // Read an alternate config file
    errors.push_to_stack();
    if let Ok(cpath) = std::env::var("APT_CONFIG") {
        if !cpath.is_empty() {
            if real_file_exists(cpath.as_bytes()) {
                let mut p = ConfigParser {
                    config,
                    errors,
                    fname: Vec::new(),
                };
                p.read_config_file(cpath.as_bytes(), false, 0);
            } else {
                errors.errno_msg(
                    MsgType::Warning,
                    "RealFileExists",
                    format!("Unable to read {}", cpath),
                    0,
                );
            }
        }
    }

    // Read the configuration parts dir
    let parts = config.find_dir_str(errors, b"Dir::Etc::parts", b"/dev/null");
    if directory_exists(&parts) {
        let mut p = ConfigParser {
            config,
            errors,
            fname: Vec::new(),
        };
        p.read_config_dir(&parts, false, 0);
    } else if !ends_with(&parts, b"/dev/null") {
        errors.errno_msg(
            MsgType::Warning,
            "DirectoryExists",
            format!("Unable to read {}", String::from_utf8_lossy(&parts)),
            0,
        );
    }

    // Read the main config file
    let fname = config.find_file_str(errors, b"Dir::Etc::main", b"/dev/null");
    if real_file_exists(&fname) {
        let mut p = ConfigParser {
            config,
            errors,
            fname: Vec::new(),
        };
        p.read_config_file(&fname, false, 0);
    }

    if config.find_b(errors, b"Debug::pkgInitConfig", false) {
        config.dump();
    }

    // APT_DOMAIN locale block — no-op for us.

    let good = !errors.pending();
    errors.merge_with_stack();
    good
}

/// BinarySpecificConfiguration — Set("Binary", flNotDir(argv0)) plus the
/// apt/apt-config special cases.
fn binary_specific_config(argv0: &[u8], config: &mut Config) {
    let binary = fl_not_dir(argv0);
    if binary == b"apt" || binary == b"apt-config" {
        if std::env::var_os("NO_COLOR").is_none() {
            config.cnd_set(b"Binary::apt::APT::Color", b"true");
        }
        config.cnd_set(b"Binary::apt::APT::Cache::Show::Version", b"2");
        config.cnd_set(b"Binary::apt::APT::Cache::AllVersions", b"false");
        config.cnd_set(b"Binary::apt::APT::Cache::ShowVirtuals", b"true");
        config.cnd_set(b"Binary::apt::APT::Cache::Search::Version", b"2");
        config.cnd_set(b"Binary::apt::APT::Cache::ShowDependencyType", b"true");
        config.cnd_set(b"Binary::apt::APT::Cache::ShowVersion", b"true");
        config.cnd_set(b"Binary::apt::APT::Get::Upgrade-Allow-New", b"true");
        config.cnd_set(b"Binary::apt::APT::Cmd::Show-Update-Stats", b"true");
        config.cnd_set(b"Binary::apt::DPkg::Progress-Fancy", b"true");
        config.cnd_set(b"Binary::apt::APT::Keep-Downloaded-Packages", b"false");
        config.cnd_set(
            b"Binary::apt::APT::Get::Update::InteractiveReleaseInfoChanges",
            b"true",
        );
        config.cnd_set(b"Binary::apt::APT::Cmd::Pattern-Only", b"true");
        // isatty(stdin) — approximate with false unless tty
        let timeout: &[u8] = if atty_stdin() { b"-1" } else { b"120" };
        config.cnd_set(b"Binary::apt::Dpkg::Lock::Timeout", timeout);
    }
    config.set(b"Binary", &binary);
}

fn atty_stdin() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

/// getDpkgStatusLocation — builds the dpkg status path.
fn get_dpkg_status_location(config: &Config, errors: &mut Errors) -> Vec<u8> {
    // PathCnf: Dir = Cnf.Find("Dir","/"); Dir::State::status="status"
    let mut path_cnf = Config::default();
    let dir_val = config.find(errors, b"Dir", b"/");
    path_cnf.set(b"Dir", &dir_val);
    path_cnf.set(b"Dir::State::status", b"status");
    let cnfstatedir = config.find(errors, b"Dir::State", b"var/lib/apt");
    let mut statedir: Vec<u8> = Vec::new();
    if ends_with(&cnfstatedir, b"/apt/") {
        statedir = cnfstatedir[..cnfstatedir.len() - 5].to_vec();
    } else if ends_with(&cnfstatedir, b"/apt") {
        statedir = cnfstatedir[..cnfstatedir.len() - 4].to_vec();
    }
    if statedir.is_empty() {
        path_cnf.set(b"Dir::State", b"var/lib/dpkg");
    } else {
        let mut p = statedir.clone();
        p.extend_from_slice(b"dpkg");
        // flCombine(statedir, "dpkg")
        let combined = fl_combine(&statedir, b"dpkg");
        path_cnf.set(b"Dir::State", &combined);
        let _ = p;
    }
    path_cnf.find_file_str(errors, b"Dir::State::status", b"")
}

/// pkgInitSystem — debSystem::Score + Initialize.
fn pkg_init_system(config: &mut Config, errors: &mut Errors) -> bool {
    // Apt::System label — unsupported -> error; empty -> score systems.
    // Only debSystem exists; compute its score.
    let label = config.find_str(errors, b"Apt::System", "");
    if !label.is_empty() {
        errors.error(format!("Packaging system '{}' is not supported", label));
        return false;
    }
    // debSystem::Score
    let dpkg_status_loc = get_dpkg_status_location(config, errors);
    let status = config.find_file_str(errors, b"Dir::State::status", dpkg_status_loc.as_slice());
    let mut score = 0i32;
    if file_exists(&status) {
        score += 10;
    }
    let dpkg = config.find_str(errors, b"Dir::Bin::dpkg", "/usr/bin/dpkg");
    if file_exists(dpkg.as_bytes()) {
        score += 10;
    }
    if file_exists(b"/etc/debian_version") {
        score += 10;
    }
    if score == 0 {
        // MaxScore starts 0 and requires Score > MaxScore -> Sys stays 0
        errors.error("Unable to determine a suitable packaging system type".to_string());
        return false;
    }
    if !pkg_init_arch_tuple_map(config, errors) {
        return false;
    }
    // debSystem::Initialize
    config.cnd_set(b"Dir::State::extended_states", b"extended_states");
    if !config.exists(b"Dir::State::status") {
        let loc = get_dpkg_status_location(config, errors);
        config.set(b"Dir::State::status", &loc);
    }
    config.cnd_set(b"Dir::Bin::dpkg", b"/usr/bin/dpkg");
    true
}

/// pkgInitArchTupleMap — reads cputable + tupletable/triplettable.
/// Only failure modes matter for us (missing tables -> error).
fn pkg_init_arch_tuple_map(config: &Config, errors: &mut Errors) -> bool {
    let tuplepath = config.find_file_str(
        errors,
        b"Dir::dpkg::tupletable",
        b"/usr/share/dpkg/tupletable",
    );
    let tripletpath = config.find_file_str(
        errors,
        b"Dir::dpkg::triplettable",
        b"/usr/share/dpkg/triplettable",
    );
    let cpupath = config.find_file_str(errors, b"Dir::dpkg::cputable", b"/usr/share/dpkg/cputable");

    // Load CPU list
    let mut cpus: Vec<Vec<u8>> = Vec::new();
    let cpu_data: Vec<u8> =
        std::fs::read(std::ffi::OsStr::from_bytes(&cpupath)).unwrap_or_default();
    let cpu_text = String::from_utf8_lossy(&cpu_data);
    let mut cpu_eof = true;
    for line in cpu_text.lines() {
        if line.is_empty() {
            cpu_eof = false;
            continue;
        }
        let lb = line.as_bytes();
        if lb[0] == b'#' || lb[0] == 0 {
            continue;
        }
        // split() on whitespace
        let first = line.split_whitespace().next().unwrap_or("");
        let stripped = strip_ws(first.as_bytes());
        cpus.push(stripped.to_vec());
    }
    if !cpu_eof {
        // getline eof semantics: reading a file that doesn't end with \n
        // still yields the last line then eof -> eof true. Our approx:
        // treat as eof unless read failed entirely.
    }
    let _ = cpu_eof;

    // Load tuple table
    let table_path = if file_exists(&tuplepath) {
        tuplepath
    } else if file_exists(&tripletpath) {
        tripletpath
    } else {
        errors.error("Cannot find dpkg tuplet or triplet table".to_string());
        return false;
    };
    let data: Vec<u8> = std::fs::read(std::ffi::OsStr::from_bytes(&table_path)).unwrap_or_default();
    if data.is_empty() && !file_exists(&table_path) {
        errors.error("Error reading the Tuple table".to_string());
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// DoIt / run — port of apt-sortpkgs.cc + private-main.cc dispatch
// ---------------------------------------------------------------------------

const PACKAGE: &str = "apt";
const PACKAGE_VERSION: &str = "2.8.4";
const COMMON_ARCH: &str = "amd64";

struct PkgName {
    name: Vec<u8>,
    ver: Vec<u8>,
    arch: Vec<u8>,
    offset: u64,
    length: usize,
}

fn pkg_name_cmp3(a: &PkgName, b: &PkgName) -> i32 {
    let mut r = stringcasecmp_range(&a.name, &b.name);
    if r == 0 {
        r = stringcasecmp_range(&a.ver, &b.ver);
    }
    if r == 0 {
        r = stringcasecmp_range(&a.arch, &b.arch);
    }
    r
}

/// FileFd::Read exact-size — loops until Size consumed or EOF/error.
fn fd_read_exact(file: &mut std::fs::File, buf: &mut [u8], errors: &mut Errors) -> bool {
    let mut off = 0usize;
    while off < buf.len() {
        match file.read(&mut buf[off..]) {
            Ok(0) => break,
            Ok(n) => off += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let eno = e.raw_os_error().unwrap_or(0);
                errors.fd_errno("read", "Read error".to_string(), eno);
                return false;
            }
        }
    }
    if off == buf.len() {
        return true;
    }
    errors.fd_error(format!(
        "read, still have {} to read but none left",
        buf.len() - off
    ));
    false
}

fn do_it(in_file: &[u8], config: &Config, errors: &mut Errors) -> bool {
    let path = std::ffi::OsStr::from_bytes(in_file);
    // Two independent fds: one for the streaming tagfile scan, one for the
    // emit-phase re-reads (the real tool shares one FileFd, but the phases
    // are sequential so independent fds are equivalent).
    let mut fd = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            let eno = e.raw_os_error().unwrap_or(0);
            errors.fd_errno(
                "open",
                format!("Could not open file {}", String::from_utf8_lossy(in_file)),
                eno,
            );
            return false;
        }
    };
    let tags_file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            let eno = e.raw_os_error().unwrap_or(0);
            errors.fd_errno(
                "open",
                format!("Could not open file {}", String::from_utf8_lossy(in_file)),
                eno,
            );
            return false;
        }
    };
    let mut tags = TagFile::new(tags_file, in_file, errors);
    if errors.pending() {
        return false;
    }

    // Parse.
    let mut list: Vec<PkgName> = Vec::new();
    let mut section = TagSection::new();
    let mut largest = 0usize;
    let mut offset = tags.offset();
    while tags.step(&mut section, errors) {
        let name = section.find(b"Package");
        let ver = section.find(b"Version");
        let arch = section.find(b"Architecture");
        if name.is_empty() {
            errors.error("Unknown package record!".to_string());
            return false;
        }
        let length = section.size();
        if largest < length {
            largest = length;
        }
        list.push(PkgName {
            name,
            ver,
            arch,
            offset,
            length,
        });
        offset = tags.offset();
    }
    if errors.pending() {
        return false;
    }

    // Sort it.
    list.sort_by(|a, b| pkg_name_cmp3(a, b).cmp(&0));

    let order: &[&[u8]] = if config.find_b(errors, b"APT::SortPkgs::Source", false) {
        TF_REWRITE_SOURCE_ORDER
    } else {
        TF_REWRITE_PACKAGE_ORDER
    };

    // Emit
    let mut stdout = std::io::stdout();
    let mut buffer = vec![0u8; largest + 1];
    for rec in &list {
        // Read in the record.
        if fd.seek(SeekFrom::Start(rec.offset)).is_err() {
            return false;
        }
        let slice = &mut buffer[..rec.length];
        if !fd_read_exact(&mut fd, slice, errors) {
            return false;
        }
        buffer[rec.length] = b'\n';
        let scan_data = Rc::new(buffer[..rec.length + 1].to_vec());
        if !section.scan(&scan_data, 0, rec.length + 1, true) {
            errors.error("Internal error, failed to scan buffer".to_string());
            return false;
        }
        if !section.write(&mut stdout, order, errors) || !out_write_all(&mut stdout, b"\n", errors)
        {
            errors.error("Internal error, failed to sort fields".to_string());
            return false;
        }
    }
    true
}

const HELP_USAGE: &str = "Usage: apt-sortpkgs [options] file1 [file2 ...]\n\
\n\
apt-sortpkgs is a simple tool to sort package information files.\n\
By default it sorts by binary package information, but the -s option\n\
can be used to switch to source package ordering instead.\n";

/// ParseCommandLine + main + DispatchCommandLine.
pub fn run(argv: &[Vec<u8>]) -> i32 {
    known_config_clear();
    let mut errors = Errors::new();
    let mut config = Config::default();
    let argc = argv.len();

    // InitLocale — no-op.

    // pkgInitConfig
    let init_ok = pkg_init_config(&mut config, &mut errors);
    if !init_ok {
        errors.color = config.find_b(&mut errors, b"APT::Color", false);
        errors.dump(MsgType::Warning);
        return 100;
    }
    sync_color(&config, &mut errors);

    if argc != 0 {
        binary_specific_config(&argv[0], &mut config);
    }

    // GetCommand — only "help" exists in the dispatch table
    let cmd_called = get_command(argc, argv);
    // BinaryCommandSpecificConfiguration — no-op for sortpkgs

    let binary_val = config.find(&mut errors, b"Binary", b"");
    let mut conf_name = b"Binary::".to_vec();
    conf_name.extend_from_slice(&binary_val);
    config.move_sub_tree(&conf_name, None);

    // CommandLine args — "help" drops only the program-specific args
    let args = command_args(cmd_called != Some("help"));

    // CmdL.Parse + pkgInitSystem
    let outcome = cmdl_parse(&args, argv, &mut config, &mut errors);
    let sys_ok = if !outcome.failed {
        pkg_init_system(&mut config, &mut errors)
    } else {
        true
    };

    if outcome.failed || !sys_ok {
        if config.find_b(&mut errors, b"version", false) {
            show_common_help(&config, &mut errors);
        }
        sync_color(&config, &mut errors);
        errors.dump(MsgType::Warning);
        return 100;
    }

    if config.find_b(&mut errors, b"APT::Get::Force-Yes", false) {
        errors.warning(
            "--force-yes is deprecated, use one of the options starting with --allow instead."
                .to_string(),
        );
    }

    // See if the help should be shown
    let help = config.find_b(&mut errors, b"help", false)
        || config.find_b(&mut errors, b"version", false)
        || (!outcome.files.is_empty() && outcome.files[0] == b"help");
    if help {
        show_common_help(&config, &mut errors);
        return 0;
    }
    if outcome.files.is_empty() {
        show_common_help(&config, &mut errors);
        return 1;
    }

    // DoIt per file; break on first failure
    for f in &outcome.files {
        if !do_it(f, &config, &mut errors) {
            break;
        }
    }

    // DispatchCommandLine(CmdL, {}) — empty Cmds -> returned=true
    let errors_pending = errors.pending();
    let quiet = config.find_i(&mut errors, b"quiet", 0);
    sync_color(&config, &mut errors);
    if quiet > 0 {
        errors.dump(MsgType::Warning);
    } else {
        errors.dump(MsgType::Debug);
    }
    if errors_pending {
        100
    } else {
        0
    }
}

fn sync_color(config: &Config, errors: &mut Errors) {
    errors.color = config.find_b(errors, b"APT::Color", false);
}

fn show_common_help(config: &Config, errors: &mut Errors) {
    // ShowCommonHelp: version line; if version -> return; ShowHelp;
    // if version -> return; ShowHelpListCommands (empty for us); tail.
    println!("{} {} ({})", PACKAGE, PACKAGE_VERSION, COMMON_ARCH);
    if config.find_b(errors, b"version", false) {
        return;
    }
    // ShowHelp(CmdL) — the usage text
    print!("{}", HELP_USAGE);
    println!();
    println!("See apt-sortpkgs(1) for more information about the available commands.");
    println!("Configuration options and syntax is detailed in apt.conf(5).");
    println!("Information about how to configure sources can be found in sources.list(5).");
    println!("Package and version choices can be expressed via apt_preferences(5).");
    println!("Security details are available in apt-secure(8).");
}
