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
//!
//! Pages are rasterized on a small pool of render threads: the worker records a
//! page as a display list ([`RenderPlan`], cheap) and a pool thread draws it, so
//! image-heavy pages decode in parallel and the worker stays free for edits.
//! Renders for pages that scroll away are cancelled; a render that finishes
//! after its document was edited is discarded and redone.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bookmark_core::{
    Annot, Doc, Field, Hit, Link, Metadata, OutlineItem, PageInfo, PageSize, PasswordRequired, Point, Quad, RenderCancel,
    RenderPlan, Snap, TextSelection, WrongPassword,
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
    /// `render_ms` is how long rasterizing took, which steers how far ahead the UI prefetches.
    Rendered { job: Job, image: egui::ColorImage, render_ms: f32 },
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
    /// Renders running on the pool, with the flag that cancels each.
    in_flight: Vec<(Job, Arc<RenderCancel>)>,
    /// Finished renders the UI may not have picked up yet. It keeps asking for a page
    /// until its result arrives, so these aren't started again while still wanted.
    delivered: Vec<Job>,
    /// How many renders may run at once (the pool size).
    render_slots: usize,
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
            && self.next_render().is_none()
            && self.search.is_none()
    }

    /// The most urgent wanted page that isn't already rendering, if a pool slot is free.
    fn next_render(&self) -> Option<usize> {
        if self.in_flight.len() >= self.render_slots {
            return None;
        }
        self.render_jobs
            .iter()
            .position(|job| !self.in_flight.iter().any(|(running, _)| running == job) && !self.delivered.contains(job))
    }

    /// Cancel running renders that `keep` rejects.
    fn cancel_in_flight(&self, keep: impl Fn(&Job) -> bool) {
        for (job, cancel) in &self.in_flight {
            if !keep(job) {
                cancel.cancel();
            }
        }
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
        inbox.0.lock().unwrap().render_slots = render_threads();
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
            inbox.cancel_in_flight(|job| job.doc != doc);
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

    /// Replace the pending render queue, cancelling running renders no longer
    /// wanted (pages scrolled away, or a new zoom). Cheap to call every frame.
    pub fn want(&self, jobs: Vec<Job>) {
        let (lock, condvar) = &*self.inbox;
        let mut inbox = lock.lock().unwrap();
        inbox.cancel_in_flight(|job| jobs.contains(job));
        // A page asked for again after the UI dropped it (scrolled away and back) renders anew.
        inbox.delivered.retain(|job| jobs.contains(job));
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
    /// Record a page and hand it to the pool (its slot is already reserved).
    Render(Job, Arc<RenderCancel>),
    SearchPage { doc: DocId, generation: u64, needle: String, page: usize, searched: usize, total: usize },
}

/// An open document paired with the pages touched by each undo/redo step, so
/// undoing only re-queries the pages that actually changed.
struct OpenDocument {
    doc: Doc,
    undo_pages: Vec<Vec<usize>>,
    redo_pages: Vec<Vec<usize>>,
}

/// How long the idle worker waits before trimming the large-block pool.
/// The delay gives the UI thread time to upload and drop the last `ColorImage`
/// it received; the pool is process-wide, so one trim frees both threads'
/// cached blocks. New work arriving during the wait is picked up immediately.
const IDLE_RELIEF_DELAY: Duration = Duration::from_millis(300);

/// What the worker should do next after waiting on the inbox.
enum Next {
    Task(Task),
    /// Nothing to do and work ran since the last release: return freed pages.
    Relieve,
    Quit,
}

fn worker_loop(inbox: Arc<(Mutex<Inbox>, Condvar)>, tx: Sender<Event>, ctx: egui::Context) {
    // MuPDF's store is shared with the render pool (see `set_shared_cache_limit`).
    let slots = inbox.0.lock().unwrap().render_slots;
    let pool = RenderPool::spawn(slots, inbox.clone(), tx.clone(), ctx.clone());

    let mut docs: HashMap<DocId, OpenDocument> = HashMap::new();
    let mut ui_disconnected = false;
    let mut relief_pending = false;

    loop {
        match pop_next_task(&inbox, ui_disconnected, relief_pending) {
            Next::Task(task) => {
                relief_pending = true;
                let events = dispatch_task(task, &mut docs, &pool);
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
            Next::Relieve => {
                bookmark_core::bigalloc::trim();
                crate::mem::release_free_memory();
                relief_pending = false;
            }
            Next::Quit => break,
        }
    }
    inbox.0.lock().unwrap().cancel_in_flight(|_| false);
    pool.shut_down();
}

/// Block until work arrives and pop the highest-priority task:
/// Close → Edit (including queued saves on exit) → Quit → Select → Open → Render → Search.
///
/// When the inbox is idle, `relief_pending` was set by prior work, and the UI
/// is still connected, wait briefly for new work before returning
/// [`Next::Relieve`] so freed page buffers can be handed back to the OS.
fn pop_next_task(inbox: &(Mutex<Inbox>, Condvar), ui_disconnected: bool, relief_pending: bool) -> Next {
    let (lock, condvar) = inbox;
    let mut guard = lock.lock().unwrap();

    // Pool threads notify the condvar when a render finishes, freeing a slot.
    while !guard.quit && !ui_disconnected && guard.is_idle() {
        guard = if !relief_pending {
            condvar.wait_while(guard, |inbox| !inbox.quit && inbox.is_idle()).unwrap()
        } else if !guard.in_flight.is_empty() {
            // Trim only once the pool is quiet too.
            condvar.wait_while(guard, |inbox| !inbox.quit && inbox.is_idle() && !inbox.in_flight.is_empty()).unwrap()
        } else {
            let (guard, timeout) = condvar
                .wait_timeout_while(guard, IDLE_RELIEF_DELAY, |inbox| {
                    !inbox.quit && inbox.is_idle() && inbox.in_flight.is_empty()
                })
                .unwrap();
            if timeout.timed_out() {
                return Next::Relieve;
            }
            guard
        };
    }

    if !guard.close.is_empty() {
        Next::Task(Task::Close(std::mem::take(&mut guard.close)))
    } else if !guard.edits.is_empty() {
        let (doc, edit) = guard.edits.remove(0);
        Next::Task(Task::Edit { doc, edit, author: guard.author.clone() })
    } else if guard.quit || ui_disconnected {
        Next::Quit
    } else if let Some(request) = guard.select.take() {
        Next::Task(Task::Select(request))
    } else if !guard.open.is_empty() {
        let (doc, path, password) = guard.open.remove(0);
        Next::Task(Task::Open { doc, path, password })
    } else if let Some(index) = guard.next_render() {
        let job = guard.render_jobs.remove(index);
        match RenderCancel::new() {
            Ok(cancel) => {
                let cancel = Arc::new(cancel);
                guard.in_flight.push((job, cancel.clone()));
                Next::Task(Task::Render(job, cancel))
            }
            // Couldn't allocate a cancel flag (out of memory): a no-op task, so the
            // job is simply asked for again next frame.
            Err(_) => Next::Task(Task::Close(Vec::new())),
        }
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
        Next::Task(task)
    }
}

fn dispatch_task(task: Task, docs: &mut HashMap<DocId, OpenDocument>, pool: &RenderPool) -> Vec<Event> {
    match task {
        Task::Close(ids) => {
            for id in ids {
                docs.remove(&id);
                pool.forget(id);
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
            // Renders of the old content still running must not land after the edit's events.
            pool.invalidate(id);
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
                pool.invalidate(doc);
                vec![Event::Opened { doc, info, outline, meta }]
            }
            Err(err) if err.downcast_ref::<PasswordRequired>().is_some() => vec![Event::PasswordRequired { doc, wrong: false }],
            Err(err) if err.downcast_ref::<WrongPassword>().is_some() => vec![Event::PasswordRequired { doc, wrong: true }],
            Err(err) => vec![Event::OpenFailed { doc, error: format!("{err:#}") }],
        },
        Task::Render(job, cancel) => {
            let plan = docs.get(&job.doc).map(|open| open.doc.render_plan(job.page, job.scale, job.rotation));
            match plan {
                Some(Ok(plan)) => {
                    pool.submit(job, plan, cancel);
                    Vec::new()
                }
                Some(Err(err)) => {
                    pool.release(&cancel);
                    vec![Event::RenderFailed { job, error: format!("{err:#}") }]
                }
                None => {
                    pool.release(&cancel); // document closed meanwhile
                    Vec::new()
                }
            }
        }
    }
}

/// Render threads: two fewer than the cores (UI and worker), between 1 and 3.
/// More would mostly add peak memory: each image-heavy page decodes into
/// buffers several times its final size.
fn render_threads() -> usize {
    // `BOOKMARK_RENDER_THREADS` overrides it, for measuring.
    let env = std::env::var("BOOKMARK_RENDER_THREADS").ok().and_then(|n| n.parse::<usize>().ok());
    env.unwrap_or_else(|| thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(2).clamp(1, 3))).max(1)
}

/// A page handed to a pool thread.
struct PoolTask {
    job: Job,
    plan: RenderPlan,
    cancel: Arc<RenderCancel>,
    /// The document's edit epoch when the plan was recorded.
    epoch: u64,
}

/// State the worker and pool threads share.
struct PoolShared {
    inbox: Arc<(Mutex<Inbox>, Condvar)>,
    /// Bumped on every edit of a document; results recorded under an older epoch are dropped.
    epochs: Mutex<HashMap<DocId, u64>>,
    ctx: egui::Context,
}

impl PoolShared {
    /// Free the pool slot held by `cancel` and wake the worker to fill it.
    fn release(&self, cancel: &Arc<RenderCancel>) {
        self.finish(cancel, None);
    }

    /// Like [`Self::release`], also recording a result that was sent to the UI.
    fn finish(&self, cancel: &Arc<RenderCancel>, delivered: Option<Job>) {
        let (lock, condvar) = &*self.inbox;
        let mut inbox = lock.lock().unwrap();
        inbox.in_flight.retain(|(_, c)| !Arc::ptr_eq(c, cancel));
        inbox.delivered.extend(delivered);
        condvar.notify_one();
    }
}

struct RenderPool {
    shared: Arc<PoolShared>,
    tasks: Option<Sender<PoolTask>>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl RenderPool {
    fn spawn(size: usize, inbox: Arc<(Mutex<Inbox>, Condvar)>, tx: Sender<Event>, ctx: egui::Context) -> Self {
        let shared = Arc::new(PoolShared { inbox, epochs: Mutex::default(), ctx });
        let (tasks, queue) = mpsc::channel::<PoolTask>();
        let queue = Arc::new(Mutex::new(queue));
        let threads = (0..size)
            .map(|i| {
                let (shared, queue, tx) = (shared.clone(), queue.clone(), tx.clone());
                thread::Builder::new()
                    .name(format!("bookmark-raster-{i}"))
                    .spawn(move || pool_thread(&shared, &queue, &tx))
                    .expect("spawn raster thread")
            })
            .collect();
        Self { shared, tasks: Some(tasks), threads }
    }

    fn submit(&self, job: Job, plan: RenderPlan, cancel: Arc<RenderCancel>) {
        let epoch = self.shared.epochs.lock().unwrap().get(&job.doc).copied().unwrap_or(0);
        let task = PoolTask { job, plan, cancel, epoch };
        if let Some(Err(mpsc::SendError(task))) = self.tasks.as_ref().map(|tasks| tasks.send(task)) {
            self.release(&task.cancel);
        }
    }

    fn release(&self, cancel: &Arc<RenderCancel>) {
        self.shared.release(cancel);
    }

    /// Mark `doc`'s content as changed so renders recorded before now are discarded.
    fn invalidate(&self, doc: DocId) {
        let mut epochs = self.shared.epochs.lock().unwrap();
        *epochs.entry(doc).or_default() += 1;
        // Its pages must render again even where the UI already has them. Done under the
        // epoch lock, which raster threads hold from sending a result to recording it.
        self.shared.inbox.0.lock().unwrap().delivered.retain(|job| job.doc != doc);
    }

    fn forget(&self, doc: DocId) {
        self.shared.epochs.lock().unwrap().remove(&doc);
    }

    /// Stop accepting work and wait for the threads to finish their current page.
    fn shut_down(mut self) {
        self.tasks = None;
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

fn pool_thread(shared: &PoolShared, queue: &Mutex<Receiver<PoolTask>>, tx: &Sender<Event>) {
    loop {
        // Hold the queue lock only while waiting for the next task.
        let Ok(PoolTask { job, plan, cancel, epoch }) = queue.lock().unwrap().recv() else { return };
        let started = Instant::now();
        let event = match plan.render(&cancel) {
            Ok(mut rendered) => {
                if let Some([paper, ink]) = job.recolor {
                    recolor(bytemuck::cast_slice_mut(&mut rendered.rgba), paper, ink);
                }
                let size = [rendered.width as usize, rendered.height as usize];
                let render_ms = started.elapsed().as_secs_f32() * 1000.0;
                Some(Event::Rendered { job, image: color_image(size, rendered.rgba), render_ms })
            }
            Err(_) if cancel.is_cancelled() => None,
            Err(err) => Some(Event::RenderFailed { job, error: format!("{err:#}") }),
        };
        drop(plan);
        // Send while holding the epoch lock: an edit bumps the epoch before sending its
        // own events, so a stale page can never arrive after the edit's `PageChanged`.
        let epochs = shared.epochs.lock().unwrap();
        let sent = event.is_some_and(|event| epochs.get(&job.doc).copied().unwrap_or(0) == epoch && tx.send(event).is_ok());
        if sent {
            shared.ctx.request_repaint();
        }
        shared.finish(&cancel, sent.then_some(job));
        drop(epochs);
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

/// Build a `ColorImage` from tightly packed premultiplied RGBA pixels, reusing
/// the pixel buffer in place when possible so a full page is not copied.
fn color_image(size: [usize; 2], rgba: Vec<u32>) -> egui::ColorImage {
    let pixels: Vec<egui::Color32> = match bytemuck::allocation::try_cast_vec(rgba) {
        Ok(pixels) => pixels,
        Err((_, words)) => words
            .into_iter()
            .map(|px| {
                let [r, g, b, a] = px.to_ne_bytes();
                egui::Color32::from_rgba_premultiplied(r, g, b, a)
            })
            .collect(),
    };
    egui::ColorImage::new(size, pixels)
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
    fn color_image_conversion_preserves_premultiplied_bytes() {
        let size = [2, 2];
        let bytes = [0, 0, 0, 255, 200, 30, 30, 255, 10, 20, 30, 128, 255, 255, 255, 255];
        let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|px| u32::from_ne_bytes(*px)).collect();
        let ptr = words.as_ptr();
        let image = color_image(size, words);
        assert_eq!(image.pixels.as_ptr().cast::<u32>(), ptr, "pixels reuse the render buffer");
        let expected = egui::ColorImage::from_rgba_premultiplied(size, &bytes);
        assert_eq!(image.size, expected.size);
        assert_eq!(image.source_size, expected.source_size);
        assert_eq!(image.pixels, expected.pixels);
        let actual: Vec<u8> = image.pixels.iter().flat_map(|px| px.to_array()).collect();
        assert_eq!(actual, bytes);
    }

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
    fn finished_pages_render_again_only_when_asked_anew_or_edited() {
        let dir = std::env::temp_dir().join(format!("bookmark-worker-delivered-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.pdf");
        sample_pdf(&path);

        let w = Worker::spawn(egui::Context::default());
        w.open(1, path);
        wait_for_event(&w, |e| matches!(e, Event::Opened { .. }));
        let job = Job { doc: 1, page: 0, scale: 1.0, recolor: None, rotation: 0 };
        let rendered = |e: &Event| matches!(e, Event::Rendered { job: j, .. } if *j == job);
        let no_render_within = |w: &Worker, ms: u64| {
            let deadline = Instant::now() + Duration::from_millis(ms);
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                // The UI keeps asking every frame until it has picked the result up.
                w.want(vec![job]);
                if let Ok(ev) = w.events.recv_timeout(left.min(Duration::from_millis(20))) {
                    assert!(!rendered(&ev), "page rendered again while its result was pending");
                }
            }
        };

        w.want(vec![job]);
        wait_for_event(&w, rendered);
        no_render_within(&w, 300);

        // Dropped (scrolled away) and wanted again: renders anew.
        w.want(Vec::new());
        w.want(vec![job]);
        wait_for_event(&w, rendered);
        no_render_within(&w, 100);

        // An edit changes the page, so the same job renders again.
        w.edit(1, Edit::Ink { page: 0, strokes: vec![vec![(80.0, 80.0), (200.0, 120.0)]], color: [1.0, 0.0, 0.0], width: 2.0 });
        wait_for_event(&w, |e| matches!(e, Event::PageChanged { .. }));
        w.want(vec![job]);
        wait_for_event(&w, rendered);
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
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
