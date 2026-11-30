//! Fuzzy matching, ported from fzy (<https://github.com/jhawthorn/fzy>, MIT).
//!
//! A query matches a candidate if all query characters appear in order
//! (case-insensitively). Among matches, fzy prefers:
//! - consecutive matched characters (`man` in `Manual`),
//! - word-boundary matches: after `/`, `-`, `_`, space, `.`, or a camelCase
//!   transition (`um` → **U**ser**M**anual),
//! - smaller gaps and matches nearer the start.
//!
//! Scoring uses a two-row dynamic program (O(M) memory); recovering matched
//! character positions for highlighting allocates the full N×M table and is
//! only called for rows actually visible on screen.

const GAP_LEADING: f64 = -0.005;
const GAP_TRAILING: f64 = -0.005;
const GAP_INNER: f64 = -0.01;
const MATCH_CONSECUTIVE: f64 = 1.0;
const MATCH_SLASH: f64 = 0.9;
const MATCH_WORD: f64 = 0.8;
const MATCH_CAPITAL: f64 = 0.7;
const MATCH_DOT: f64 = 0.6;
/// Candidates longer than this still match as subsequences, but are not scored (as in fzy).
const MAX_SCORED_LEN: usize = 1024;

pub const SCORE_MIN: f64 = f64::NEG_INFINITY;
pub const SCORE_MAX: f64 = f64::INFINITY;

/// A search query, lowercased once and reused across all candidates.
pub struct Query {
    chars_lower: Vec<char>,
}

impl Query {
    pub fn new(text: &str) -> Self {
        Self { chars_lower: text.trim().chars().flat_map(char::to_lowercase).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.chars_lower.is_empty()
    }

    /// Score `candidate`, or return `None` if it does not match. Higher is better.
    pub fn score(&self, candidate: &str) -> Option<f64> {
        let candidate_chars: Vec<char> = candidate.chars().collect();
        let candidate_lower = lowercase_1to1(&candidate_chars);
        if !self.is_subsequence(&candidate_lower) {
            return None;
        }
        let (query_len, candidate_len) = (self.chars_lower.len(), candidate_chars.len());
        if query_len == 0 || candidate_len > MAX_SCORED_LEN {
            return Some(SCORE_MIN);
        }
        if query_len == candidate_len {
            return Some(SCORE_MAX); // matched every character, so strings are equal
        }

        let bonuses = position_bonuses(&candidate_chars);
        let mut match_scores = vec![SCORE_MIN; candidate_len];
        let mut best_scores = vec![SCORE_MIN; candidate_len];
        let mut prev_match_scores = vec![SCORE_MIN; candidate_len];
        let mut prev_best_scores = vec![SCORE_MIN; candidate_len];

        for row in 0..query_len {
            self.compute_row(
                row,
                &candidate_lower,
                &bonuses,
                &mut match_scores,
                &mut best_scores,
                &prev_match_scores,
                &prev_best_scores,
            );
            std::mem::swap(&mut match_scores, &mut prev_match_scores);
            std::mem::swap(&mut best_scores, &mut prev_best_scores);
        }
        Some(prev_best_scores[candidate_len - 1])
    }

    /// Character indices in `candidate` of the highest-scoring match, for highlighting.
    pub fn positions(&self, candidate: &str) -> Vec<usize> {
        let candidate_chars: Vec<char> = candidate.chars().collect();
        let candidate_lower = lowercase_1to1(&candidate_chars);
        let (query_len, candidate_len) = (self.chars_lower.len(), candidate_chars.len());
        if query_len == 0 || candidate_len > MAX_SCORED_LEN || !self.is_subsequence(&candidate_lower) {
            return Vec::new();
        }
        if query_len == candidate_len {
            return (0..query_len).collect();
        }

        let bonuses = position_bonuses(&candidate_chars);
        // `match_table[i][j]`: best score matching query[0..=i] ending with a match at candidate[j].
        // `best_table[i][j]`:  best score matching query[0..=i] anywhere within candidate[0..=j].
        let mut match_table = vec![vec![SCORE_MIN; candidate_len]; query_len];
        let mut best_table = vec![vec![SCORE_MIN; candidate_len]; query_len];

        for row in 0..query_len {
            let (prev_match_rows, cur_match_rows) = match_table.split_at_mut(row);
            let (prev_best_rows, cur_best_rows) = best_table.split_at_mut(row);
            let prev_match = prev_match_rows.last().map(Vec::as_slice).unwrap_or(&[]);
            let prev_best = prev_best_rows.last().map(Vec::as_slice).unwrap_or(&[]);
            self.compute_row(
                row,
                &candidate_lower,
                &bonuses,
                &mut cur_match_rows[0],
                &mut cur_best_rows[0],
                prev_match,
                prev_best,
            );
        }

        // Backtrack from the last query character to reconstruct the optimal match indices.
        let mut positions = vec![0; query_len];
        let mut require_consecutive = false;
        let mut col = candidate_len as isize - 1;
        for row in (0..query_len).rev() {
            while col >= 0 {
                let c = col as usize;
                let matched_here = match_table[row][c] != SCORE_MIN
                    && (require_consecutive || match_table[row][c] == best_table[row][c]);
                if matched_here {
                    // If this cell came from a consecutive match bonus, the previous query
                    // character must also be matched directly at `c - 1`.
                    require_consecutive = row > 0
                        && c > 0
                        && best_table[row][c] == match_table[row - 1][c - 1] + MATCH_CONSECUTIVE;
                    positions[row] = c;
                    col -= 1;
                    break;
                }
                col -= 1;
            }
        }
        positions
    }

    fn is_subsequence(&self, candidate_lower: &[char]) -> bool {
        let mut iter = candidate_lower.iter();
        self.chars_lower.iter().all(|qc| iter.any(|cc| cc == qc))
    }

    /// Fill one row of fzy's dynamic program:
    /// - `match_row[col]`: best score ending with `query[row]` matched at `candidate[col]`.
    /// - `best_row[col]`:  best score for `query[0..=row]` within `candidate[0..=col]`.
    ///
    /// `prev_*` hold the previous row (unused when `row == 0`).
    #[allow(clippy::too_many_arguments)]
    fn compute_row(
        &self,
        row: usize,
        candidate_lower: &[char],
        bonuses: &[f64],
        match_row: &mut [f64],
        best_row: &mut [f64],
        prev_match_row: &[f64],
        prev_best_row: &[f64],
    ) {
        let gap_penalty = if row == self.chars_lower.len() - 1 { GAP_TRAILING } else { GAP_INNER };
        let mut running_best = SCORE_MIN;

        for col in 0..candidate_lower.len() {
            if self.chars_lower[row] == candidate_lower[col] {
                let match_score = if row == 0 {
                    col as f64 * GAP_LEADING + bonuses[col]
                } else if col > 0 {
                    // Either start a new word/gap match or extend a consecutive run.
                    (prev_best_row[col - 1] + bonuses[col]).max(prev_match_row[col - 1] + MATCH_CONSECUTIVE)
                } else {
                    SCORE_MIN
                };
                match_row[col] = match_score;
                running_best = match_score.max(running_best + gap_penalty);
            } else {
                match_row[col] = SCORE_MIN;
                running_best += gap_penalty;
            }
            best_row[col] = running_best;
        }
    }
}

/// Lowercase each character 1-to-1 so character indices stay aligned with the original string.
fn lowercase_1to1(chars: &[char]) -> Vec<char> {
    chars.iter().map(|ch| ch.to_lowercase().next().unwrap_or(*ch)).collect()
}

/// Compute fzy's word-boundary bonus at each character position based on the preceding char.
fn position_bonuses(chars: &[char]) -> Vec<f64> {
    let mut prev = '/';
    chars
        .iter()
        .map(|&ch| {
            let bonus = if ch.is_lowercase() || ch.is_ascii_digit() {
                separator_bonus(prev)
            } else if ch.is_uppercase() {
                if prev.is_lowercase() { MATCH_CAPITAL } else { separator_bonus(prev) }
            } else {
                0.0
            };
            prev = ch;
            bonus
        })
        .collect()
}

fn separator_bonus(prev: char) -> f64 {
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
