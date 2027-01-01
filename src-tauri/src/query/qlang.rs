//! Pure query parser. See `docs/SEARCH.md` for syntax.
//!
//! Intersect space-separated terms. Double quotes keep text together.
//! Terms starting with quotes are literal, disabling `!` negation and `key:` prefixes.

use crate::error::AppError;
use regex::bytes::{Regex, RegexBuilder};

use crate::engine::pinyin;
use crate::engine::volume::fold_into;

/// One lowercase name or path predicate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    Literal {
        bytes: Vec<u8>,
        pinyin: bool,
    },
    /// Match the entire name with `*` or `?` wildcards.
    Glob(Vec<u8>),
}

impl Term {
    pub fn new(text: &str) -> Self {
        let bytes = fold(text);
        if bytes.iter().any(|&b| b == b'*' || b == b'?') {
            Term::Glob(bytes)
        } else {
            let pinyin = pinyin::is_pinyin_needle(&bytes);
            Term::Literal { bytes, pinyin }
        }
    }

    /// Longest literal required in every match, used for prefiltering.
    pub fn literal(&self) -> &[u8] {
        match self {
            Term::Literal { bytes, .. } => bytes,
            Term::Glob(pattern) => pattern
                .split(|&b| b == b'*' || b == b'?')
                .max_by_key(|s| s.len())
                .unwrap_or_default(),
        }
    }
}

#[derive(Default, Clone)]
pub struct Query {
    pub name: Vec<Term>,
    pub not_name: Vec<Term>,
    /// Match against the full path.
    pub path: Vec<Term>,
    pub not_path: Vec<Term>,
    pub regex: Vec<Regex>,
    /// Allowed lowercase extensions without dots. Empty permits all.
    pub exts: Vec<Vec<u8>>,
    /// The following ranges include both endpoints.
    pub size: Option<(u64, u64)>,
    pub alloc: Option<(u64, u64)>,
    pub mtime: Option<(i64, i64)>,
    /// `Some(true)` selects directories and `Some(false)` selects files.
    pub dir: Option<bool>,
    pub empty: bool,
    pub hardlink: bool,
    /// Skip secondary links when drilling into a type to match its totals.
    pub type_group: bool,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.name.is_empty()
            && self.not_name.is_empty()
            && self.path.is_empty()
            && self.not_path.is_empty()
            && self.regex.is_empty()
            && self.exts.is_empty()
            && self.size.is_none()
            && self.alloc.is_none()
            && self.mtime.is_none()
            && self.dir.is_none()
            && !self.empty
            && !self.hardlink
    }
}

pub fn fold(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    fold_into(text.as_bytes(), &mut out);
    out
}

/// Convert between local time and UTC per date to respect historical daylight saving rules.
pub struct Zone<'a> {
    /// Convert local wall time encoded as UTC seconds to Unix seconds.
    pub to_utc: &'a dyn Fn(i64) -> i64,
    pub to_local: &'a dyn Fn(i64) -> i64,
}

struct Token {
    text: String,
    quoted: bool,
}

/// Split on spaces. Append quoted text to the current term without the quotes.
/// Only leading quotes make a term literal. Keep the prefix in `path:"program files"`.
fn tokens(text: &str) -> Result<Vec<Token>, AppError> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut inside, mut started, mut quoted) = (false, false, false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted |= !started;
                inside = !inside;
                started = true;
            }
            c if c.is_whitespace() && !inside => {
                if started {
                    out.push(Token {
                        text: std::mem::take(&mut cur),
                        quoted,
                    });
                    (started, quoted) = (false, false);
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if inside {
        return Err(AppError::new("unmatchedQuote"));
    }
    if started {
        out.push(Token { text: cur, quoted });
    }
    Ok(out)
}

fn split_op(v: &str) -> (&str, &str) {
    for op in [">=", "<=", ">", "<", "="] {
        if let Some(r) = v.strip_prefix(op) {
            return (op, r);
        }
    }
    ("", v)
}

// ---------------- Size ----------------

fn parse_size_val(key: &str, s: &str) -> Result<u64, AppError> {
    let s = s.trim().to_ascii_lowercase();
    let cut = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(cut);
    let n: f64 = num.parse().map_err(|_| {
        AppError::with("invalidSizeValue", serde_json::json!({"key":key,"value":s}))
    })?;
    let shift = match unit.trim() {
        "" | "b" => 0,
        "k" | "kb" | "kib" => 10,
        "m" | "mb" | "mib" => 20,
        "g" | "gb" | "gib" => 30,
        "t" | "tb" | "tib" => 40,
        u => {
            return Err(AppError::with(
                "invalidSizeUnit",
                serde_json::json!({"key":key,"unit":u}),
            ))
        }
    };
    let v = n * (1u64 << shift) as f64;
    if !v.is_finite() || v >= 1.8e19 {
        return Err(AppError::with(
            "sizeTooLarge",
            serde_json::json!({"key":key}),
        ));
    }
    Ok(v as u64)
}

fn iec_unit(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "kib" | "mib" | "gib" | "tib"
    )
}

fn parse_size(key: &str, v: &str) -> Result<(u64, u64), AppError> {
    if v.is_empty() {
        return Err(AppError::with(
            "sizeMissing",
            serde_json::json!({"key":key}),
        ));
    }
    if let Some((a, b)) = v.split_once("..") {
        let lo = if a.is_empty() {
            0
        } else {
            // Inherit the right unit only for IEC ranges. Legacy 1..2mb still starts at one byte.
            let suffix = b
                .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
                .trim();
            if iec_unit(suffix) && a.chars().all(|c| c.is_ascii_digit() || c == '.') {
                parse_size_val(key, &format!("{a}{suffix}"))?
            } else {
                parse_size_val(key, a)?
            }
        };
        let hi = if b.is_empty() {
            u64::MAX
        } else {
            parse_size_val(key, b)?
        };
        if lo > hi {
            return Err(AppError::with(
                "reversedSizeRange",
                serde_json::json!({"key":key}),
            ));
        }
        return Ok((lo, hi));
    }
    let (op, rest) = split_op(v);
    let x = parse_size_val(key, rest)?;
    Ok(match op {
        ">" => (x.saturating_add(1), u64::MAX),
        ">=" => (x, u64::MAX),
        // `<0` gives an empty range.
        "<" if x == 0 => (1, 0),
        "<" => (0, x - 1),
        "<=" => (0, x),
        _ => (x, x),
    })
}

// ---------------- Dates ----------------

/// Gregorian date to days since 1970-01-01 (Howard Hinnant's algorithm)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

/// Half-open interval `[start, end)` and whether it is relative to now
struct TimeVal {
    start: i64,
    end: i64,
    relative: bool,
}

fn parse_time_val(s: &str, now: i64, zone: &Zone<'_>) -> Result<TimeVal, AppError> {
    let s = s.trim().to_ascii_lowercase();
    let bad = || AppError::with("invalidDateValue", serde_json::json!({"value":s}));
    // Convert each local endpoint independently across daylight saving transitions.
    let span = |from: i64, to: i64| TimeVal {
        start: (zone.to_utc)(from * 86_400),
        end: (zone.to_utc)(to * 86_400),
        relative: false,
    };
    let today = (zone.to_local)(now).div_euclid(86_400);
    match s.as_str() {
        "today" => return Ok(span(today, today + 1)),
        "yesterday" => return Ok(span(today - 1, today)),
        _ => {}
    }
    let cut = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if cut > 0 && cut < s.len() {
        let (num, unit) = s.split_at(cut);
        let per = match unit {
            "h" => Some(3_600),
            "d" => Some(86_400),
            "w" => Some(7 * 86_400),
            "mo" => Some(30 * 86_400),
            "y" => Some(365 * 86_400),
            _ => None,
        };
        if let Some(per) = per {
            let n: i64 = num.parse().map_err(|_| bad())?;
            let start = now.saturating_sub(n.saturating_mul(per));
            return Ok(TimeVal {
                start,
                end: start + 1,
                relative: true,
            });
        }
    }
    let parts: Vec<&str> = s.split(['-', '/']).collect();
    let num = |p: &str| p.parse::<i64>().map_err(|_| bad());
    let y = num(parts[0])?;
    if !(1601..=9999).contains(&y) || parts[0].len() != 4 {
        return Err(bad());
    }
    match parts[..] {
        [_] => Ok(span(days_from_civil(y, 1, 1), days_from_civil(y + 1, 1, 1))),
        [_, m] => {
            let m = num(m)?;
            if !(1..=12).contains(&m) {
                return Err(bad());
            }
            let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            Ok(span(days_from_civil(y, m, 1), days_from_civil(ny, nm, 1)))
        }
        [_, m, d] => {
            let (m, d) = (num(m)?, num(d)?);
            if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
                return Err(bad());
            }
            let day = days_from_civil(y, m, d);
            Ok(span(day, day + 1))
        }
        _ => Err(bad()),
    }
}

fn parse_time(v: &str, now: i64, zone: &Zone<'_>) -> Result<(i64, i64), AppError> {
    if v.is_empty() {
        return Err(AppError::new("dateMissing"));
    }
    if let Some((a, b)) = v.split_once("..") {
        let lo = if a.is_empty() {
            i64::MIN
        } else {
            parse_time_val(a, now, zone)?.start
        };
        let hi = if b.is_empty() {
            i64::MAX
        } else {
            parse_time_val(b, now, zone)?.end - 1
        };
        return Ok((lo, hi));
    }
    let (op, rest) = split_op(v);
    let t = parse_time_val(rest, now, zone)?;
    Ok(match op {
        // 7d means within seven days. A bare date selects that day, month or year.
        "" if t.relative => (t.start, i64::MAX),
        "" | "=" => (t.start, t.end - 1),
        ">" => (t.end, i64::MAX),
        ">=" => (t.start, i64::MAX),
        "<" => (i64::MIN, t.start - 1),
        _ => (i64::MIN, t.end - 1),
    })
}

// ---------------- Entry point ----------------

fn and_range<T: Ord + Copy>(cur: Option<(T, T)>, new: (T, T)) -> Option<(T, T)> {
    Some(match cur {
        Some((a, b)) => (a.max(new.0), b.min(new.1)),
        None => new,
    })
}

fn set_dir(q: &mut Query, want_dir: bool) -> Result<(), AppError> {
    if q.dir.is_some_and(|d| d != want_dir) {
        return Err(AppError::new("fileFolderConflict"));
    }
    q.dir = Some(want_dir);
    Ok(())
}

/// Recognize `key:value`. Return `false` for unknown syntax to treat it as plain text.
fn apply_key(
    q: &mut Query,
    token: &str,
    neg: bool,
    now: i64,
    zone: &Zone<'_>,
) -> Result<bool, AppError> {
    let Some((key, v)) = token.split_once(':') else {
        return Ok(false);
    };
    let key = key.to_ascii_lowercase();
    let known = match key.as_str() {
        "ext" | "size" | "alloc" | "dm" | "path" | "regex" => true,
        // Treat `dir:xxx` as plain text.
        "file" | "folder" | "dir" | "empty" | "hardlink" => v.is_empty(),
        _ => false,
    };
    if !known {
        return Ok(false);
    }
    if neg && key != "path" {
        return Err(AppError::with(
            "negationNotAllowed",
            serde_json::json!({"key":key}),
        ));
    }
    match key.as_str() {
        "path" => {
            if v.is_empty() {
                return Err(AppError::new("pathMissing"));
            }
            let term = Term::new(&v.replace('/', "\\"));
            if neg {
                q.not_path.push(term);
            } else {
                q.path.push(term);
            }
        }
        "ext" => {
            let before = q.exts.len();
            q.exts.extend(
                v.split([';', ','])
                    .map(|e| fold(e.trim().trim_start_matches('.')))
                    .filter(|e| !e.is_empty()),
            );
            if q.exts.len() == before {
                return Err(AppError::new("extMissing"));
            }
        }
        "size" => q.size = and_range(q.size, parse_size("size", v)?),
        "alloc" => q.alloc = and_range(q.alloc, parse_size("alloc", v)?),
        "dm" => q.mtime = and_range(q.mtime, parse_time(v, now, zone)?),
        "regex" => {
            if v.is_empty() {
                return Err(AppError::new("regexMissing"));
            }
            let re = RegexBuilder::new(v)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| {
                    let text = e.to_string();
                    let last = text.lines().last().unwrap_or("");
                    AppError::detail("invalidRegex", last.trim_start_matches("error: "))
                })?;
            q.regex.push(re);
        }
        "file" => set_dir(q, false)?,
        "folder" | "dir" => set_dir(q, true)?,
        "empty" => q.empty = true,
        _ => q.hardlink = true,
    }
    Ok(true)
}

/// Parse with `now` in Unix seconds. Syntax errors include a code and interpolation arguments.
pub fn parse(text: &str, now: i64, zone: &Zone<'_>) -> Result<Query, AppError> {
    let mut q = Query::default();
    let mut tokens = tokens(text)?.into_iter().peekable();
    while let Some(mut token) = tokens.next() {
        if !token.quoted
            && token.text.split_once(':').is_some_and(|(key, _)| {
                matches!(key.to_ascii_lowercase().as_str(), "size" | "alloc")
            })
        {
            // size:1 KiB..2 MiB spans three terms. Quoted units and legacy spaced kb remain name terms.
            while token.text.ends_with(|c: char| c.is_ascii_digit())
                && tokens.peek().is_some_and(|next| {
                    let unit = next
                        .text
                        .split_once("..")
                        .map_or(next.text.as_str(), |(unit, _)| unit);
                    !next.quoted && iec_unit(unit)
                })
            {
                token.text.push_str(&tokens.next().unwrap().text);
            }
        }
        let (neg, text) = match token.text.strip_prefix('!') {
            Some(rest) if !token.quoted && !rest.is_empty() => (true, rest),
            _ => (false, token.text.as_str()),
        };
        if text.is_empty() || (!token.quoted && apply_key(&mut q, text, neg, now, zone)?) {
            continue;
        }
        let text = text.replace('/', "\\");
        let list = match (text.contains('\\'), neg) {
            (true, false) => &mut q.path,
            (true, true) => &mut q.not_path,
            (false, false) => &mut q.name,
            (false, true) => &mut q.not_name,
        };
        list.push(Term::new(&text));
    }
    Ok(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TZ8: i64 = 8 * 3600;

    fn now() -> i64 {
        // 2025-06-15 12:00:00 UTC
        days_from_civil(2025, 6, 15) * 86_400 + 12 * 3600
    }

    fn parse_at(s: &str, now: i64, offset: i64) -> Result<Query, AppError> {
        parse(
            s,
            now,
            &Zone {
                to_utc: &|local| local - offset,
                to_local: &|utc| utc + offset,
            },
        )
    }

    fn p(s: &str) -> Query {
        parse_at(s, now(), TZ8).unwrap_or_else(|e| panic!("Expected {s:?} to parse, got {e}"))
    }

    fn err(s: &str) -> AppError {
        parse_at(s, now(), TZ8)
            .err()
            .unwrap_or_else(|| panic!("Expected a parse error for {s:?}"))
    }

    fn texts(terms: &[Term]) -> Vec<String> {
        terms
            .iter()
            .map(|t| match t {
                Term::Literal { bytes, .. } => String::from_utf8_lossy(bytes).into_owned(),
                Term::Glob(g) => format!("glob:{}", String::from_utf8_lossy(g)),
            })
            .collect()
    }

    #[test]
    fn plain_terms_paths_negation_and_wildcards() {
        let q = p(r"Report  win\system32 /tmp/x !Temp !c:\cache *.LOG img_???.png");
        assert_eq!(texts(&q.name), ["report", "glob:*.log", "glob:img_???.png"]);
        assert_eq!(texts(&q.path), [r"win\system32", r"\tmp\x"]);
        assert_eq!(texts(&q.not_name), ["temp"]);
        assert_eq!(texts(&q.not_path), [r"c:\cache"]);
        assert!(p("   ").is_empty());
        assert_eq!(texts(&p("!").name), ["!"]);
        assert_eq!(Term::new("*.log").literal(), b".log");
    }

    #[test]
    fn quoted_words_are_literal() {
        let q = p(r#""my report" "!important.txt" "size:10" "file:""#);
        assert_eq!(
            texts(&q.name),
            ["my report", "!important.txt", "size:10", "file:"]
        );
        assert!(q.not_name.is_empty() && q.size.is_none() && q.dir.is_none());
        // Only leading quotes escape a term. Quotes after a prefix group spaces.
        assert_eq!(texts(&p(r#"path:"program files""#).path), ["program files"]);
        assert_eq!(texts(&p(r#"!"my temp""#).not_name), ["my temp"]);
        assert!(err(r#""abc"#).code == "unmatchedQuote");
    }

    #[test]
    fn keys_and_unknown_prefixes() {
        let q = p(r"c:\users\x dir:abc foo:bar empty:x");
        assert_eq!(texts(&q.path), [r"c:\users\x"]);
        assert_eq!(texts(&q.name), ["dir:abc", "foo:bar", "empty:x"]);
        assert_eq!(p("ext:.jpg;png,gif ext:DLL").exts.len(), 4);
        assert!(err("ext:;;").code == "extMissing");
        assert_eq!(p("file:").dir, Some(false));
        assert_eq!(p("folder:").dir, Some(true));
        assert_eq!(p("dir: x").dir, Some(true));
        assert!(err("file: folder:").code == "fileFolderConflict");
        assert!(p("empty:").empty && p("hardlink:").hardlink);
        assert!(err("!ext:dll").code == "negationNotAllowed");
        assert!(err("!empty:").code == "negationNotAllowed");
        assert_eq!(texts(&p("!path:temp").not_path), ["temp"]);
    }

    #[test]
    fn size_and_alloc_ranges() {
        let kb = 1024u64;
        assert_eq!(p("size:>100mb").size, Some((100 * kb * kb + 1, u64::MAX)));
        assert_eq!(p("size:>=1gb").size, Some((kb * kb * kb, u64::MAX)));
        assert_eq!(p("size:<1kb").size, Some((0, 1023)));
        assert_eq!(p("size:<=1.5kb").size, Some((0, 1536)));
        assert_eq!(p("size:500").size, Some((500, 500)));
        assert_eq!(p("size:..5k").size, Some((0, 5 * kb)));
        assert_eq!(p("size:1g..").size, Some((kb * kb * kb, u64::MAX)));
        assert_eq!(p("size:>1kb size:<10kb").size, Some((kb + 1, 10 * kb - 1)));
        assert_eq!(
            p("alloc:100mb..1gb").alloc,
            Some((100 * kb * kb, kb * kb * kb))
        );
        let none = p("size:<0").size.unwrap();
        assert!(none.0 > none.1);
        assert_eq!(
            serde_json::to_value(err("size:abc")).unwrap(),
            serde_json::json!({
                "code":"invalidSizeValue", "params":{"key":"size","value":"abc"}
            })
        );
        assert!(err("alloc:>10xb").code == "invalidSizeUnit");
        assert!(err("size:").code == "sizeMissing");
    }

    #[test]
    fn iec_units_and_separated_suffixes() {
        for (iec, legacy) in [("KiB", "kb"), ("mIB", "mb"), ("GiB", "gb"), ("TIB", "tb")] {
            assert_eq!(
                p(&format!("size:1.5{iec}")).size,
                p(&format!("size:1.5{legacy}")).size
            );
            let q = p(&format!("ALLOC:>1.5 {iec}"));
            assert_eq!(q.alloc, p(&format!("alloc:>1.5{legacy}")).alloc);
            assert!(q.name.is_empty());
        }
        for (text, lo) in [
            ("size:1..2 MiB", 1 << 20),
            ("size:1..2MiB", 1 << 20),
            ("size:1 KiB..2 MiB", 1024),
            ("size:1KiB..2 MiB", 1024),
            ("size:1 KiB..2MiB", 1024),
            ("size:1..2mb", 1),
        ] {
            let q = p(text);
            assert_eq!(q.size, Some((lo, 2 << 20)), "{text}");
            assert!(q.name.is_empty());
        }
        assert_eq!(p("alloc:0.5..1 GiB").alloc, Some((1 << 29, 1 << 30)));
        assert_eq!(p(r#"size:1..2 "MiB""#).size, Some((1, 2)));
        assert_eq!(err("size:1 KiB..2").code, "reversedSizeRange");
        assert_eq!(err("alloc:3MiB..2kiB").code, "reversedSizeRange");
        let spaced = p("size:1.5 KiB");
        assert_eq!(spaced.size, Some((1536, 1536)));
        assert!(spaced.name.is_empty());
        assert_eq!(p(r#"size:1 "KiB""#).name.len(), 1);
        assert_eq!(p("size:1 kb").name.len(), 1);
    }

    #[test]
    fn dm_relative_dates_and_ranges() {
        let n = now();
        let day = |y, m, d| days_from_civil(y, m, d) * 86_400 - TZ8;
        assert_eq!(p("dm:7d").mtime, Some((n - 7 * 86_400, i64::MAX)));
        assert_eq!(p("dm:<30d").mtime, Some((i64::MIN, n - 30 * 86_400 - 1)));
        let d1 = day(2025, 6, 1);
        assert_eq!(p("dm:2025-06-01").mtime, Some((d1, d1 + 86_399)));
        assert_eq!(p("dm:2025/06/01").mtime, p("dm:2025-06-01").mtime);
        assert_eq!(p("dm:>2025-06-01").mtime, Some((d1 + 86_400, i64::MAX)));
        assert_eq!(p("dm:<=2025-06-01").mtime, Some((i64::MIN, d1 + 86_399)));
        assert_eq!(
            p("dm:2025-02").mtime,
            Some((day(2025, 2, 1), day(2025, 3, 1) - 1))
        );
        assert_eq!(
            p("dm:2025-12").mtime,
            Some((day(2025, 12, 1), day(2026, 1, 1) - 1))
        );
        assert_eq!(
            p("dm:2025-01..2025-03").mtime,
            Some((day(2025, 1, 1), day(2025, 4, 1) - 1))
        );
        assert_eq!(p("dm:today").mtime.unwrap().0, day(2025, 6, 15));
        assert_eq!(p("dm:yesterday").mtime.unwrap().0, day(2025, 6, 14));
        // At 20:00 UTC it is already the next day in UTC+8.
        let late = days_from_civil(2025, 6, 15) * 86_400 + 20 * 3600;
        let t = parse_at("dm:today", late, TZ8).unwrap().mtime.unwrap();
        assert_eq!(t.0, day(2025, 6, 16));
        for bad in [
            "dm:",
            "dm:abc",
            "dm:2025-13",
            "dm:2025-02-30",
            "dm:25-01-01",
            "dm:5x",
            "dm:>",
        ] {
            assert!(
                matches!(err(bad).code, "dateMissing" | "invalidDateValue"),
                "{bad}"
            );
        }
    }

    /// Apply each date's own offset when summer and winter differ.
    #[test]
    fn each_date_uses_its_own_offset() {
        let summer = days_from_civil(2025, 4, 1) * 86_400;
        let offset = move |t: i64| if t >= summer { 2 * 3600 } else { 3600 };
        let zone = Zone {
            to_utc: &|local| local - offset(local),
            to_local: &|utc| utc + offset(utc),
        };
        let range = parse("dm:2025-01..2025-07", now(), &zone)
            .unwrap()
            .mtime
            .unwrap();
        assert_eq!(range.0, days_from_civil(2025, 1, 1) * 86_400 - 3600);
        assert_eq!(range.1, days_from_civil(2025, 8, 1) * 86_400 - 7200 - 1);
    }

    #[test]
    fn regex_is_case_insensitive() {
        let q = p(r"regex:^img_\d+\.JPG$");
        assert!(q.regex[0].is_match(b"img_0042.jpg"));
        assert!(!q.regex[0].is_match(b"img_x.jpg"));
        assert!(err("regex:(abc").code == "invalidRegex");
        assert!(err("regex:").code == "regexMissing");
    }
}
