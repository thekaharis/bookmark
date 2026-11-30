//! Printing: printer discovery, the Print dialog, and submitting a print-ready
//! PDF to the platform's print spooler.
//!
//! Blocking operations (printer discovery, `lp`, PowerShell) run off the UI thread.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use anyhow::{Context, Result};
use eframe::egui::{self, Align, CursorIcon, Key, Layout, RichText, Sense, Stroke, TextEdit, Ui, vec2};

use crate::icons;
use crate::theme::{self, Palette};
use crate::widgets;

// ------------------------------------------------------------------ options

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageMode {
    #[default]
    All,
    Current,
    Range,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Duplex {
    #[default]
    Off,
    LongEdge,
    ShortEdge,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

#[derive(Clone, Debug)]
pub struct PrintOptions {
    /// `None` uses the operating system's default printer.
    pub printer: Option<String>,
    pub page_mode: PageMode,
    pub range_text: String,
    /// Number of copies (`1..=99`).
    pub copies: u32,
    pub duplex: Duplex,
    pub fit_to_page: bool,
    pub orientation: Orientation,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self {
            printer: None,
            page_mode: PageMode::All,
            range_text: String::new(),
            copies: 1,
            duplex: Duplex::Off,
            fit_to_page: true,
            orientation: Orientation::Auto,
        }
    }
}

impl PrintOptions {
    /// Resolve selected zero-based pages (`None` = whole document).
    pub fn pages(&self, page_count: usize, current_page: usize) -> Result<Option<Vec<usize>>, String> {
        match self.page_mode {
            PageMode::All => Ok(None),
            PageMode::Current => Ok(Some(vec![current_page.min(page_count.saturating_sub(1))])),
            PageMode::Range => flatten_ranges(&self.range_text, page_count).map(Some),
        }
    }
}

/// Parse a page spec (`1-3, 7`) and flatten its groups into zero-based page indices.
pub fn flatten_ranges(spec: &str, page_count: usize) -> Result<Vec<usize>, String> {
    let groups = bookmark_core::parse_ranges(spec, page_count).map_err(|err| err.to_string())?;
    Ok(groups.into_iter().flatten().collect())
}

/// Confirmed print job returned by [`PrintDialog::show`].
#[derive(Clone, Debug)]
pub struct PrintRequest {
    pub pages: Option<Vec<usize>>,
    pub options: PrintOptions,
    pub job_title: String,
}

/// Metadata about the active document shown in the Print dialog.
#[derive(Clone, Debug)]
pub struct PrintTarget {
    pub name: String,
    pub page_count: usize,
    pub current_page: usize,
}

// ------------------------------------------------------------------ printers

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrinterList {
    pub printers: Vec<String>,
    pub default: Option<String>,
}

/// Parse `lpstat -a`: one printer per line, starting with its queue name.
pub fn parse_lpstat_printers(output: &str) -> Vec<String> {
    let mut printers: Vec<String> = Vec::new();
    for line in output.lines() {
        let Some(name) = line.split_whitespace().next() else { continue };
        if !printers.iter().any(|existing| existing == name) {
            printers.push(name.to_owned());
        }
    }
    printers
}

/// Parse `lpstat -d`: `system default destination: Office` (or `no system default destination`).
pub fn parse_lpstat_default(output: &str) -> Option<String> {
    for line in output.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        if !key.to_ascii_lowercase().contains("default") {
            continue;
        }
        let value = value.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("none") {
            continue;
        }
        return Some(value.to_owned());
    }
    None
}

/// Run a command and return non-empty stdout, or `None` if unavailable.
fn run_capture(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    (!stdout.trim().is_empty()).then_some(stdout)
}

/// Discover configured printers on the current platform (never fails).
pub fn discover_printers() -> PrinterList {
    #[cfg(unix)]
    {
        let printers = run_capture("lpstat", &["-a"]).map(|s| parse_lpstat_printers(&s)).unwrap_or_default();
        let default = run_capture("lpstat", &["-d"]).and_then(|s| parse_lpstat_default(&s));
        PrinterList { printers, default }
    }
    #[cfg(windows)]
    {
        let printers = run_capture(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", "Get-Printer | Select-Object -ExpandProperty Name"],
        )
        .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default();
        let default = run_capture(
            "powershell",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Get-CimInstance Win32_Printer | Where-Object Default | Select-Object -First 1).Name",
            ],
        )
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
        PrinterList { printers, default }
    }
    #[cfg(not(any(unix, windows)))]
    {
        PrinterList::default()
    }
}

// ------------------------------------------------------------ job submission

/// Build a non-empty, single-line print job title (replacing control characters with spaces).
pub fn sanitized_job_title(pdf_path: &Path, job_title: &str) -> String {
    let cleaned: String = job_title.chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        pdf_path.file_stem().map_or_else(|| "Bookmark print job".to_owned(), |s| s.to_string_lossy().into_owned())
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// Build `lp` arguments ending with `--` and `pdf_path`.
pub fn build_lp_args(pdf_path: &Path, options: &PrintOptions, job_title: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    if let Some(printer) = &options.printer {
        args.push("-d".into());
        args.push(printer.into());
    }
    let copies = options.copies.clamp(1, 99);
    if copies > 1 {
        args.push("-n".into());
        args.push(copies.to_string().into());
    }
    args.push("-t".into());
    args.push(sanitized_job_title(pdf_path, job_title).into());

    let sides_opt = match options.duplex {
        Duplex::Off => "sides=one-sided",
        Duplex::LongEdge => "sides=two-sided-long-edge",
        Duplex::ShortEdge => "sides=two-sided-short-edge",
    };
    args.push("-o".into());
    args.push(sides_opt.into());

    if options.fit_to_page {
        args.push("-o".into());
        args.push("fit-to-page".into());
    }
    if let Some(ipp_orientation) = match options.orientation {
        Orientation::Auto => None,
        Orientation::Portrait => Some("3"),
        Orientation::Landscape => Some("4"),
    } {
        args.push("-o".into());
        args.push(format!("orientation-requested={ipp_orientation}").into());
    }
    args.push("--".into());
    args.push(pdf_path.as_os_str().to_owned());
    args
}

fn friendly_status(page_count: Option<usize>, printer: Option<&str>) -> String {
    let subject = match page_count {
        Some(1) => "1 page".to_owned(),
        Some(n) => format!("{n} pages"),
        None => "the document".to_owned(),
    };
    format!("Sent {subject} to {}", printer.unwrap_or("the default printer"))
}

/// Submit `pdf_path` to the OS print spooler and clean up temporary files where safe.
///
/// On Unix, `lp` copies the PDF into its spool before exiting, so we delete the
/// temporary file immediately. On Windows, the shell Print verb reads asynchronously,
/// so the temp file is left in the temp directory.
pub fn submit_print_job(pdf_path: &Path, options: &PrintOptions, job_title: &str) -> Result<String> {
    let page_count = bookmark_core::Doc::open(pdf_path).ok().and_then(|doc| doc.page_count().ok());
    let printer = options.printer.clone();

    #[cfg(unix)]
    {
        let args = build_lp_args(pdf_path, options, job_title);
        let output = std::process::Command::new("lp").args(&args).output().context("running lp")?;
        let _ = std::fs::remove_file(pdf_path);
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            anyhow::bail!(if stderr.is_empty() { format!("lp exited with {}", output.status) } else { stderr });
        }
        Ok(friendly_status(page_count, printer.as_deref()))
    }

    #[cfg(windows)]
    {
        let script = match &printer {
            Some(name) => format!("Start-Process -FilePath {} -Verb PrintTo -ArgumentList {}", ps_quote_path(pdf_path), ps_quote(name)),
            None => format!("Start-Process -FilePath {} -Verb Print", ps_quote_path(pdf_path)),
        };
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .context("running PowerShell")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            anyhow::bail!(if stderr.is_empty() { format!("PowerShell exited with {}", output.status) } else { stderr });
        }
        Ok(friendly_status(page_count, printer.as_deref()))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (job_title, printer);
        anyhow::bail!("printing is not supported on this platform")
    }
}

/// Allocate a unique temporary PDF path for one print job.
pub fn temp_pdf_path(request_id: u64) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("bookmark-print-{}-{nanos}-{request_id}.pdf", std::process::id()))
}

#[cfg(windows)]
fn ps_quote_path(path: &Path) -> String {
    ps_quote(&path.to_string_lossy())
}

#[cfg(windows)]
fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

// -------------------------------------------------------------------- dialog

#[derive(Default)]
enum PrinterState {
    #[default]
    Unknown,
    Discovering,
    Ready(PrinterList),
}

#[derive(Default)]
pub struct PrintDialog {
    pub open: bool,
    pub options: PrintOptions,
    printers: PrinterState,
    discovery_rx: Option<Receiver<PrinterList>>,
    /// Focus the range text input on the frame after switching to `PageMode::Range`.
    focus_range: bool,
}

impl PrintDialog {
    /// Open the dialog and refresh the printer list on a background thread.
    pub fn begin(&mut self, ctx: &egui::Context) {
        self.open = true;
        self.discovery_rx = None;
        self.start_discovery(ctx);
    }

    fn start_discovery(&mut self, ctx: &egui::Context) {
        if self.discovery_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(discover_printers());
            ctx.request_repaint();
        });
        self.discovery_rx = Some(rx);
        self.printers = PrinterState::Discovering;
    }

    fn poll_discovery(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.discovery_rx else { return };
        match rx.try_recv() {
            Ok(list) => {
                // Clear selection if the previously chosen printer disappeared.
                if let Some(selected) = &self.options.printer
                    && !list.printers.contains(selected)
                {
                    self.options.printer = None;
                }
                self.printers = PrinterState::Ready(list);
                self.discovery_rx = None;
                ctx.request_repaint();
            }
            Err(TryRecvError::Empty) => ctx.request_repaint(),
            Err(TryRecvError::Disconnected) => {
                self.printers = PrinterState::Ready(PrinterList::default());
                self.discovery_rx = None;
            }
        }
    }

    /// Show the Print modal. Returns a [`PrintRequest`] once confirmed.
    pub fn show(&mut self, ctx: &egui::Context, target: Option<PrintTarget>) -> Option<PrintRequest> {
        if !self.open {
            return None;
        }
        let Some(target) = target else {
            self.open = false;
            return None;
        };
        self.poll_discovery(ctx);

        let pages_label = if target.page_count == 1 { "1 page".to_owned() } else { format!("{} pages", target.page_count) };
        let subtitle = format!("{} · {pages_label}", target.name);

        let mut request = None;
        let should_close = widgets::titled_modal(ctx, "print", "Print", &subtitle, 460.0, 18, |ui, p| {
            self.draw_printer_section(ui, p);
            let parsed_pages = self.draw_pages_section(ui, p, &target);
            self.draw_options_section(ui, p);
            self.draw_footer(ui, &target, &parsed_pages, &mut request)
        });

        if should_close {
            self.open = false;
        }
        request
    }

    fn draw_printer_section(&mut self, ui: &mut Ui, p: &Palette) {
        let (printers, default_printer, discovering) = match &self.printers {
            PrinterState::Ready(list) => (list.printers.clone(), list.default.clone(), false),
            _ => (Vec::new(), None, true),
        };

        widgets::section_heading(ui, p, "Printer");
        ui.add_space(4.0);
        widgets::inset_well(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical().max_height(132.0).auto_shrink([false, true]).show(ui, |ui| {
                let default_label = match &default_printer {
                    Some(name) => format!("System default ({name})"),
                    None => "System default".to_owned(),
                };
                if printer_choice_row(ui, p, &default_label, self.options.printer.is_none()) {
                    self.options.printer = None;
                }
                if discovering {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        icons::spinner(ui.painter(), r.center(), 6.5, ui.input(|i| i.time), p.muted);
                        ui.label(RichText::new("Looking for printers…").font(theme::mono(11.5)).color(p.muted));
                        ui.ctx().request_repaint();
                    });
                    ui.add_space(4.0);
                }
                for name in &printers {
                    if printer_choice_row(ui, p, name, self.options.printer.as_deref() == Some(name.as_str())) {
                        self.options.printer = Some(name.clone());
                    }
                }
                if !discovering && printers.is_empty() {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("No printers configured; jobs go to the system default.")
                                .font(theme::mono(11.0))
                                .color(p.faint),
                        );
                    });
                    ui.add_space(4.0);
                }
            });
        });
    }

    fn draw_pages_section(&mut self, ui: &mut Ui, p: &Palette, target: &PrintTarget) -> Result<Option<Vec<usize>>, String> {
        ui.add_space(12.0);
        widgets::section_heading(ui, p, "Pages");
        ui.add_space(4.0);

        let prev_mode = self.options.page_mode;
        let current_label = format!("Current (p. {})", (target.current_page + 1).min(target.page_count.max(1)));
        ui.push_id("print-pages", |ui| {
            widgets::segmented(
                ui,
                &mut self.options.page_mode,
                &[(PageMode::All, "All"), (PageMode::Current, current_label.as_str()), (PageMode::Range, "Range")],
            );
        });
        if self.options.page_mode != prev_mode && self.options.page_mode == PageMode::Range {
            self.focus_range = true;
        }
        if self.options.page_mode == PageMode::Range {
            ui.add_space(6.0);
            let should_focus = std::mem::take(&mut self.focus_range);
            let field = widgets::inset_well(p).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                ui.add(
                    TextEdit::singleline(&mut self.options.range_text)
                        .hint_text(RichText::new("1-3, 7, 10-end").color(p.faint))
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY),
                )
            });
            if should_focus {
                field.inner.request_focus();
            }
        }

        // Parse after drawing the range box so the page count updates live.
        let parsed = self.options.pages(target.page_count, target.current_page);
        if self.options.page_mode == PageMode::Range {
            ui.add_space(4.0);
            match &parsed {
                Ok(Some(pages)) => {
                    let count = pages.len();
                    ui.label(RichText::new(format!("{count} page{}", if count == 1 { "" } else { "s" })).font(theme::mono(11.0)).color(p.muted));
                }
                Ok(None) => {}
                Err(err) => {
                    ui.label(RichText::new(err).font(theme::mono(11.0)).color(p.danger));
                }
            }
        } else if self.options.page_mode == PageMode::Current {
            ui.add_space(4.0);
            ui.label(RichText::new("1 page").font(theme::mono(11.0)).color(p.muted));
        }
        parsed
    }

    fn draw_options_section(&mut self, ui: &mut Ui, p: &Palette) {
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Copies").color(p.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut copies = self.options.copies.clamp(1, 99) as f32;
                if widgets::stepper(ui, &mut copies, 1.0, 1.0..=99.0, |v| format!("{}", v.round() as u32)) {
                    self.options.copies = copies.round() as u32;
                }
            });
        });

        ui.add_space(10.0);
        ui.label(RichText::new("Two-sided").color(p.text));
        ui.add_space(4.0);
        ui.push_id("print-duplex", |ui| {
            widgets::segmented(
                ui,
                &mut self.options.duplex,
                &[(Duplex::Off, "Off"), (Duplex::LongEdge, "Long edge"), (Duplex::ShortEdge, "Short edge")],
            );
        });

        ui.add_space(10.0);
        ui.label(RichText::new("Orientation").color(p.text));
        ui.add_space(4.0);
        ui.push_id("print-orientation", |ui| {
            widgets::segmented(
                ui,
                &mut self.options.orientation,
                &[(Orientation::Auto, "Auto"), (Orientation::Portrait, "Portrait"), (Orientation::Landscape, "Landscape")],
            );
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Fit to page").color(p.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                widgets::toggle(ui, &mut self.options.fit_to_page);
            });
        });
    }

    fn draw_footer(
        &self,
        ui: &mut Ui,
        target: &PrintTarget,
        parsed_pages: &Result<Option<Vec<usize>>, String>,
        request: &mut Option<PrintRequest>,
    ) -> bool {
        ui.add_space(18.0);
        let valid = parsed_pages.is_ok();
        let enter_pressed = ui.input(|i| i.key_pressed(Key::Enter));
        let mut close = false;

        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let print_clicked = ui.add_enabled_ui(valid, |ui| widgets::button(ui, "Print", true)).inner.clicked();
                if (print_clicked || (enter_pressed && valid))
                    && let Ok(pages) = parsed_pages
                {
                    let job_title = Path::new(&target.name)
                        .file_stem()
                        .map_or_else(|| target.name.clone(), |s| s.to_string_lossy().into_owned());
                    *request = Some(PrintRequest { pages: pages.clone(), options: self.options.clone(), job_title });
                    close = true;
                }
                if widgets::button(ui, "Cancel", false).clicked() {
                    close = true;
                }
            });
        });
        close
    }
}

/// Selectable radio row in the printer list. Returns `true` when clicked.
fn printer_choice_row(ui: &mut Ui, p: &Palette, label: &str, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if selected {
        ui.painter().rect_filled(rect, p.radius(6), p.selected);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, p.radius(6), p.hover);
    }
    let left = rect.min.x + 8.0;
    let dot_center = egui::pos2(left + 5.0, rect.center().y);
    ui.painter().circle_stroke(dot_center, 4.5, Stroke::new(1.0, if selected { p.accent } else { p.border }));
    if selected {
        ui.painter().circle_filled(dot_center, 2.2, p.accent);
    }
    let color = if selected || resp.hovered() { p.text } else { p.muted };
    let font = if selected { theme::medium(12.0) } else { theme::mono(12.0) };
    let galley = ui.painter().layout(label.to_owned(), font, color, rect.width() - 32.0);
    ui.painter().galley(egui::pos2(left + 18.0, rect.center().y - galley.size().y / 2.0), galley, color);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lpstat_printers_take_the_first_token() {
        let text = "Office_Laser accepting requests since Mon 01 Jan 2026 09:00:00 AM\n\nLab accepting requests since Mon 01 Jan 2026 09:00:00 AM\nOffice_Laser accepting requests since Mon 01 Jan 2026 10:00:00 AM\n";
        assert_eq!(parse_lpstat_printers(text), vec!["Office_Laser".to_owned(), "Lab".to_owned()]);
        assert!(parse_lpstat_printers("").is_empty());
        assert!(parse_lpstat_printers("   \n\t\n").is_empty());
    }

    #[test]
    fn lpstat_default_is_after_the_colon() {
        assert_eq!(parse_lpstat_default("system default destination: Office_Laser\n"), Some("Office_Laser".to_owned()));
        assert_eq!(parse_lpstat_default("no system default destination\n"), None);
        assert_eq!(parse_lpstat_default("system default destination: \n"), None);
        assert_eq!(parse_lpstat_default(""), None);
    }

    fn opts() -> PrintOptions {
        PrintOptions::default()
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn lp_args_cover_every_option() {
        let path = Path::new("/tmp/job-42.pdf");
        let full = PrintOptions {
            printer: Some("Office".into()),
            copies: 3,
            duplex: Duplex::LongEdge,
            fit_to_page: true,
            orientation: Orientation::Landscape,
            ..opts()
        };
        assert_eq!(
            strings(&build_lp_args(path, &full, "Quarterly report\n")),
            vec![
                "-d", "Office", "-n", "3", "-t", "Quarterly report",
                "-o", "sides=two-sided-long-edge", "-o", "fit-to-page", "-o", "orientation-requested=4",
                "--", "/tmp/job-42.pdf",
            ]
        );

        assert_eq!(
            strings(&build_lp_args(path, &opts(), "Report")),
            vec!["-t", "Report", "-o", "sides=one-sided", "-o", "fit-to-page", "--", "/tmp/job-42.pdf"]
        );

        let plain = PrintOptions { duplex: Duplex::ShortEdge, fit_to_page: false, orientation: Orientation::Portrait, ..opts() };
        assert_eq!(
            strings(&build_lp_args(path, &plain, "  ")),
            vec!["-t", "job-42", "-o", "sides=two-sided-short-edge", "-o", "orientation-requested=3", "--", "/tmp/job-42.pdf"],
            "an empty title falls back to the file stem"
        );
    }

    #[test]
    fn ranges_flatten_and_validate() {
        assert_eq!(flatten_ranges("1-3, 7", 10).unwrap(), vec![0, 1, 2, 6]);
        assert_eq!(flatten_ranges("2; 9-10", 10).unwrap(), vec![1, 8, 9]);
        assert_eq!(flatten_ranges("8-end", 10).unwrap(), vec![7, 8, 9]);
        assert!(flatten_ranges("11", 10).is_err());
        assert!(flatten_ranges("", 10).is_err());
    }

    #[test]
    fn page_choices() {
        let mut o = opts();
        assert_eq!(o.pages(10, 4).unwrap(), None);
        o.page_mode = PageMode::Current;
        assert_eq!(o.pages(10, 4).unwrap(), Some(vec![4]));
        o.page_mode = PageMode::Range;
        o.range_text = "1-2, 9".into();
        assert_eq!(o.pages(10, 4).unwrap(), Some(vec![0, 1, 8]));
        o.range_text = "99".into();
        assert!(o.pages(10, 4).is_err());
    }

    #[test]
    fn job_titles_are_single_line() {
        let path = Path::new("/tmp/untitled.pdf");
        assert_eq!(sanitized_job_title(path, " A\tB\nC "), "A B C");
        assert_eq!(sanitized_job_title(path, "   "), "untitled");
    }
}
