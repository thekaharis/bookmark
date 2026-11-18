//! The render thread.
//!
//! MuPDF documents can't cross threads, so one worker thread owns the open
//! document. The UI thread never blocks on it: it posts the list of pages it
//! currently wants (most important first) and picks up finished pages from a
//! channel. Posting a new list *replaces* the old one, so pages that scrolled
//! out of view before being rendered are simply never rendered.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use bookmark_core::{Doc, Metadata, OutlineItem, PageSize, RenderedPage};
use eframe::egui;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Job {
    /// Which opened document this job belongs to; stale jobs are dropped.
    pub doc_gen: u64,
    pub page: usize,
    /// Device pixels per PDF point.
    pub scale: f32,
}

#[allow(clippy::large_enum_variant)] // Opened is sent once per document
pub enum Event {
    Opened { doc_gen: u64, path: PathBuf, sizes: Vec<PageSize>, outline: Vec<OutlineItem>, meta: Metadata },
    Rendered { job: Job, page: RenderedPage },
    Failed(String),
}

#[derive(Default)]
struct Inbox {
    open: Option<PathBuf>,
    jobs: Vec<Job>,
    quit: bool,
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

    pub fn open(&self, path: PathBuf) {
        let (lock, cv) = &*self.inbox;
        let mut inbox = lock.lock().unwrap();
        inbox.open = Some(path);
        inbox.jobs.clear();
        cv.notify_one();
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
        {
            let (lock, cv) = &*self.inbox;
            lock.lock().unwrap().quit = true;
            cv.notify_one();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run(inbox: Arc<(Mutex<Inbox>, Condvar)>, tx: Sender<Event>, ctx: egui::Context) {
    bookmark_core::set_thread_cache_limit(bookmark_core::DEFAULT_CACHE_BYTES);

    let mut doc: Option<Doc> = None;
    let mut doc_gen = 0u64;
    let (lock, cv) = &*inbox;

    loop {
        // Wait for something to do.
        let (open, job) = {
            let mut g = cv
                .wait_while(lock.lock().unwrap(), |i| !i.quit && i.open.is_none() && i.jobs.is_empty())
                .unwrap();
            if g.quit {
                return;
            }
            match g.open.take() {
                Some(p) => (Some(p), None),
                None => (None, Some(g.jobs.remove(0))),
            }
        };

        let event = if let Some(path) = open {
            doc = None; // free the previous document before loading the next
            match load(&path) {
                Ok((d, sizes, outline, meta)) => {
                    doc_gen += 1;
                    doc = Some(d);
                    Event::Opened { doc_gen, path, sizes, outline, meta }
                }
                Err(e) => Event::Failed(format!("{e:#}")),
            }
        } else {
            let job = job.unwrap();
            match &doc {
                Some(d) if job.doc_gen == doc_gen => match d.render(job.page, job.scale) {
                    Ok(page) => Event::Rendered { job, page },
                    Err(e) => Event::Failed(format!("page {}: {e:#}", job.page + 1)),
                },
                _ => continue, // stale job from a previous document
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
