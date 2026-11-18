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

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use bookmark_core::{Doc, Metadata, OutlineItem, PageSize};
use eframe::egui;

/// Identifies an open document. Assigned by the UI, one per tab.
pub type DocId = u64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Job {
    pub doc: DocId,
    pub page: usize,
    /// Device pixels per PDF point.
    pub scale: f32,
}

#[allow(clippy::large_enum_variant)] // Opened is sent once per document
pub enum Event {
    Opened { doc: DocId, sizes: Vec<PageSize>, outline: Vec<OutlineItem>, meta: Metadata },
    OpenFailed { doc: DocId, error: String },
    /// Ready to upload: built here so the UI thread never touches pixels.
    Rendered { job: Job, image: egui::ColorImage },
    RenderFailed { job: Job, error: String },
}

#[derive(Default)]
struct Inbox {
    open: Vec<(DocId, PathBuf)>,
    close: Vec<DocId>,
    jobs: Vec<Job>,
    quit: bool,
}

impl Inbox {
    fn idle(&self) -> bool {
        self.open.is_empty() && self.close.is_empty() && self.jobs.is_empty()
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
        });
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
    Open(DocId, PathBuf),
    Render(Job),
}

fn run(inbox: Arc<(Mutex<Inbox>, Condvar)>, tx: Sender<Event>, ctx: egui::Context) {
    bookmark_core::set_thread_cache_limit(bookmark_core::DEFAULT_CACHE_BYTES);

    let mut docs: HashMap<DocId, Doc> = HashMap::new();
    let (lock, cv) = &*inbox;

    loop {
        // Priority: free memory first, then open (so tabs appear quickly), then render.
        let task = {
            let mut g = cv.wait_while(lock.lock().unwrap(), |i| !i.quit && i.idle()).unwrap();
            if g.quit {
                return;
            }
            if !g.close.is_empty() {
                Task::Close(std::mem::take(&mut g.close))
            } else if !g.open.is_empty() {
                let (d, p) = g.open.remove(0);
                Task::Open(d, p)
            } else {
                Task::Render(g.jobs.remove(0))
            }
        };

        let event = match task {
            Task::Close(ids) => {
                for id in ids {
                    docs.remove(&id);
                }
                continue;
            }
            Task::Open(doc, path) => match load(&path) {
                Ok((d, sizes, outline, meta)) => {
                    docs.insert(doc, d);
                    Event::Opened { doc, sizes, outline, meta }
                }
                Err(e) => Event::OpenFailed { doc, error: format!("{e:#}") },
            },
            Task::Render(job) => {
                let Some(d) = docs.get(&job.doc) else { continue };
                match d.render(job.page, job.scale) {
                    Ok(r) => {
                        let size = [r.width as usize, r.height as usize];
                        Event::Rendered { job, image: egui::ColorImage::from_rgba_premultiplied(size, &r.rgba) }
                    }
                    Err(e) => Event::RenderFailed { job, error: format!("{e:#}") },
                }
            }
        };

        if tx.send(event).is_err() {
            return; // UI is gone
        }
        ctx.request_repaint();
    }
}

fn load(path: &PathBuf) -> anyhow::Result<(Doc, Vec<PageSize>, Vec<OutlineItem>, Metadata)> {
    let doc = Doc::open(path)?;
    let sizes = doc.page_sizes()?;
    let outline = doc.outline().unwrap_or_default();
    let meta = doc.metadata()?;
    Ok((doc, sizes, outline, meta))
}
