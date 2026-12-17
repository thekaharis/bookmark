//! bookmark-core: the engine layer of Bookmark.
//!
//! Everything that touches MuPDF lives here, behind a small Rust API, so the GUI
//! and CLI never deal with FFI types directly. If the engine is ever swapped,
//! only this crate changes.
//!
//! Threading note: MuPDF documents are bound to the thread that opened them
//! (the `mupdf` crate keeps a thread-local fz_context). `Doc` is therefore
//! `!Send`; the GUI owns one on a dedicated render thread and talks to it
//! through channels.

pub mod bigalloc;
mod cache;
mod doc;
mod ffi;
mod forms;
mod fs_util;
mod links;
mod markup;
pub mod ops;
mod print;
mod render;
mod rotate;
mod text;

pub use cache::{DEFAULT_CACHE_BYTES, set_shared_cache_limit, set_thread_cache_limit};

pub use doc::{Doc, Metadata, OutlineItem, PageSize, PasswordRequired, RenderedPage, WrongPassword};
pub use forms::{Field, FieldKind};
pub use fs_util::same_file;
pub use links::{Link, LinkTarget};
pub use markup::{Annot, AnnotKind, PageInfo, Point, Quad, SaveReport, quad_bounds};
pub use ops::{merge, parse_ranges, rotate, rotate_with_password, split, split_with_password, PageRanges};
pub use render::{RenderCancel, RenderPlan};
pub use rotate::normalize_rotation;
pub use text::{Hit, Snap, TextSelection};
