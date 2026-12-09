//! Faithful port of apt-sortpkgs (apt 2.8.x): sorts deb822 Packages/Sources
//! stanzas by (Package, Version, Architecture) case-insensitively and
//! rewrites each stanza's fields in the canonical apt order
//! (TFRewritePackageOrder / TFRewriteSourceOrder with -s/--source or
//! APT::SortPkgs::Source).
//!
//! Replicates: pkgTagFile/pkgTagSection scanning (EOF newline padding,
//! section extents, last-occurrence-wins Find, raw-value FindRaw),
//! pkgTagSection::Write field ordering, apt CommandLine option parsing
//! (-s/-h/-v/-q/-c/-o/--cli-version, --no-* negation), apt.conf config
//! files (Dir::Etc::parts + Dir::Etc::main + APT_CONFIG), and apt's
//! GlobalError message dump semantics.

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::Path;

// ---------------------------------------------------------------------------
// Error/message system — port of apt-pkg/contrib/error.cc GlobalError
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[allow(dead_code)]
enum MsgType {
    Debug = 0,
    Audit = 5,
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
}

impl Errors {
    fn new() -> Self {
        Self {
            messages: Vec::new(),
            pending: false,
            stacks: Vec::new(),
        }
    }
    fn push(&mut self, ty: MsgType, text: String) {
        if ty == MsgType::Error || ty == MsgType::Fatal {
            self.pending = true;
        }
        self.messages.push(Msg { text, ty });
    }
    fn error(&mut self, text: String) {
        self.push(MsgType::Error, text);
    }
    fn notice(&mut self, text: String) {
        self.push(MsgType::Notice, text);
    }
    /// InsertErrno: "<desc> - <func> (<errno>: <strerror>)".
    fn errno_msg(&mut self, ty: MsgType, func: &str, desc: String, errsv: i32) {
        let text = format!("{} - {} ({}: {})", desc, func, errsv, errno_str(errsv));
        self.push(ty, text);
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
    /// DumpErrors(threshold): prints messages with Type >= threshold.
    fn dump(&mut self, threshold: MsgType, config: &Config) {
        let color = config.find_b("APT::Color", false);
        let out_ver = config.find_i("APT::Output-Version", 0);
        for m in self.messages.drain(..) {
            if m.ty < threshold {
                continue;
            }
            print_msg(&m, color, out_ver);
        }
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

fn print_msg(m: &Msg, color: bool, out_ver: i64) {
    let (prefix, color_code) = match m.ty {
        MsgType::Fatal | MsgType::Error => ("E:", "\x1b[1;31m"),
        MsgType::Warning => ("W:", "\x1b[1;33m"),
        MsgType::Notice => ("N:", "\x1b[1m"),
        MsgType::Audit => ("A:", "\x1b[1m"),
        MsgType::Debug => ("Debug:", ""),
    };
    let mut out = String::new();
    if color && !color_code.is_empty() {
        out.push_str(color_code);
    }
    out.push_str(prefix);
    out.push(' ');
    if color && !color_code.is_empty() {
        out.push_str("\x1b[0m");
        if out_ver >= 30 {
            out.push_str("\x1b[1m");
        }
    }
    // Continuation: each \n or \r run inside text -> "\n   " before next text.
    let bytes = m.text.as_bytes();
    let mut line_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' || bytes[i] == b'\r' {
            out.push_str(&m.text[line_start..i]);
            let mut j = i;
            while j < bytes.len() && (bytes[j] == b'\n' || bytes[j] == b'\r') {
                j += 1;
            }
            if j < bytes.len() {
                out.push('\n');
                out.push_str("   ");
            }
            line_start = j;
            i = j;
        } else {
            i += 1;
        }
    }
    out.push_str(&m.text[line_start..]);
    eprintln!("{}", out);
}

// ---------------------------------------------------------------------------
// Configuration — port of apt-pkg/contrib/configuration.{h,cc}
// ---------------------------------------------------------------------------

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

/// C isspace (ASCII): space, \t, \n, \v, \f, \r.
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}
fn is_space_ascii(c: u8) -> bool {
    is_space(c)
}

/// Split a config name into segments per Configuration::Lookup.
/// Returns segments as (start,end) byte ranges plus a flag for the
/// trailing "::" empty-tag case.
fn lookup_segments(name: &str) -> Vec<(usize, usize)> {
    let bytes = name.as_bytes();
    let end = bytes.len();
    let mut segs = Vec::new();
    let mut start = 0usize;
    let mut tagend = 0usize;
    while end.wrapping_sub(tagend) >= 2 && tagend < end {
        if bytes[tagend] == b':' && bytes[tagend + 1] == b':' {
            segs.push((start, tagend));
            start = tagend + 2;
            tagend = start + 1; // C++ TagEnd=Start=TagEnd+2 then for-loop TagEnd++
            continue;
        }
        tagend += 1;
    }
    if end.wrapping_sub(start) == 0 {
        segs.push((start, start)); // trailing :: -> empty tag
    } else {
        segs.push((start, end));
    }
    segs
}

fn child_matches(child: &CItem, tag: &str) -> bool {
    child.tag.len() == tag.len() && child.tag.as_bytes().eq_ignore_ascii_case(tag.as_bytes())
}

impl Config {
    fn lookup(&self, name: &str) -> Option<&CItem> {
        if name.is_empty() {
            return None;
        }
        let segs = lookup_segments(name);
        // trailing "::" -> empty tag -> Lookup(create=false) returns 0
        if segs.last().map(|&(s, e)| s == e).unwrap_or(false) {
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

    fn item_mut(&mut self, name: &str) -> Option<&mut CItem> {
        let segs = lookup_segments(name);
        let mut item = &mut self.root;
        for &(s, e) in &segs {
            let tag = &name[s..e];
            if e == s {
                if item.children.is_empty() {
                    return None;
                }
                item = item.children.last_mut()?;
                continue;
            }
            let p = item.children.iter().position(|c| child_matches(c, tag))?;
            item = &mut item.children[p];
        }
        Some(item)
    }

    fn find(&self, name: &str, default: &str) -> String {
        match self.lookup(name) {
            Some(it) if !it.value.is_empty() => it.value.clone(),
            _ => default.to_string(),
        }
    }
    fn find_i(&self, name: &str, default: i64) -> i64 {
        match self.lookup(name) {
            Some(it) if !it.value.is_empty() => strtol_base0(&it.value).unwrap_or(default),
            _ => default,
        }
    }
    fn find_b(&self, name: &str, default: bool) -> bool {
        match self.lookup(name) {
            Some(it) if !it.value.is_empty() => string_to_bool(&it.value, default),
            _ => default,
        }
    }
    fn set(&mut self, name: &str, value: &str) {
        if name.is_empty() {
            return;
        }
        // create-or-get then assign — do it with a small recursive setter
        // to avoid raw pointers.
        self.set_inner(name, value, true);
    }
    fn cnd_set(&mut self, name: &str, value: &str) {
        if name.is_empty() {
            return;
        }
        self.set_inner(name, value, false);
    }
    fn set_inner(&mut self, name: &str, value: &str, overwrite: bool) {
        let segs = lookup_segments(name);
        fn descend(
            item: &mut CItem,
            name: &str,
            segs: &[(usize, usize)],
            idx: usize,
            value: &str,
            overwrite: bool,
        ) -> bool {
            if idx == segs.len() {
                if overwrite || item.value.is_empty() {
                    item.value = value.to_string();
                }
                return true;
            }
            let (s, e) = segs[idx];
            let tag = &name[s..e];
            if e == s {
                if item.children.is_empty() {
                    item.children.push(CItem::default());
                }
                let last = item.children.len() - 1;
                return descend(
                    &mut item.children[last],
                    name,
                    segs,
                    idx + 1,
                    value,
                    overwrite,
                );
            }
            let pos = item.children.iter().position(|c| child_matches(c, tag));
            match pos {
                Some(p) => descend(&mut item.children[p], name, segs, idx + 1, value, overwrite),
                None => {
                    item.children.push(CItem {
                        tag: tag.to_string(),
                        value: String::new(),
                        children: Vec::new(),
                    });
                    let last = item.children.len() - 1;
                    descend(
                        &mut item.children[last],
                        name,
                        segs,
                        idx + 1,
                        value,
                        overwrite,
                    )
                }
            }
        }
        descend(&mut self.root, name, &segs, 0, value, overwrite);
    }
    fn set_int(&mut self, name: &str, value: i64) {
        self.set(name, &value.to_string());
    }
    fn exists(&self, name: &str) -> bool {
        self.lookup(name).is_some()
    }

    fn clear(&mut self, name: &str) {
        if let Some(it) = self.item_mut(name) {
            it.value.clear();
            it.children.clear();
        }
    }

    /// FindFile — compose value with ancestor values, RootDir prefix,
    /// flNormalize.
    fn find_file(&self, name: &str, default: &str) -> String {
        let mut result = self
            .lookup("RootDir")
            .map(|i| i.value.clone())
            .unwrap_or_default();
        if !result.is_empty() && !result.ends_with('/') {
            result.push('/');
        }
        match self.lookup(name) {
            Some(it) if !it.value.is_empty() => {
                let mut val = it.value.clone();
                for pv in self.ancestor_values(name).iter().rev() {
                    if pv.is_empty() {
                        continue;
                    }
                    if val.starts_with('/') {
                        if val.starts_with("/dev/null") {
                            val.replace_range(0..9, "");
                        }
                        break;
                    }
                    if val.len() >= 2 && (val.starts_with("~/") || val.starts_with("./")) {
                        break;
                    }
                    if val.len() >= 3 && val.starts_with("../") {
                        break;
                    }
                    if !pv.ends_with('/') {
                        val.insert(0, '/');
                    }
                    val.insert_str(0, pv);
                }
                result.push_str(&val);
            }
            _ => result.push_str(default),
        }
        fl_normalize(&result)
    }
    fn find_dir(&self, name: &str, default: &str) -> String {
        let res = self.find_file(name, default);
        if res.ends_with('/') {
            return res;
        }
        if let Some(pos) = res.rfind("/dev/null") {
            if pos == res.len() - 9 {
                return res;
            }
        }
        format!("{}/", res)
    }

    /// Values of ancestor items along the lookup path (excluding the item).
    fn ancestor_values(&self, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        if name.is_empty() {
            return out;
        }
        let segs = lookup_segments(name);
        let mut item = &self.root;
        for &(s, e) in segs.iter().take(segs.len().saturating_sub(1)) {
            let tag = &name[s..e];
            if e == s {
                break;
            }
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

    /// MoveSubTree — collect leaf (tag-path, value) pairs under OldRoot,
    /// Set/CndSet them at NewRoot (or root), then clear OldRoot.
    fn move_sub_tree(&mut self, old_root: &str, new_root: Option<&str>, overwrite: bool) {
        if old_root.is_empty() {
            return;
        }
        if let Some(nr) = new_root {
            if nr.eq_ignore_ascii_case(old_root) {
                return;
            }
            let oldroot = format!("{}::", old_root);
            if strcasestr(nr, &oldroot) {
                return;
            }
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        if let Some(old) = self.lookup(old_root) {
            // C++ MoveSubTree visits every node in DFS and Sets
            // NewRoot+FullTag -> Value for each (including non-leaf).
            fn collect_all(item: &CItem, base: &mut Vec<String>, out: &mut Vec<(String, String)>) {
                out.push((base.join("::"), item.value.clone()));
                for child in &item.children {
                    base.push(child.tag.clone());
                    collect_all(child, base, out);
                    base.pop();
                }
            }
            let mut base = Vec::new();
            // skip the root item itself; children carry the path
            for child in &old.children {
                base.push(child.tag.clone());
                collect_all(child, &mut base, &mut pairs);
                base.pop();
            }
        }
        let prefix = new_root.map(|s| format!("{}::", s)).unwrap_or_default();
        for (tag, val) in pairs {
            let dest = format!("{}{}", prefix, tag);
            if overwrite {
                self.set(&dest, &val);
            } else {
                self.cnd_set(&dest, &val);
            }
        }
        self.clear(old_root);
    }

    /// Tree(Name) -> children (tag, value) pairs.
    fn tree_children(&self, name: &str) -> Vec<(String, String)> {
        match self.lookup(name) {
            Some(it) => it
                .children
                .iter()
                .map(|c| (c.tag.clone(), c.value.clone()))
                .collect(),
            None => Vec::new(),
        }
    }
}

fn strcasestr(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    (0..=h.len() - n.len()).any(|i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

fn fl_normalize(file: &str) -> String {
    if file.is_empty() {
        return String::new();
    }
    let mut f = file.to_string();
    while let Some(p) = f.find("/./") {
        f.replace_range(p..p + 3, "/");
    }
    while let Some(p) = f.find("//") {
        f.replace_range(p..p + 2, "/");
    }
    if f.starts_with("/dev/null") {
        f.truncate(9);
    }
    f
}

fn fl_not_dir(file: &str) -> &str {
    match file.rfind('/') {
        Some(p) => &file[p + 1..],
        None => file,
    }
}

fn strtol_base0(s: &str) -> Option<i64> {
    let t = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if t.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r)
    } else {
        (false, t)
    };
    let (digits, radix) = if rest.starts_with("0x") || rest.starts_with("0X") {
        (&rest[2..], 16u32)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (&rest[1..], 8u32)
    } else {
        (rest, 10u32)
    };
    let mut val: i64 = 0;
    let mut any = false;
    for c in digits.chars() {
        match c.to_digit(radix) {
            Some(d) => {
                any = true;
                val = val.wrapping_mul(radix as i64).wrapping_add(d as i64);
            }
            None => break,
        }
    }
    if !any {
        return None;
    }
    Some(if neg { -val } else { val })
}

/// strtol base-10 with full-string consumption (IntLevel options).
fn strtol10_full(s: &str) -> Option<i64> {
    let t = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if t.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r)
    } else {
        (false, t)
    };
    let mut val: i64 = 0;
    let mut consumed = 0usize;
    for c in rest.chars() {
        match c.to_digit(10) {
            Some(d) => {
                val = val.wrapping_mul(10).wrapping_add(d as i64);
                consumed += c.len_utf8();
            }
            None => break,
        }
    }
    if consumed == 0 {
        return None;
    }
    let prefix_len = t.len() - rest.len();
    if prefix_len + consumed != t.len() {
        return None;
    }
    Some(if neg { -val } else { val })
}

/// strtol with full-string consumption check (ParseEnd == TextEnd).
fn strtol_full(s: &str) -> Option<i64> {
    let t = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if t.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r)
    } else {
        (false, t)
    };
    let (digits, radix) = if rest.starts_with("0x") || rest.starts_with("0X") {
        (&rest[2..], 16u32)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (&rest[1..], 8u32)
    } else {
        (rest, 10u32)
    };
    let mut val: i64 = 0;
    let mut consumed = 0usize;
    for c in digits.chars() {
        match c.to_digit(radix) {
            Some(d) => {
                val = val.wrapping_mul(radix as i64).wrapping_add(d as i64);
                consumed += c.len_utf8();
            }
            None => break,
        }
    }
    if consumed == 0 {
        return None;
    }
    // strtol stops at first invalid char; anything after (incl. spaces) fails
    let prefix_len = t.len() - digits.len();
    if prefix_len + consumed != t.len() {
        return None;
    }
    Some(if neg { -val } else { val })
}

/// StringToBool — returns Some(0/1) or None (Default).
fn string_to_bool_opt(text: &str) -> Option<i32> {
    if let Some(v) = strtol_full(text) {
        if (0..=1).contains(&v) {
            return Some(v as i32);
        }
    }
    let t = text;
    if t.eq_ignore_ascii_case("no")
        || t.eq_ignore_ascii_case("false")
        || t.eq_ignore_ascii_case("without")
        || t.eq_ignore_ascii_case("off")
        || t.eq_ignore_ascii_case("disable")
    {
        return Some(0);
    }
    if t.eq_ignore_ascii_case("yes")
        || t.eq_ignore_ascii_case("true")
        || t.eq_ignore_ascii_case("with")
        || t.eq_ignore_ascii_case("on")
        || t.eq_ignore_ascii_case("enable")
    {
        return Some(1);
    }
    None
}

fn string_to_bool(text: &str, default: bool) -> bool {
    string_to_bool_opt(text).map(|v| v == 1).unwrap_or(default)
}

// ---------------------------------------------------------------------------
// apt.conf parser — port of ReadConfigFile / ReadConfigDir
// ---------------------------------------------------------------------------

fn subst_var_tabs(s: &str) -> String {
    s.replace('\t', "        ")
}

/// APT::String::Strip — trim leading/trailing isspace.
fn strip_ws(s: &str) -> &str {
    let b = s.as_bytes();
    let mut a = 0;
    let mut z = b.len();
    while a < z && is_space(b[a]) {
        a += 1;
    }
    while z > a && is_space(b[z - 1]) {
        z -= 1;
    }
    &s[a..z]
}

/// ParseQuoteWord — returns (word, consumed_bytes_incl_trailing_ws).
fn parse_quote_word(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    let mut c = 0usize;
    while c < b.len() && b[c] == b' ' {
        c += 1;
    }
    if c >= b.len() {
        return None;
    }
    let mut i = c;
    while i < b.len() && !is_space(b[i]) {
        if b[i] == b'"' {
            let off = s[i + 1..].find('"')?;
            i += off + 2;
            continue;
        }
        if b[i] == b'[' {
            let off = s[i + 1..].find(']')?;
            i += off + 2;
            continue;
        }
        i += 1;
    }
    let word_span = &s[c..i];
    let wb = word_span.as_bytes();
    let mut res = String::new();
    let mut k = 0usize;
    while k < wb.len() {
        if wb[k] == b'%'
            && k + 2 < wb.len()
            && wb[k + 1].is_ascii_hexdigit()
            && wb[k + 2].is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&wb[k + 1..k + 3]).ok()?;
            let v = i64::from_str_radix(hex, 16).ok()? as u8;
            res.push(v as char);
            k += 3;
            continue;
        }
        if wb[k] != b'"' {
            res.push(wb[k] as char);
        }
        k += 1;
    }
    while i < b.len() && is_space(b[i]) {
        i += 1;
    }
    Some((res, i))
}

/// ParseCWord — concatenated "..." segments; returns (word, consumed).
fn parse_c_word(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    let mut c = 0usize;
    while c < b.len() && b[c] == b' ' {
        c += 1;
    }
    if c >= b.len() {
        return None;
    }
    let string_start = c;
    let mut res = String::new();
    while c < b.len() {
        if b[c] == b'"' {
            c += 1;
            while c < b.len() && b[c] != b'"' {
                res.push(b[c] as char);
                c += 1;
            }
            if c >= b.len() {
                return None;
            }
            c += 1; // past closing quote
            continue;
        }
        if c != string_start && is_space(b[c]) && is_space(b[c - 1]) {
            c += 1;
            continue;
        }
        if !is_space(b[c]) {
            return None;
        }
        res.push(' ');
        c += 1;
    }
    Some((res, c))
}

fn find_sub(hay: &str, needle: &str, from: usize) -> Option<usize> {
    hay.get(from..)?.find(needle).map(|p| p + from)
}

fn leave_scope(stack: &mut Vec<String>, parent: &mut String) {
    match stack.pop() {
        Some(p) => *parent = p,
        None => parent.clear(),
    }
}

struct ConfigParser<'a> {
    config: &'a mut Config,
    errors: &'a mut Errors,
    fname: String,
}

impl<'a> ConfigParser<'a> {
    fn read_config_file(&mut self, fname: &str, as_sectional: bool, depth: u32) -> bool {
        self.fname = fname.to_string();
        // OpenConfigurationFileFd: open O_RDONLY; failure -> WarningE
        let data = match std::fs::File::open(fname) {
            Ok(mut f) => {
                let mut buf = Vec::new();
                use std::io::Read;
                // On read error (e.g. EISDIR) FileFd marks Failed -> empty parse
                let _ = f.read_to_end(&mut buf);
                buf
            }
            Err(e) => {
                let eno = e.raw_os_error().unwrap_or(0);
                self.errors.errno_msg(
                    MsgType::Warning,
                    "open",
                    format!("Unable to read {}", fname),
                    eno,
                );
                return false;
            }
        };
        let text = String::from_utf8_lossy(&data).into_owned();
        self.parse_lines(&text, as_sectional, depth)
    }

    fn read_config_dir(&mut self, dir: &str, as_sectional: bool, depth: u32) -> bool {
        self.errors.push_to_stack();
        let files = get_list_of_files_in_dir(dir, self.errors, self.config);
        let good_list = !self.errors.pending;
        self.errors.merge_with_stack();
        let mut good = good_list;
        for f in files {
            if !self.read_config_file(&f, as_sectional, depth) {
                good = false;
            }
        }
        good
    }

    fn parse_lines(&mut self, content: &str, as_sectional: bool, depth: u32) -> bool {
        let mut stack: Vec<String> = Vec::new();
        let mut parent_tag = String::new();
        let mut line_buffer = String::new();
        let mut in_comment = false;
        let mut cur_line = 0u32;

        for raw_line in content.split('\n') {
            let expanded = subst_var_tabs(raw_line);
            let input = strip_ws(&expanded);
            cur_line += 1;
            let mut line = input.to_string();

            if in_comment {
                match line.find("*/") {
                    Some(end) => {
                        line = line[end + 2..].to_string();
                        in_comment = false;
                    }
                    None => continue,
                }
            }

            // // comments: truncate at first // preceded by even # of '"'
            {
                let mut start = 0usize;
                while let Some(p) = find_sub(&line, "//", start) {
                    let quotes = line[..p].bytes().filter(|&c| c == b'"').count();
                    if quotes % 2 != 0 {
                        start = p + 1;
                        continue;
                    }
                    line.truncate(p);
                    break;
                }
                // # comments with magic exceptions
                const MAGIC: [&str; 3] = ["clear", "include", "x-apt-configure-index"];
                let mut start = 0usize;
                while let Some(p) = find_sub(&line, "#", start) {
                    let quotes = line[..p].bytes().filter(|&c| c == b'"').count();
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
            let mut fragment = String::new();
            {
                let mut rest = line.as_str();
                loop {
                    match rest.find("/*") {
                        Some(start) => {
                            let quotes = rest[..start].bytes().filter(|&c| c == b'"').count();
                            if quotes % 2 != 0 {
                                fragment.push_str(&rest[..start + 2]);
                                rest = &rest[start + 2..];
                                continue;
                            }
                            fragment.push_str(&rest[..start]);
                            match rest[start + 2..].find("*/") {
                                Some(e) => {
                                    rest = &rest[start + 2 + e + 2..];
                                }
                                None => {
                                    in_comment = true;
                                    rest = "";
                                    break;
                                }
                            }
                        }
                        None => {
                            fragment.push_str(rest);
                            break;
                        }
                    }
                }
            }

            if fragment.is_empty() {
                continue;
            }

            // Split fragment on { } ; outside quotes; process each piece.
            let fb = fragment.as_bytes();
            let mut in_quote = false;
            let mut seg_start = 0usize;
            let mut i = 0usize;
            while i < fb.len() {
                if fb[i] == b'"' {
                    in_quote = !in_quote;
                }
                if !in_quote && (fb[i] == b'{' || fb[i] == b';' || fb[i] == b'}') {
                    let term = fb[i] as char;
                    let seg = &fragment[seg_start..i];
                    let trimmed = strip_ws(seg);
                    if !line_buffer.is_empty() && !trimmed.is_empty() {
                        line_buffer.push(' ');
                    }
                    line_buffer.push_str(trimmed);
                    seg_start = i + 1;

                    if term == '{' && line_buffer.is_empty() {
                        self.errors.error(format!(
                            "Syntax error {}:{}: Block starts with no name.",
                            self.fname, cur_line
                        ));
                        return false;
                    }
                    if line_buffer.is_empty() {
                        if term == '}' {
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
                                self.fname, cur_line
                            ));
                            return false;
                        }
                    };
                    consumed += used;
                    let rest = &lb[consumed..];
                    let mut word = String::new();
                    let mut no_word = false;
                    let mut word_from_tag = false;
                    if let Some((w, u)) = parse_c_word(rest) {
                        word = w;
                        consumed += u;
                    } else if let Some((w, u)) = parse_quote_word(rest) {
                        word = w;
                        consumed += u;
                    } else if term != '{' {
                        word = std::mem::take(&mut tag);
                        word_from_tag = true;
                    } else {
                        no_word = true;
                    }
                    let _ = word_from_tag;
                    if !lb[consumed..].trim().is_empty()
                        || lb[consumed..]
                            .chars()
                            .any(|c| c != ' ' && !is_space(c as u8))
                    {
                        // strlen(Pos) != 0 — Pos is a char*; strlen counts
                        // to NUL i.e. end of string. Our `consumed` tracks
                        // bytes; remaining must be empty.
                        if !lb[consumed..].is_empty() {
                            self.errors.error(format!(
                                "Syntax error {}:{}: Extra junk after value",
                                self.fname, cur_line
                            ));
                            return false;
                        }
                    }

                    // Scope descent
                    if term == '{' {
                        stack.push(parent_tag.clone());
                        let mut tag = tag.clone();
                        let mut word = word.clone();
                        if as_sectional && !word.is_empty() {
                            tag.push_str("::");
                            tag.push_str(&word);
                            word.clear();
                        }
                        if parent_tag.is_empty() {
                            parent_tag = tag.clone();
                        } else {
                            parent_tag.push_str("::");
                            parent_tag.push_str(&tag);
                        }
                        tag.clear();
                        // NoWord -> nothing set; else Set(Item, Word)
                        if !no_word {
                            let item = if parent_tag.is_empty() {
                                tag.clone()
                            } else {
                                format!("{}::{}", parent_tag, tag)
                            };
                            let item = if term == '{' && tag.is_empty() {
                                parent_tag.clone()
                            } else {
                                item
                            };
                            self.config.set(&item, &word);
                        }
                    } else {
                        // ';' or '}'
                        let mut item = if parent_tag.is_empty() {
                            tag.clone()
                        } else if term != '{' || !tag.is_empty() {
                            format!("{}::{}", parent_tag, tag)
                        } else {
                            parent_tag.clone()
                        };
                        // directives
                        if !tag.is_empty() && tag.starts_with('#') {
                            if !parent_tag.is_empty() {
                                self.errors.error(format!("Syntax error {}:{}: Directives can only be done at the top level", self.fname, cur_line));
                                return false;
                            }
                            let directive = tag[1..].to_string();
                            if directive == "clear" {
                                self.config.clear(&word);
                            } else if directive == "include" {
                                if depth > 10 {
                                    self.errors.error(format!(
                                        "Syntax error {}:{}: Too many nested includes",
                                        self.fname, cur_line
                                    ));
                                    return false;
                                }
                                let ok = if word.ends_with('/') {
                                    self.read_config_dir(&word, as_sectional, depth + 1)
                                } else {
                                    self.read_config_file(&word, as_sectional, depth + 1)
                                };
                                if !ok {
                                    self.errors.error(format!(
                                        "Syntax error {}:{}: Included from here",
                                        self.fname, cur_line
                                    ));
                                    return false;
                                }
                            } else if directive == "x-apt-configure-index" {
                                // LoadConfigurationIndex — ignore (not observable)
                            } else {
                                self.errors.error(format!(
                                    "Syntax error {}:{}: Unsupported directive '{}'",
                                    self.fname, cur_line, directive
                                ));
                                return false;
                            }
                        } else if tag.is_empty() && !no_word && word == "#clear" {
                            self.errors.error(format!("Syntax error {}:{}: clear directive requires an option tree as argument", self.fname, cur_line));
                            return false;
                        } else if !no_word {
                            self.config.set(&item, &word);
                        }
                        let _ = &mut item;
                    }

                    line_buffer.clear();
                    if term == '}' {
                        leave_scope(&mut stack, &mut parent_tag);
                    }
                    i += 1;
                    continue;
                }
                i += 1;
            }
            // remainder of fragment -> line_buffer
            {
                let rest = strip_ws(&fragment[seg_start..]);
                if !rest.is_empty() {
                    if !line_buffer.is_empty() {
                        line_buffer.push(' ');
                    }
                    line_buffer.push_str(rest);
                }
            }
        }

        if !line_buffer.is_empty() {
            self.errors.error(format!(
                "Syntax error {}:{}: Extra junk at end of file",
                self.fname, cur_line
            ));
            return false;
        }
        true
    }
}

fn fl_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(p) => &name[p + 1..],
        None => name,
    }
}

fn fl_combine(dir: &str, file: &str) -> String {
    if file.is_empty() {
        return String::new();
    }
    if file.starts_with('/') || dir.is_empty() {
        return file.to_string();
    }
    if file.len() >= 2 && file.starts_with("./") {
        return file.to_string();
    }
    let mut d = dir.to_string();
    if !d.ends_with('/') {
        d.push('/');
    }
    d.push_str(file);
    d
}

/// GetListOfFilesInDir(Dir, "conf", SortList=true, AllowNoExt=true).
fn get_list_of_files_in_dir(dir: &str, errors: &mut Errors, _config: &Config) -> Vec<String> {
    let mut list = Vec::new();
    let path = Path::new(dir);
    if !path.is_dir() {
        errors.error(format!(
            "List of files can't be created as '{}' is not a directory",
            dir
        ));
        return list;
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            let eno = e.raw_os_error().unwrap_or(0);
            if eno == 13 {
                errors.errno_msg(
                    MsgType::Warning,
                    "opendir",
                    format!("Unable to read {}", dir),
                    eno,
                );
            } else {
                errors.errno_msg(
                    MsgType::Error,
                    "opendir",
                    format!("Unable to read {}", dir),
                    eno,
                );
            }
            return list;
        }
    };
    let mut names: Vec<String> = Vec::new();
    for ent in rd.flatten() {
        let name_os = ent.file_name();
        let name = name_os.to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let full = fl_combine(dir, &name);
        let ft = ent.file_type().ok();
        let is_reg = ft.map(|t| t.is_file()).unwrap_or_else(|| {
            std::fs::metadata(&full)
                .map(|m| m.is_file())
                .unwrap_or(false)
        });
        if !is_reg {
            // non-regular: skip dirs silently when ext mismatch; notice
            // for other non-regular files not matching Ignore-Files-Silently
            let is_dir = ft.map(|t| t.is_dir()).unwrap_or_else(|| {
                std::fs::metadata(&full)
                    .map(|m| m.is_dir())
                    .unwrap_or(false)
            });
            let ext = fl_extension(&name);
            let has_ext = !(ext.is_empty() || ext == name);
            if is_dir && (!has_ext || ext != "conf") {
                continue;
            }
            // Ignore-Files-Silently regexes: ~$, .disabled$, .bak$,
            // .dpkg-*, .ucf-*, .save$, .orig$, .distUpgrade$
            let ignored = name.ends_with('~')
                || name.ends_with(".disabled")
                || name.ends_with(".bak")
                || name.contains(".dpkg-")
                || name.contains(".ucf-")
                || name.ends_with(".save")
                || name.ends_with(".orig")
                || name.ends_with(".distUpgrade");
            if !ignored {
                errors.notice(format!(
                    "Ignoring '{}' in directory '{}' as it is not a regular file",
                    name, dir
                ));
            }
            continue;
        }
        // extension filter: "conf" or no extension
        let ext = fl_extension(&name);
        let no_ext = ext.is_empty() || ext == name;
        if !no_ext && ext != "conf" {
            let ignored = name.ends_with('~')
                || name.ends_with(".disabled")
                || name.ends_with(".bak")
                || name.contains(".dpkg-")
                || name.contains(".ucf-")
                || name.ends_with(".save")
                || name.ends_with(".orig")
                || name.ends_with(".distUpgrade");
            if !ignored {
                errors.notice(format!(
                    "Ignoring file '{}' in directory '{}' as it has an invalid filename extension",
                    name, dir
                ));
            }
            continue;
        }
        if no_ext && !name.contains('.') {
            // files with no '.' at all: d_ext == name -> no extension -> OK (allowed)
        }
        // bad-char check (run-parts style): alpha/digit/_/-/: and '.' allowed
        let mut bad = false;
        for &c in name.as_bytes() {
            if !(c.is_ascii_alphabetic()
                || c.is_ascii_digit()
                || c == b'_'
                || c == b'-'
                || c == b':'
                || c == b'.')
            {
                bad = true;
                break;
            }
        }
        if bad || name.ends_with('.') {
            continue;
        }
        names.push(full);
    }
    names.sort();
    list.extend(names);
    list
}

// ---------------------------------------------------------------------------
// CommandLine — port of apt-pkg/contrib/cmndline.cc + private-cmndline.cc
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
#[allow(dead_code)]
enum ArgKind {
    Flag,
    HasArg,
    IntLevel,
    ConfigFile,
    ArbItem,
}

struct Arg {
    short: u8,
    long: Option<&'static str>,
    conf_name: Option<&'static str>,
    kind: ArgKind,
    inv_boolean: bool,
}

fn command_args(cmd_is_help: bool) -> Vec<Arg> {
    let mut v = Vec::new();
    if !cmd_is_help {
        v.push(Arg {
            short: b's',
            long: Some("source"),
            conf_name: Some("APT::SortPkgs::Source"),
            kind: ArgKind::Flag,
            inv_boolean: false,
        });
    }
    v.push(Arg {
        short: b'h',
        long: Some("help"),
        conf_name: Some("help"),
        kind: ArgKind::Flag,
        inv_boolean: false,
    });
    v.push(Arg {
        short: b'v',
        long: Some("version"),
        conf_name: Some("version"),
        kind: ArgKind::Flag,
        inv_boolean: false,
    });
    v.push(Arg {
        short: 0,
        long: Some("color"),
        conf_name: Some("APT::Color"),
        kind: ArgKind::Flag,
        inv_boolean: false,
    });
    v.push(Arg {
        short: b'q',
        long: Some("quiet"),
        conf_name: Some("quiet"),
        kind: ArgKind::IntLevel,
        inv_boolean: false,
    });
    v.push(Arg {
        short: 0,
        long: Some("audit"),
        conf_name: Some("APT::Audit"),
        kind: ArgKind::Flag,
        inv_boolean: false,
    });
    v.push(Arg {
        short: b'q',
        long: Some("silent"),
        conf_name: Some("quiet"),
        kind: ArgKind::IntLevel,
        inv_boolean: false,
    });
    v.push(Arg {
        short: b'c',
        long: Some("config-file"),
        conf_name: None,
        kind: ArgKind::ConfigFile,
        inv_boolean: false,
    });
    v.push(Arg {
        short: b'o',
        long: Some("option"),
        conf_name: None,
        kind: ArgKind::ArbItem,
        inv_boolean: false,
    });
    v
}

struct ParseOutcome {
    files: Vec<String>,
    failed: bool,
}

/// Shared HandleOpt tail: given resolved Argument/CertainArg/IncI apply the
/// option. Returns Ok(true) when the C++ `Opt += strlen(Opt)` path ran —
/// i.e. the rest of a short-option cluster was consumed.
#[allow(clippy::too_many_arguments)]
fn handle_opt_apply(
    i: &mut usize,
    _argc: usize,
    argv: &[String],
    mut argument: Option<String>,
    mut certain_arg: bool,
    inc_i: usize,
    a: &Arg,
    preceed: bool,
    config: &mut Config,
    errors: &mut Errors,
    fname_for_c: &str,
) -> Result<bool, ()> {
    match a.kind {
        ArgKind::HasArg | ArgKind::ConfigFile | ArgKind::ArbItem => {
            let arg_str = match argument.take() {
                Some(s) => s,
                None => {
                    errors.error(format!("Option {} requires an argument.", argv[*i]));
                    return Err(());
                }
            };
            if a.kind == ArgKind::ConfigFile {
                let mut p = ConfigParser {
                    config,
                    errors,
                    fname: fname_for_c.to_string(),
                };
                if !p.read_config_file(&arg_str, false, 0) {
                    return Err(());
                }
            } else if a.kind == ArgKind::ArbItem {
                match arg_str.find('=') {
                    Some(j) => config.set(&arg_str[..j], &arg_str[j + 1..]),
                    None => {
                        errors.error(format!(
                            "Option {}: Configuration item specification must have an =<val>.",
                            arg_str
                        ));
                        return Err(());
                    }
                }
            } else if let Some(cn) = a.conf_name {
                config.set(cn, &arg_str);
            }
            *i += inc_i;
            Ok(true)
        }
        ArgKind::IntLevel => {
            if let Some(arg_str) = &argument {
                if let Some(v) = strtol10_full(arg_str) {
                    if let Some(cn) = a.conf_name {
                        config.set_int(cn, v);
                    }
                    *i += inc_i;
                    return Ok(true);
                }
                if certain_arg {
                    errors.error(format!(
                        "Option {} requires an integer argument, not '{}'",
                        argv[*i], arg_str
                    ));
                    return Err(());
                }
            }
            if let Some(cn) = a.conf_name {
                let cur = config.find_i(cn, 0);
                config.set_int(cn, cur + 1);
            }
            Ok(false)
        }
        ArgKind::Flag => {
            let mut sense: i32 = -1;
            let mut buffer_arg: Option<String> = None;
            let mut ate = false;
            loop {
                if argument.is_none() {
                    if !preceed {
                        break;
                    }
                    let av = argv[*i].clone();
                    if av.len() >= 300 {
                        errors.error(format!("Option '{}' is too long", av));
                        return Err(());
                    }
                    let j = av.trim_start_matches('-');
                    match j.find('-') {
                        Some(d) => {
                            buffer_arg = Some(j[..d].to_string());
                            argument = buffer_arg.clone();
                            certain_arg = true;
                        }
                        None => break,
                    }
                }
                let arg_str = argument.clone().unwrap();
                match string_to_bool_opt(&arg_str) {
                    Some(s) => {
                        sense = s;
                        if buffer_arg.is_none() {
                            *i += inc_i;
                            ate = true;
                        }
                        break;
                    }
                    None => {
                        if certain_arg {
                            errors.error(format!(
                                "Sense {} is not understood, try true or false.",
                                arg_str
                            ));
                            return Err(());
                        }
                        argument = None;
                        buffer_arg = None;
                        certain_arg = false;
                        continue;
                    }
                }
            }
            if sense == -1 {
                sense = if a.inv_boolean { 0 } else { 1 };
            }
            if let Some(cn) = a.conf_name {
                config.set_int(cn, sense as i64);
            }
            Ok(ate)
        }
    }
}

fn cmdl_parse(
    args: &[Arg],
    argv: &[String],
    config: &mut Config,
    errors: &mut Errors,
) -> ParseOutcome {
    let argc = argv.len();
    let mut files: Vec<String> = Vec::new();
    let mut i = 1usize;
    while i < argc {
        let opt = argv[i].clone();
        let ob = opt.as_bytes();
        if ob[0] != b'-' {
            files.push(opt);
            i += 1;
            continue;
        }
        let rest = &opt[1..]; // after first '-'
        let rb = rest.as_bytes();
        if rest.is_empty() {
            // bare "-" — C++ skips it silently (not a file, not an option)
            i += 1;
            continue;
        }
        if rb.len() == 1 && rb[0] == b'-' {
            i += 1;
            break;
        }
        if rb[0] != b'-' {
            // short option cluster
            let mut oi = 0usize;
            let consumed_i = false;
            while oi < rb.len() {
                let ch = rb[oi];
                let aidx = match args.iter().position(|a| a.short == ch) {
                    Some(p) => p,
                    None => {
                        errors.error(format!("Command line option '{}' [from {}] is not understood in combination with the other options.", ch as char, opt));
                        return ParseOutcome {
                            files,
                            failed: true,
                        };
                    }
                };
                let a = &args[aidx];
                // Determine Argument per Opt position within cluster
                let opt_len = rb.len() - oi;
                let mut argument: Option<String> = None;
                let mut certain_arg = false;
                let mut inc_i = 0usize;
                if opt_len == 1 {
                    inc_i = 1;
                    if i + 1 < argc && !argv[i + 1].starts_with('-') {
                        argument = Some(argv[i + 1].clone());
                    }
                } else if rb[oi + 1] == b'=' {
                    certain_arg = true;
                    argument = Some(rest[oi + 2..].to_string());
                } else {
                    argument = Some(rest[oi + 1..].to_string());
                }
                // handle_opt_apply returns true when C++ did
                // `Opt += strlen(Opt)` — the rest of the cluster is gone.
                match handle_opt_apply(
                    &mut i,
                    argc,
                    argv,
                    argument,
                    certain_arg,
                    inc_i,
                    a,
                    false,
                    config,
                    errors,
                    "",
                ) {
                    Ok(ate) => {
                        if ate {
                            oi = rb.len();
                        }
                    }
                    Err(()) => {
                        return ParseOutcome {
                            files,
                            failed: true,
                        }
                    }
                }
                let _ = consumed_i;
                if oi < rb.len() {
                    oi += 1;
                }
            }
            let _ = consumed_i;
            i += 1;
            continue;
        }
        // long option
        let lname = &rest[1..]; // after second '-'
        let eq = lname.find('=').unwrap_or(lname.len());
        let opt_name = &lname[..eq];
        let has_eq = eq < lname.len();
        let mut found: Option<usize> = None;
        for (idx, a) in args.iter().enumerate() {
            if let Some(lo) = a.long {
                if lo.eq_ignore_ascii_case(opt_name) {
                    found = Some(idx);
                    break;
                }
            }
        }
        let mut preceed = false;
        let mut aidx = found;
        if aidx.is_none() {
            // try no- prefix: first '-' within opt_name
            if let Some(dash) = opt_name.find('-') {
                let sub = &opt_name[dash + 1..];
                for (idx, a) in args.iter().enumerate() {
                    if let Some(lo) = a.long {
                        if lo.eq_ignore_ascii_case(sub) {
                            aidx = Some(idx);
                            break;
                        }
                    }
                }
                if aidx.is_none() && sub.len() == 1 {
                    let ch = sub.as_bytes()[0];
                    for (idx, a) in args.iter().enumerate() {
                        if a.short == ch {
                            aidx = Some(idx);
                            break;
                        }
                    }
                }
                if aidx.is_none() && sub.len() != 1 {
                    errors.error(format!("Command line option {} is not understood in combination with the other options", opt));
                    return ParseOutcome {
                        files,
                        failed: true,
                    };
                }
                if aidx.is_none() {
                    errors.error(format!("Command line option {} is not understood in combination with the other options", opt));
                    return ParseOutcome {
                        files,
                        failed: true,
                    };
                }
                let arg = &args[aidx.unwrap()];
                if arg.kind != ArgKind::Flag {
                    errors.error(format!("Command line option {} is not boolean", opt));
                    return ParseOutcome {
                        files,
                        failed: true,
                    };
                }
                preceed = true;
            } else {
                errors.error(format!("Command line option {} is not understood in combination with the other options", opt));
                return ParseOutcome {
                    files,
                    failed: true,
                };
            }
        }
        let a = &args[aidx.unwrap()];
        // Build Argument: OptEnd-- semantics — Opt points at last char of
        // the matched name; Opt[1] is 0 (no '=') or '='.
        let mut argument: Option<String> = None;
        let mut certain_arg = false;
        let mut inc_i = 0usize;
        if has_eq {
            certain_arg = true;
            argument = Some(lname[eq + 1..].to_string());
        } else {
            inc_i = 1;
            if i + 1 < argc && !argv[i + 1].starts_with('-') {
                argument = Some(argv[i + 1].clone());
            }
        }
        match handle_opt_apply(
            &mut i,
            argc,
            argv,
            argument,
            certain_arg,
            inc_i,
            a,
            preceed,
            config,
            errors,
            "",
        ) {
            Ok(_) => {}
            Err(()) => {
                return ParseOutcome {
                    files,
                    failed: true,
                }
            }
        }
        // C++ advances I by 1 (the option token) plus whatever IncI the
        // handler already applied for a consumed next-argv.
        i += 1;
    }
    while i < argc {
        files.push(argv[i].clone());
        i += 1;
    }
    ParseOutcome {
        files,
        failed: false,
    }
}

// ---------------------------------------------------------------------------
// pkgTagSection / pkgTagFile — port of tagfile.cc
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TagData {
    start_tag: usize,
    end_tag: usize,
    start_value: usize,
}

struct Section {
    tags: Vec<TagData>, // last = sentinel
    /// absolute offset of section start in the scanned buffer
    base: usize,
    /// Stop after TrimRecord (pre-trim extent end, absolute)
    stop_pre_trim: usize,
    /// Stop after Trim (absolute)
    stop_trimmed: usize,
    /// the scanned bytes [base, stop_pre_trim)
    buf: Vec<u8>,
}

impl Section {
    fn tag_name<'a>(&'a self, t: &TagData) -> &'a [u8] {
        &self.buf[t.start_tag..t.end_tag]
    }
    /// Find — last matching tag (case-insensitive), processed value.
    fn find_pos(&self, name: &str) -> Option<usize> {
        let nb = name.as_bytes();
        for idx in (0..self.tags.len().saturating_sub(1)).rev() {
            let t = &self.tags[idx];
            let tb = self.tag_name(t);
            if tb.len() == nb.len() && tb.eq_ignore_ascii_case(nb) {
                return Some(idx);
            }
        }
        None
    }
    fn find(&self, name: &str) -> Option<String> {
        let pos = self.find_pos(name)?;
        self.find_internal(pos)
    }
    fn find_internal(&self, pos: usize) -> Option<String> {
        if pos + 1 >= self.tags.len() {
            return None;
        }
        let start = self.tags[pos].start_value;
        let mut end = self.tags[pos + 1].start_tag;
        if start > end {
            return None;
        }
        while end > start && is_space_ascii(self.buf[end - 1]) {
            end -= 1;
        }
        Some(String::from_utf8_lossy(&self.buf[start..end]).into_owned())
    }
    fn find_raw(&self, name: &str) -> String {
        match self.find_pos(name) {
            Some(p) => self.find_raw_internal(p),
            None => String::new(),
        }
    }
    fn find_raw_internal(&self, pos: usize) -> String {
        if pos + 1 >= self.tags.len() {
            return String::new();
        }
        let t = self.tags[pos];
        let region = &self.buf[t.end_tag..t.start_value];
        let colon = match region.iter().position(|&c| c == b':') {
            Some(p) => t.end_tag + p,
            None => return String::new(),
        };
        let start = colon + 1;
        let mut end = self.tags[pos + 1].start_tag;
        if start > end {
            return String::new();
        }
        while end > start && is_space_ascii(self.buf[end - 1]) {
            end -= 1;
        }
        String::from_utf8_lossy(&self.buf[start..end]).into_owned()
    }
    fn exists(&self, name: &str) -> bool {
        self.find_pos(name).is_some()
    }
}

/// pkgTagSection::Scan — faithful port.
fn scan_section(buf: &[u8], start: usize) -> Option<Section> {
    let end = buf.len();
    let section_base = start;
    let mut stop = start;
    let mut tags: Vec<TagData> = Vec::new();
    let mut last_tag: Option<TagData> = None;

    while stop < end {
        // TrimRecord(true) is a no-op; Stop==End handled by loop cond
        if !is_space_ascii(buf[stop]) {
            if let Some(t) = last_tag.take() {
                tags.push(t);
            }
            // find colon
            let colon = buf[stop..end]
                .iter()
                .position(|&c| c == b':')
                .map(|p| stop + p)?;
            // EndTag
            let mut endtag = colon;
            if endtag > stop {
                endtag -= 1;
            }
            while endtag > stop && is_space_ascii(buf[endtag]) {
                endtag -= 1;
            }
            endtag += 1;
            // value start
            let mut v = colon + 1;
            while v < end && is_space_ascii(buf[v]) {
                if buf[v] == b'\n' {
                    let next = if v + 1 < end { buf[v + 1] } else { 0 };
                    if next != b' ' {
                        break;
                    }
                }
                v += 1;
            }
            if v >= end {
                return None;
            }
            last_tag = Some(TagData {
                start_tag: stop - section_base,
                end_tag: endtag - section_base,
                start_value: v - section_base,
            });
            stop = v;
        }
        // memchr '\n'
        let nl = buf[stop..end]
            .iter()
            .position(|&c| c == b'\n')
            .map(|p| stop + p)?;
        stop = nl;
        // \r skip
        while stop + 1 < end && buf[stop + 1] == b'\r' {
            stop += 1;
        }
        if stop + 1 < end && buf[stop + 1] == b'\n' {
            if let Some(t) = last_tag.take() {
                tags.push(t);
            }
            tags.push(TagData {
                start_tag: stop - section_base,
                end_tag: stop - section_base,
                start_value: usize::MAX,
            });
            // TrimRecord(false)
            while stop < end && (buf[stop] == b'\n' || buf[stop] == b'\r') {
                stop += 1;
            }
            let pre_trim = stop;
            // Trim()
            let mut trimmed = stop;
            while trimmed > section_base + 2 {
                let idx = trimmed - 2;
                if idx < section_base {
                    break;
                }
                if buf[idx] == b'\n' || buf[idx] == b'\r' {
                    trimmed -= 1;
                } else {
                    break;
                }
            }
            return Some(Section {
                tags,
                base: section_base,
                stop_pre_trim: pre_trim,
                stop_trimmed: trimmed,
                buf: buf[section_base..pre_trim].to_vec(),
            });
        }
        stop += 1;
    }
    None
}

/// pkgTagFile::Fill EOF padding.
fn pad_eof(buf: &[u8]) -> Vec<u8> {
    if buf.is_empty() {
        return Vec::new();
    }
    let mut line_count = 0usize;
    let mut i = buf.len();
    while i > 0 {
        let c = buf[i - 1];
        if c == b'\n' || c == b'\r' {
            if c == b'\n' {
                line_count += 1;
            }
            i -= 1;
        } else {
            break;
        }
    }
    if line_count >= 2 {
        return buf.to_vec();
    }
    let mut out = buf.to_vec();
    out.extend(std::iter::repeat_n(b'\n', 2 - line_count));
    out
}

struct Record {
    name: String,
    ver: String,
    arch: String,
    offset: usize,
    length: usize,
}

fn string_case_cmp(a: &[u8], b: &[u8]) -> i32 {
    let n = a.len().min(b.len());
    for i in 0..n {
        let ca = (a[i] as char).to_ascii_lowercase() as u8;
        let cb = (b[i] as char).to_ascii_lowercase() as u8;
        if ca != cb {
            return ca as i32 - cb as i32;
        }
    }
    a.len() as i32 - b.len() as i32
}

fn do_it(path: &str, source_mode: bool, errors: &mut Errors) -> Result<Vec<u8>, ()> {
    let data = match std::fs::File::open(path) {
        Ok(mut f) => {
            let mut buf = Vec::new();
            use std::io::Read;
            match f.read_to_end(&mut buf) {
                Ok(_) => buf,
                Err(e) => {
                    let eno = e.raw_os_error().unwrap_or(0);
                    errors.errno_msg(MsgType::Error, "read", "Read error".to_string(), eno);
                    return Err(());
                }
            }
        }
        Err(e) => {
            let eno = e.raw_os_error().unwrap_or(0);
            errors.errno_msg(
                MsgType::Error,
                "open",
                format!("Could not open file {}", path),
                eno,
            );
            return Err(());
        }
    };

    let buf = pad_eof(&data);

    let mut list: Vec<Record> = Vec::new();
    let mut pos = 0usize;
    let mut offset = 0usize;

    while pos < buf.len() {
        match scan_section(&buf, pos) {
            Some(sec) => {
                let name = sec.find("Package").unwrap_or_default();
                if name.is_empty() {
                    errors.error("Unknown package record!".to_string());
                    return Err(());
                }
                let ver = sec.find("Version").unwrap_or_default();
                let arch = sec.find("Architecture").unwrap_or_default();
                let length = sec.stop_trimmed - sec.base;
                let rec_offset = offset;
                offset += sec.stop_pre_trim - sec.base;
                pos = sec.stop_pre_trim;
                list.push(Record {
                    name,
                    ver,
                    arch,
                    offset: rec_offset,
                    length,
                });
            }
            None => {
                let remaining = buf.len() - pos;
                if remaining <= 3 {
                    break;
                }
                errors.error(format!("Unable to parse package file {} (1)", path));
                return Err(());
            }
        }
    }

    list.sort_by(|a, b| {
        string_case_cmp(a.name.as_bytes(), b.name.as_bytes())
            .cmp(&0)
            .then_with(|| string_case_cmp(a.ver.as_bytes(), b.ver.as_bytes()).cmp(&0))
            .then_with(|| string_case_cmp(a.arch.as_bytes(), b.arch.as_bytes()).cmp(&0))
    });

    let order: &[&str] = if source_mode {
        TF_REWRITE_SOURCE_ORDER
    } else {
        TF_REWRITE_PACKAGE_ORDER
    };

    let mut out: Vec<u8> = Vec::new();
    for rec in &list {
        if rec.offset + rec.length > data.len() {
            let still = rec.length - data.len().saturating_sub(rec.offset);
            errors.error(format!("read, still have {} to read but none left", still));
            return Err(());
        }
        let mut raw = data[rec.offset..rec.offset + rec.length].to_vec();
        raw.push(b'\n');
        let sec = match scan_section(&raw, 0) {
            Some(s) => s,
            None => {
                errors.error("Internal error, failed to scan buffer".to_string());
                return Err(());
            }
        };
        write_section(&sec, order, &mut out);
        out.push(b'\n');
    }
    Ok(out)
}

fn write_tag(out: &mut Vec<u8>, tag: &str, value: &str) {
    out.extend_from_slice(tag.as_bytes());
    if value.is_empty()
        || value
            .as_bytes()
            .first()
            .map(|&c| is_space_ascii(c))
            .unwrap_or(false)
    {
        out.push(b':');
    } else {
        out.extend_from_slice(b": ");
    }
    out.extend_from_slice(value.as_bytes());
    out.push(b'\n');
}

fn write_section(sec: &Section, order: &[&str], out: &mut Vec<u8>) {
    for name in order {
        if sec.exists(name) {
            let raw = sec.find_raw(name);
            write_tag(out, name, &raw);
        }
    }
    for t in sec.tags.iter().take(sec.tags.len().saturating_sub(1)) {
        let flen = t.end_tag - t.start_tag;
        let mut ordered = false;
        for name in order {
            if name.len() == flen
                && name
                    .as_bytes()
                    .eq_ignore_ascii_case(&sec.buf[t.start_tag..t.end_tag])
            {
                ordered = true;
                break;
            }
        }
        if ordered {
            continue;
        }
        let fieldname = String::from_utf8_lossy(&sec.buf[t.start_tag..t.end_tag]).into_owned();
        let raw = sec.find_raw(&fieldname);
        write_tag(out, &fieldname, &raw);
    }
}

static TF_REWRITE_PACKAGE_ORDER: &[&str] = &[
    "Package",
    "Package-Type",
    "Architecture",
    "Architecture-Variant",
    "Subarchitecture",
    "Version",
    "Kernel-Version",
    "Built-Using",
    "Static-Built-Using",
    "Built-For-Profiles",
    "Auto-Built-Package",
    "Multi-Arch",
    "Status",
    "Priority",
    "Build-Essential",
    "Protected",
    "Important",
    "Essential",
    "Installer-Menu-Item",
    "Section",
    "Source",
    "Origin",
    "Phased-Update-Percentage",
    "Maintainer",
    "Original-Maintainer",
    "Bugs",
    "Config-Version",
    "Conffiles",
    "Triggers-Awaited",
    "Triggers-Pending",
    "Installed-Size",
    "Provides",
    "Pre-Depends",
    "Depends",
    "Recommends",
    "Suggests",
    "Conflicts",
    "Breaks",
    "Replaces",
    "Enhances",
    "Filename",
    "MSDOS-Filename",
    "Size",
    "MD5sum",
    "SHA1",
    "SHA256",
    "SHA512",
    "Homepage",
    "Description",
    "Description-md5",
    "Tag",
    "Task",
];

static TF_REWRITE_SOURCE_ORDER: &[&str] = &[
    "Package",
    "Source",
    "Format",
    "Binary",
    "Architecture",
    "Architecture-Variant",
    "Version",
    "Priority",
    "Section",
    "Origin",
    "Maintainer",
    "Original-Maintainer",
    "Uploaders",
    "Dm-Upload-Allowed",
    "Standards-Version",
    "Build-Depends",
    "Build-Depends-Arch",
    "Build-Depends-Indep",
    "Build-Conflicts",
    "Build-Conflicts-Arch",
    "Build-Conflicts-Indep",
    "Testsuite",
    "Testsuite-Triggers",
    "Homepage",
    "Description",
    "Vcs-Browser",
    "Vcs-Browse",
    "Vcs-Arch",
    "Vcs-Bzr",
    "Vcs-Cvs",
    "Vcs-Darcs",
    "Vcs-Git",
    "Vcs-Hg",
    "Vcs-Mtn",
    "Vcs-Svn",
    "Directory",
    "Package-List",
    "Files",
    "Checksums-Md5",
    "Checksums-Sha1",
    "Checksums-Sha256",
    "Checksums-Sha512",
];

// ---------------------------------------------------------------------------
// Top-level driver
// ---------------------------------------------------------------------------

pub const PACKAGE: &str = "apt";
pub const PACKAGE_VERSION: &str = "2.8.4";
pub const COMMON_ARCH: &str = "amd64";

const HELP_TEXT: &str = "Usage: apt-sortpkgs [options] file1 [file2 ...]\n\
\n\
apt-sortpkgs is a simple tool to sort package information files.\n\
By default it sorts by binary package information, but the -s option\n\
can be used to switch to source package ordering instead.\n";

const COMMON_TAIL: &str = "\n\
See apt-sortpkgs(1) for more information about the available commands.\n\
Configuration options and syntax is detailed in apt.conf(5).\n\
Information about how to configure sources can be found in sources.list(5).\n\
Package and version choices can be expressed via apt_preferences(5).\n\
Security details are available in apt-secure(8).\n";

fn show_common_help(config: &Config) {
    println!("{} {} ({})", PACKAGE, PACKAGE_VERSION, COMMON_ARCH);
    if config.find_b("version", false) {
        return;
    }
    print!("{}", HELP_TEXT);
    print!("{}", COMMON_TAIL);
}

fn pkg_init_config(config: &mut Config, errors: &mut Errors) -> bool {
    config.cnd_set("APT::Architecture", COMMON_ARCH);
    if !config.exists("APT::Build-Essential") {
        config.set("APT::Build-Essential::", "build-essential");
    }
    config.cnd_set("APT::Install-Recommends", "true");
    config.cnd_set("APT::Install-Suggests", "false");
    config.cnd_set("Dir", "/");
    config.cnd_set("Dir::State", "var/lib/apt");
    config.cnd_set("Dir::State::lists", "lists/");
    config.cnd_set("Dir::State::cdroms", "cdroms.list");
    config.cnd_set("Dir::Cache", "var/cache/apt");
    config.cnd_set("Dir::Cache::archives", "archives/");
    config.cnd_set("Dir::Cache::srcpkgcache", "srcpkgcache.bin");
    config.cnd_set("Dir::Cache::pkgcache", "pkgcache.bin");
    config.cnd_set("Dir::Etc", "etc/apt");
    config.cnd_set("Dir::Boot", "boot");
    config.cnd_set("Dir::Usr", "usr");
    config.cnd_set("Dir::Etc::sourcelist", "sources.list");
    config.cnd_set("Dir::Etc::sourceparts", "sources.list.d");
    config.cnd_set("Dir::Etc::main", "apt.conf");
    config.cnd_set("Dir::Etc::netrc", "auth.conf");
    config.cnd_set("Dir::Etc::netrcparts", "auth.conf.d");
    config.cnd_set("Dir::Etc::parts", "apt.conf.d");
    config.cnd_set("Dir::Etc::preferences", "preferences");
    config.cnd_set("Dir::Etc::preferencesparts", "preferences.d");
    config.cnd_set("Dir::Etc::trustedparts", "trusted.gpg.d");
    config.cnd_set("Dir::Log", "var/log/apt");
    config.cnd_set("DPkg::Path", "/usr/sbin:/usr/bin:/sbin:/bin");
    config.cnd_set("APT::Sandbox::User", "_apt");

    errors.push_to_stack();

    if let Ok(cfg) = std::env::var("APT_CONFIG") {
        if !cfg.is_empty() {
            if real_file_exists(&cfg) {
                let mut p = ConfigParser {
                    config,
                    errors,
                    fname: cfg.clone(),
                };
                p.read_config_file(&cfg, false, 0);
            } else {
                let eno = std::fs::metadata(&cfg)
                    .err()
                    .and_then(|e| e.raw_os_error())
                    .unwrap_or(2);
                errors.errno_msg(
                    MsgType::Warning,
                    "RealFileExists",
                    format!("Unable to read {}", cfg),
                    eno,
                );
            }
        }
    }

    let parts = config.find_dir("Dir::Etc::parts", "/dev/null");
    if dir_exists(&parts) {
        let mut p = ConfigParser {
            config,
            errors,
            fname: String::new(),
        };
        p.read_config_dir(&parts, false, 0);
    } else if !parts.ends_with("/dev/null") {
        let trimmed = parts.trim_end_matches('/');
        let eno = std::fs::metadata(trimmed)
            .err()
            .and_then(|e| e.raw_os_error())
            .unwrap_or(2);
        errors.errno_msg(
            MsgType::Warning,
            "DirectoryExists",
            format!("Unable to read {}", trimmed),
            eno,
        );
    }

    let fname = config.find_file("Dir::Etc::main", "/dev/null");
    if real_file_exists(&fname) {
        let mut p = ConfigParser {
            config,
            errors,
            fname: fname.clone(),
        };
        p.read_config_file(&fname, false, 0);
    }

    let good = !errors.pending;
    errors.merge_with_stack();
    good
}

fn real_file_exists(p: &str) -> bool {
    std::fs::metadata(p).map(|m| m.is_file()).unwrap_or(false)
}
fn dir_exists(p: &str) -> bool {
    std::fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false)
}

fn binary_specific_config(config: &mut Config, argv0: &str) {
    let binary = fl_not_dir(argv0).to_string();
    if binary == "apt-cdrom" || binary == "apt-config" {
        config.cnd_set(
            "Binary::apt-cdrom::APT::Internal::OpProgress::EraseLines",
            "false",
        );
    }
    config.set("Binary", &binary);
    let no_color =
        std::env::var_os("NO_COLOR").is_none() && std::env::var_os("APT_NO_COLOR").is_none();
    config.cnd_set(
        "Version::1.2::APT::Color",
        if no_color { "true" } else { "false" },
    );
    config.cnd_set("Version::3.0::APT::Output-Version", "30");
    config.cnd_set("Version::1.1::APT::Cache::Show::Version", "2");
    config.cnd_set("Version::1.1::APT::Cache::AllVersions", "false");
    config.cnd_set("Version::1.1::APT::Cache::ShowVirtuals", "true");
    config.cnd_set("Version::1.1::APT::Cache::Search::Version", "2");
    config.cnd_set("Version::1.1::APT::Cache::ShowDependencyType", "true");
    config.cnd_set("Version::1.1::APT::Cache::ShowVersion", "true");
    config.cnd_set("Version::1.1::APT::Get::Upgrade-Allow-New", "true");
    config.cnd_set("Version::1.1::APT::Cmd::Show-Update-Stats", "true");
    config.cnd_set("Version::1.2::DPkg::Progress-Fancy", "true");
    config.cnd_set("Version::1.2::APT::Keep-Downloaded-Packages", "false");
    config.cnd_set(
        "Version::1.5::APT::Get::Update::InteractiveReleaseInfoChanges",
        "true",
    );
    config.cnd_set("Version::2.0::APT::Cmd::Pattern-Only", "true");
    config.cnd_set("Version::3.0::Pager", "true");
    config.cnd_set("Version::0.31::APT::Solver", "3.0");
    config.cnd_set("Version::1.21::APT::Solver", "3.0");
    config.cnd_set("Version::2.11::APT::Solver", "3.0");
    config.cnd_set("Version::3.1::APT::Solver", "3.0");
}

fn parse_cli_version(v: &str) -> Option<(u64, Option<u64>)> {
    let mut parts = v.split('.');
    let first: u64 = parts.next()?.parse().ok()?;
    match parts.next() {
        None => Some((first, None)),
        Some(s) => Some((first, Some(s.parse().ok()?))),
    }
}

fn cli_version_compatible(level: &str, pattern: &str) -> bool {
    let (lf, ls) = match parse_cli_version(level) {
        Some(x) => x,
        None => return false,
    };
    let (pf, ps) = match parse_cli_version(pattern) {
        Some(x) => x,
        None => return false,
    };
    let ls = ls.unwrap_or(0);
    if lf > pf {
        return false;
    }
    if lf < pf {
        return ls < 10;
    }
    if let Some(p) = ps {
        if ls < p {
            return ls != 9;
        }
    } else if ls == 9 {
        return false;
    }
    if let Some(p) = ps {
        if ls > p {
            return false;
        }
    }
    true
}

fn init_version(config: &mut Config, errors: &mut Errors) -> bool {
    let dv = parse_cli_version(PACKAGE_VERSION).unwrap();
    let requested = config.find("APT::Version", "");
    let requested_version;
    if requested.is_empty() {
        if config.find("Binary", "") == "apt" {
            requested_version = PACKAGE_VERSION.to_string();
        } else {
            requested_version = format!("0.{}", dv.0 * 10 + dv.1.unwrap_or(0));
        }
    } else {
        requested_version = requested.clone();
        let (pf, ps) = parse_cli_version(&requested_version).unwrap_or((0, Some(0)));
        let clean = format!("{}.{}", pf, ps.unwrap_or(0));
        let supported = format!(
            "{}.{}",
            pf,
            dv.0.saturating_sub(pf) * 10 + dv.1.unwrap_or(0)
        );
        if !cli_version_compatible(&clean, &supported) {
            errors.error(format!(
                "Requested version {} is not supported in version {} ({} is)",
                requested_version, PACKAGE_VERSION, supported
            ));
            return false;
        }
    }
    let tags = config.tree_children("Version");
    for (tag, _val) in tags {
        if cli_version_compatible(&tag, &requested_version) {
            let sub = format!("Version::{}", tag);
            config.move_sub_tree(&sub, None, false);
        }
    }
    true
}

fn get_command(argv: &[String]) -> Option<String> {
    for (i, arg) in argv.iter().enumerate().skip(1) {
        if arg == "--" {
            for pre in argv.iter().take(i).skip(1) {
                if pre == "help" {
                    return Some("help".to_string());
                }
            }
            if argv.get(i + 1).is_some_and(|a| a == "help") {
                return Some("help".to_string());
            }
            return None;
        }
    }
    for arg in argv.iter().skip(1) {
        if arg.starts_with('-') {
            continue;
        }
        if arg == "help" {
            return Some("help".to_string());
        }
    }
    None
}

/// Run the whole tool; returns the process exit code.
pub fn run(argv: &[String]) -> i32 {
    let mut config = Config::default();
    let mut errors = Errors::new();

    if !pkg_init_config(&mut config, &mut errors) {
        errors.dump(MsgType::Warning, &config);
        return 100;
    }

    let argv0 = argv.first().map(|s| s.as_str()).unwrap_or("apt-sortpkgs");
    binary_specific_config(&mut config, argv0);

    let cmd_called = get_command(argv);
    let args = command_args(cmd_called.as_deref() == Some("help"));

    let binary = fl_not_dir(argv0).to_string();
    let conf_key = format!("Binary::{}", binary);
    config.move_sub_tree(&conf_key, None, true);

    let outcome = cmdl_parse(&args, argv, &mut config, &mut errors);

    if outcome.failed || !init_version(&mut config, &mut errors) {
        if config.find_b("version", false) {
            show_common_help(&config);
        }
        errors.dump(MsgType::Warning, &config);
        return 100;
    }

    let files = &outcome.files;
    if config.find_b("help", false)
        || config.find_b("version", false)
        || (!files.is_empty() && files[0] == "help")
    {
        show_common_help(&config);
        return 0;
    }
    if files.is_empty() {
        show_common_help(&config);
        return 1;
    }

    let source_mode = config.find_b("APT::SortPkgs::Source", false);
    for f in files {
        match do_it(f, source_mode, &mut errors) {
            Ok(bytes) => {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(&bytes);
                let _ = out.flush();
            }
            Err(()) => break,
        }
    }

    let had_errors = errors.pending;
    if config.find_b("APT::Audit", false) {
        errors.dump(MsgType::Audit, &config);
    } else if config.find_i("quiet", 0) > 0 {
        errors.dump(MsgType::Warning, &config);
    } else {
        errors.dump(MsgType::Notice, &config);
    }
    if had_errors {
        100
    } else {
        0
    }
}
