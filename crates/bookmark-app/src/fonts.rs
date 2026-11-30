//! Installed font discovery for the Preferences font picker.
//!
//! Scanning every installed font takes a moment, so it only runs when needed:
//! in the background when the user opens the font picker, or once for a family
//! not yet cached in `fonts.tsv` inside the app-data folder. A cached font loads
//! as fast as the default one.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::theme::FontSource;

const SF_MONO_DIR: &str = "/System/Applications/Utilities/Terminal.app/Contents/Resources/Fonts";

#[derive(Clone, Debug)]
pub struct Family {
    pub name: String,
    pub monospaced: bool,
}

/// Location of a specific font face on disk.
struct FontFaceRef {
    path: PathBuf,
    face_index: u32,
}

static FONT_DB: OnceLock<fontdb::Database> = OnceLock::new();
static INSTALLED_FAMILIES: OnceLock<Vec<Family>> = OnceLock::new();

fn font_db() -> &'static fontdb::Database {
    FONT_DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        // SF Mono ships inside Terminal.app rather than in standard system font directories.
        db.load_fonts_dir(SF_MONO_DIR);
        db
    })
}

/// Begin scanning installed fonts on a background thread (idempotent).
pub fn scan_in_background(ctx: &eframe::egui::Context) {
    if INSTALLED_FAMILIES.get().is_some() {
        return;
    }
    static SCAN_STARTED: OnceLock<()> = OnceLock::new();
    if SCAN_STARTED.set(()).is_err() {
        return;
    }
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        load_families_now();
        ctx.request_repaint();
    });
}

/// Every installed font family, sorted alphabetically, once the scan completes.
pub fn families() -> Option<&'static [Family]> {
    INSTALLED_FAMILIES.get().map(Vec::as_slice)
}

fn load_families_now() -> &'static [Family] {
    INSTALLED_FAMILIES.get_or_init(|| {
        let mut families: Vec<Family> = Vec::new();
        for face in font_db().faces() {
            let Some((name, _)) = face.families.first() else { continue };
            // Skip hidden macOS system fonts (e.g. ".SF NS…") and duplicates.
            if name.starts_with('.') || families.iter().any(|existing| &existing.name == name) {
                continue;
            }
            families.push(Family { name: name.clone(), monospaced: face.monospaced });
        }
        families.sort_by_key(|family| family.name.to_lowercase());
        families
    })
}

/// Resolve a font setting (`spec` = installed family name or path to a font file)
/// into its regular face and optional medium/semibold face.
pub fn resolve(spec: &str, cache_dir: Option<&Path>) -> Result<(FontSource, Option<FontSource>), String> {
    let spec = spec.trim();
    if looks_like_font_path(spec) {
        let path = expand_home(spec);
        let bytes = std::fs::read(&path).map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        return Ok((FontSource::new(bytes, 0), None));
    }

    let cache_path = cache_dir.map(|dir| dir.join("fonts.tsv"));
    if let Some(hit) = cache_path.as_deref().and_then(|path| load_cached(path, spec)) {
        return Ok(hit);
    }

    let (regular_ref, medium_ref) =
        locate_family(spec).ok_or_else(|| format!("no installed font is called \"{spec}\""))?;
    if let Some(path) = &cache_path {
        save_to_cache(path, spec, &regular_ref, medium_ref.as_ref());
    }

    let read_face = |face: &FontFaceRef| std::fs::read(&face.path).ok().map(|b| FontSource::new(b, face.face_index));
    let regular = read_face(&regular_ref).ok_or_else(|| format!("couldn't read {}", regular_ref.path.display()))?;
    let medium = medium_ref.as_ref().and_then(read_face);
    Ok((regular, medium))
}

/// Locate the regular and (if distinct) medium/semibold face files for `family`.
fn locate_family(family: &str) -> Option<(FontFaceRef, Option<FontFaceRef>)> {
    let db = font_db();
    let canonical_name = load_families_now()
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(family))?
        .name
        .clone();

    let query_weight = |weight| {
        db.query(&fontdb::Query {
            families: &[fontdb::Family::Name(&canonical_name)],
            weight,
            stretch: fontdb::Stretch::Normal,
            style: fontdb::Style::Normal,
        })
    };
    let face_ref = |id| {
        let face = db.face(id)?;
        match &face.source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
                Some(FontFaceRef { path: path.clone(), face_index: face.index })
            }
            fontdb::Source::Binary(_) => None,
        }
    };

    let regular_id = query_weight(fontdb::Weight::NORMAL)?;
    let medium_id = query_weight(fontdb::Weight::MEDIUM)
        .filter(|&id| id != regular_id)
        .or_else(|| query_weight(fontdb::Weight::SEMIBOLD).filter(|&id| id != regular_id));
    Some((face_ref(regular_id)?, medium_id.and_then(face_ref)))
}

fn looks_like_font_path(spec: &str) -> bool {
    spec.contains('/') || spec.contains('\\') || [".ttf", ".otf", ".ttc"].iter().any(|ext| spec.to_lowercase().ends_with(ext))
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// Cache format per line: `family \t regular_path \t regular_index \t medium_path \t medium_index`.
fn load_cached(cache_path: &Path, family: &str) -> Option<(FontSource, Option<FontSource>)> {
    let text = std::fs::read_to_string(cache_path).ok()?;
    let line = text.lines().find(|l| l.split('\t').next().is_some_and(|f| f.eq_ignore_ascii_case(family)))?;
    let cols: Vec<&str> = line.split('\t').collect();
    let read_cols = |path: &str, index: &str| {
        std::fs::read(path).ok().map(|bytes| FontSource::new(bytes, index.parse().unwrap_or(0)))
    };

    let regular = read_cols(cols.get(1)?, cols.get(2)?)?;
    let medium = match (cols.get(3), cols.get(4)) {
        (Some(path), Some(index)) if !path.is_empty() => Some(read_cols(path, index)?),
        _ => None,
    };
    Some((regular, medium))
}

fn save_to_cache(cache_path: &Path, family: &str, regular: &FontFaceRef, medium: Option<&FontFaceRef>) {
    let mut lines: Vec<String> = std::fs::read_to_string(cache_path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.split('\t').next().is_some_and(|f| f.eq_ignore_ascii_case(family)))
        .map(str::to_owned)
        .collect();

    let (med_path, med_idx) = medium.map_or((String::new(), String::new()), |m| {
        (m.path.display().to_string(), m.face_index.to_string())
    });
    lines.push(format!("{family}\t{}\t{}\t{med_path}\t{med_idx}", regular.path.display(), regular.face_index));

    if let Some(dir) = cache_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(cache_path, lines.join("\n") + "\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_paths() {
        assert!(looks_like_font_path("~/Fonts/Iosevka.ttf"));
        assert!(looks_like_font_path("Iosevka.otf"));
        assert!(!looks_like_font_path("JetBrains Mono"));
        assert!(resolve("/nonexistent/font.ttf", None).is_err());
    }

    /// Finds a real installed family (scans the system's fonts).
    #[test]
    #[ignore = "scans installed fonts"]
    fn finds_installed_families() {
        let fams = load_families_now();
        assert!(!fams.is_empty());
        let menlo = fams.iter().find(|f| f.name == "Menlo").expect("Menlo is installed on macOS");
        assert!(menlo.monospaced);
        let dir = std::env::temp_dir().join(format!("bookmark-fonts-{}", std::process::id()));
        let (regular, _) = resolve("menlo", Some(&dir)).unwrap();
        assert!(!regular.bytes.is_empty());
        assert!(load_cached(&dir.join("fonts.tsv"), "Menlo").is_some(), "second time comes from the cache");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
