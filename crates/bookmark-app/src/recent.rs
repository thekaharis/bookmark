//! Recently opened files: where you were, and your markers, per file.
//! (The dialog that lists them lives in `finder.rs`.)
//!
//! Stored as one small tab-separated text file in the platform's app-data
//! folder (`~/Library/Application Support/Bookmark/recent.tsv` on macOS):
//!
//! ```text
//! path <TAB> opened (unix secs) <TAB> page <TAB> page count <TAB> markers ("0:12:40.5,3:80:0")
//! ```
//! No serialization crates needed, and it stays readable by hand.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};


/// A position in a document: page index and offset from the page top, in points.
pub type Pos = (usize, f32);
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
    /// How many entries to keep (a setting).
    pub limit: usize,
}

impl Default for RecentStore {
    fn default() -> Self {
        Self { entries: Vec::new(), file: None, dirty: false, limit: 60 }
    }
}

pub fn data_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("BOOKMARK_DATA_DIR") {
        return Some(d.into());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        home.map(|h| h.join("Library/Application Support/Bookmark"))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Bookmark"))
    } else {
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or(home.map(|h| h.join(".local/share"))).map(|d| d.join("bookmark"))
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl RecentStore {
    pub fn load() -> Self {
        let file = data_dir().map(|d| d.join("recent.tsv"));
        let entries = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).map(|s| s.lines().filter_map(parse).collect()).unwrap_or_default();
        Self { entries, file, dirty: false, limit: 60 }
    }

    pub fn get(&self, path: &Path) -> Option<&Recent> {
        self.entries.iter().find(|e| e.path == path)
    }

    /// Record that `path` was just opened, moving it to the top.
    pub fn touch(&mut self, path: &Path, pages: usize) {
        let mut entry = match self.entries.iter().position(|e| e.path == path) {
            Some(i) => self.entries.remove(i),
            None => Recent { path: path.to_owned(), opened: 0, page: 0, pages, markers: [None; 10] },
        };
        entry.opened = now();
        entry.pages = pages;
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

    /// Remember the reading position and markers of an open document.
    pub fn update(&mut self, path: &Path, page: usize, markers: &Markers) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.path == path)
            && (e.page != page || e.markers != *markers)
        {
            e.page = page;
            e.markers = *markers;
            self.dirty = true;
        }
    }

    pub fn remove(&mut self, path: &Path) {
        self.entries.retain(|e| e.path != path);
        self.dirty = true;
    }

    /// Write to disk if anything changed (atomic: temp file + rename).
    pub fn save(&mut self) {
        let Some(file) = &self.file else { return };
        if !self.dirty {
            return;
        }
        let mut out = String::new();
        for e in &self.entries {
            let p = e.path.to_string_lossy();
            if p.contains(['\t', '\n']) {
                continue;
            }
            let markers: Vec<String> =
                e.markers.iter().enumerate().filter_map(|(i, m)| m.map(|(pg, off)| format!("{i}:{pg}:{off:.1}"))).collect();
            out.push_str(&format!("{p}\t{}\t{}\t{}\t{}\n", e.opened, e.page, e.pages, markers.join(",")));
        }
        let ok = file.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && {
            let tmp = file.with_extension("tmp");
            std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, file).is_ok()
        };
        if ok {
            self.dirty = false;
        }
    }
}

fn parse(line: &str) -> Option<Recent> {
    let mut f = line.split('\t');
    let path = PathBuf::from(f.next()?);
    let opened = f.next()?.parse().ok()?;
    let page = f.next()?.parse().ok()?;
    let pages = f.next()?.parse().ok()?;
    let mut markers = [None; 10];
    for m in f.next().unwrap_or("").split(',').filter(|m| !m.is_empty()) {
        let mut parts = m.split(':');
        let (Some(i), Some(pg), Some(off)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if let (Ok(i), Ok(pg), Ok(off)) = (i.parse::<usize>(), pg.parse(), off.parse()) && i < 10 {
            markers[i] = Some((pg, off));
        }
    }
    Some(Recent { path, opened, page, pages, markers })
}

/// The documents open when Bookmark quit, in tab order, and which one was
/// active: `session.txt` in the data folder, one path per line, the active
/// one marked with a leading `*`.
pub fn save_session(paths: &[&Path], active: Option<usize>) {
    let Some(dir) = data_dir() else { return };
    let text: String = paths.iter().enumerate().map(|(i, p)| format!("{}{}\n", if Some(i) == active { "*" } else { "" }, p.display())).collect();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("session.txt"), text);
}

/// The last session's documents (those that still exist), and the active one's index.
pub fn load_session() -> (Vec<PathBuf>, Option<usize>) {
    let text = data_dir().and_then(|d| std::fs::read_to_string(d.join("session.txt")).ok()).unwrap_or_default();
    let mut paths = Vec::new();
    let mut active = None;
    for line in text.lines().filter(|l| !l.is_empty()) {
        let (star, p) = match line.strip_prefix('*') {
            Some(p) => (true, p),
            None => (false, line),
        };
        let p = PathBuf::from(p);
        if p.exists() {
            if star {
                active = Some(paths.len());
            }
            paths.push(p);
        }
    }
    (paths, active)
}

/// "just now", "12 min ago", "yesterday", "2026-03-14".
pub fn ago(then: u64, now: u64) -> String {
    let s = now.saturating_sub(then);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        172_800..604_800 => format!("{} days ago", s / 86_400),
        _ => {
            let (y, m, d) = civil_from_days((then / 86_400) as i64);
            format!("{y}-{m:02}-{d:02}")
        }
    }
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `/Users/me/Documents` → `~/Documents`.
pub fn tilde(p: &Path) -> String {
    let s = p.display().to_string();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_line() {
        let mut m = [None; 10];
        m[0] = Some((12, 40.5));
        m[3] = Some((80, 0.0));
        let e = Recent { path: "/a/b.pdf".into(), opened: 1_700_000_000, page: 7, pages: 99, markers: m };
        let line = format!("/a/b.pdf\t{}\t7\t99\t0:12:40.5,3:80:0.0", e.opened);
        let back = parse(&line).unwrap();
        assert_eq!(back.page, 7);
        assert_eq!(back.pages, 99);
        assert_eq!(back.markers, m);
    }

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
        assert_eq!(ago(100, 130), "just now");
        assert_eq!(ago(0, 3 * 3600), "3 h ago");
    }
}
