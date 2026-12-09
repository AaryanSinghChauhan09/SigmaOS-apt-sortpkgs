//! SigmaOS-apt-sortpkgs — Debian Packages-file stanza sorter.
//!
//! SigmaOS-native component's `apt-sortpkgs`: reads a `Packages`/`Sources`-style
//! deb822 index (records separated by blank lines, `Key: value` fields,
//! continuation lines start with a space) and emits the records sorted by
//! package name then version. Sorting keeps indexes deterministic and makes
//! diffs between regenerated indexes minimal — the same reason Debian sorts
//! its shipped package lists.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::fmt;

/// Errors raised by this component.
#[derive(Debug, thiserror::Error)]
pub enum ComponentError {
    /// A line could not be parsed as a `Key: value` field.
    #[error("malformed line: {0}")]
    Malformed(String),
    /// A continuation line appeared before any field.
    #[error("continuation line without a field")]
    OrphanContinuation,
}

/// Result alias for component operations.
pub type ComponentResult<T> = Result<T, ComponentError>;

/// One deb822 record: an ordered map of field → value.
///
/// Field order is preserved (the Debian control format is order-sensitive for
/// readability), while lookup is by field name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stanza {
    fields: Vec<(String, String)>,
}

impl Stanza {
    /// Create an empty stanza.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set a field, replacing any existing value for that field.
    pub fn set(&mut self, key: &str, value: &str) {
        if let Some(slot) = self.fields.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value.to_string();
        } else {
            self.fields.push((key.to_string(), value.to_string()));
        }
    }

    /// Get a field value by name.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Package name (`Package` field), if present.
    pub fn package(&self) -> Option<&str> {
        self.get("Package")
    }

    /// Version (`Version` field), if present.
    pub fn version(&self) -> Option<&str> {
        self.get("Version")
    }

    /// Iterate fields in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.fields.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

impl fmt::Display for Stanza {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (k, v) in &self.fields {
            writeln!(f, "{}: {}", k, v)?;
        }
        Ok(())
    }
}

/// Parse deb822 text into stanzas. Records are separated by blank lines;
/// a line beginning with whitespace continues the previous field's value.
pub fn parse(input: &str) -> ComponentResult<Vec<Stanza>> {
    let mut stanzas = Vec::new();
    let mut cur = Stanza::new();
    let mut last_key: Option<String> = None;

    for line in input.lines() {
        if line.trim().is_empty() {
            if !cur.fields.is_empty() {
                stanzas.push(std::mem::take(&mut cur));
            }
            last_key = None;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            // Continuation: append to the previous field's value.
            let key = last_key
                .as_ref()
                .ok_or(ComponentError::OrphanContinuation)?;
            let add = line.trim();
            if let Some(slot) = cur.fields.iter_mut().find(|(k, _)| *k == *key) {
                if !slot.1.is_empty() {
                    slot.1.push(' ');
                }
                slot.1.push_str(add);
            }
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| ComponentError::Malformed(format!("bad line: {}", line)))?;
        let key = key.trim().to_string();
        cur.set(&key, value.trim());
        last_key = Some(key);
    }
    if !cur.fields.is_empty() {
        stanzas.push(cur);
    }
    Ok(stanzas)
}

/// Order value for a non-digit, non-'~' byte per dpkg verrevcmp:
/// letters keep their byte value; punctuation sorts after letters.
fn char_order(c: u8) -> i32 {
    if c.is_ascii_alphabetic() {
        c as i32
    } else {
        c as i32 + 256
    }
}

/// Compare two upstream/revision strings per deb-version(7), mirroring
/// dpkg's verrevcmp: digit runs compare numerically, '~' sorts before
/// everything including end-of-string, letters before punctuation.
fn verrevcmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut ai, mut bi) = (0usize, 0usize);
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    loop {
        match (ai < ab.len(), bi < bb.len()) {
            (false, false) => return Ordering::Equal,
            // end-of-string sorts after '~' but before everything else
            (false, true) => {
                return if bb[bi] == b'~' {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (true, false) => {
                return if ab[ai] == b'~' {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (true, true) => {}
        }
        let (ac, bc) = (ab[ai], bb[bi]);
        match (ac.is_ascii_digit(), bc.is_ascii_digit()) {
            (true, true) => {
                let (as_, bs) = (ai, bi);
                while ai < ab.len() && ab[ai].is_ascii_digit() {
                    ai += 1;
                }
                while bi < bb.len() && bb[bi].is_ascii_digit() {
                    bi += 1;
                }
                let at = a[as_..ai].trim_start_matches('0');
                let bt = b[bs..bi].trim_start_matches('0');
                match at.len().cmp(&bt.len()).then_with(|| at.cmp(bt)) {
                    Ordering::Equal => {}
                    ord => return ord,
                }
            }
            (true, false) => {
                // digits sort before non-digits except '~'
                return if bc == b'~' {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            (false, true) => {
                return if ac == b'~' {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            (false, false) => {
                let ord = match (ac == b'~', bc == b'~') {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => char_order(ac).cmp(&char_order(bc)),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
                ai += 1;
                bi += 1;
            }
        }
    }
}

/// Debian version comparison: `[epoch:]upstream[-revision]`.
pub fn deb_version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    fn split_epoch(v: &str) -> (u64, &str) {
        match v.split_once(':') {
            Some((e, r)) => (e.parse().unwrap_or(0), r),
            None => (0, v),
        }
    }
    fn split_rev(v: &str) -> (&str, &str) {
        match v.rfind('-') {
            Some(i) => (&v[..i], &v[i + 1..]),
            None => (v, ""),
        }
    }
    let (ea, ra) = split_epoch(a);
    let (eb, rb) = split_epoch(b);
    ea.cmp(&eb).then_with(|| {
        let (ua, da) = split_rev(ra);
        let (ub, db) = split_rev(rb);
        // dpkg treats an all-zero revision ("0", "00") as equal to an
        // absent one — verrevcmp zero-strips digit runs before comparing.
        let da = da.trim_start_matches('0');
        let db = db.trim_start_matches('0');
        verrevcmp(ua, ub).then_with(|| verrevcmp(da, db))
    })
}

/// Sort stanzas by (Package, Debian Version). Stanzas without a
/// `Package` field sort last; ties fall back to full field comparison
/// for determinism. Versions compare per deb-version(7), not
/// lexicographically ("1.10" > "1.9").
pub fn sort_stanzas(stanzas: &mut [Stanza]) {
    stanzas.sort_by(|a, b| {
        let ka = a.package().unwrap_or("\u{10FFFF}");
        let kb = b.package().unwrap_or("\u{10FFFF}");
        ka.cmp(kb)
            .then_with(|| deb_version_cmp(a.version().unwrap_or(""), b.version().unwrap_or("")))
            .then_with(|| a.fields.cmp(&b.fields))
    });
}

/// Serialize stanzas back to deb822 text (blank line between records).
pub fn render(stanzas: &[Stanza]) -> String {
    let mut out = String::new();
    for (i, s) in stanzas.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&s.to_string());
    }
    out
}

/// Convenience: parse → sort → render in one call.
pub fn sort_packages(input: &str) -> ComponentResult<String> {
    let mut stanzas = parse(input)?;
    sort_stanzas(&mut stanzas);
    Ok(render(&stanzas))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "Package: zlib1g\nVersion: 1.2.13\nDescription: compression\n\nPackage: bash\nVersion: 5.2\nDescription: shell\n\nPackage: apt\nVersion: 2.6\nDescription: pkg mgr\n";

    #[test]
    fn parse_extracts_fields() {
        let s = parse(SAMPLE).unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].package(), Some("zlib1g"));
        assert_eq!(s[0].get("Version"), Some("1.2.13"));
    }

    #[test]
    fn sort_orders_by_name() {
        let out = sort_packages(SAMPLE).unwrap();
        let names: Vec<&str> = out
            .lines()
            .filter(|l| l.starts_with("Package:"))
            .map(|l| l[9..].trim())
            .collect();
        assert_eq!(names, vec!["apt", "bash", "zlib1g"]);
    }

    #[test]
    fn continuation_lines_join() {
        let input = "Package: foo\nDescription: line one\n more text\nVersion: 1.0\n";
        let s = parse(input).unwrap();
        assert_eq!(s[0].get("Description"), Some("line one more text"));
    }

    #[test]
    fn render_roundtrips() {
        let s = parse(SAMPLE).unwrap();
        let text = render(&s);
        let s2 = parse(&text).unwrap();
        assert_eq!(s, s2);
    }

    #[test]
    fn versions_sort_debian_order() {
        // Arrange — same package, versions that lexicographic sort gets wrong
        let input = "Package: p\nVersion: 1.10\n\nPackage: p\nVersion: 1.9\n\nPackage: p\nVersion: 1.0~rc1\n";
        // Act
        let out = sort_packages(input).unwrap();
        // Assert — Debian order: 1.0~rc1 < 1.9 < 1.10
        let vers: Vec<&str> = out
            .lines()
            .filter(|l| l.starts_with("Version:"))
            .map(|l| l[8..].trim())
            .collect();
        assert_eq!(vers, vec!["1.0~rc1", "1.9", "1.10"]);
    }

    #[test]
    fn missing_package_sorts_last() {
        let input = "Version: 9.9\n\nPackage: aaa\nVersion: 1.0\n";
        let out = sort_packages(input).unwrap();
        assert!(out.find("Package: aaa").unwrap() < out.find("Version: 9.9").unwrap());
    }
}
