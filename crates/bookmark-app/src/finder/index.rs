//! Background PDF library discovery: Spotlight (`mdfind`) on macOS and
//! depth-limited folder traversal on other platforms.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use eframe::egui;

#[derive(Default, PartialEq)]
pub(super) enum IndexState {
    #[default]
    Idle,
    Searching,
    Failed(String),
}

/// What a library scan found, plus protected folders macOS kept out of reach.
pub(super) struct FoundPdfs {
    pub(super) paths: Vec<PathBuf>,
    pub(super) denied: Vec<String>,
}

/// Every PDF under the home folder, refreshed on a background thread each time
/// "All PDFs" is opened. The previous results stay usable while refreshing.
#[derive(Default)]
pub(super) struct PdfIndex {
    pub(super) paths: Vec<PathBuf>,
    /// Protected folders macOS refused access to (see [`request_macos_folder_access`]).
    pub(super) denied: Vec<String>,
    pub(super) state: IndexState,
    rx: Option<Receiver<Result<FoundPdfs, String>>>,
}

impl PdfIndex {
    pub(super) fn refresh(&mut self, ctx: &egui::Context) {
        if self.rx.is_some() {
            return; // scan already running
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(find_pdfs());
            ctx.request_repaint();
        });
        self.rx = Some(rx);
        self.state = IndexState::Searching;
    }

    /// Pick up a finished scan. Returns `true` if the path list changed.
    pub(super) fn poll(&mut self) -> bool {
        let Some(result) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return false;
        };
        self.rx = None;
        match result {
            Ok(found) => {
                self.state = IndexState::Idle;
                self.denied = found.denied;
                let changed = found.paths != self.paths;
                self.paths = found.paths;
                changed
            }
            Err(err) => {
                self.state = IndexState::Failed(err);
                false
            }
        }
    }
}

/// Find PDFs: Spotlight on macOS (fast, pre-indexed), or walk standard document
/// folders elsewhere. `BOOKMARK_SEARCH_DIR` overrides the search root (always walks).
pub(super) fn find_pdfs() -> Result<FoundPdfs, String> {
    if let Some(dir) = std::env::var_os("BOOKMARK_SEARCH_DIR") {
        return Ok(FoundPdfs { paths: walk_pdfs(&[PathBuf::from(dir)]), denied: Vec::new() });
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("no home folder")?;
    if !cfg!(target_os = "macos") {
        let roots = ["Documents", "Downloads", "Desktop"].map(|d| home.join(d));
        return Ok(FoundPdfs { paths: walk_pdfs(&roots), denied: Vec::new() });
    }

    let denied = request_macos_folder_access(&home);
    let output = std::process::Command::new("mdfind")
        .arg("-onlyin")
        .arg(&home)
        .arg("kMDItemContentType == 'com.adobe.pdf'")
        .output()
        .map_err(|err| format!("Spotlight: {err}"))?;
    if !output.status.success() {
        return Err("Spotlight search failed".into());
    }

    let library_dir = home.join("Library");
    // Keep iCloud Drive and third-party cloud drives stored under ~/Library.
    let allowed_library_roots = [library_dir.join("Mobile Documents"), library_dir.join("CloudStorage")];
    let mut paths: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(PathBuf::from)
        .filter(|path| !path.starts_with(&library_dir) || allowed_library_roots.iter().any(|root| path.starts_with(root)))
        .filter(|path| !has_hidden_component(path))
        .collect();
    paths.sort();
    Ok(FoundPdfs { paths, denied })
}

/// macOS hides Documents, Downloads, Desktop, and cloud drives until the user
/// grants permission, and Spotlight silently omits them. Reading each folder
/// once triggers the system permission prompt (blocking until answered) so the
/// Spotlight query immediately sees newly allowed folders. Returns the names
/// of folders that remain denied.
fn request_macos_folder_access(home: &Path) -> Vec<String> {
    let mut places: Vec<(String, PathBuf)> = ["Documents", "Downloads", "Desktop"]
        .map(|name| (name.to_owned(), home.join(name)))
        .into();
    places.push(("iCloud Drive".into(), home.join("Library/Mobile Documents/com~apple~CloudDocs")));
    if let Ok(drives) = std::fs::read_dir(home.join("Library/CloudStorage")) {
        places.extend(drives.flatten().map(|entry| {
            (cloud_provider_label(&entry.file_name().to_string_lossy()), entry.path())
        }));
    }

    let mut denied: Vec<String> = places
        .into_iter()
        .filter(|(_, path)| path.exists())
        .filter(|(_, path)| matches!(std::fs::read_dir(path), Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied))
        .map(|(label, _)| label)
        .collect();
    denied.dedup();
    denied
}

/// Convert a macOS CloudStorage folder name (e.g. `GoogleDrive-me@example.com`) to a readable label.
fn cloud_provider_label(dir_name: &str) -> String {
    let provider = dir_name.split('-').next().unwrap_or(dir_name);
    match provider {
        "GoogleDrive" => "Google Drive".into(),
        "OneDrive" => "OneDrive".into(),
        "Dropbox" => "Dropbox".into(),
        "Box" => "Box".into(),
        other => other.to_owned(),
    }
}

fn has_hidden_component(path: &Path) -> bool {
    path.components().any(|comp| comp.as_os_str().to_string_lossy().starts_with('.'))
}

/// Depth- and count-limited recursive walk for `.pdf` files, skipping dotfiles/folders.
pub(super) fn walk_pdfs(roots: &[PathBuf]) -> Vec<PathBuf> {
    const MAX_DEPTH: usize = 10;
    const MAX_FILES: usize = 50_000;

    let mut found = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().map(|root| (root.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            match entry.file_type() {
                Ok(ft) if ft.is_dir() && depth < MAX_DEPTH => stack.push((path, depth + 1)),
                Ok(ft) if ft.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf")) => {
                    found.push(path);
                    if found.len() >= MAX_FILES {
                        return found;
                    }
                }
                _ => {}
            }
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_finds_pdfs_and_skips_hidden() {
        let root = std::env::temp_dir().join(format!("bookmark-walk-{}", std::process::id()));
        for rel in ["a/one.pdf", "a/b/two.PDF", "a/notes.txt", ".secret/three.pdf"] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
        }
        let found: Vec<String> = walk_pdfs(std::slice::from_ref(&root))
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into())
            .collect();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.contains(&"one.pdf".into()) && found.contains(&"two.PDF".into()));
    }
}
