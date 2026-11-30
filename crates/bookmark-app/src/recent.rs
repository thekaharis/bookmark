//! Recently opened files: reading position and markers, persisted per file.
//! (The quick-open dialog that lists them lives in `finder`.)
//!
//! Stored as a plain tab-separated text file in the platform's app-data folder
//! (`~/Library/Application Support/Bookmark/recent.tsv` on macOS):
//!
//! ```text
//! path <TAB> opened (unix secs) <TAB> page <TAB> page count <TAB> markers ("0:12:40.5,3:80:0")
//! ```
//!
//! No serialization crate is needed, and the file remains human-readable.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A reading position in a document: `(page_index, offset_from_page_top_pt)`.
pub type Pos = (usize, f32);
/// Up to 10 WordStar-style place markers (`^K 0–9` sets, `^Q 0–9` jumps).
pub type Markers = [Option<Pos>; 10];

#[derive(Clone, Debug)]
pub struct Recent {
    pub path: PathBuf,
    pub opened: u64,
    pub page: usize,
    pub pages: usize,
    pub markers: Markers,
}

pub struct RecentStore {
    pub entries: Vec<Recent>,
    file: Option<PathBuf>,
    dirty: bool,
    /// Maximum number of recent entries to retain (user setting).
    pub limit: usize,
}

impl Default for RecentStore {
    fn default() -> Self {
        Self { entries: Vec::new(), file: None, dirty: false, limit: 60 }
    }
}

/// Platform-specific app-data directory (`BOOKMARK_DATA_DIR` overrides).
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BOOKMARK_DATA_DIR") {
        return Some(dir.into());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        home.map(|h| h.join("Library/Application Support/Bookmark"))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Bookmark"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".local/share")))
            .map(|d| d.join("bookmark"))
    }
}

/// Current Unix timestamp in seconds.
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl RecentStore {
    pub fn load() -> Self {
        let file = data_dir().map(|dir| dir.join("recent.tsv"));
        let entries = file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| text.lines().filter_map(parse_entry).collect())
            .unwrap_or_default();
        Self { entries, file, dirty: false, limit: 60 }
    }

    pub fn get(&self, path: &Path) -> Option<&Recent> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    /// Record that `path` was just opened, moving it to the top of the list.
    pub fn touch(&mut self, path: &Path, page_count: usize) {
        let mut entry = match self.entries.iter().position(|e| e.path == path) {
            Some(idx) => self.entries.remove(idx),
            None => Recent { path: path.to_owned(), opened: 0, page: 0, pages: page_count, markers: [None; 10] },
        };
        entry.opened = unix_now();
        entry.pages = page_count;
        self.entries.insert(0, entry);
        self.entries.truncate(self.limit);
        self.dirty = true;
    }

    /// Forget every recent file.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.dirty = true;
    }

    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        if self.entries.len() > self.limit {
            self.entries.truncate(self.limit);
            self.dirty = true;
        }
    }

    /// Update the saved reading page and markers for an open document.
    pub fn update(&mut self, path: &Path, page: usize, markers: &Markers) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.path == path)
            && (entry.page != page || entry.markers != *markers)
        {
            entry.page = page;
            entry.markers = *markers;
            self.dirty = true;
        }
    }

    pub fn remove(&mut self, path: &Path) {
        self.entries.retain(|entry| entry.path != path);
        self.dirty = true;
    }

    /// Atomically persist to disk if anything changed since the last save.
    pub fn save(&mut self) {
        let Some(file) = &self.file else { return };
        if !self.dirty {
            return;
        }
        let mut serialized = String::new();
        for entry in &self.entries {
            let path_str = entry.path.to_string_lossy();
            if path_str.contains(['\t', '\n']) {
                continue;
            }
            let markers: Vec<String> = entry
                .markers
                .iter()
                .enumerate()
                .filter_map(|(slot, pos)| pos.map(|(page, offset)| format!("{slot}:{page}:{offset:.1}")))
                .collect();
            serialized.push_str(&format!(
                "{path_str}\t{}\t{}\t{}\t{}\n",
                entry.opened,
                entry.page,
                entry.pages,
                markers.join(",")
            ));
        }

        let wrote_ok = file.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && {
            let temp_path = file.with_extension("tmp");
            std::fs::write(&temp_path, serialized).is_ok() && std::fs::rename(&temp_path, file).is_ok()
        };
        if wrote_ok {
            self.dirty = false;
        }
    }
}

fn parse_entry(line: &str) -> Option<Recent> {
    let mut fields = line.split('\t');
    let path = PathBuf::from(fields.next()?);
    let opened = fields.next()?.parse().ok()?;
    let page = fields.next()?.parse().ok()?;
    let pages = fields.next()?.parse().ok()?;
    let mut markers = [None; 10];
    for token in fields.next().unwrap_or("").split(',').filter(|m| !m.is_empty()) {
        let mut parts = token.split(':');
        let (Some(slot), Some(page_str), Some(offset_str)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(slot), Ok(pg), Ok(offset)) = (slot.parse::<usize>(), page_str.parse(), offset_str.parse())
            && slot < 10
        {
            markers[slot] = Some((pg, offset));
        }
    }
    Some(Recent { path, opened, page, pages, markers })
}

/// Persist the documents open at quit time in tab order (`session.txt` in the
/// app-data folder, one path per line, with `*` marking the active tab).
pub fn save_session(paths: &[&Path], active: Option<usize>) {
    let Some(dir) = data_dir() else { return };
    let text: String = paths
        .iter()
        .enumerate()
        .map(|(idx, path)| format!("{}{}\n", if Some(idx) == active { "*" } else { "" }, path.display()))
        .collect();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("session.txt"), text);
}

/// Load the last session's documents (filtering out deleted files) and the active tab index.
pub fn load_session() -> (Vec<PathBuf>, Option<usize>) {
    let text = data_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join("session.txt")).ok())
        .unwrap_or_default();
    let mut paths = Vec::new();
    let mut active = None;
    for line in text.lines().filter(|l| !l.is_empty()) {
        let (is_active, raw_path) = match line.strip_prefix('*') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let path = PathBuf::from(raw_path);
        if path.exists() {
            if is_active {
                active = Some(paths.len());
            }
            paths.push(path);
        }
    }
    (paths, active)
}

/// Format a past Unix timestamp as a human-friendly relative label
/// (`"just now"`, `"12 min ago"`, `"yesterday"`, or `"2026-03-14"`).
pub fn relative_time(then: u64, now: u64) -> String {
    let elapsed_secs = now.saturating_sub(then);
    match elapsed_secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", elapsed_secs / 60),
        3600..86_400 => format!("{} h ago", elapsed_secs / 3600),
        86_400..172_800 => "yesterday".into(),
        172_800..604_800 => format!("{} days ago", elapsed_secs / 86_400),
        _ => {
            let (year, month, day) = civil_from_days((then / 86_400) as i64);
            format!("{year}-{month:02}-{day:02}")
        }
    }
}

/// Convert days since 1970-01-01 to `(year, month, day)` using Howard Hinnant's algorithm.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let shifted = days_since_epoch + 719_468; // shift epoch from 1970-01-01 to 0000-03-01
    let era = shifted.div_euclid(146_097); // 400-year Gregorian cycle
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * march_month + 2) / 5 + 1) as u32;
    let month = if march_month < 10 { march_month + 3 } else { march_month - 9 } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Replace a leading `$HOME` prefix with `~` (e.g. `/Users/me/Documents` → `~/Documents`).
pub fn shorten_home(path: &Path) -> String {
    let display = path.display().to_string();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && display.starts_with(&home) => format!("~{}", &display[home.len()..]),
        _ => display,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_line() {
        let mut markers = [None; 10];
        markers[0] = Some((12, 40.5));
        markers[3] = Some((80, 0.0));
        let entry = Recent { path: "/a/b.pdf".into(), opened: 1_700_000_000, page: 7, pages: 99, markers };
        let line = format!("/a/b.pdf\t{}\t7\t99\t0:12:40.5,3:80:0.0", entry.opened);
        let parsed = parse_entry(&line).unwrap();
        assert_eq!(parsed.page, 7);
        assert_eq!(parsed.pages, 99);
        assert_eq!(parsed.markers, markers);
    }

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
        assert_eq!(relative_time(100, 130), "just now");
        assert_eq!(relative_time(0, 3 * 3600), "3 h ago");
    }
}
