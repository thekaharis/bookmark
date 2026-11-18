//! `bm` — headless companion to the Bookmark viewer. Handy for scripting and
//! for testing the core engine without the GUI.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;
use bookmark_core::{merge, parse_ranges, split, Doc};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "bm", version, about = "Bookmark PDF tools")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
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
    /// Render every page once and report timings.
    Bench {
        file: PathBuf,
        #[arg(short, long, default_value_t = 2.0)]
        scale: f32,
        /// MuPDF resource cache size in MB (0 = MuPDF default of 256 MB).
        #[arg(short, long, default_value_t = 64)]
        cache_mb: usize,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Info { file } => {
            let m = Doc::open(&file)?.metadata()?;
            let rows = [
                ("Title", m.title.as_str()),
                ("Author", &m.author),
                ("Subject", &m.subject),
                ("Keywords", &m.keywords),
                ("Creator", &m.creator),
                ("Producer", &m.producer),
                ("Created", &m.creation_date),
                ("Modified", &m.mod_date),
                ("Format", &m.format),
                ("Encryption", &m.encryption),
            ];
            for (k, v) in rows.iter().filter(|(_, v)| !v.is_empty()) {
                println!("{k:<11} {v}");
            }
            println!("{:<11} {}", "Pages", m.page_count);
            println!("{:<11} {}", "Form", if m.has_form { "yes" } else { "no" });
        }
        Cmd::Toc { file } => {
            let toc = Doc::open(&file)?.outline()?;
            if toc.is_empty() {
                println!("(no outline)");
            }
            for item in toc {
                let target = item.page.map(|p| format!("p.{}", p + 1)).or(item.uri).unwrap_or_default();
                println!("{}{}  {}", "  ".repeat(item.depth), item.title, target);
            }
        }
        Cmd::Merge { output, inputs } => {
            let n = merge(&inputs, &output)?;
            println!("wrote {} ({n} pages)", output.display());
        }
        Cmd::Split { file, ranges, out_dir } => {
            let count = Doc::open(&file)?.page_count()?;
            let groups = parse_ranges(&ranges, count)?;
            std::fs::create_dir_all(&out_dir)?;
            for p in split(&file, &groups, &out_dir)? {
                println!("wrote {}", p.display());
            }
        }
        Cmd::Render { file, page, scale, output } => {
            let doc = Doc::open(&file)?;
            let t = Instant::now();
            let r = doc.render(page.saturating_sub(1), scale)?;
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let mut ppm = format!("P6\n{} {}\n255\n", r.width, r.height).into_bytes();
            ppm.extend_from_slice(&r.rgb);
            std::fs::write(&output, ppm)?;
            println!("rendered {}x{} in {ms:.1} ms -> {}", r.width, r.height, output.display());
        }
        Cmd::Bench { file, scale, cache_mb } => {
            if cache_mb > 0 {
                bookmark_core::set_thread_cache_limit(cache_mb << 20);
            }
            let t0 = Instant::now();
            let doc = Doc::open(&file)?;
            let sizes = doc.page_sizes()?;
            let open_ms = t0.elapsed().as_secs_f64() * 1e3;
            let mut times = Vec::with_capacity(sizes.len());
            for i in 0..sizes.len() {
                let t = Instant::now();
                let r = doc.render(i, scale)?;
                times.push(t.elapsed().as_secs_f64() * 1e3);
                drop(r);
            }
            times.sort_by(|a, b| a.total_cmp(b));
            let sum: f64 = times.iter().sum();
            let pct = |q: f64| times[((times.len() - 1) as f64 * q) as usize];
            println!("pages        {}", times.len());
            println!("open+sizes   {open_ms:.1} ms");
            println!("render total {sum:.0} ms  (scale {scale})");
            println!("per page     mean {:.1}  p50 {:.1}  p95 {:.1}  max {:.1} ms",
                sum / times.len() as f64, pct(0.5), pct(0.95), pct(1.0));
        }
    }
    Ok(())
}
