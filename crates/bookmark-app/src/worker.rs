//! The render thread.
//!
//! MuPDF documents can't cross threads, so one worker thread owns every open
//! document (one per tab). They share a single MuPDF resource cache, so extra
//! tabs cost only their parsed structure, not another cache.
//!
//! The UI thread never blocks on the worker: it posts the pages it currently
//! wants (active tab only, most important first) and picks up finished pages
//! from a channel. Posting a new list *replaces* the old one, so pages that
//! scrolled out of view, or belong to a tab you switched away from, are simply
//! never rendered.
//!
//! Edits (highlights, drawings, deletes, undo, save) run here too, in the order
//! they were made, before any rendering.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use bookmark_core::{
    Annot, Doc, Field, Hit, Link, Metadata, OutlineItem, PageInfo, PageSize, PasswordRequired, Point, Quad, Snap,
    TextSelection, WrongPassword,
};
use eframe::egui;

/// Identifies an open document. Assigned by the UI, one per tab.
pub type DocId = u64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Job {
    pub doc: DocId,
    pub page: usize,
    /// Device pixels per PDF point.
    pub scale: f32,
    /// Recolour to these paper and ink colours (see [`recolor`]).
    pub recolor: Option<[[u8; 3]; 2]>,
    /// Viewer-only clockwise rotation in `0 | 90 | 180 | 270` degrees.
    pub rotation: i32,
}

pub enum Edit {
    Highlight { page: usize, quads: Vec<Quad>, color: [f32; 3] },
    Ink { page: usize, strokes: Vec<Vec<Point>>, color: [f32; 3], width: f32 },
    Delete { page: usize, id: i32 },
    /// Fill in a form field: text, a dropdown choice, or a checkbox/radio state (`Off` clears).
    SetField { page: usize, id: i32, value: String },
    ResetForm,
    /// Permanently rotate pages clockwise by the given degrees.
    RotatePages(Vec<(usize, i32)>),
    Undo,
    Redo,
    Save,
    SaveCopy(PathBuf),
    /// Write a print-ready copy (all pages when `pages` is `None`) to `dst`,
    /// applying any viewer-only `rotations`. Running it here means every edit
    /// queued before it is already applied.
    ExportPrint { pages: Option<Vec<usize>>, rotations: Vec<(usize, i32)>, dst: PathBuf, request_id: u64 },
}

/// After any edit: what the UI shows about saving and undo.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EditState {
    pub dirty: bool,
    pub can_undo: bool,
    pub can_redo: bool,
}

#[allow(clippy::large_enum_variant)] // Opened is sent once per document
pub enum Event {
    Opened { doc: DocId, info: PageInfo, outline: Vec<OutlineItem>, meta: Metadata },
    OpenFailed { doc: DocId, error: String },
    /// An encrypted PDF needs a password. `wrong`: the last one was incorrect.
    PasswordRequired { doc: DocId, wrong: bool },
    /// Ready to upload: built here so the UI thread never touches pixels.
    Rendered { job: Job, image: egui::ColorImage },
    RenderFailed { job: Job, error: String },
    /// A page changed: its annotations, form fields, links and size (after a
    /// rotation) now, and its pixels are stale.
    PageChanged { doc: DocId, page: usize, annots: Vec<Annot>, fields: Vec<Field>, links: Vec<Link>, size: PageSize },
    /// Document was rewritten and reopened on save: all annotation/field IDs were refreshed.
    DocReloaded { doc: DocId, annots: Vec<Annot>, fields: Vec<Field>, links: Vec<Link>, sizes: Vec<PageSize>, file_size: u64 },
    /// Text between two points (for a highlight drag or a text selection), echoing the request.
    Selection { request: SelectRequest, selection: TextSelection },
    /// Search matches on some pages. `searched`: pages done so far; `done`: all of them.
    SearchHits { doc: DocId, generation: u64, hits: Vec<(usize, Vec<Hit>)>, searched: usize, done: bool },
    Edited { doc: DocId, state: EditState },
    /// `copy`: where a copy was written, if this was "save a copy".
    Saved { doc: DocId, copy: Option<PathBuf>, file_size: Option<u64>, result: Result<(), String> },
    /// A print-ready copy was written (or not): the UI sends it to a printer.
    PrintExported { doc: DocId, request_id: u64, dst: PathBuf, page_count: usize, result: Result<(), String> },
    EditFailed { error: String },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectRequest {
    pub doc: DocId,
    /// (page, point in page space); the two may be on different pages, in either order.
    pub from: (usize, Point),
    pub to: (usize, Point),
    pub snap: Snap,
}

/// A search in progress: the pages still to look at, nearest the reader first.
struct Search {
    doc: DocId,
    generation: u64,
    needle: String,
    pages: std::collections::VecDeque<usize>,
    total: usize,
}

#[derive(Default)]
struct Inbox {
    open: Vec<(DocId, PathBuf, Option<String>)>,
    close: Vec<DocId>,
    edits: Vec<(DocId, Edit)>,
    /// Only the latest matters while dragging.
    select: Option<SelectRequest>,
    jobs: Vec<Job>,
    /// Runs page by page when there's nothing to render.
    search: Option<Search>,
    /// Recorded as the author of new annotations.
    author: String,
    quit: bool,
}

impl Inbox {
    fn idle(&self) -> bool {
        self.open.is_empty() && self.close.is_empty() && self.edits.is_empty() && self.select.is_none() && self.jobs.is_empty() && self.search.is_none()
    }
}

pub struct Worker {
    inbox: Arc<(Mutex<Inbox>, Condvar)>,
    pub events: Receiver<Event>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn spawn(ctx: egui::Context) -> Self {
        let inbox: Arc<(Mutex<Inbox>, Condvar)> = Arc::default();
        let (tx, events) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("bookmark-render".into())
            .spawn({
                let inbox = inbox.clone();
                move || run(inbox, tx, ctx)
            })
            .expect("spawn render thread");
        Self { inbox, events, handle: Some(handle) }
    }

    fn with_inbox(&self, f: impl FnOnce(&mut Inbox)) {
        let (lock, cv) = &*self.inbox;
        f(&mut lock.lock().unwrap());
        cv.notify_one();
    }

    pub fn open(&self, doc: DocId, path: PathBuf) {
        self.with_inbox(|i| i.open.push((doc, path, None)));
    }

    /// Open an encrypted PDF with `password`.
    pub fn open_with_password(&self, doc: DocId, path: PathBuf, password: String) {
        self.with_inbox(|i| i.open.push((doc, path, Some(password))));
    }

    pub fn close(&self, doc: DocId) {
        self.with_inbox(|i| {
            // Not opened yet? Then just forget the request.
            let before = i.open.len();
            i.open.retain(|(d, _, _)| *d != doc);
            if i.open.len() == before {
                i.close.push(doc);
            }
            i.jobs.retain(|j| j.doc != doc);
            i.edits.retain(|(d, _)| *d != doc);
            if i.search.as_ref().is_some_and(|s| s.doc == doc) {
                i.search = None;
            }
        });
    }

    pub fn edit(&self, doc: DocId, edit: Edit) {
        self.with_inbox(|i| i.edits.push((doc, edit)));
    }

    pub fn set_author(&self, author: &str) {
        self.with_inbox(|i| i.author = author.to_owned());
    }

    /// Search `pages` pages of `doc` for `needle`, starting at page `from` and
    /// wrapping around. Replaces any search in progress; results come back as
    /// `SearchHits` tagged with `generation`.
    pub fn search(&self, doc: DocId, generation: u64, needle: &str, from: usize, pages: usize) {
        let order = (0..pages).map(|i| (from + i) % pages.max(1)).collect();
        self.with_inbox(|i| i.search = Some(Search { doc, generation, needle: needle.to_owned(), pages: order, total: pages }));
    }

    pub fn stop_search(&self) {
        self.with_inbox(|i| i.search = None);
    }

    pub fn select(&self, request: SelectRequest) {
        self.with_inbox(|i| i.select = Some(request));
    }

    /// Replace the wanted-page list. Cheap to call every frame.
    pub fn want(&self, jobs: Vec<Job>) {
        let (lock, cv) = &*self.inbox;
        let mut inbox = lock.lock().unwrap();
        if inbox.jobs != jobs {
            inbox.jobs = jobs;
            cv.notify_one();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.with_inbox(|i| i.quit = true);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

enum Task {
    Close(Vec<DocId>),
    /// With the author for new annotations.
    Edit(DocId, Edit, String),
    Select(SelectRequest),
    Open(DocId, PathBuf, Option<String>),
    Render(Job),
    /// One page of a search; `searched` counts it.
    Search { doc: DocId, generation: u64, needle: String, page: usize, searched: usize, total: usize },
}

/// An open document plus the pages each undo/redo step touched, so undoing
/// re-lists only those pages.
struct Open {
    doc: Doc,
    undo_pages: Vec<Vec<usize>>,
    redo_pages: Vec<Vec<usize>>,
}

fn run(inbox: Arc<(Mutex<Inbox>, Condvar)>, tx: Sender<Event>, ctx: egui::Context) {
    bookmark_core::set_thread_cache_limit(bookmark_core::DEFAULT_CACHE_BYTES);

    let mut docs: HashMap<DocId, Open> = HashMap::new();
    let (lock, cv) = &*inbox;
    let mut ui_gone = false;

    loop {
        // Priority: free memory, apply edits in order (including draining saves on quit),
        // follow a drag, open, then render.
        let task = {
            let mut g = cv.wait_while(lock.lock().unwrap(), |i| !i.quit && !ui_gone && i.idle()).unwrap();
            if !g.close.is_empty() {
                Task::Close(std::mem::take(&mut g.close))
            } else if !g.edits.is_empty() {
                let (d, e) = g.edits.remove(0);
                Task::Edit(d, e, g.author.clone())
            } else if g.quit || ui_gone {
                return;
            } else if let Some(s) = g.select.take() {
                Task::Select(s)
            } else if !g.open.is_empty() {
                let (d, p, pw) = g.open.remove(0);
                Task::Open(d, p, pw)
            } else if !g.jobs.is_empty() {
                Task::Render(g.jobs.remove(0))
            } else {
                let s = g.search.as_mut().unwrap();
                let page = s.pages.pop_front().unwrap_or(0);
                let task = Task::Search { doc: s.doc, generation: s.generation, needle: s.needle.clone(), page, searched: s.total - s.pages.len(), total: s.total };
                if s.pages.is_empty() {
                    g.search = None;
                }
                task
            }
        };

        let events = match task {
            Task::Close(ids) => {
                for id in ids {
                    docs.remove(&id);
                }
                continue;
            }
            Task::Edit(id, edit, author) => {
                if let Edit::SaveCopy(ref dst) = edit
                    && let Some((&other_id, _)) = docs.iter().find(|(_, open)| bookmark_core::same_file(open.doc.path(), dst))
                {
                    let msg = if other_id == id {
                        "cannot save a copy over the currently open file; use Save instead"
                    } else {
                        "that file is currently open in another tab; close it or choose a different name"
                    };
                    vec![Event::Saved { doc: id, copy: Some(dst.clone()), file_size: None, result: Err(msg.into()) }]
                } else {
                    match docs.get_mut(&id) {
                        Some(open) => {
                            open.doc.set_author(Some(author));
                            apply(id, open, edit)
                        }
                        None => continue,
                    }
                }
            }
            Task::Select(request) => {
                let Some(open) = docs.get(&request.doc) else { continue };
                match open.doc.select_text(request.from, request.to, request.snap) {
                    Ok(selection) => vec![Event::Selection { request, selection }],
                    Err(_) => continue, // e.g. a page without text: nothing to show
                }
            }
            Task::Search { doc, generation, needle, page, searched, total } => {
                let Some(open) = docs.get(&doc) else { continue };
                let hits = open.doc.search_page(page, &needle).unwrap_or_default();
                let done = searched == total;
                // Report pages with matches at once; otherwise only progress, now and then.
                if hits.is_empty() && !done && searched % 32 != 0 {
                    continue;
                }
                let hits = if hits.is_empty() { Vec::new() } else { vec![(page, hits)] };
                vec![Event::SearchHits { doc, generation, hits, searched, done }]
            }
            Task::Open(doc, path, password) => match load(&path, password.as_deref()) {
                Ok((d, info, outline, meta)) => {
                    docs.insert(doc, Open { doc: d, undo_pages: Vec::new(), redo_pages: Vec::new() });
                    vec![Event::Opened { doc, info, outline, meta }]
                }
                Err(e) if e.downcast_ref::<PasswordRequired>().is_some() => vec![Event::PasswordRequired { doc, wrong: false }],
                Err(e) if e.downcast_ref::<WrongPassword>().is_some() => vec![Event::PasswordRequired { doc, wrong: true }],
                Err(e) => vec![Event::OpenFailed { doc, error: format!("{e:#}") }],
            },
            Task::Render(job) => {
                let Some(open) = docs.get(&job.doc) else { continue };
                match open.doc.render_rotated(job.page, job.scale, job.rotation) {
                    Ok(mut r) => {
                        if let Some([paper, ink]) = job.recolor {
                            recolor(&mut r.rgba, paper, ink);
                        }
                        let size = [r.width as usize, r.height as usize];
                        vec![Event::Rendered { job, image: egui::ColorImage::from_rgba_premultiplied(size, &r.rgba) }]
                    }
                    Err(e) => vec![Event::RenderFailed { job, error: format!("{e:#}") }],
                }
            }
        };

        if !ui_gone {
            for event in events {
                if tx.send(event).is_err() {
                    ui_gone = true; // UI is gone; finish draining queued edits before exiting
                    break;
                }
            }
            if !ui_gone {
                ctx.request_repaint();
            }
        }
    }
}

/// Apply one edit and report what changed.
fn apply(id: DocId, open: &mut Open, edit: Edit) -> Vec<Event> {
    let Open { doc, undo_pages, redo_pages } = open;
    let is_new = !matches!(edit, Edit::Undo | Edit::Redo | Edit::Save | Edit::SaveCopy(_) | Edit::ExportPrint { .. });
    let changed: anyhow::Result<Vec<usize>> = match edit {
        Edit::Highlight { page, quads, color } => doc.add_highlight(page, &quads, color).map(|_| vec![page]),
        Edit::Ink { page, strokes, color, width } => doc.add_ink(page, &strokes, color, width).map(|_| vec![page]),
        Edit::Delete { page, id } => doc.delete_annot(page, id).map(|_| vec![page]),
        Edit::SetField { page, id, value } => doc.set_field(page, id, &value).map(|_| vec![page]),
        Edit::ResetForm => doc.reset_form(),
        Edit::RotatePages(changes) => doc.rotate_pages(&changes),
        // Undo/redo move the touched pages between the two stacks.
        Edit::Undo => Ok(doc.undo().then(|| undo_pages.pop()).flatten().inspect(|p| redo_pages.push(p.clone())).unwrap_or_default()),
        Edit::Redo => Ok(doc.redo().then(|| redo_pages.pop()).flatten().inspect(|p| undo_pages.push(p.clone())).unwrap_or_default()),
        Edit::Save => {
            let mut out = Vec::new();
            match doc.save_report() {
                Ok(report) => {
                    if report.rewritten {
                        // A full rewrite reopened the file: history resets and xref IDs may have changed.
                        undo_pages.clear();
                        redo_pages.clear();
                        if let Ok(info) = doc.page_info() {
                            let sizes = info.sizes.clone();
                            out.push(Event::DocReloaded { doc: id, annots: info.annots, fields: info.fields, links: info.links, sizes, file_size: report.file_size });
                        }
                    }
                    out.push(Event::Saved { doc: id, copy: None, file_size: Some(report.file_size), result: Ok(()) });
                }
                Err(e) => {
                    out.push(Event::Saved { doc: id, copy: None, file_size: None, result: Err(format!("{e:#}")) });
                }
            }
            out.push(Event::Edited { doc: id, state: edit_state(doc) });
            return out;
        }
        Edit::SaveCopy(dst) => {
            let result = doc.save_copy(&dst).map_err(|e| format!("{e:#}"));
            return vec![Event::Saved { doc: id, copy: Some(dst), file_size: None, result }];
        }
        Edit::ExportPrint { pages, rotations, dst, request_id } => {
            let result = doc.export_for_print_with_rotations(pages.as_deref(), &rotations, &dst).map_err(|e| format!("{e:#}"));
            let page_count = match &result {
                Ok(n) => *n,
                Err(_) => 0,
            };
            return vec![Event::PrintExported { doc: id, request_id, dst, page_count, result: result.map(|_| ()) }];
        }
    };
    let pages = match changed {
        Ok(pages) => pages,
        Err(e) => return vec![Event::EditFailed { error: format!("{e:#}") }],
    };
    if is_new && !pages.is_empty() {
        undo_pages.push(pages.clone());
        redo_pages.clear();
    }
    let mut events: Vec<Event> = pages
        .into_iter()
        .filter_map(|page| {
            let size = doc.page_size(page).ok()?;
            Some(Event::PageChanged { doc: id, page, annots: doc.annotations(page).ok()?, fields: doc.fields(page).ok()?, links: doc.links(page).ok()?, size })
        })
        .collect();
    events.push(Event::Edited { doc: id, state: edit_state(doc) });
    events
}

/// Recolour a page for reading in the dark: lightness is inverted with hue
/// and saturation kept (black text turns light, a red heading stays red),
/// then white maps to `paper` and black to `ink`. Pages are opaque, so
/// alpha is left alone.
pub fn recolor(rgba: &mut [u8], paper: [u8; 3], ink: [u8; 3]) {
    // Per channel: out = paper + (ink - paper) · v / 255, as a lookup table.
    let lut: [[u8; 256]; 3] = std::array::from_fn(|c| {
        std::array::from_fn(|v| (paper[c] as i32 + (ink[c] as i32 - paper[c] as i32) * v as i32 / 255) as u8)
    });
    for px in rgba.as_chunks_mut::<4>().0 {
        let (r, g, b) = (px[0], px[1], px[2]);
        // HSL lightness inversion: shift every channel by 255 - (max + min).
        let shift = 255 - (r.max(g).max(b) as i32 + r.min(g).min(b) as i32);
        px[0] = lut[0][(r as i32 + shift) as usize];
        px[1] = lut[1][(g as i32 + shift) as usize];
        px[2] = lut[2][(b as i32 + shift) as usize];
    }
}

fn edit_state(doc: &Doc) -> EditState {
    EditState { dirty: doc.is_dirty(), can_undo: doc.can_undo(), can_redo: doc.can_redo() }
}

fn load(path: &PathBuf, password: Option<&str>) -> anyhow::Result<(Doc, PageInfo, Vec<OutlineItem>, Metadata)> {
    let doc = Doc::open_with_password(path, password)?;
    let info = doc.page_info()?;
    let outline = doc.outline().unwrap_or_default();
    let meta = doc.metadata()?;
    Ok((doc, info, outline, meta))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recolor_maps_paper_and_ink_and_keeps_hue() {
        let (paper, ink) = ([0x1f, 0x1f, 0x20], [0xcc, 0xcc, 0xc8]);
        let mut px = vec![255, 255, 255, 255, 0, 0, 0, 255, 200, 30, 30, 255];
        recolor(&mut px, paper, ink);
        assert_eq!(&px[0..3], &paper, "white paper becomes the theme's paper");
        assert_eq!(&px[4..7], &ink, "black ink becomes the theme's ink");
        let (r, g, b) = (px[8], px[9], px[10]);
        assert!(r > g && r > b, "red stays red: {r} {g} {b}");
    }
    use std::time::Duration;

    /// One-page PDF with a line of text 92 pt from the top (see bookmark-core's markup tests).
    fn sample_pdf(path: &std::path::Path) {
        let content = "BT /F1 24 Tf 72 700 Td (Highlight me please) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").bytes());
        }
        out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
        std::fs::write(path, out).unwrap();
    }

    fn next(w: &Worker, want: impl Fn(&Event) -> bool) -> Event {
        loop {
            let e = w.events.recv_timeout(Duration::from_secs(10)).expect("worker answered");
            if want(&e) {
                return e;
            }
        }
    }

    #[test]
    fn highlight_undo_redo_save_through_the_worker() {
        let dir = std::env::temp_dir().join(format!("bookmark-worker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.pdf");
        sample_pdf(&path);

        let w = Worker::spawn(egui::Context::default());
        w.open(1, path.clone());
        let Event::Opened { info, .. } = next(&w, |e| matches!(e, Event::Opened { .. })) else { unreachable!() };
        assert!(info.annots.is_empty());

        // Dragging across the text: the worker answers with the quads to highlight.
        w.select(SelectRequest { doc: 1, from: (0, (70.0, 85.0)), to: (0, (400.0, 85.0)), snap: Snap::Chars });
        let Event::Selection { selection, .. } = next(&w, |e| matches!(e, Event::Selection { .. })) else { unreachable!() };
        let quads = selection.pages[0].1.clone();
        assert!(!quads.is_empty());
        assert_eq!(selection.text, "Highlight me please");

        // Searching: a stale search is replaced, and the answer carries the new generation.
        w.search(1, 1, "nothing here", 0, 1);
        w.search(1, 2, "please", 0, 1);
        let Event::SearchHits { generation, hits, done, .. } = next(&w, |e| matches!(e, Event::SearchHits { generation: 2, .. })) else { unreachable!() };
        assert_eq!((generation, done), (2, true));
        assert_eq!(hits.len(), 1, "one page with a match");

        w.edit(1, Edit::Highlight { page: 0, quads, color: [1.0, 0.86, 0.36] });
        let Event::PageChanged { annots, .. } = next(&w, |e| matches!(e, Event::PageChanged { .. })) else { unreachable!() };
        assert_eq!(annots.len(), 1);
        let Event::Edited { state, .. } = next(&w, |e| matches!(e, Event::Edited { .. })) else { unreachable!() };
        assert_eq!(state, EditState { dirty: true, can_undo: true, can_redo: false });

        w.edit(1, Edit::Undo);
        let Event::PageChanged { annots, page, .. } = next(&w, |e| matches!(e, Event::PageChanged { .. })) else { unreachable!() };
        assert_eq!((page, annots.len()), (0, 0), "undo re-lists the page it touched");
        w.edit(1, Edit::Redo);
        let Event::PageChanged { annots, .. } = next(&w, |e| matches!(e, Event::PageChanged { .. })) else { unreachable!() };
        assert_eq!(annots.len(), 1);

        w.edit(1, Edit::Save);
        let Event::Saved { result, copy, .. } = next(&w, |e| matches!(e, Event::Saved { .. })) else { unreachable!() };
        assert!(result.is_ok() && copy.is_none());
        let Event::Edited { state, .. } = next(&w, |e| matches!(e, Event::Edited { .. })) else { unreachable!() };
        assert!(!state.dirty);
        drop(w);
        assert_eq!(Doc::open(&path).unwrap().page_info().unwrap().annots.len(), 1, "the highlight is in the file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_drains_queued_saves_on_drop_and_guards_open_copy_targets() {
        let dir = std::env::temp_dir().join(format!("bookmark-worker-drain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.pdf");
        let b = dir.join("b.pdf");
        let copy = dir.join("copy.pdf");
        sample_pdf(&a);
        sample_pdf(&b);

        let w = Worker::spawn(egui::Context::default());
        w.open(1, a.clone());
        w.open(2, b.clone());
        let _ = next(&w, |e| matches!(e, Event::Opened { doc: 1, .. }));
        let _ = next(&w, |e| matches!(e, Event::Opened { doc: 2, .. }));

        // Cannot save a copy over self or another open tab.
        w.edit(1, Edit::SaveCopy(b.clone()));
        let Event::Saved { result, .. } = next(&w, |e| matches!(e, Event::Saved { doc: 1, .. })) else { unreachable!() };
        assert!(result.is_err(), "cannot overwrite another open tab");

        // Queue edits + Save + SaveCopy and drop the worker immediately without waiting.
        w.edit(1, Edit::Ink { page: 0, strokes: vec![vec![(50.0, 50.0), (120.0, 80.0)]], color: [0.2, 0.2, 0.2], width: 2.0 });
        w.edit(1, Edit::Save);
        w.edit(1, Edit::SaveCopy(copy.clone()));
        drop(w);

        assert_eq!(Doc::open(&a).unwrap().page_info().unwrap().annots.len(), 1, "queued Save drained before exit");
        assert_eq!(Doc::open(&copy).unwrap().page_info().unwrap().annots.len(), 1, "queued SaveCopy drained before exit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn password_prompt_then_opened_through_the_worker() {
        let dir = std::env::temp_dir().join(format!("bookmark-worker-password-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("plain.pdf");
        let locked = dir.join("locked.pdf");
        sample_pdf(&plain);
        let doc = mupdf::pdf::PdfDocument::open(plain.to_str().unwrap()).unwrap();
        let mut opts = mupdf::pdf::PdfWriteOptions::default();
        opts.set_encryption(mupdf::pdf::Encryption::Aes256)
            .set_user_password("secret")
            .set_owner_password("owner");
        doc.save_with_options(locked.to_str().unwrap(), opts).unwrap();

        let w = Worker::spawn(egui::Context::default());
        w.open(1, locked.clone());
        let Event::PasswordRequired { doc, wrong } = next(&w, |e| matches!(e, Event::PasswordRequired { .. })) else { unreachable!() };
        assert_eq!((doc, wrong), (1, false), "a locked file asks for a password");

        w.open_with_password(1, locked.clone(), "nope".into());
        let Event::PasswordRequired { doc, wrong } = next(&w, |e| matches!(e, Event::PasswordRequired { .. })) else { unreachable!() };
        assert_eq!((doc, wrong), (1, true), "a wrong password is reported as such");

        w.open_with_password(1, locked.clone(), "secret".into());
        let Event::Opened { info, .. } = next(&w, |e| matches!(e, Event::Opened { doc: 1, .. })) else { unreachable!() };
        assert_eq!(info.sizes.len(), 1);
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn print_export_runs_after_queued_edits() {
        let dir = std::env::temp_dir().join(format!("bookmark-worker-print-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.pdf");
        sample_pdf(&path);

        let w = Worker::spawn(egui::Context::default());
        w.open(1, path.clone());
        let _ = next(&w, |e| matches!(e, Event::Opened { doc: 1, .. }));

        // The highlight and the export are queued together: the export must see it.
        let quad = [(70.0, 84.0), (320.0, 84.0), (70.0, 106.0), (320.0, 106.0)];
        w.edit(1, Edit::Highlight { page: 0, quads: vec![quad], color: [1.0, 0.86, 0.36] });
        let dst = dir.join("print.pdf");
        w.edit(1, Edit::ExportPrint { pages: None, rotations: Vec::new(), dst: dst.clone(), request_id: 7 });

        let Event::PrintExported { request_id, page_count, result, .. } = next(&w, |e| matches!(e, Event::PrintExported { .. })) else { unreachable!() };
        assert_eq!((request_id, page_count), (7, 1));
        assert!(result.is_ok());
        assert_eq!(Doc::open(&dst).unwrap().page_info().unwrap().annots.len(), 1, "the queued highlight is in the print copy");
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_pages_updates_sizes_and_is_undoable_through_the_worker() {
        let dir = std::env::temp_dir().join(format!("bookmark-worker-rotate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rotate.pdf");
        sample_pdf(&path);

        let w = Worker::spawn(egui::Context::default());
        w.open(1, path.clone());
        let Event::Opened { info, .. } = next(&w, |e| matches!(e, Event::Opened { doc: 1, .. })) else { unreachable!() };
        assert_eq!((info.sizes[0].width, info.sizes[0].height), (612.0, 792.0));

        w.edit(1, Edit::RotatePages(vec![(0, 90)]));
        let Event::PageChanged { size, .. } = next(&w, |e| matches!(e, Event::PageChanged { doc: 1, .. })) else { unreachable!() };
        assert_eq!((size.width, size.height), (792.0, 612.0), "page space follows the rotation");
        let Event::Edited { state, .. } = next(&w, |e| matches!(e, Event::Edited { doc: 1, .. })) else { unreachable!() };
        assert!(state.dirty && state.can_undo);

        w.edit(1, Edit::Undo);
        let Event::PageChanged { size, .. } = next(&w, |e| matches!(e, Event::PageChanged { doc: 1, .. })) else { unreachable!() };
        assert_eq!((size.width, size.height), (612.0, 792.0), "undo restores the page size");

        w.edit(1, Edit::Redo);
        w.edit(1, Edit::Save);
        let Event::Saved { result, .. } = next(&w, |e| matches!(e, Event::Saved { doc: 1, .. })) else { unreachable!() };
        assert!(result.is_ok());
        drop(w);
        assert_eq!(Doc::open(&path).unwrap().page_rotation(0).unwrap(), 90);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_rewrite_save_emits_doc_reloaded() {
        let dir = std::env::temp_dir().join(format!("bookmark-worker-rewrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("damaged.pdf");
        sample_pdf(&path);
        let bytes = std::fs::read(&path).unwrap();
        let damaged = String::from_utf8_lossy(&bytes).replace("startxref\n", "startxref\n9");
        std::fs::write(&path, damaged.as_bytes()).unwrap();

        let w = Worker::spawn(egui::Context::default());
        w.open(1, path.clone());
        let _ = next(&w, |e| matches!(e, Event::Opened { doc: 1, .. }));
        w.edit(1, Edit::Ink { page: 0, strokes: vec![vec![(50.0, 50.0), (120.0, 80.0)]], color: [0.2, 0.2, 0.2], width: 2.0 });
        let _ = next(&w, |e| matches!(e, Event::Edited { doc: 1, .. }));

        w.edit(1, Edit::Save);
        let Event::DocReloaded { annots, file_size, .. } = next(&w, |e| matches!(e, Event::DocReloaded { doc: 1, .. })) else { unreachable!() };
        assert_eq!(annots.len(), 1);
        assert_eq!(file_size, std::fs::metadata(&path).unwrap().len());
        let Event::Saved { result, .. } = next(&w, |e| matches!(e, Event::Saved { doc: 1, .. })) else { unreachable!() };
        assert!(result.is_ok());
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
