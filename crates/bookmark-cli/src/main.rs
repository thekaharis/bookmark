//! `bm` — headless companion to the Bookmark viewer. Handy for scripting and
//! for testing the core engine without the GUI.

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Result, bail};
use bookmark_core::{DEFAULT_CACHE_BYTES, Doc, merge, parse_ranges, split_with_password};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "bm", version, about = "Bookmark PDF tools")]
struct Cli {
    /// Password for an encrypted PDF.
    #[arg(long, global = true)]
    password: Option<String>,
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
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match run(cli.cmd, cli.password.as_deref(), &mut io::stdout().lock()) {
        // `bm toc big.pdf | head` closes the pipe early; that's not an error.
        Err(e) if e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) => Ok(()),
        other => other,
    }
}

fn run(cmd: Cmd, password: Option<&str>, out: &mut impl Write) -> Result<()> {
    match cmd {
        Cmd::Info { file } => {
            let m = Doc::open_with_password(&file, password)?.metadata()?;
            let size = format!("{:.1} MB", m.file_size as f64 / 1e6);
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
                ("Size", &size),
                ("Pages", &m.page_count.to_string()),
                ("Form", if m.has_form { "yes" } else { "no" }),
            ];
            for (k, v) in rows.iter().filter(|(_, v)| !v.is_empty()) {
                writeln!(out, "{k:<11} {v}")?;
            }
        }
        Cmd::Toc { file } => {
            let toc = Doc::open_with_password(&file, password)?.outline()?;
            if toc.is_empty() {
                writeln!(out, "(no outline)")?;
            }
            for item in toc {
                let target = item.page.map(|p| format!("p.{}", p + 1)).or(item.uri).unwrap_or_default();
                writeln!(out, "{}{}  {target}", "  ".repeat(item.depth), item.title)?;
            }
        }
        Cmd::Merge { output, inputs } => {
            let n = merge(&inputs, &output)?;
            writeln!(out, "wrote {} ({n} pages)", output.display())?;
        }
        Cmd::Split { file, ranges, out_dir } => {
            let groups = parse_ranges(&ranges, Doc::open_with_password(&file, password)?.page_count()?)?;
            std::fs::create_dir_all(&out_dir)?;
            for p in split_with_password(&file, &groups, &out_dir, password)? {
                writeln!(out, "wrote {}", p.display())?;
            }
        }
        Cmd::Rotate { file, degrees, pages, output } => {
            if degrees % 90 != 0 {
                bail!("--degrees must be a multiple of 90 (got {degrees})");
            }
            let count = Doc::open_with_password(&file, password)?.page_count()?;
            let pages: Option<Vec<usize>> = match pages {
                Some(spec) => Some(parse_ranges(&spec, count)?.into_iter().flatten().collect()),
                None => None,
            };
            let changed = bookmark_core::rotate_with_password(&file, pages.as_deref(), degrees, output.as_deref(), password)?;
            let target = output.as_deref().unwrap_or(&file);
            writeln!(out, "rotated {changed} page(s) in {}", target.display())?;
        }
        Cmd::Render { file, page, scale, output } => {
            let doc = Doc::open_with_password(&file, password)?;
            let t = Instant::now();
            let r = doc.render(page.saturating_sub(1), scale)?;
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let mut ppm = format!("P6\n{} {}\n255\n", r.width, r.height).into_bytes();
            ppm.extend(r.rgba.as_chunks::<4>().0.iter().flat_map(|px| &px[..3])); // PPM has no alpha
            std::fs::write(&output, ppm)?;
            writeln!(out, "rendered {}x{} in {ms:.1} ms -> {}", r.width, r.height, output.display())?;
        }
        Cmd::Bench { file, scale, cache_mb } => {
            if cache_mb > 0 {
                bookmark_core::set_thread_cache_limit(cache_mb << 20);
            }
            let t0 = Instant::now();
            let doc = Doc::open_with_password(&file, password)?;
            let pages = doc.page_sizes()?.len();
            let open_ms = t0.elapsed().as_secs_f64() * 1e3;
            if pages == 0 {
                bail!("{} has no pages", file.display());
            }
            let mut times: Vec<f64> = (0..pages)
                .map(|i| {
                    let t = Instant::now();
                    doc.render(i, scale).map(|_| t.elapsed().as_secs_f64() * 1e3)
                })
                .collect::<Result<_>>()?;
            times.sort_by(f64::total_cmp);
            let sum: f64 = times.iter().sum();
            let pct = |q: f64| times[((pages - 1) as f64 * q) as usize];
            writeln!(out, "pages        {pages}")?;
            writeln!(out, "open+sizes   {open_ms:.1} ms")?;
            writeln!(out, "render total {sum:.0} ms  (scale {scale}, cache {cache_mb} MB)")?;
            writeln!(
                out,
                "per page     mean {:.1}  p50 {:.1}  p95 {:.1}  max {:.1} ms",
                sum / pages as f64,
                pct(0.5),
                pct(0.95),
                pct(1.0)
            )?;
        }
    }
    Ok(())
}
