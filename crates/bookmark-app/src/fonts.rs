//! Installed fonts, found by family name for the font setting.
//!
//! Scanning every installed font takes a moment, so it happens only when
//! needed: in the background when Preferences lists the fonts, or once for
//! a font that isn't in the small cache of resolved families yet
//! (`fonts.tsv` in the data folder). A cached font loads as fast as the
//! default one.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::theme::FontBytes;

const SF_MONO_DIR: &str = "/System/Applications/Utilities/Terminal.app/Contents/Resources/Fonts";

#[derive(Clone, Debug)]
pub struct Family {
    pub name: String,
    pub monospaced: bool,
}

static DB: OnceLock<fontdb::Database> = OnceLock::new();
static FAMILIES: OnceLock<Vec<Family>> = OnceLock::new();

fn db() -> &'static fontdb::Database {
    DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        // SF Mono ships inside Terminal.app rather than with the system fonts.
        db.load_fonts_dir(SF_MONO_DIR);
        db
    })
}

/// Start scanning installed fonts, if that hasn't happened yet.
pub fn scan_in_background(ctx: &eframe::egui::Context) {
    if FAMILIES.get().is_some() {
        return;
    }
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        families_now();
        ctx.request_repaint();
    });
}

/// Every installed family, sorted, once the scan has finished.
pub fn families() -> Option<&'static [Family]> {
    FAMILIES.get().map(Vec::as_slice)
}

fn families_now() -> &'static [Family] {
    FAMILIES.get_or_init(|| {
        let mut out: Vec<Family> = Vec::new();
        for face in db().faces() {
            let Some((name, _)) = face.families.first() else { continue };
            // Hidden system fonts (".SF NS…") aren't meant to be picked.
            if name.starts_with('.') || out.iter().any(|f| &f.name == name) {
                continue;
            }
            out.push(Family { name: name.clone(), monospaced: face.monospaced });
        }
        out.sort_by_key(|f| f.name.to_lowercase());
        out
    })
}

/// A font setting's regular and (if the family has one) medium weight.
/// `spec` is a family name or a path to a font file.
pub fn resolve(spec: &str, cache_dir: Option<&Path>) -> Result<(FontBytes, Option<FontBytes>), String> {
    let spec = spec.trim();
    if looks_like_path(spec) {
        let path = expand_home(spec);
        let bytes = std::fs::read(&path).map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        return Ok(((bytes, 0), None));
    }
    let cache = cache_dir.map(|d| d.join("fonts.tsv"));
    if let Some(hit) = cache.as_deref().and_then(|c| cached(c, spec)) {
        return Ok(hit);
    }
    let (regular, medium) = locate(spec).ok_or_else(|| format!("no installed font is called \"{spec}\""))?;
    if let Some(c) = &cache {
        remember(c, spec, &regular, medium.as_ref());
    }
    let read = |(p, i): &FaceRef| std::fs::read(p).ok().map(|b| (b, *i));
    let r = read(&regular).ok_or_else(|| format!("couldn't read {}", regular.0.display()))?;
    Ok((r, medium.as_ref().and_then(read)))
}

/// A font file and the face's index in it.
type FaceRef = (PathBuf, u32);

/// Paths and face indices of a family's regular and medium faces.
fn locate(family: &str) -> Option<(FaceRef, Option<FaceRef>)> {
    let db = db();
    // Family names are matched without regard to case.
    let name = families_now().iter().find(|f| f.name.eq_ignore_ascii_case(family))?.name.clone();
    let find = |weight| {
        db.query(&fontdb::Query { families: &[fontdb::Family::Name(&name)], weight, stretch: fontdb::Stretch::Normal, style: fontdb::Style::Normal })
    };
    let path_of = |id| {
        let face = db.face(id)?;
        match &face.source {
            fontdb::Source::File(p) | fontdb::Source::SharedFile(p, _) => Some((p.clone(), face.index)),
            fontdb::Source::Binary(_) => None,
        }
    };
    let regular = find(fontdb::Weight::NORMAL)?;
    let medium = find(fontdb::Weight::MEDIUM).filter(|&m| m != regular).or_else(|| find(fontdb::Weight::SEMIBOLD).filter(|&m| m != regular));
    Some((path_of(regular)?, medium.and_then(path_of)))
}

fn looks_like_path(s: &str) -> bool {
    s.contains('/') || s.contains('\\') || [".ttf", ".otf", ".ttc"].iter().any(|e| s.to_lowercase().ends_with(e))
}

fn expand_home(s: &str) -> PathBuf {
    match (s.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(s),
    }
}

/// `family <TAB> path <TAB> index <TAB> medium path <TAB> medium index`
fn cached(cache: &Path, family: &str) -> Option<(FontBytes, Option<FontBytes>)> {
    let text = std::fs::read_to_string(cache).ok()?;
    let line = text.lines().find(|l| l.split('\t').next().is_some_and(|f| f.eq_ignore_ascii_case(family)))?;
    let f: Vec<&str> = line.split('\t').collect();
    let read = |p: &str, i: &str| std::fs::read(p).ok().map(|b| (b, i.parse().unwrap_or(0)));
    let regular = read(f.get(1)?, f.get(2)?)?;
    let medium = match (f.get(3), f.get(4)) {
        (Some(p), Some(i)) if !p.is_empty() => Some(read(p, i)?),
        _ => None,
    };
    Some((regular, medium))
}

fn remember(cache: &Path, family: &str, regular: &FaceRef, medium: Option<&FaceRef>) {
    let mut lines: Vec<String> = std::fs::read_to_string(cache)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.split('\t').next().is_some_and(|f| f.eq_ignore_ascii_case(family)))
        .map(str::to_owned)
        .collect();
    let (mp, mi) = medium.map_or((String::new(), String::new()), |(p, i)| (p.display().to_string(), i.to_string()));
    lines.push(format!("{family}\t{}\t{}\t{mp}\t{mi}", regular.0.display(), regular.1));
    if let Some(dir) = cache.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(cache, lines.join("\n") + "\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_paths() {
        assert!(looks_like_path("~/Fonts/Iosevka.ttf"));
        assert!(looks_like_path("Iosevka.otf"));
        assert!(!looks_like_path("JetBrains Mono"));
        assert!(resolve("/nonexistent/font.ttf", None).is_err());
    }

    /// Finds a real installed family (scans the system's fonts).
    #[test]
    #[ignore = "scans installed fonts"]
    fn finds_installed_families() {
        let fams = families_now();
        assert!(!fams.is_empty());
        let menlo = fams.iter().find(|f| f.name == "Menlo").expect("Menlo is installed on macOS");
        assert!(menlo.monospaced);
        let dir = std::env::temp_dir().join(format!("bookmark-fonts-{}", std::process::id()));
        let (r, _) = resolve("menlo", Some(&dir)).unwrap();
        assert!(!r.0.is_empty());
        assert!(cached(&dir.join("fonts.tsv"), "Menlo").is_some(), "second time comes from the cache");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
