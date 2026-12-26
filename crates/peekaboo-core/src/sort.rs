//! Deterministic, locale-independent filename sorting (`peekaboo-natural-v1`, BRW-03).
//!
//! One comparator is shared by the thumbnail strip, layered scan, `peekaboo list` and
//! MCP `list_images`, so humans and agents see the same order.
//!
//! Rules for [`natural_compare`] (applied to the filename stem, then the extension):
//!
//! 1. Split into runs of ASCII digits and runs of everything else.
//! 2. Numeric runs compare by value with leading zeros ignored (compare stripped digit
//!    strings by length then bytes, so arbitrarily long runs never overflow). Equal
//!    values break ties by **shorter original run first**, then original bytes.
//!    Thus `img2` < `img02` < `img10`.
//! 3. Non-digit runs compare character by character: ASCII letters compare
//!    case-insensitively first (`A` == `a`), with a code-point tie-break; non-ASCII
//!    characters compare by Unicode code point. No locale, ICU or OS collation.
//! 4. The extension is compared only after the stem, using the same rules.
//! 5. Full paths compare parent components first, then the filename.

use std::cmp::Ordering;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Stable identifier of the comparator used for `natural` sorting.
pub const NATURAL_ORDER_ID: &str = "peekaboo-natural-v1";

/// Sorting modes available in CLI, MCP and GUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SortMode {
    #[default]
    Natural,
    NameBytes,
    Mtime,
    Captured,
    Size,
    Pixels,
}

impl SortMode {
    /// Parses a `--sort` / `sort` value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "natural" => Some(Self::Natural),
            "name-bytes" | "bytes" => Some(Self::NameBytes),
            "mtime" => Some(Self::Mtime),
            "captured" => Some(Self::Captured),
            "size" => Some(Self::Size),
            "pixels" => Some(Self::Pixels),
            _ => None,
        }
    }

    /// Stable token used in JSON output and preferences.
    pub fn token(self) -> &'static str {
        match self {
            Self::Natural => "natural",
            Self::NameBytes => "name-bytes",
            Self::Mtime => "mtime",
            Self::Captured => "captured",
            Self::Size => "size",
            Self::Pixels => "pixels",
        }
    }

    /// Human-readable label for the GUI settings dialog.
    pub fn label(self) -> &'static str {
        match self {
            Self::Natural => "自然顺序（img2 在 img10 前）",
            Self::NameBytes => "文件名逐字节",
            Self::Mtime => "文件修改时间",
            Self::Captured => "拍摄时间（无 EXIF 回退修改时间）",
            Self::Size => "文件体积",
            Self::Pixels => "像素数量",
        }
    }
}

impl fmt::Display for SortMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.token())
    }
}

/// One header-only metadata record sufficient for every sort mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortEntry {
    pub path: std::path::PathBuf,
    pub size: u64,
    pub mtime_ns: u64,
    /// EXIF capture time in Unix nanoseconds, `None` when absent.
    pub captured_ns: Option<u64>,
    pub width: u32,
    pub height: u32,
}

/// Outcome of [`sort_entries`]: the effective mode and fallback marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SortOutcome {
    pub sort: SortMode,
    pub order_id: &'static str,
    /// `"mtime"` when `captured` sort fell back to mtime for at least one entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_fallback: Option<&'static str>,
}

/// Compares numeric runs without overflow, then breaks ties by shorter original run.
fn compare_digit_runs(a: &str, b: &str) -> Ordering {
    let a_val = a.trim_start_matches('0');
    let b_val = b.trim_start_matches('0');
    let a_val = if a_val.is_empty() { "0" } else { a_val };
    let b_val = if b_val.is_empty() { "0" } else { b_val };
    a_val
        .len()
        .cmp(&b_val.len())
        .then_with(|| a_val.cmp(b_val))
        .then_with(|| a.len().cmp(&b.len()))
        .then_with(|| a.cmp(b))
}

/// Compares non-digit text: ASCII letters case-insensitively with code-point tie-break,
/// all other characters by Unicode code point.
fn compare_text_runs(a: &str, b: &str) -> Ordering {
    let mut ac = a.chars();
    let mut bc = b.chars();
    loop {
        match (ac.next(), bc.next()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let primary = match (x.is_ascii_alphabetic(), y.is_ascii_alphabetic()) {
                    (true, true) => x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase()),
                    _ => x.cmp(&y),
                };
                let ord = primary.then_with(|| x.cmp(&y));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn next_run(s: &str) -> (&str, &str) {
    let numeric = s.as_bytes().first().is_some_and(u8::is_ascii_digit);
    let end = s
        .char_indices()
        .find(|(_, ch)| ch.is_ascii_digit() != numeric)
        .map(|(index, _)| index)
        .unwrap_or(s.len());
    (&s[..end], &s[end..])
}

/// Deterministic natural-order comparison of two strings (stem + extension rules apply
/// to filename components when comparing paths).
pub fn natural_compare(a: &str, b: &str) -> Ordering {
    let (a_stem, a_ext) = split_ext(a);
    let (b_stem, b_ext) = split_ext(b);
    natural_runs(a_stem, b_stem).then_with(|| natural_runs(a_ext, b_ext))
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(0) | None => (name, ""),
        Some(index) => (&name[..index], &name[index + 1..]),
    }
}

fn natural_runs(a: &str, b: &str) -> Ordering {
    let (mut ra, mut rb) = (a, b);
    while !ra.is_empty() && !rb.is_empty() {
        let (ta, rest_a) = next_run(ra);
        let (tb, rest_b) = next_run(rb);
        let numeric = ta.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && tb.as_bytes().first().is_some_and(u8::is_ascii_digit);
        let ord = if numeric {
            compare_digit_runs(ta, tb)
        } else if ta.as_bytes().first().is_some_and(u8::is_ascii_digit)
            || tb.as_bytes().first().is_some_and(u8::is_ascii_digit)
        {
            // A digit run sorts before a non-digit run at the same position.
            ta.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_digit)
                .cmp(&tb.as_bytes().first().is_some_and(u8::is_ascii_digit))
                .reverse()
        } else {
            compare_text_runs(ta, tb)
        };
        if ord != Ordering::Equal {
            return ord;
        }
        ra = rest_a;
        rb = rest_b;
    }
    ra.len().cmp(&rb.len()).then_with(|| ra.cmp(rb))
}

fn compare_component_lists<'a>(
    a: impl Iterator<Item = &'a str>,
    b: impl Iterator<Item = &'a str>,
) -> Ordering {
    let mut ac = a.peekable();
    let mut bc = b.peekable();
    loop {
        match (ac.next(), bc.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let ord = natural_runs(x, y);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Compares two `/`-separated relative names (as stored in [`crate::ThumbnailStrip`])
/// component by component; the extension is compared last on the filename only.
pub fn natural_relative_compare(a: &str, b: &str) -> Ordering {
    let (a_parent, a_name) = a.rsplit_once('/').unwrap_or(("", a));
    let (b_parent, b_name) = b.rsplit_once('/').unwrap_or(("", b));
    compare_component_lists(a_parent.split('/'), b_parent.split('/'))
        .then_with(|| natural_compare(a_name, b_name))
}

/// Compares two paths by parent components then filename using the natural comparator.
pub fn natural_path_compare(a: &Path, b: &Path) -> Ordering {
    let mut ia = a.parent().into_iter().flat_map(|p| p.components());
    let mut ib = b.parent().into_iter().flat_map(|p| p.components());
    loop {
        match (ia.next(), ib.next()) {
            (Some(x), Some(y)) => {
                let ord = natural_compare(
                    &x.as_os_str().to_string_lossy(),
                    &y.as_os_str().to_string_lossy(),
                );
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => break,
        }
    }
    natural_compare(
        &a.file_name().unwrap_or_default().to_string_lossy(),
        &b.file_name().unwrap_or_default().to_string_lossy(),
    )
}

/// Sorts a slice of header-only entries by `mode` with deterministic ties.
///
/// Primary key ties always break by [`natural_path_compare`] unless `mode` is
/// [`SortMode::NameBytes`], where raw path bytes break ties (identical to the primary key).
/// For [`SortMode::Captured`], entries without EXIF use `mtime_ns` and the outcome marks
/// `sort_fallback: Some("mtime")`.
/// One comparator for all sort presets; shared by [`sort_entries`] and the global
/// browsing wall so every surface produces the same order.
pub fn compare_entries(a: &SortEntry, b: &SortEntry, mode: SortMode) -> Ordering {
    let primary = match mode {
        SortMode::Natural | SortMode::NameBytes => Ordering::Equal,
        SortMode::Mtime => a.mtime_ns.cmp(&b.mtime_ns),
        SortMode::Captured => a
            .captured_ns
            .unwrap_or(a.mtime_ns)
            .cmp(&b.captured_ns.unwrap_or(b.mtime_ns)),
        SortMode::Size => a.size.cmp(&b.size),
        SortMode::Pixels => (a.width as u64)
            .saturating_mul(a.height as u64)
            .cmp(&(b.width as u64).saturating_mul(b.height as u64)),
    };
    if primary != Ordering::Equal {
        return primary;
    }
    if mode == SortMode::NameBytes {
        a.path.as_os_str().cmp(b.path.as_os_str())
    } else {
        natural_path_compare(&a.path, &b.path)
    }
}

pub fn sort_entries(entries: &mut [SortEntry], mode: SortMode) -> SortOutcome {
    let fallback =
        if mode == SortMode::Captured && entries.iter().any(|entry| entry.captured_ns.is_none()) {
            Some("mtime")
        } else {
            None
        };
    entries.sort_by(|a, b| compare_entries(a, b, mode));
    SortOutcome {
        sort: mode,
        order_id: if mode == SortMode::Natural {
            NATURAL_ORDER_ID
        } else {
            "peekaboo-sort-v1"
        },
        sort_fallback: fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmp(a: &str, b: &str) -> Ordering {
        natural_compare(a, b)
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
        v.sort_by(|a, b| natural_relative_compare(a, b));
        v
    }

    #[test]
    fn natural_order_puts_img2_before_img10_and_handles_leading_zeros() {
        assert_eq!(cmp("img2", "img10"), Ordering::Less);
        assert_eq!(cmp("img02", "img10"), Ordering::Less);
        assert_eq!(
            cmp("img2", "img02"),
            Ordering::Less,
            "shorter run wins equal value"
        );
        assert_eq!(cmp("img002", "img02"), Ordering::Greater);
        let names = sorted(&[
            "img10.png",
            "img2.png",
            "img1.png",
            "img02.png",
            "img20.png",
        ]);
        assert_eq!(
            names,
            vec![
                "img1.png",
                "img2.png",
                "img02.png",
                "img10.png",
                "img20.png"
            ]
        );
    }

    #[test]
    fn natural_order_handles_very_long_digit_runs_without_overflow() {
        let a = format!("a{}.png", "9".repeat(200));
        let b = format!("a1{}.png", "0".repeat(200));
        assert_eq!(cmp(&a, &b), Ordering::Less);
        assert_eq!(cmp(&b, &a), Ordering::Greater);
        let same_value = format!("a0{}.png", "7".repeat(100));
        let shorter = format!("a{}.png", "7".repeat(100));
        assert_eq!(cmp(&shorter, &same_value), Ordering::Less);
    }

    #[test]
    fn ascii_case_is_insensitive_with_code_point_tie_break_and_extension_last() {
        assert_eq!(
            cmp("Photo", "photo"),
            Ordering::Less,
            "'P' (80) < 'p' (112)"
        );
        assert_eq!(cmp("a.jpg", "A.png"), Ordering::Greater);
        assert_eq!(cmp("a.png", "a.jpg"), Ordering::Greater);
        assert_eq!(cmp("a.PNG", "a.png"), Ordering::Less);
        assert_eq!(cmp("a", "a.png"), Ordering::Less);
    }

    #[test]
    fn non_ascii_compares_by_code_point_without_locale() {
        assert_eq!(cmp("é", "z"), Ordering::Greater);
        assert_eq!(cmp("中", "文"), Ordering::Less);
        assert_eq!(cmp("Ä", "ä"), Ordering::Less);
    }

    #[test]
    fn relative_paths_sort_parent_then_filename() {
        let names = sorted(&[
            "b/img10.png",
            "a/img2.png",
            "a/img10.png",
            "a/img1.png",
            "b/img2.png",
        ]);
        assert_eq!(
            names,
            vec![
                "a/img1.png",
                "a/img2.png",
                "a/img10.png",
                "b/img2.png",
                "b/img10.png"
            ]
        );
    }

    #[test]
    fn sort_modes_parse_and_captured_marks_mtime_fallback() {
        for mode in [
            SortMode::Natural,
            SortMode::NameBytes,
            SortMode::Mtime,
            SortMode::Captured,
            SortMode::Size,
            SortMode::Pixels,
        ] {
            assert_eq!(SortMode::parse(mode.token()), Some(mode));
        }
        assert_eq!(SortMode::parse("bogus"), None);
        let mut entries = vec![
            SortEntry {
                path: "a.png".into(),
                size: 10,
                mtime_ns: 100,
                captured_ns: Some(50),
                width: 10,
                height: 10,
            },
            SortEntry {
                path: "b.png".into(),
                size: 20,
                mtime_ns: 200,
                captured_ns: None,
                width: 5,
                height: 5,
            },
            SortEntry {
                path: "c.png".into(),
                size: 5,
                mtime_ns: 300,
                captured_ns: Some(10),
                width: 100,
                height: 100,
            },
        ];
        let outcome = sort_entries(&mut entries, SortMode::Captured);
        assert_eq!(outcome.sort_fallback, Some("mtime"));
        assert_eq!(
            entries
                .iter()
                .map(|e| e.path.as_os_str().to_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["c.png", "a.png", "b.png"]
        );
        let outcome = sort_entries(&mut entries, SortMode::Size);
        assert_eq!(outcome.sort_fallback, None);
        assert_eq!(entries[0].path.as_os_str(), "c.png");
        let outcome = sort_entries(&mut entries, SortMode::Pixels);
        assert_eq!(outcome.sort_fallback, None);
        assert_eq!(entries[0].path.as_os_str(), "b.png");
        assert_eq!(entries[2].path.as_os_str(), "c.png");
        assert_eq!(
            sort_entries(&mut entries, SortMode::Natural).order_id,
            NATURAL_ORDER_ID
        );
    }
}
