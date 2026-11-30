//! Dedicated MuPDF render and edit worker thread.
//!
//! MuPDF documents are `!Send` (bound to the thread-local `fz_context`), so a
//! single worker thread owns every open [`Doc`]. All tabs share one bounded
//! MuPDF resource cache so opening more tabs costs only parsed metadata.
//!
//! The UI thread never blocks on the worker: it replaces the desired render
//! queue each frame (active tab only, visible center pages first) and polls
//! finished [`Event`]s from a channel. Edits (annotations, form fills, rotations,
//! undo/redo, saves, print exports) always execute in order ahead of rendering.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use bookmark_core::{
    Annot, Doc, Field, Hit, Link, Metadata, OutlineItem, PageInfo, PageSize, PasswordRequired, Point, Quad, Snap,
    TextSelection, WrongPassword,
};
use eframe::egui;

/// Identifies an open document tab. Assigned monotonically by the UI.
pub type DocId = u64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Job {
    pub doc: DocId,
    pub page: usize,
    /// Device pixels per PDF point.
    pub scale: f32,
    /// Optional `[paper_rgb, ink_rgb]` recoloring targets (see [`recolor`]).
    pub recolor: Option<[[u8; 3]; 2]>,
    /// Viewer-only clockwise rotation (`0 | 90 | 180 | 270`).
    pub rotation: i32,
}

pub enum Edit {
    Highlight { page: usize, quads: Vec<Quad>, color: [f32; 3] },
    Ink { page: usize, strokes: Vec<Vec<Point>>, color: [f32; 3], width: f32 },
    Delete { page: usize, id: i32 },
    /// Set a form field's text, dropdown choice, or checkbox/radio state (`"Off"` to clear).
    SetField { page: usize, id: i32, value: String },
    ResetForm,
    /// Permanently rotate pages clockwise by the given deltas.
    RotatePages(Vec<(usize, i32)>),
    Undo,
    Redo,
    Save,
    SaveCopy(PathBuf),
    /// Export a print-ready copy (`pages = None` means all pages) to `dst` with
    /// optional viewer-only rotations. Queued as an edit so prior unsaved edits land first.
    ExportPrint { pages: Option<Vec<usize>>, rotations: Vec<(usize, i32)>, dst: PathBuf, request_id: u64 },
}

/// Undo/redo and unsaved status snapshot reported after every edit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EditState {
    pub dirty: bool,
    pub can_undo: bool,
    pub can_redo: bool,
}

#[allow(clippy::large_enum_variant)] // Opened is emitted once per document
pub enum Event {
    Opened { doc: DocId, info: PageInfo, outline: Vec<OutlineItem>, meta: Metadata },
    OpenFailed { doc: DocId, error: String },
    /// An encrypted PDF requires a password (`wrong = true` means the last attempt failed).
    PasswordRequired { doc: DocId, wrong: bool },
    /// Pre-converted `ColorImage` ready for GPU upload so the UI thread never copies pixels.
    Rendered { job: Job, image: egui::ColorImage },
    RenderFailed { job: Job, error: String },
    /// One page was modified: refreshed annotations, fields, links, and page size.
    PageChanged { doc: DocId, page: usize, annots: Vec<Annot>, fields: Vec<Field>, links: Vec<Link>, size: PageSize },
    /// Document was rewritten and reopened on save: all object IDs were refreshed.
    DocReloaded { doc: DocId, annots: Vec<Annot>, fields: Vec<Field>, links: Vec<Link>, sizes: Vec<PageSize>, file_size: u64 },
    Selection { request: SelectRequest, selection: TextSelection },
    /// Streaming search hits. `searched` is pages checked so far; `done` means search finished.
    SearchHits { doc: DocId, generation: u64, hits: Vec<(usize, Vec<Hit>)>, searched: usize, done: bool },
    Edited { doc: DocId, state: EditState },
    /// `copy` is `Some(dst)` for Save a copy, or `None` for in-place Save.
    Saved { doc: DocId, copy: Option<PathBuf>, file_size: Option<u64>, result: Result<(), String> },
    PrintExported { doc: DocId, request_id: u64, dst: PathBuf, page_count: usize, result: Result<(), String> },
    EditFailed { error: String },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectRequest {
    pub doc: DocId,
    /// `(page, point)` in PDF page space; endpoints may span pages in either order.
    pub from: (usize, Point),
    pub to: (usize, Point),
    pub snap: Snap,
}

/// Active background text search, ordered nearest-to-reader first.
struct ActiveSearch {
    doc: DocId,
    generation: u64,
    needle: String,
    remaining_pages: VecDeque<usize>,
    total_pages: usize,
}

#[derive(Default)]
struct Inbox {
    open: Vec<(DocId, PathBuf, Option<String>)>,
    close: Vec<DocId>,
    edits: Vec<(DocId, Edit)>,
    /// Coalesced to only the latest pointer position during a drag.
    select: Option<SelectRequest>,
    render_jobs: Vec<Job>,
    /// Runs one page at a time only when no higher-priority work is pending.
    search: Option<ActiveSearch>,
    /// Author recorded on new annotations.
    author: String,
    quit: bool,
}

impl Inbox {
    fn is_idle(&self) -> bool {
        self.open.is_empty()
            && self.close.is_empty()
            && self.edits.is_empty()
            && self.select.is_none()
            && self.render_jobs.is_empty()
            && self.search.is_none()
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
                move || worker_loop(inbox, tx, ctx)
            })
            .expect("spawn render thread");
        Self { inbox, events, handle: Some(handle) }
    }

    fn update_inbox(&self, f: impl FnOnce(&mut Inbox)) {
        let (lock, condvar) = &*self.inbox;
        f(&mut lock.lock().unwrap());
        condvar.notify_one();
    }

    pub fn open(&self, doc: DocId, path: PathBuf) {
        self.update_inbox(|inbox| inbox.open.push((doc, path, None)));
    }

    pub fn open_with_password(&self, doc: DocId, path: PathBuf, password: String) {
        self.update_inbox(|inbox| inbox.open.push((doc, path, Some(password))));
    }

    pub fn close(&self, doc: DocId) {
        self.update_inbox(|inbox| {
            // If the open request hasn't run yet, just cancel it instead of queuing a close.
            let before = inbox.open.len();
            inbox.open.retain(|(id, _, _)| *id != doc);
            if inbox.open.len() == before {
                inbox.close.push(doc);
            }
            inbox.render_jobs.retain(|job| job.doc != doc);
            inbox.edits.retain(|(id, _)| *id != doc);
            if inbox.search.as_ref().is_some_and(|s| s.doc == doc) {
                inbox.search = None;
            }
        });
    }

    pub fn edit(&self, doc: DocId, edit: Edit) {
        self.update_inbox(|inbox| inbox.edits.push((doc, edit)));
    }

    pub fn set_author(&self, author: &str) {
        self.update_inbox(|inbox| inbox.author = author.to_owned());
    }

    /// Search `page_count` pages of `doc` for `needle`, starting at `start_page` and wrapping.
    pub fn search(&self, doc: DocId, generation: u64, needle: &str, start_page: usize, page_count: usize) {
        let page_order = (0..page_count).map(|offset| (start_page + offset) % page_count.max(1)).collect();
        self.update_inbox(|inbox| {
            inbox.search = Some(ActiveSearch {
                doc,
                generation,
                needle: needle.to_owned(),
                remaining_pages: page_order,
                total_pages: page_count,
            });
        });
    }

    pub fn stop_search(&self) {
        self.update_inbox(|inbox| inbox.search = None);
    }

    pub fn select(&self, request: SelectRequest) {
        self.update_inbox(|inbox| inbox.select = Some(request));
    }

    /// Replace the pending render queue. Cheap to call every frame (no-op when unchanged).
    pub fn want(&self, jobs: Vec<Job>) {
        let (lock, condvar) = &*self.inbox;
        let mut inbox = lock.lock().unwrap();
        if inbox.render_jobs != jobs {
            inbox.render_jobs = jobs;
            condvar.notify_one();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.update_inbox(|inbox| inbox.quit = true);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// One unit of work popped from the inbox in priority order.
enum Task {
    Close(Vec<DocId>),
    Edit { doc: DocId, edit: Edit, author: String },
    Select(SelectRequest),
    Open { doc: DocId, path: PathBuf, password: Option<String> },
    Render(Job),
    SearchPage { doc: DocId, generation: u64, needle: String, page: usize, searched: usize, total: usize },
}

/// An open document paired with the pages touched by each undo/redo step, so
/// undoing only re-queries the pages that actually changed.
struct OpenDocument {
    doc: Doc,
    undo_pages: Vec<Vec<usize>>,
    redo_pages: Vec<Vec<usize>>,
}

fn worker_loop(inbox: Arc<(Mutex<Inbox>, Condvar)>, tx: Sender<Event>, ctx: egui::Context) {
    bookmark_core::set_thread_cache_limit(bookmark_core::DEFAULT_CACHE_BYTES);

    let mut docs: HashMap<DocId, OpenDocument> = HashMap::new();
    let mut ui_disconnected = false;

    while let Some(task) = pop_next_task(&inbox, ui_disconnected) {
        let events = dispatch_task(task, &mut docs);
        if !ui_disconnected && !events.is_empty() {
            for event in events {
                if tx.send(event).is_err() {
                    // UI has exited; keep draining queued edits/saves before terminating.
                    ui_disconnected = true;
                    break;
                }
            }
            if !ui_disconnected {
                ctx.request_repaint();
            }
        }
    }
}

/// Block until work arrives and pop the highest-priority task:
/// Close → Edit (including queued saves on exit) → Quit → Select → Open → Render → Search.
fn pop_next_task(inbox: &(Mutex<Inbox>, Condvar), ui_disconnected: bool) -> Option<Task> {
    let (lock, condvar) = inbox;
    let mut guard = condvar
        .wait_while(lock.lock().unwrap(), |inbox| !inbox.quit && !ui_disconnected && inbox.is_idle())
        .unwrap();

    if !guard.close.is_empty() {
        Some(Task::Close(std::mem::take(&mut guard.close)))
    } else if !guard.edits.is_empty() {
        let (doc, edit) = guard.edits.remove(0);
        Some(Task::Edit { doc, edit, author: guard.author.clone() })
    } else if guard.quit || ui_disconnected {
        None
    } else if let Some(request) = guard.select.take() {
        Some(Task::Select(request))
    } else if !guard.open.is_empty() {
        let (doc, path, password) = guard.open.remove(0);
        Some(Task::Open { doc, path, password })
    } else if !guard.render_jobs.is_empty() {
        Some(Task::Render(guard.render_jobs.remove(0)))
    } else {
        let search = guard.search.as_mut().expect("inbox is not idle");
        let page = search.remaining_pages.pop_front().unwrap_or(0);
        let searched = search.total_pages - search.remaining_pages.len();
        let task = Task::SearchPage {
            doc: search.doc,
            generation: search.generation,
            needle: search.needle.clone(),
            page,
            searched,
            total: search.total_pages,
        };
        if search.remaining_pages.is_empty() {
            guard.search = None;
        }
        Some(task)
    }
}

fn dispatch_task(task: Task, docs: &mut HashMap<DocId, OpenDocument>) -> Vec<Event> {
    match task {
        Task::Close(ids) => {
            for id in ids {
                docs.remove(&id);
            }
            Vec::new()
        }
        Task::Edit { doc: id, edit, author } => {
            if let Edit::SaveCopy(ref dst) = edit
                && let Some((&other_id, _)) = docs.iter().find(|(_, open)| bookmark_core::same_file(open.doc.path(), dst))
            {
                let msg = if other_id == id {
                    "cannot save a copy over the currently open file; use Save instead"
                } else {
                    "that file is currently open in another tab; close it or choose a different name"
                };
                return vec![Event::Saved { doc: id, copy: Some(dst.clone()), file_size: None, result: Err(msg.into()) }];
            }
            let Some(open) = docs.get_mut(&id) else { return Vec::new() };
            open.doc.set_author(Some(author));
            apply_edit(id, open, edit)
        }
        Task::Select(request) => {
            let Some(open) = docs.get(&request.doc) else { return Vec::new() };
            match open.doc.select_text(request.from, request.to, request.snap) {
                Ok(selection) => vec![Event::Selection { request, selection }],
                Err(_) => Vec::new(), // e.g. scanned page with no text
            }
        }
        Task::SearchPage { doc, generation, needle, page, searched, total } => {
            let Some(open) = docs.get(&doc) else { return Vec::new() };
            let hits = open.doc.search_page(page, &needle).unwrap_or_default();
            let done = searched == total;
            // Report pages with hits immediately; report empty progress every 32 pages.
            if hits.is_empty() && !done && searched % 32 != 0 {
                return Vec::new();
            }
            let hits = if hits.is_empty() { Vec::new() } else { vec![(page, hits)] };
            vec![Event::SearchHits { doc, generation, hits, searched, done }]
        }
        Task::Open { doc, path, password } => match load_document(&path, password.as_deref()) {
            Ok((opened, info, outline, meta)) => {
                docs.insert(doc, OpenDocument { doc: opened, undo_pages: Vec::new(), redo_pages: Vec::new() });
                vec![Event::Opened { doc, info, outline, meta }]
            }
            Err(err) if err.downcast_ref::<PasswordRequired>().is_some() => vec![Event::PasswordRequired { doc, wrong: false }],
            Err(err) if err.downcast_ref::<WrongPassword>().is_some() => vec![Event::PasswordRequired { doc, wrong: true }],
            Err(err) => vec![Event::OpenFailed { doc, error: format!("{err:#}") }],
        },
        Task::Render(job) => {
            let Some(open) = docs.get(&job.doc) else { return Vec::new() };
            match open.doc.render_rotated(job.page, job.scale, job.rotation) {
                Ok(mut rendered) => {
                    if let Some([paper, ink]) = job.recolor {
                        recolor(&mut rendered.rgba, paper, ink);
                    }
                    let size = [rendered.width as usize, rendered.height as usize];
                    vec![Event::Rendered { job, image: egui::ColorImage::from_rgba_premultiplied(size, &rendered.rgba) }]
                }
                Err(err) => vec![Event::RenderFailed { job, error: format!("{err:#}") }],
            }
        }
    }
}

/// Apply one edit and return the resulting UI events.
fn apply_edit(id: DocId, open: &mut OpenDocument, edit: Edit) -> Vec<Event> {
    let OpenDocument { doc, undo_pages, redo_pages } = open;
    let is_new_edit = !matches!(edit, Edit::Undo | Edit::Redo | Edit::Save | Edit::SaveCopy(_) | Edit::ExportPrint { .. });

    let touched_pages: anyhow::Result<Vec<usize>> = match edit {
        Edit::Highlight { page, quads, color } => doc.add_highlight(page, &quads, color).map(|_| vec![page]),
        Edit::Ink { page, strokes, color, width } => doc.add_ink(page, &strokes, color, width).map(|_| vec![page]),
        Edit::Delete { page, id } => doc.delete_annot(page, id).map(|_| vec![page]),
        Edit::SetField { page, id, value } => doc.set_field(page, id, &value).map(|_| vec![page]),
        Edit::ResetForm => doc.reset_form(),
        Edit::RotatePages(changes) => doc.rotate_pages(&changes),
        Edit::Undo => Ok(doc
            .undo()
            .then(|| undo_pages.pop())
            .flatten()
            .inspect(|pages| redo_pages.push(pages.clone()))
            .unwrap_or_default()),
        Edit::Redo => Ok(doc
            .redo()
            .then(|| redo_pages.pop())
            .flatten()
            .inspect(|pages| undo_pages.push(pages.clone()))
            .unwrap_or_default()),
        Edit::Save => return handle_save(id, doc, undo_pages, redo_pages),
        Edit::SaveCopy(dst) => {
            let result = doc.save_copy(&dst).map_err(|err| format!("{err:#}"));
            return vec![Event::Saved { doc: id, copy: Some(dst), file_size: None, result }];
        }
        Edit::ExportPrint { pages, rotations, dst, request_id } => {
            let result = doc.export_for_print_with_rotations(pages.as_deref(), &rotations, &dst).map_err(|err| format!("{err:#}"));
            let page_count = result.as_ref().copied().unwrap_or(0);
            return vec![Event::PrintExported { doc: id, request_id, dst, page_count, result: result.map(|_| ()) }];
        }
    };

    let pages = match touched_pages {
        Ok(pages) => pages,
        Err(err) => return vec![Event::EditFailed { error: format!("{err:#}") }],
    };
    if is_new_edit && !pages.is_empty() {
        undo_pages.push(pages.clone());
        redo_pages.clear();
    }

    let mut events: Vec<Event> = pages
        .into_iter()
        .filter_map(|page| {
            let size = doc.page_size(page).ok()?;
            Some(Event::PageChanged {
                doc: id,
                page,
                annots: doc.annotations(page).ok()?,
                fields: doc.fields(page).ok()?,
                links: doc.links(page).ok()?,
                size,
            })
        })
        .collect();
    events.push(Event::Edited { doc: id, state: current_edit_state(doc) });
    events
}

fn handle_save(
    id: DocId,
    doc: &mut Doc,
    undo_pages: &mut Vec<Vec<usize>>,
    redo_pages: &mut Vec<Vec<usize>>,
) -> Vec<Event> {
    let mut events = Vec::new();
    match doc.save_report() {
        Ok(report) => {
            if report.rewritten {
                // Full rewrite reopened the file: undo journal reset and xref IDs may have changed.
                undo_pages.clear();
                redo_pages.clear();
                if let Ok(info) = doc.page_info() {
                    events.push(Event::DocReloaded {
                        doc: id,
                        annots: info.annots,
                        fields: info.fields,
                        links: info.links,
                        sizes: info.sizes,
                        file_size: report.file_size,
                    });
                }
            }
            events.push(Event::Saved { doc: id, copy: None, file_size: Some(report.file_size), result: Ok(()) });
        }
        Err(err) => {
            events.push(Event::Saved { doc: id, copy: None, file_size: None, result: Err(format!("{err:#}")) });
        }
    }
    events.push(Event::Edited { doc: id, state: current_edit_state(doc) });
    events
}

/// Recolor an opaque RGBA page for night reading: invert HSL lightness while
/// preserving hue and saturation (black ink turns light, colored diagrams keep
/// their hues), then map white → `paper` and black → `ink`.
pub fn recolor(rgba: &mut [u8], paper: [u8; 3], ink: [u8; 3]) {
    // Precompute per-channel linear interpolation from `paper` (v = 0) to `ink` (v = 255).
    let lut: [[u8; 256]; 3] = std::array::from_fn(|channel| {
        std::array::from_fn(|v| (paper[channel] as i32 + (ink[channel] as i32 - paper[channel] as i32) * v as i32 / 255) as u8)
    });
    for px in rgba.as_chunks_mut::<4>().0 {
        let (r, g, b) = (px[0], px[1], px[2]);
        // HSL lightness inversion shifts every channel by `255 - (max + min)`.
        let shift = 255 - (r.max(g).max(b) as i32 + r.min(g).min(b) as i32);
        px[0] = lut[0][(r as i32 + shift) as usize];
        px[1] = lut[1][(g as i32 + shift) as usize];
        px[2] = lut[2][(b as i32 + shift) as usize];
    }
}

fn current_edit_state(doc: &Doc) -> EditState {
    EditState { dirty: doc.is_dirty(), can_undo: doc.can_undo(), can_redo: doc.can_redo() }
}

fn load_document(path: &Path, password: Option<&str>) -> anyhow::Result<(Doc, PageInfo, Vec<OutlineItem>, Metadata)> {
    let doc = Doc::open_with_password(path, password)?;
    let info = doc.page_info()?;
    let outline = doc.outline().unwrap_or_default();
    let meta = doc.metadata()?;
    Ok((doc, info, outline, meta))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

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

    /// One-page PDF with a line of text 92 pt from the top.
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

    fn wait_for_event(worker: &Worker, matches: impl Fn(&Event) -> bool) -> Event {
        loop {
            let ev = worker.events.recv_timeout(Duration::from_secs(10)).expect("worker answered");
            if matches(&ev) {
                return ev;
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
        let Event::Opened { info, .. } = wait_for_event(&w, |e| matches!(e, Event::Opened { .. })) else { unreachable!() };
        assert!(info.annots.is_empty());

        w.select(SelectRequest { doc: 1, from: (0, (70.0, 85.0)), to: (0, (400.0, 85.0)), snap: Snap::Chars });
        let Event::Selection { selection, .. } = wait_for_event(&w, |e| matches!(e, Event::Selection { .. })) else { unreachable!() };
        let quads = selection.pages[0].1.clone();
        assert!(!quads.is_empty());
        assert_eq!(selection.text, "Highlight me please");

        w.search(1, 1, "nothing here", 0, 1);
        w.search(1, 2, "please", 0, 1);
        let Event::SearchHits { generation, hits, done, .. } =
            wait_for_event(&w, |e| matches!(e, Event::SearchHits { generation: 2, .. }))
        else {
            unreachable!()
        };
        assert_eq!((generation, done), (2, true));
        assert_eq!(hits.len(), 1);

        w.edit(1, Edit::Highlight { page: 0, quads, color: [1.0, 0.86, 0.36] });
        let Event::PageChanged { annots, .. } = wait_for_event(&w, |e| matches!(e, Event::PageChanged { .. })) else { unreachable!() };
        assert_eq!(annots.len(), 1);
        let Event::Edited { state, .. } = wait_for_event(&w, |e| matches!(e, Event::Edited { .. })) else { unreachable!() };
        assert_eq!(state, EditState { dirty: true, can_undo: true, can_redo: false });

        w.edit(1, Edit::Undo);
        let Event::PageChanged { annots, page, .. } = wait_for_event(&w, |e| matches!(e, Event::PageChanged { .. })) else { unreachable!() };
        assert_eq!((page, annots.len()), (0, 0));
        w.edit(1, Edit::Redo);
        let Event::PageChanged { annots, .. } = wait_for_event(&w, |e| matches!(e, Event::PageChanged { .. })) else { unreachable!() };
        assert_eq!(annots.len(), 1);

        w.edit(1, Edit::Save);
        let Event::Saved { result, copy, .. } = wait_for_event(&w, |e| matches!(e, Event::Saved { .. })) else { unreachable!() };
        assert!(result.is_ok() && copy.is_none());
        let Event::Edited { state, .. } = wait_for_event(&w, |e| matches!(e, Event::Edited { .. })) else { unreachable!() };
        assert!(!state.dirty);
        drop(w);
        assert_eq!(Doc::open(&path).unwrap().page_info().unwrap().annots.len(), 1);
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
        let _ = wait_for_event(&w, |e| matches!(e, Event::Opened { doc: 1, .. }));
        let _ = wait_for_event(&w, |e| matches!(e, Event::Opened { doc: 2, .. }));

        w.edit(1, Edit::SaveCopy(b.clone()));
        let Event::Saved { result, .. } = wait_for_event(&w, |e| matches!(e, Event::Saved { doc: 1, .. })) else { unreachable!() };
        assert!(result.is_err());

        w.edit(1, Edit::Ink { page: 0, strokes: vec![vec![(50.0, 50.0), (120.0, 80.0)]], color: [0.2, 0.2, 0.2], width: 2.0 });
        w.edit(1, Edit::Save);
        w.edit(1, Edit::SaveCopy(copy.clone()));
        drop(w);

        assert_eq!(Doc::open(&a).unwrap().page_info().unwrap().annots.len(), 1);
        assert_eq!(Doc::open(&copy).unwrap().page_info().unwrap().annots.len(), 1);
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
        let Event::PasswordRequired { doc, wrong } = wait_for_event(&w, |e| matches!(e, Event::PasswordRequired { .. })) else { unreachable!() };
        assert_eq!((doc, wrong), (1, false));

        w.open_with_password(1, locked.clone(), "nope".into());
        let Event::PasswordRequired { doc, wrong } = wait_for_event(&w, |e| matches!(e, Event::PasswordRequired { .. })) else { unreachable!() };
        assert_eq!((doc, wrong), (1, true));

        w.open_with_password(1, locked.clone(), "secret".into());
        let Event::Opened { info, .. } = wait_for_event(&w, |e| matches!(e, Event::Opened { doc: 1, .. })) else { unreachable!() };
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
        let _ = wait_for_event(&w, |e| matches!(e, Event::Opened { doc: 1, .. }));

        let quad = [(70.0, 84.0), (320.0, 84.0), (70.0, 106.0), (320.0, 106.0)];
        w.edit(1, Edit::Highlight { page: 0, quads: vec![quad], color: [1.0, 0.86, 0.36] });
        let dst = dir.join("print.pdf");
        w.edit(1, Edit::ExportPrint { pages: None, rotations: Vec::new(), dst: dst.clone(), request_id: 7 });

        let Event::PrintExported { request_id, page_count, result, .. } =
            wait_for_event(&w, |e| matches!(e, Event::PrintExported { .. }))
        else {
            unreachable!()
        };
        assert_eq!((request_id, page_count), (7, 1));
        assert!(result.is_ok());
        assert_eq!(Doc::open(&dst).unwrap().page_info().unwrap().annots.len(), 1);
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
        let Event::Opened { info, .. } = wait_for_event(&w, |e| matches!(e, Event::Opened { doc: 1, .. })) else { unreachable!() };
        assert_eq!((info.sizes[0].width, info.sizes[0].height), (612.0, 792.0));

        w.edit(1, Edit::RotatePages(vec![(0, 90)]));
        let Event::PageChanged { size, .. } = wait_for_event(&w, |e| matches!(e, Event::PageChanged { doc: 1, .. })) else { unreachable!() };
        assert_eq!((size.width, size.height), (792.0, 612.0));
        let Event::Edited { state, .. } = wait_for_event(&w, |e| matches!(e, Event::Edited { doc: 1, .. })) else { unreachable!() };
        assert!(state.dirty && state.can_undo);

        w.edit(1, Edit::Undo);
        let Event::PageChanged { size, .. } = wait_for_event(&w, |e| matches!(e, Event::PageChanged { doc: 1, .. })) else { unreachable!() };
        assert_eq!((size.width, size.height), (612.0, 792.0));

        w.edit(1, Edit::Redo);
        w.edit(1, Edit::Save);
        let Event::Saved { result, .. } = wait_for_event(&w, |e| matches!(e, Event::Saved { doc: 1, .. })) else { unreachable!() };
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
        let _ = wait_for_event(&w, |e| matches!(e, Event::Opened { doc: 1, .. }));
        w.edit(1, Edit::Ink { page: 0, strokes: vec![vec![(50.0, 50.0), (120.0, 80.0)]], color: [0.2, 0.2, 0.2], width: 2.0 });
        let _ = wait_for_event(&w, |e| matches!(e, Event::Edited { doc: 1, .. }));

        w.edit(1, Edit::Save);
        let Event::DocReloaded { annots, file_size, .. } =
            wait_for_event(&w, |e| matches!(e, Event::DocReloaded { doc: 1, .. }))
        else {
            unreachable!()
        };
        assert_eq!(annots.len(), 1);
        assert_eq!(file_size, std::fs::metadata(&path).unwrap().len());
        let Event::Saved { result, .. } = wait_for_event(&w, |e| matches!(e, Event::Saved { doc: 1, .. })) else { unreachable!() };
        assert!(result.is_ok());
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
