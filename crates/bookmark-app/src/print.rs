//! Printing: printer discovery, the Print dialog, and handing a print-ready
//! PDF to the platform's print system.
//!
//! Everything that can block (discovery, `lp`, PowerShell) runs off the UI
//! thread. The dialog itself mirrors the merge and split dialogs: a soft
//! backdrop, a rounded card, and controls from [`crate::widgets`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use anyhow::{Context, Result};
use eframe::egui::{self, Align, CursorIcon, Key, Layout, RichText, Sense, Stroke, TextEdit, vec2};

use crate::icons::{self, Icon};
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
    /// `None` prints to the system default printer.
    pub printer: Option<String>,
    pub page_mode: PageMode,
    pub range_text: String,
    /// 1..=99.
    pub copies: u32,
    pub duplex: Duplex,
    pub fit_to_page: bool,
    pub orientation: Orientation,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self { printer: None, page_mode: PageMode::All, range_text: String::new(), copies: 1, duplex: Duplex::Off, fit_to_page: true, orientation: Orientation::Auto }
    }
}

impl PrintOptions {
    /// Zero-based pages to export: `None` for the whole document.
    pub fn pages(&self, page_count: usize, current_page: usize) -> Result<Option<Vec<usize>>, String> {
        match self.page_mode {
            PageMode::All => Ok(None),
            PageMode::Current => Ok(Some(vec![current_page.min(page_count.saturating_sub(1))])),
            PageMode::Range => flatten_ranges(&self.range_text, page_count).map(Some),
        }
    }
}

/// Parse a page spec (`1-3,7`) and flatten its groups into zero-based indices.
pub fn flatten_ranges(spec: &str, page_count: usize) -> Result<Vec<usize>, String> {
    let groups = bookmark_core::parse_ranges(spec, page_count).map_err(|e| e.to_string())?;
    Ok(groups.into_iter().flatten().collect())
}

/// What the user asked to print. Returned by [`PrintDialog::show`].
#[derive(Clone, Debug)]
pub struct PrintRequest {
    pub pages: Option<Vec<usize>>,
    pub options: PrintOptions,
    pub job_title: String,
}

/// The open document the dialog describes.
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

/// `lpstat -a`: one printer per line, starting with its name.
pub fn parse_lpstat_printers(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in s.lines() {
        let Some(name) = line.split_whitespace().next() else { continue };
        if !out.iter().any(|p| p == name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// `lpstat -d`: `system default destination: Office` (or `no system default destination`).
pub fn parse_lpstat_default(s: &str) -> Option<String> {
    for line in s.lines() {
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

/// Run a program and return its stdout, or `None` if it isn't installed. A
/// non-zero exit with useful output (`lpstat -d` with no default) still counts.
fn run_capture(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program).args(args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

/// Ask the platform for its printers. Never fails: a missing `lpstat` or
/// PowerShell simply means an empty list and the system default.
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
            &["-NoProfile", "-NonInteractive", "-Command", "(Get-CimInstance Win32_Printer | Where-Object Default | Select-Object -First 1).Name"],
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

// ------------------------------------------------------------ lp submission

/// A non-empty, single-line job title (control characters become spaces).
pub fn sanitized_job_title(pdf_path: &Path, job_title: &str) -> String {
    let cleaned: String = job_title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        pdf_path.file_stem().map_or_else(|| "Bookmark print job".to_owned(), |s| s.to_string_lossy().into_owned())
    } else {
        cleaned.chars().take(120).collect()
    }
}

/// The arguments for `lp`, ending with `--` and the PDF path.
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
    args.push("-o".into());
    args.push(
        match options.duplex {
            Duplex::Off => "sides=one-sided",
            Duplex::LongEdge => "sides=two-sided-long-edge",
            Duplex::ShortEdge => "sides=two-sided-short-edge",
        }
        .into(),
    );
    if options.fit_to_page {
        args.push("-o".into());
        args.push("fit-to-page".into());
    }
    if let Some(code) = match options.orientation {
        Orientation::Auto => None,
        Orientation::Portrait => Some("3"),
        Orientation::Landscape => Some("4"),
    } {
        args.push("-o".into());
        args.push(format!("orientation-requested={code}").into());
    }
    args.push("--".into());
    args.push(pdf_path.as_os_str().to_owned());
    args
}

fn friendly_status(pages: Option<usize>, printer: Option<&str>) -> String {
    let what = match pages {
        Some(1) => "1 page".to_owned(),
        Some(n) => format!("{n} pages"),
        None => "the document".to_owned(),
    };
    format!("Sent {what} to {}", printer.unwrap_or("the default printer"))
}

fn page_count_of(path: &Path) -> Option<usize> {
    bookmark_core::Doc::open(path).ok().and_then(|doc| doc.page_count().ok())
}

/// Send `pdf_path` to a printer and clean up the temporary file.
///
/// Unix: `lp` copies the file into the spool before it exits, so the export can
/// be deleted straight away. Windows: the shell's Print/PrintTo verb owns the
/// file until the print handler has read it, so it is left in the temp folder.
pub fn submit_print_job(pdf_path: &Path, options: &PrintOptions, job_title: &str) -> Result<String> {
    let pages = page_count_of(pdf_path);
    let printer = options.printer.clone();

    #[cfg(unix)]
    {
        let args = build_lp_args(pdf_path, options, job_title);
        let out = std::process::Command::new("lp").args(&args).output().context("running lp")?;
        // `lp` has spooled the document by the time it returns, so neither a
        // success nor a failure needs the export any more.
        let _ = std::fs::remove_file(pdf_path);
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            anyhow::bail!(if stderr.is_empty() { format!("lp exited with {}", out.status) } else { stderr });
        }
        Ok(friendly_status(pages, printer.as_deref()))
    }

    #[cfg(windows)]
    {
        let script = match &printer {
            Some(printer) => format!("Start-Process -FilePath {} -Verb PrintTo -ArgumentList {}", ps_quote(pdf_path), ps_quote_str(printer)),
            None => format!("Start-Process -FilePath {} -Verb Print", ps_quote(pdf_path)),
        };
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .context("running PowerShell")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            anyhow::bail!(if stderr.is_empty() { format!("PowerShell exited with {}", out.status) } else { stderr });
        }
        Ok(friendly_status(pages, printer.as_deref()))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (job_title, printer);
        anyhow::bail!("printing is not supported on this platform")
    }
}

/// A unique PDF in the temp folder for one print job.
pub fn temp_pdf_path(request_id: u64) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("bookmark-print-{}-{nanos}-{request_id}.pdf", std::process::id()))
}

#[cfg(windows)]
fn ps_quote(path: &Path) -> String {
    ps_quote_str(&path.to_string_lossy())
}

#[cfg(windows)]
fn ps_quote_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

// -------------------------------------------------------------------- dialog

#[derive(Default)]
enum PrinterState {
    #[default]
    Unknown,
    Discovering,
    Ready(PrinterList),
}

pub struct PrintDialog {
    pub open: bool,
    pub options: PrintOptions,
    printers: PrinterState,
    discovery: Option<Receiver<PrinterList>>,
    /// Focus the range box on the next frame (after its segment is picked).
    focus_range: bool,
}

impl Default for PrintDialog {
    fn default() -> Self {
        Self { open: false, options: PrintOptions::default(), printers: PrinterState::Unknown, discovery: None, focus_range: false }
    }
}

impl PrintDialog {
    /// Open the dialog and start looking for printers in the background.
    pub fn begin(&mut self, ctx: &egui::Context) {
        self.open = true;
        // Refresh every time the dialog opens: printers come and go.
        self.discovery = None;
        self.start_discovery(ctx);
    }

    fn start_discovery(&mut self, ctx: &egui::Context) {
        if self.discovery.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(discover_printers());
            ctx.request_repaint();
        });
        self.discovery = Some(rx);
        self.printers = PrinterState::Discovering;
    }

    fn poll_discovery(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.discovery else { return };
        match rx.try_recv() {
            Ok(list) => {
                // Forget a printer that is no longer configured.
                if let Some(selected) = &self.options.printer
                    && !list.printers.contains(selected)
                {
                    self.options.printer = None;
                }
                self.printers = PrinterState::Ready(list);
                self.discovery = None;
                ctx.request_repaint();
            }
            Err(TryRecvError::Empty) => ctx.request_repaint(),
            Err(TryRecvError::Disconnected) => {
                self.printers = PrinterState::Ready(PrinterList::default());
                self.discovery = None;
            }
        }
    }

    /// Show the modal. Returns a request once the user clicks Print (or presses
    /// Enter on a valid choice).
    pub fn show(&mut self, ctx: &egui::Context, target: Option<PrintTarget>) -> Option<PrintRequest> {
        if !self.open {
            return None;
        }
        let Some(target) = target else {
            self.open = false;
            return None;
        };
        self.poll_discovery(ctx);
        let p = theme::palette(ctx);
        let (printers, default, discovering) = match &self.printers {
            PrinterState::Ready(list) => (list.printers.clone(), list.default.clone(), false),
            _ => (Vec::new(), None, true),
        };

        let mut request = None;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("print")).frame(widgets::modal_frame(&p, 18)).backdrop_color(widgets::backdrop(&p));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(460.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Print").font(theme::medium(14.0)).color(p.text));
                    ui.add_space(2.0);
                    let pages_label = if target.page_count == 1 { "1 page".to_owned() } else { format!("{} pages", target.page_count) };
                    ui.label(RichText::new(format!("{} · {pages_label}", target.name)).color(p.muted));
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    close |= widgets::icon_button(ui, Icon::Close, "Close  esc").clicked();
                });
            });
            ui.add_space(14.0);

            // Printer.
            section(ui, &p, "Printer");
            well(&p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(132.0).auto_shrink([false, true]).show(ui, |ui| {
                    let system = match &default {
                        Some(d) => format!("System default ({d})"),
                        None => "System default".to_owned(),
                    };
                    if choice_row(ui, &p, &system, self.options.printer.is_none()) {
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
                        if choice_row(ui, &p, name, self.options.printer.as_deref() == Some(name.as_str())) {
                            self.options.printer = Some(name.clone());
                        }
                    }
                    if !discovering && printers.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(8.0);
                            ui.label(RichText::new("No printers configured; jobs go to the system default.").font(theme::mono(11.0)).color(p.faint));
                        });
                        ui.add_space(4.0);
                    }
                });
            });

            // Pages.
            ui.add_space(12.0);
            section(ui, &p, "Pages");
            let before = self.options.page_mode;
            let current_label = format!("Current (p. {})", (target.current_page + 1).min(target.page_count.max(1)));
            ui.push_id("print-pages", |ui| {
                widgets::segmented(
                    ui,
                    &mut self.options.page_mode,
                    &[(PageMode::All, "All"), (PageMode::Current, current_label.as_str()), (PageMode::Range, "Range")],
                );
            });
            if self.options.page_mode != before && self.options.page_mode == PageMode::Range {
                self.focus_range = true;
            }
            if self.options.page_mode == PageMode::Range {
                ui.add_space(6.0);
                let focus = std::mem::take(&mut self.focus_range);
                let field = well(&p).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.options.range_text)
                            .hint_text(RichText::new("1-3, 7, 10-end").color(p.faint))
                            .frame(egui::Frame::NONE)
                            .desired_width(f32::INFINITY),
                    )
                });
                if focus {
                    field.inner.request_focus();
                }
            }
            // Parsed after the range box so the count follows the typing.
            let parsed = self.options.pages(target.page_count, target.current_page);
            if self.options.page_mode == PageMode::Range {
                ui.add_space(4.0);
                match &parsed {
                    Ok(Some(pages)) => {
                        let n = pages.len();
                        ui.label(RichText::new(format!("{n} page{}", if n == 1 { "" } else { "s" })).font(theme::mono(11.0)).color(p.muted));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        ui.label(RichText::new(e).font(theme::mono(11.0)).color(p.danger));
                    }
                }
            } else if self.options.page_mode == PageMode::Current {
                ui.add_space(4.0);
                ui.label(RichText::new("1 page").font(theme::mono(11.0)).color(p.muted));
            }

            // Copies, duplex, orientation, fit.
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

            // Buttons. Enter prints only when the page choice is valid.
            ui.add_space(18.0);
            let valid = parsed.is_ok();
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let clicked = ui.add_enabled_ui(valid, |ui| widgets::button(ui, "Print", true)).inner.clicked();
                    if (clicked || (enter && valid))
                        && let Ok(pages) = &parsed
                    {
                        let job_title = Path::new(&target.name)
                            .file_stem()
                            .map_or_else(|| target.name.clone(), |s| s.to_string_lossy().into_owned());
                        request = Some(PrintRequest { pages: pages.clone(), options: self.options.clone(), job_title });
                        close = true;
                    }
                    if widgets::button(ui, "Cancel", false).clicked() {
                        close = true;
                    }
                });
            });
            close
        });

        if resp.should_close() {
            close = true;
        }
        if close {
            self.open = false;
        }
        request
    }
}

/// A small uppercase heading above a group of controls.
fn section(ui: &mut egui::Ui, p: &Palette, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).font(theme::medium(10.5)).color(p.faint));
    ui.add_space(4.0);
}

/// An inset well for the printer list and the range box.
fn well(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.canvas)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(egui::CornerRadius::same(p.r(8)))
        .inner_margin(egui::Margin::same(4))
}

/// One selectable printer row. Returns true when clicked.
fn choice_row(ui: &mut egui::Ui, p: &Palette, label: &str, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if selected {
        ui.painter().rect_filled(rect, p.r(6), p.selected);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, p.r(6), p.hover);
    }
    let left = rect.min.x + 8.0;
    let dot = egui::pos2(left + 5.0, rect.center().y);
    ui.painter().circle_stroke(dot, 4.5, Stroke::new(1.0, if selected { p.accent } else { p.border }));
    if selected {
        ui.painter().circle_filled(dot, 2.2, p.accent);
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
                "-d",
                "Office",
                "-n",
                "3",
                "-t",
                "Quarterly report",
                "-o",
                "sides=two-sided-long-edge",
                "-o",
                "fit-to-page",
                "-o",
                "orientation-requested=4",
                "--",
                "/tmp/job-42.pdf",
            ]
        );

        // Defaults: no printer, one copy (no -n), one-sided fit, auto orientation.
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
