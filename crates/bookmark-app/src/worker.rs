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

use bookmark_core::{Annot, Doc, Field, Metadata, OutlineItem, PageInfo, Point, Quad};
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
}

pub enum Edit {
    Highlight { page: usize, quads: Vec<Quad>, color: [f32; 3] },
    Ink { page: usize, strokes: Vec<Vec<Point>>, color: [f32; 3], width: f32 },
    Delete { page: usize, id: i32 },
    /// Fill in a form field: text, a dropdown choice, or a checkbox/radio state (`Off` clears).
    SetField { page: usize, id: i32, value: String },
    ResetForm,
    Undo,
    Redo,
    Save,
    SaveCopy(PathBuf),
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
    /// Ready to upload: built here so the UI thread never touches pixels.
    Rendered { job: Job, image: egui::ColorImage },
    RenderFailed { job: Job, error: String },
    /// A page changed: its annotations and form fields now, and its pixels are stale.
    PageChanged { doc: DocId, page: usize, annots: Vec<Annot>, fields: Vec<Field> },
    /// Text under a highlight drag.
    Selection { doc: DocId, page: usize, quads: Vec<Quad> },
    Edited { doc: DocId, state: EditState },
    /// `copy`: where a copy was written, if this was "save a copy".
    Saved { doc: DocId, copy: Option<PathBuf>, result: Result<(), String> },
    EditFailed { error: String },
}

pub struct SelectRequest {
    pub doc: DocId,
    pub page: usize,
    pub from: Point,
    pub to: Point,
}

#[derive(Default)]
struct Inbox {
    open: Vec<(DocId, PathBuf)>,
    close: Vec<DocId>,
    edits: Vec<(DocId, Edit)>,
    /// Only the latest matters while dragging.
    select: Option<SelectRequest>,
    jobs: Vec<Job>,
    /// Recorded as the author of new annotations.
    author: String,
    quit: bool,
}

impl Inbox {
    fn idle(&self) -> bool {
        self.open.is_empty() && self.close.is_empty() && self.edits.is_empty() && self.select.is_none() && self.jobs.is_empty()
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
        self.with_inbox(|i| i.open.push((doc, path)));
    }

    pub fn close(&self, doc: DocId) {
        self.with_inbox(|i| {
            // Not opened yet? Then just forget the request.
            let before = i.open.len();
            i.open.retain(|(d, _)| *d != doc);
            if i.open.len() == before {
                i.close.push(doc);
            }
            i.jobs.retain(|j| j.doc != doc);
            i.edits.retain(|(d, _)| *d != doc);
        });
    }

    pub fn edit(&self, doc: DocId, edit: Edit) {
        self.with_inbox(|i| i.edits.push((doc, edit)));
    }

    pub fn set_author(&self, author: &str) {
        self.with_inbox(|i| i.author = author.to_owned());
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
    Open(DocId, PathBuf),
    Render(Job),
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

    loop {
        // Priority: free memory, apply edits in order, follow a drag, open, then render.
        let task = {
            let mut g = cv.wait_while(lock.lock().unwrap(), |i| !i.quit && i.idle()).unwrap();
            if g.quit {
                return;
            }
            if !g.close.is_empty() {
                Task::Close(std::mem::take(&mut g.close))
            } else if !g.edits.is_empty() {
                let (d, e) = g.edits.remove(0);
                Task::Edit(d, e, g.author.clone())
            } else if let Some(s) = g.select.take() {
                Task::Select(s)
            } else if !g.open.is_empty() {
                let (d, p) = g.open.remove(0);
                Task::Open(d, p)
            } else {
                Task::Render(g.jobs.remove(0))
            }
        };

        let events = match task {
            Task::Close(ids) => {
                for id in ids {
                    docs.remove(&id);
                }
                continue;
            }
            Task::Edit(id, edit, author) => match docs.get_mut(&id) {
                Some(open) => {
                    open.doc.set_author(Some(author));
                    apply(id, open, edit)
                }
                None => continue,
            },
            Task::Select(s) => {
                let Some(open) = docs.get(&s.doc) else { continue };
                match open.doc.select(s.page, s.from, s.to) {
                    Ok((quads, _text)) => vec![Event::Selection { doc: s.doc, page: s.page, quads }],
                    Err(_) => continue, // e.g. a page without text: nothing to show
                }
            }
            Task::Open(doc, path) => match load(&path) {
                Ok((d, info, outline, meta)) => {
                    docs.insert(doc, Open { doc: d, undo_pages: Vec::new(), redo_pages: Vec::new() });
                    vec![Event::Opened { doc, info, outline, meta }]
                }
                Err(e) => vec![Event::OpenFailed { doc, error: format!("{e:#}") }],
            },
            Task::Render(job) => {
                let Some(open) = docs.get(&job.doc) else { continue };
                match open.doc.render(job.page, job.scale) {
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

        for event in events {
            if tx.send(event).is_err() {
                return; // UI is gone
            }
        }
        ctx.request_repaint();
    }
}

/// Apply one edit and report what changed.
fn apply(id: DocId, open: &mut Open, edit: Edit) -> Vec<Event> {
    let Open { doc, undo_pages, redo_pages } = open;
    let is_new = !matches!(edit, Edit::Undo | Edit::Redo | Edit::Save | Edit::SaveCopy(_));
    let changed: anyhow::Result<Vec<usize>> = match edit {
        Edit::Highlight { page, quads, color } => doc.add_highlight(page, &quads, color).map(|_| vec![page]),
        Edit::Ink { page, strokes, color, width } => doc.add_ink(page, &strokes, color, width).map(|_| vec![page]),
        Edit::Delete { page, id } => doc.delete_annot(page, id).map(|_| vec![page]),
        Edit::SetField { page, id, value } => doc.set_field(page, id, &value).map(|_| vec![page]),
        Edit::ResetForm => doc.reset_form(),
        // Undo/redo move the touched pages between the two stacks.
        Edit::Undo => Ok(doc.undo().then(|| undo_pages.pop()).flatten().inspect(|p| redo_pages.push(p.clone())).unwrap_or_default()),
        Edit::Redo => Ok(doc.redo().then(|| redo_pages.pop()).flatten().inspect(|p| undo_pages.push(p.clone())).unwrap_or_default()),
        Edit::Save => {
            let result = doc.save();
            if result.is_ok() && !doc.can_undo() {
                // A full rewrite reopened the file, which starts a fresh history.
                undo_pages.clear();
                redo_pages.clear();
            }
            let saved = Event::Saved { doc: id, copy: None, result: result.map_err(|e| format!("{e:#}")) };
            return vec![saved, Event::Edited { doc: id, state: edit_state(doc) }];
        }
        Edit::SaveCopy(dst) => {
            let result = doc.save_copy(&dst).map_err(|e| format!("{e:#}"));
            return vec![Event::Saved { doc: id, copy: Some(dst), result }];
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
        .filter_map(|page| Some(Event::PageChanged { doc: id, page, annots: doc.annotations(page).ok()?, fields: doc.fields(page).ok()? }))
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

fn load(path: &PathBuf) -> anyhow::Result<(Doc, PageInfo, Vec<OutlineItem>, Metadata)> {
    let doc = Doc::open(path)?;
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
        w.select(SelectRequest { doc: 1, page: 0, from: (70.0, 85.0), to: (400.0, 85.0) });
        let Event::Selection { quads, .. } = next(&w, |e| matches!(e, Event::Selection { .. })) else { unreachable!() };
        assert!(!quads.is_empty());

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
}
