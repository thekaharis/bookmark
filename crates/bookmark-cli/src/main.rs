//! `bm` — headless companion to the Bookmark viewer.
//! Handy for scripting and for exercising `bookmark-core` without the GUI.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Result, bail};
use bookmark_core::{DEFAULT_CACHE_BYTES, Doc, merge, parse_ranges, rotate_with_password, split_with_password};
use clap::{Parser, Subcommand};

#[global_allocator]
static ALLOC: bookmark_core::bigalloc::PoolAllocator = bookmark_core::bigalloc::PoolAllocator;

#[derive(Parser)]
#[command(name = "bm", version, about = "Bookmark PDF tools")]
struct Cli {
    /// Password for an encrypted PDF.
    #[arg(long, global = true)]
    password: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show document metadata.
    Info { file: PathBuf },
    /// Print the table of contents (chapters / bookmarks).
    Toc { file: PathBuf },
    /// Merge several PDFs into one, in the given order.
    Merge {
        #[arg(short, long)]
        output: PathBuf,
        #[arg(required = true, num_args = 2..)]
        inputs: Vec<PathBuf>,
    },
    /// Split a PDF. Ranges: "1-3;4;5-end" (one file per ;-group) or "each".
    Split {
        file: PathBuf,
        #[arg(short, long, default_value = "each")]
        ranges: String,
        #[arg(short, long, default_value = ".")]
        out_dir: PathBuf,
    },
    /// Render one page to a PPM image (debugging aid).
    Render {
        file: PathBuf,
        #[arg(short, long, default_value_t = 1)]
        page: usize,
        #[arg(short, long, default_value_t = 2.0)]
        scale: f32,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Rotate pages clockwise. `--pages` accepts the same ranges as `split`;
    /// without it every page turns. Saves in place, or to `--output`.
    Rotate {
        file: PathBuf,
        #[arg(short, long, allow_hyphen_values = true)]
        degrees: i32,
        #[arg(short, long)]
        pages: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Render every page once and report timings.
    Bench {
        file: PathBuf,
        #[arg(short, long, default_value_t = 2.0)]
        scale: f32,
        /// MuPDF resource cache in MB, as the viewer uses (0 = MuPDF's default, 256 MB).
        #[arg(short, long, default_value_t = DEFAULT_CACHE_BYTES >> 20)]
        cache_mb: usize,
        /// Rasterize on this many threads, with pages recorded on one thread as the viewer does.
        #[arg(short, long, default_value_t = 1)]
        threads: usize,
    },
}

fn main() -> Result<()> {
    bookmark_core::bigalloc::install_for_mupdf();
    let cli = Cli::parse();
    match run(cli.command, cli.password.as_deref(), &mut io::stdout().lock()) {
        // `bm toc big.pdf | head` closes the pipe early; treat that as normal exit.
        Err(err) if err.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) => Ok(()),
        other => other,
    }
}

fn run(command: Command, password: Option<&str>, out: &mut impl Write) -> Result<()> {
    match command {
        Command::Info { file } => cmd_info(&file, password, out),
        Command::Toc { file } => cmd_toc(&file, password, out),
        Command::Merge { output, inputs } => cmd_merge(&inputs, &output, out),
        Command::Split { file, ranges, out_dir } => cmd_split(&file, &ranges, &out_dir, password, out),
        Command::Rotate { file, degrees, pages, output } => {
            cmd_rotate(&file, degrees, pages.as_deref(), output.as_deref(), password, out)
        }
        Command::Render { file, page, scale, output } => cmd_render(&file, page, scale, &output, password, out),
        Command::Bench { file, scale, cache_mb, threads } => cmd_bench(&file, scale, cache_mb, threads, password, out),
    }
}

fn cmd_info(file: &Path, password: Option<&str>, out: &mut impl Write) -> Result<()> {
    let meta = Doc::open_with_password(file, password)?.metadata()?;
    let size = format!("{:.1} MB", meta.file_size as f64 / 1e6);
    let pages = meta.page_count.to_string();
    let rows = [
        ("Title", meta.title.as_str()),
        ("Author", &meta.author),
        ("Subject", &meta.subject),
        ("Keywords", &meta.keywords),
        ("Creator", &meta.creator),
        ("Producer", &meta.producer),
        ("Created", &meta.creation_date),
        ("Modified", &meta.mod_date),
        ("Format", &meta.format),
        ("Encryption", &meta.encryption),
        ("Size", &size),
        ("Pages", &pages),
        ("Form", if meta.has_form { "yes" } else { "no" }),
    ];
    for (label, value) in rows.iter().filter(|(_, value)| !value.is_empty()) {
        writeln!(out, "{label:<11} {value}")?;
    }
    Ok(())
}

fn cmd_toc(file: &Path, password: Option<&str>, out: &mut impl Write) -> Result<()> {
    let outline = Doc::open_with_password(file, password)?.outline()?;
    if outline.is_empty() {
        writeln!(out, "(no outline)")?;
        return Ok(());
    }
    for item in outline {
        let target = item.page.map(|p| format!("p.{}", p + 1)).or(item.uri).unwrap_or_default();
        writeln!(out, "{}{}  {target}", "  ".repeat(item.depth), item.title)?;
    }
    Ok(())
}

fn cmd_merge(inputs: &[PathBuf], output: &Path, out: &mut impl Write) -> Result<()> {
    let page_count = merge(inputs, output)?;
    writeln!(out, "wrote {} ({page_count} pages)", output.display())?;
    Ok(())
}

fn cmd_split(file: &Path, ranges: &str, out_dir: &Path, password: Option<&str>, out: &mut impl Write) -> Result<()> {
    let page_count = Doc::open_with_password(file, password)?.page_count()?;
    let groups = parse_ranges(ranges, page_count)?;
    std::fs::create_dir_all(out_dir)?;
    for written_path in split_with_password(file, &groups, out_dir, password)? {
        writeln!(out, "wrote {}", written_path.display())?;
    }
    Ok(())
}

fn cmd_rotate(
    file: &Path,
    degrees: i32,
    pages_spec: Option<&str>,
    output: Option<&Path>,
    password: Option<&str>,
    out: &mut impl Write,
) -> Result<()> {
    if degrees % 90 != 0 {
        bail!("--degrees must be a multiple of 90 (got {degrees})");
    }
    let page_count = Doc::open_with_password(file, password)?.page_count()?;
    let pages: Option<Vec<usize>> = match pages_spec {
        Some(spec) => Some(parse_ranges(spec, page_count)?.into_iter().flatten().collect()),
        None => None,
    };
    let changed = rotate_with_password(file, pages.as_deref(), degrees, output, password)?;
    let target = output.unwrap_or(file);
    writeln!(out, "rotated {changed} page(s) in {}", target.display())?;
    Ok(())
}

fn cmd_render(file: &Path, page: usize, scale: f32, output: &Path, password: Option<&str>, out: &mut impl Write) -> Result<()> {
    let doc = Doc::open_with_password(file, password)?;
    let started = Instant::now();
    let rendered = doc.render(page.saturating_sub(1), scale)?;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1e3;

    // Binary PPM (P6) stores RGB without alpha.
    let mut ppm = format!("P6\n{} {}\n255\n", rendered.width, rendered.height).into_bytes();
    ppm.extend(rendered.rgba.iter().flat_map(|px| {
        let [r, g, b, _] = px.to_ne_bytes();
        [r, g, b]
    }));
    std::fs::write(output, ppm)?;
    writeln!(out, "rendered {}x{} in {elapsed_ms:.1} ms -> {}", rendered.width, rendered.height, output.display())?;
    Ok(())
}

/// Record each page's display list on this thread and rasterize them on `threads`
/// threads, keeping at most one page queued per thread like the viewer. Returns
/// each page's time from being recorded to being rasterized.
fn bench_parallel(doc: &Doc, page_count: usize, scale: f32, threads: usize) -> Result<Vec<f64>> {
    use std::sync::mpsc;
    let (tasks, queue) = mpsc::sync_channel::<(bookmark_core::RenderPlan, Instant)>(0);
    let queue = std::sync::Mutex::new(queue);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| -> Result<Vec<f64>> {
                    let cancel = bookmark_core::RenderCancel::new()?;
                    let mut times = Vec::new();
                    loop {
                        let Ok((plan, recorded)) = queue.lock().unwrap().recv() else { return Ok(times) };
                        plan.render(&cancel)?;
                        times.push(recorded.elapsed().as_secs_f64() * 1e3);
                    }
                })
            })
            .collect();
        for page in 0..page_count {
            let started = Instant::now();
            let plan = doc.render_plan(page, scale, 0)?;
            if tasks.send((plan, started)).is_err() {
                break;
            }
        }
        drop(tasks);
        let mut times = Vec::with_capacity(page_count);
        for worker in workers {
            times.extend(worker.join().expect("render thread panicked")?);
        }
        Ok(times)
    })
}

fn cmd_bench(
    file: &Path,
    scale: f32,
    cache_mb: usize,
    threads: usize,
    password: Option<&str>,
    out: &mut impl Write,
) -> Result<()> {
    if cache_mb > 0 {
        if threads > 1 {
            bookmark_core::set_shared_cache_limit(cache_mb << 20);
        } else {
            bookmark_core::set_thread_cache_limit(cache_mb << 20);
        }
    }
    let open_started = Instant::now();
    let doc = Doc::open_with_password(file, password)?;
    let page_count = doc.page_sizes()?.len();
    let open_ms = open_started.elapsed().as_secs_f64() * 1e3;
    if page_count == 0 {
        bail!("{} has no pages", file.display());
    }

    let started = Instant::now();
    let mut page_times_ms = if threads > 1 {
        bench_parallel(&doc, page_count, scale, threads)?
    } else {
        (0..page_count)
            .map(|page| {
                let started = Instant::now();
                doc.render(page, scale).map(|_| started.elapsed().as_secs_f64() * 1e3)
            })
            .collect::<Result<_>>()?
    };
    let wall_ms = started.elapsed().as_secs_f64() * 1e3;
    page_times_ms.sort_by(f64::total_cmp);

    let total_ms: f64 = page_times_ms.iter().sum();
    let percentile = |fraction: f64| page_times_ms[((page_count - 1) as f64 * fraction) as usize];
    writeln!(out, "pages        {page_count}")?;
    writeln!(out, "open+sizes   {open_ms:.1} ms")?;
    writeln!(out, "render total {total_ms:.0} ms  (scale {scale}, cache {cache_mb} MB)")?;
    writeln!(
        out,
        "wall         {wall_ms:.0} ms on {threads} thread(s), {:.1} pages/s",
        page_count as f64 / (wall_ms / 1e3)
    )?;
    writeln!(
        out,
        "per page     mean {:.1}  p50 {:.1}  p95 {:.1}  max {:.1} ms",
        total_ms / page_count as f64,
        percentile(0.5),
        percentile(0.95),
        percentile(1.0)
    )?;
    Ok(())
}
