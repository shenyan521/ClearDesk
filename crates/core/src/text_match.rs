//! Literal and pinyin matching for clipboard history, Peek and Dock.
use pinyin::ToPinyinMulti;

pub struct QueryMatcher {
    terms: Vec<ParsedTerm>,
}

struct ParsedTerm {
    lower: String,
    ascii_lower: bool,
    pinyin_term: Option<String>,
}

impl QueryMatcher {
    pub(crate) fn new(query: &str) -> Self {
        let terms = query
            .split_whitespace()
            .map(|term| {
                let lower = term.to_lowercase();
                let ascii_lower = lower.is_ascii();
                // Only pure ASCII alphanumeric terms (e.g. "wx", "huiyi", "wx2026") fall back to
                // pinyin/initials matching; punctuation like "%", "_", "\" stays strictly literal.
                let pinyin_term = (!lower.is_empty()
                    && lower.bytes().all(|b| b.is_ascii_alphanumeric()))
                .then(|| lower.clone());
                ParsedTerm {
                    lower,
                    ascii_lower,
                    pinyin_term,
                }
            })
            .collect();
        Self { terms }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Rank a matched filename stem just as a literal name: exact, prefix, infix.
    pub(crate) fn phonetic_rank(&self, stem: &str) -> u8 {
        let [term] = self.terms.as_slice() else {
            return 2;
        };
        let Some(term) = term.pinyin_term.as_deref() else {
            return 2;
        };
        let parts = segments(stem);
        let abbreviated = initials(&parts, 0, term);
        if (abbreviated && parts.len() == term.len()) || spells(&parts, 0, term, true) {
            0
        } else if abbreviated || spells(&parts, 0, term, false) {
            1
        } else {
            2
        }
    }

    fn matches(&self, text: &str) -> bool {
        if self.terms.is_empty() {
            return true;
        }
        let mut lower_buf = String::new();
        self.matches_with_scratch(text, &mut lower_buf)
    }

    pub(crate) fn matches_with_scratch(&self, text: &str, lower_buf: &mut String) -> bool {
        if self.terms.is_empty() {
            return true;
        }
        let mut lower_ready = false;
        let mut pinyin: Option<Vec<Segment>> = None;
        for term in &self.terms {
            let literal_hit = if term.ascii_lower {
                contains_ascii_icase(text.as_bytes(), term.lower.as_bytes())
            } else {
                if !lower_ready {
                    lower_buf.clear();
                    for ch in text.chars() {
                        if ch.is_ascii() {
                            lower_buf.push(ch.to_ascii_lowercase());
                        } else {
                            for lc in ch.to_lowercase() {
                                lower_buf.push(lc);
                            }
                        }
                    }
                    lower_ready = true;
                }
                lower_buf.contains(term.lower.as_str())
            };
            if literal_hit {
                continue;
            }
            let Some(pt) = term.pinyin_term.as_deref() else {
                return false;
            };
            let segments = pinyin.get_or_insert_with(|| segments(text));
            if !(0..segments.len())
                .any(|i| spells(segments, i, pt, false) || initials(segments, i, pt))
            {
                return false;
            }
        }
        true
    }
}

#[inline]
fn contains_ascii_icase(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if n > haystack.len() {
        return false;
    }
    let first = needle_lower[0];
    let last_start = haystack.len() - n;
    let mut i = 0;
    while i <= last_start {
        if haystack[i].to_ascii_lowercase() == first {
            let mut matched = true;
            for j in 1..n {
                if haystack[i + j].to_ascii_lowercase() != needle_lower[j] {
                    matched = false;
                    break;
                }
            }
            if matched {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Search in a local list: every whitespace-separated term must appear in `text`, literally
/// (case-insensitive, punctuation kept) or in the pinyin / initials of its first characters,
/// ("wx" and "weixin" find 微信).
pub fn matches_terms(text: &str, query: &str) -> bool {
    QueryMatcher::new(query).matches(text)
}
/// One searchable unit at the start of a text: every reading of a Han character, or a run of
/// letters and digits.
enum Segment {
    Han(Vec<&'static str>),
    Word(String),
}
/// Readings are kept per character without expanding combinations for every row.
fn segments(text: &str) -> Vec<Segment> {
    let mut out: Vec<Segment> = vec![];
    let mut in_word = false;
    for c in text.chars().take(64) {
        if let Some(readings) = c.to_pinyin_multi() {
            out.push(Segment::Han(
                readings.into_iter().map(|p| p.plain()).collect(),
            ));
            in_word = false;
        } else if c.is_alphanumeric() {
            match out.last_mut() {
                Some(Segment::Word(w)) if in_word => w.extend(c.to_lowercase()),
                _ => out.push(Segment::Word(c.to_lowercase().collect())),
            }
            in_word = true;
        } else {
            in_word = false;
        }
    }
    out
}
/// Does `term` spell out the readings from segment `i` on? It may end inside a reading.
fn spells(s: &[Segment], i: usize, term: &str, exact: bool) -> bool {
    let Some(seg) = s.get(i) else {
        return false;
    };
    let try_reading = |r: &str| {
        if r.starts_with(term) {
            !exact || (r == term && i + 1 == s.len())
        } else {
            term.strip_prefix(r)
                .is_some_and(|rest| spells(s, i + 1, rest, exact))
        }
    };
    match seg {
        Segment::Han(readings) => readings.iter().any(|r| try_reading(r)),
        Segment::Word(w) => try_reading(w),
    }
}
/// Initials ("yh" for 银行, "wx" for 微信 or "Windows Xbox") from segment `i` on.
fn initials(s: &[Segment], i: usize, term: &str) -> bool {
    term.chars().enumerate().all(|(n, c)| match s.get(i + n) {
        Some(Segment::Han(readings)) => readings.iter().any(|r| r.starts_with(c)),
        Some(Segment::Word(w)) => w.starts_with(c),
        None => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_matcher_reuses_scratch_and_matches_ascii_cjk_and_pinyin() {
        let mut scratch = String::new();
        let m = QueryMatcher::new("WX 2026");
        assert!(!m.is_empty());
        assert!(m.matches_with_scratch("微信群会议纪要 2026", &mut scratch));
        assert!(!m.matches_with_scratch("微信群会议纪要 2025", &mut scratch));

        let ascii = QueryMatcher::new("HTTP_200 ok");
        assert!(ascii.matches_with_scratch("Response http_200 OK!", &mut scratch));
        assert!(!ascii.matches_with_scratch("Response http_404 OK!", &mut scratch));

        let cjk = QueryMatcher::new("报价 50%_");
        assert!(cjk.matches_with_scratch("订单报价单 50%_discount", &mut scratch));
        assert!(!cjk.matches_with_scratch("订单报价单 50Xdiscount", &mut scratch));

        assert!(QueryMatcher::new("   ").is_empty());
        assert!(QueryMatcher::new("   ").matches("anything"));
    }
}
