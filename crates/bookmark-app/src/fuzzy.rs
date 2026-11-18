//! Fuzzy matching, ported from fzy (https://github.com/jhawthorn/fzy, MIT).
//!
//! A query matches a candidate if its characters appear in order (case
//! insensitive). Among matches, fzy prefers:
//! - consecutive characters (`man` in `Manual`),
//! - characters at the start of a word: after `/`, `-`, `_`, space, `.`,
//!   or a lowercase→uppercase change (`um` → **U**ser**M**anual),
//! - small gaps, and matches near the start.
//!
//! The score is computed with fzy's two-row dynamic programme; positions
//! (for highlighting) need the full matrix and are only computed for rows
//! that are actually drawn.

const GAP_LEADING: f64 = -0.005;
const GAP_TRAILING: f64 = -0.005;
const GAP_INNER: f64 = -0.01;
const MATCH_CONSECUTIVE: f64 = 1.0;
const MATCH_SLASH: f64 = 0.9;
const MATCH_WORD: f64 = 0.8;
const MATCH_CAPITAL: f64 = 0.7;
const MATCH_DOT: f64 = 0.6;
/// Longer candidates still match, but aren't scored (as in fzy).
const MAX_LEN: usize = 1024;

pub const SCORE_MIN: f64 = f64::NEG_INFINITY;
pub const SCORE_MAX: f64 = f64::INFINITY;

/// A query, lowercased once for all candidates.
pub struct Query {
    lower: Vec<char>,
}

impl Query {
    pub fn new(text: &str) -> Self {
        Self { lower: text.trim().chars().flat_map(char::to_lowercase).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.lower.is_empty()
    }

    /// Score `candidate`, or `None` if it doesn't match. Higher is better.
    pub fn score(&self, candidate: &str) -> Option<f64> {
        let hay: Vec<char> = candidate.chars().collect();
        let lower = lowercase(&hay);
        if !self.has_match(&lower) {
            return None;
        }
        let (n, m) = (self.lower.len(), hay.len());
        if n == 0 || m > MAX_LEN {
            return Some(SCORE_MIN);
        }
        if n == m {
            return Some(SCORE_MAX); // it matched, so it's the same string
        }
        let bonus = bonuses(&hay);
        let (mut d, mut mm) = (vec![SCORE_MIN; m], vec![SCORE_MIN; m]);
        let (mut last_d, mut last_m) = (vec![SCORE_MIN; m], vec![SCORE_MIN; m]);
        for i in 0..n {
            self.row(i, &lower, &bonus, &mut d, &mut mm, &last_d, &last_m);
            std::mem::swap(&mut d, &mut last_d);
            std::mem::swap(&mut mm, &mut last_m);
        }
        Some(last_m[m - 1])
    }

    /// Indices (in chars) of the candidate characters that matched, for highlighting.
    pub fn positions(&self, candidate: &str) -> Vec<usize> {
        let hay: Vec<char> = candidate.chars().collect();
        let lower = lowercase(&hay);
        let (n, m) = (self.lower.len(), hay.len());
        if n == 0 || m > MAX_LEN || !self.has_match(&lower) {
            return Vec::new();
        }
        if n == m {
            return (0..n).collect();
        }
        let bonus = bonuses(&hay);
        let mut d = vec![vec![SCORE_MIN; m]; n];
        let mut mm = vec![vec![SCORE_MIN; m]; n];
        for i in 0..n {
            let (prev_d, prev_m) = if i > 0 { (d[i - 1].clone(), mm[i - 1].clone()) } else { (vec![], vec![]) };
            let (row_d, row_m) = (&mut d[i], &mut mm[i]);
            self.row(i, &lower, &bonus, row_d, row_m, &prev_d, &prev_m);
        }

        // Walk back from the end, preferring the best-scoring path.
        let mut pos = vec![0; n];
        let mut match_required = false;
        let mut j = m as isize - 1;
        for i in (0..n).rev() {
            while j >= 0 {
                let ju = j as usize;
                if d[i][ju] != SCORE_MIN && (match_required || d[i][ju] == mm[i][ju]) {
                    match_required = i > 0 && ju > 0 && mm[i][ju] == d[i - 1][ju - 1] + MATCH_CONSECUTIVE;
                    pos[i] = ju;
                    j -= 1;
                    break;
                }
                j -= 1;
            }
        }
        pos
    }

    fn has_match(&self, lower_hay: &[char]) -> bool {
        let mut hay = lower_hay.iter();
        self.lower.iter().all(|c| hay.any(|h| h == c))
    }

    /// One row of fzy's DP. `d`: best score ending with a match at j;
    /// `m`: best score up to j. `last_*` is the previous row (unused for row 0).
    #[allow(clippy::too_many_arguments)]
    fn row(&self, i: usize, lower: &[char], bonus: &[f64], d: &mut [f64], m: &mut [f64], last_d: &[f64], last_m: &[f64]) {
        let n = self.lower.len();
        let gap = if i == n - 1 { GAP_TRAILING } else { GAP_INNER };
        let mut prev = SCORE_MIN;
        for j in 0..lower.len() {
            if self.lower[i] == lower[j] {
                let score = if i == 0 {
                    j as f64 * GAP_LEADING + bonus[j]
                } else if j > 0 {
                    (last_m[j - 1] + bonus[j]).max(last_d[j - 1] + MATCH_CONSECUTIVE)
                } else {
                    SCORE_MIN
                };
                d[j] = score;
                prev = score.max(prev + gap);
            } else {
                d[j] = SCORE_MIN;
                prev += gap;
            }
            m[j] = prev;
        }
    }
}

fn lowercase(chars: &[char]) -> Vec<char> {
    // One char each (lowercasing can expand a few letters; keep indices aligned).
    chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect()
}

/// Bonus for a match at each position, from the character before it.
fn bonuses(hay: &[char]) -> Vec<f64> {
    let mut last = '/';
    hay.iter()
        .map(|&c| {
            let b = if c.is_lowercase() || c.is_ascii_digit() {
                word_bonus(last)
            } else if c.is_uppercase() {
                if last.is_lowercase() { MATCH_CAPITAL } else { word_bonus(last) }
            } else {
                0.0
            };
            last = c;
            b
        })
        .collect()
}

fn word_bonus(prev: char) -> f64 {
    match prev {
        '/' => MATCH_SLASH,
        '-' | '_' | ' ' => MATCH_WORD,
        '.' => MATCH_DOT,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(q: &str, c: &str) -> f64 {
        Query::new(q).score(c).unwrap()
    }

    #[test]
    fn matches_in_order_case_insensitive() {
        assert!(Query::new("vbm").score("VirtualBox/UserManual.pdf").is_some());
        assert!(Query::new("mbv").score("VirtualBox/UserManual.pdf").is_none());
        assert!(Query::new("").score("anything").is_some());
    }

    #[test]
    fn prefers_what_fzy_prefers() {
        // consecutive beats scattered
        assert!(score("man", "manual.pdf") > score("man", "m_a_n.pdf"));
        // word starts beat mid-word
        assert!(score("um", "UserManual.pdf") > score("um", "drumroll.pdf"));
        // a match right after a slash beats one buried in a name
        assert!(score("doc", "/home/docs/a.pdf") > score("doc", "/home/paradoc/a.pdf"));
        // shorter gaps win
        assert!(score("ab", "a_b") > score("ab", "a____b"));
        // exact match is the best possible
        assert_eq!(score("abc", "ABC"), SCORE_MAX);
    }

    #[test]
    fn positions_follow_the_best_match() {
        assert_eq!(Query::new("um").positions("UserManual"), vec![0, 4]);
        // Cases from fzy's own test suite.
        assert_eq!(Query::new("amo").positions("app/models/foo"), vec![0, 4, 5]);
        assert_eq!(Query::new("amor").positions("app/models/order"), vec![0, 4, 11, 12]);
        assert_eq!(Query::new("man").positions("Documents/manual.pdf"), vec![10, 11, 12]);
    }

    #[test]
    fn fast_enough_for_big_libraries() {
        let paths: Vec<String> =
            (0..20_000).map(|i| format!("~/Documents/Projects/project-{i}/reports/Quarterly Report {i}.pdf")).collect();
        let q = Query::new("qrep");
        let t = std::time::Instant::now();
        let hits = paths.iter().filter_map(|p| q.score(p)).count();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        assert_eq!(hits, 20_000);
        // Generous bound for debug builds; release is ~10× faster.
        assert!(ms < 250.0, "scoring 20k paths took {ms:.1} ms");
    }
}
