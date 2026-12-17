//! Certificate Scanner — desktop app: scan certificates with OCRia-nano-1.5, export to CSV.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod core;
mod cxc;
mod job;
mod settings;
mod timing;
mod viewer;

use crate::core::{Engine, app_dir, compile_rules};
use crate::job::{Cmd, JobSettings, Mode, Msg, replace_file_rows, run_job};
use crate::settings::Settings;
use crate::timing::{TimingLog, fmt_duration};
use eframe::egui::{self, Color32, RichText, Theme};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Certificate Scanner — OCRia-nano-1.5")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([820.0, 560.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "cert2csv",
        options,
        Box::new(|cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            apply_accent(&cc.egui_ctx);
            Ok(Box::new(App::new()))
        }),
    )
}

// ---------- look ----------

const ACCENT_LIGHT: Color32 = Color32::from_rgb(0x1f, 0x6f, 0xe0);
const ACCENT_DARK: Color32 = Color32::from_rgb(0x4c, 0x94, 0xf0);

/// Blue accent for both themes: selections, links, hover outlines.
fn apply_accent(ctx: &egui::Context) {
    for (theme, acc) in [(Theme::Light, ACCENT_LIGHT), (Theme::Dark, ACCENT_DARK)] {
        ctx.style_mut_of(theme, |s| {
            s.visuals.selection.bg_fill = acc;
            s.visuals.selection.stroke.color = Color32::WHITE;
            s.visuals.hyperlink_color = acc;
            s.visuals.widgets.hovered.bg_stroke.color = acc;
            s.spacing.item_spacing = egui::vec2(8.0, 6.0);
            s.spacing.button_padding = egui::vec2(10.0, 5.0);
        });
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Ok,
    Flag,
    Dup,
    Err,
}

fn kind_of(status: &str) -> Kind {
    if status == "ok" || status == "ok (checked)" {
        Kind::Ok
    } else if status.starts_with("duplicate of") {
        Kind::Dup
    } else if status.starts_with("error") {
        Kind::Err
    } else {
        Kind::Flag
    }
}

fn is_checked(status: &str) -> bool {
    status.ends_with("(checked)") || status.ends_with("(reviewed)")
}

struct Palette {
    accent: Color32,
    accent_bg: Color32,
    ok: Color32,
    warn: Color32,
    bad: Color32,
    warn_bg: Color32,
    bad_bg: Color32,
}

fn palette(ctx: &egui::Context) -> Palette {
    if ctx.theme() == Theme::Dark {
        Palette {
            accent: ACCENT_DARK,
            accent_bg: Color32::from_rgb(0x1d, 0x31, 0x50),
            ok: Color32::from_rgb(0x57, 0xc2, 0x83),
            warn: Color32::from_rgb(0xef, 0xa9, 0x4a),
            bad: Color32::from_rgb(0xef, 0x6f, 0x63),
            warn_bg: Color32::from_rgb(0x3a, 0x2a, 0x12),
            bad_bg: Color32::from_rgb(0x3b, 0x1a, 0x17),
        }
    } else {
        Palette {
            accent: ACCENT_LIGHT,
            accent_bg: Color32::from_rgb(0xe6, 0xf0, 0xfd),
            ok: Color32::from_rgb(0x18, 0x80, 0x4a),
            warn: Color32::from_rgb(0xa8, 0x5d, 0x00),
            bad: Color32::from_rgb(0xc0, 0x36, 0x2c),
            warn_bg: Color32::from_rgb(0xff, 0xf4, 0xe5),
            bad_bg: Color32::from_rgb(0xfd, 0xec, 0xea),
        }
    }
}

impl Palette {
    fn of(&self, k: Kind) -> Color32 {
        match k {
            Kind::Ok => self.ok,
            Kind::Flag => self.warn,
            Kind::Dup => self.accent,
            Kind::Err => self.bad,
        }
    }
}

/// Short sound when a flagged certificate arrives (Windows system sounds).
fn chime(kind: Kind) {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBeep(utype: u32) -> i32;
        }
        const MB_ICONHAND: u32 = 0x10; // "Critical stop" sound
        const MB_ICONEXCLAMATION: u32 = 0x30; // "Exclamation" sound
        unsafe {
            MessageBeep(if kind == Kind::Err { MB_ICONHAND } else { MB_ICONEXCLAMATION });
        }
    }
    #[cfg(not(windows))]
    let _ = kind;
}

// ---------- app state ----------

struct JobHandle {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    cmds: Sender<Cmd>,
}

/// One certificate in the table: its CSV rows (one per subject, or one).
struct Entry {
    file: String,
    rows: Vec<Vec<String>>,
    secs: Option<f64>,
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Check,
    Dup,
    Err,
    Checked,
}

struct Review {
    file: String,
    draft: Vec<Vec<String>>,
    /// Status before any edits, to keep "duplicate of …"
    original_status: String,
    scan: viewer::Scan,
}

struct Toast {
    file: String,
    kind: Kind,
    text: String,
    at: Instant,
}

enum Action {
    Open(String),
    Toggle(String),
}

enum Line {
    Cert(usize),
    Sub(usize, usize),
}

struct App {
    engine: Engine,
    engine_status: Result<String, String>,
    s: Settings,
    saved: Settings,
    applied_theme: String,
    job: Option<JobHandle>,
    total: usize,
    done: usize,
    header: Vec<String>,
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
    fresh_from: usize,
    summary: Option<String>,
    last_output: Option<PathBuf>,
    watching: Option<usize>,
    last_added: Option<String>,
    last_secs: Option<f64>,
    ocr_secs_total: f64,
    busy: Duration,
    last_tick: Option<Instant>,
    run_started: Option<Instant>,
    run_ended: Option<Instant>,
    filter: Filter,
    search: String,
    focus_search: bool,
    expanded: HashSet<String>,
    review: Option<Review>,
    toasts: Vec<Toast>,
    /// Live scan-viewer zoom/position (copied into settings when idle)
    view: viewer::View,
}

impl App {
    fn new() -> Self {
        let engine = Engine::locate();
        let engine_status = engine.check().map_err(|e| format!("{e:#}"));
        let mut s = Settings::load();
        if s.fields_path.is_none() {
            let local = app_dir().join("fields.toml");
            if local.is_file() {
                s.fields_path = Some(local);
            }
        }
        // Files dropped on the app's icon
        for p in std::env::args_os().skip(1).map(PathBuf::from).filter(|p| p.exists()) {
            if !s.inputs.contains(&p) {
                s.inputs.push(p);
            }
        }
        let s_view = s.scan_view;
        App {
            engine,
            engine_status,
            saved: s.clone(),
            s,
            applied_theme: String::new(),
            job: None,
            total: 0,
            done: 0,
            header: Vec::new(),
            entries: Vec::new(),
            index: HashMap::new(),
            fresh_from: 0,
            summary: None,
            last_output: None,
            watching: None,
            last_added: None,
            last_secs: None,
            ocr_secs_total: 0.0,
            busy: Duration::ZERO,
            last_tick: None,
            run_started: None,
            run_ended: None,
            filter: Filter::All,
            search: String::new(),
            focus_search: false,
            expanded: HashSet::new(),
            review: None,
            toasts: Vec::new(),
            view: s_view,
        }
    }

    fn running(&self) -> bool {
        self.job.is_some()
    }

    fn mode(&self) -> Mode {
        if self.s.cxc {
            Mode::Cxc(if self.s.per_subject { cxc::Layout::PerSubject } else { cxc::Layout::PerCertificate })
        } else {
            Mode::Custom
        }
    }

    fn col(&self, name: &str) -> Option<usize> {
        self.header.iter().position(|h| h == name)
    }

    fn cell<'a>(&self, e: &'a Entry, name: &str) -> &'a str {
        self.col(name).and_then(|i| e.rows.first().and_then(|r| r.get(i))).map(String::as_str).unwrap_or("")
    }

    fn status<'a>(&self, e: &'a Entry) -> &'a str {
        self.cell(e, "status")
    }

    fn workers(&self) -> usize {
        self.s.workers.unwrap_or_else(auto_workers)
    }

    fn default_output(&self) -> Option<PathBuf> {
        let first = self.s.inputs.first()?;
        let dir = if first.is_dir() { first.clone() } else { first.parent()?.to_path_buf() };
        Some(dir.join("certificates.csv"))
    }

    fn ask_output(&self) -> Option<PathBuf> {
        let mut d = rfd::FileDialog::new().add_filter("CSV", &["csv"]).set_file_name("certificates.csv");
        if let Some(dir) = self.default_output().and_then(|p| p.parent().map(Path::to_path_buf)) {
            d = d.set_directory(dir);
        }
        d.save_file().map(|mut p| {
            if p.extension().is_none() {
                p.set_extension("csv");
            }
            p
        })
    }

    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for p in paths {
            if !self.s.inputs.contains(&p) {
                self.s.inputs.push(p);
            }
        }
    }

    fn has_folder(&self) -> bool {
        self.s.inputs.iter().any(|p| p.is_dir())
    }

    // ----- starting and following a scan -----

    fn start(&mut self) {
        if self.running() || self.s.inputs.is_empty() || self.engine_status.is_err() {
            return;
        }
        let rules_src = match self.s.fields_path.as_ref().filter(|_| !self.s.cxc) {
            Some(p) => match std::fs::read_to_string(p) {
                Ok(s) => s,
                Err(e) => {
                    self.summary = Some(format!("Can't read field rules: {e}"));
                    return;
                }
            },
            None => core::DEFAULT_FIELDS.to_string(),
        };
        if !self.s.cxc {
            if let Err(e) = compile_rules(&rules_src) {
                self.summary = Some(format!("Field rules problem: {e:#}"));
                return;
            }
        }
        let Some(output) = self.s.output.clone().or_else(|| self.default_output()).or_else(|| self.ask_output()) else {
            return;
        };
        let (tx, rx) = channel();
        let (cmd_tx, cmd_rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let settings = JobSettings {
            inputs: self.s.inputs.clone(),
            recursive: self.s.recursive,
            raw_text: self.s.raw_text,
            dump_text: self.s.dump_text,
            dpi: self.s.dpi,
            rules_src,
            mode: self.mode(),
            output: output.clone(),
            engine: self.engine.clone(),
            watch: self.s.watch && self.has_folder(),
            skip_known: self.s.skip_known,
            workers: self.workers(),
            batch: self.s.batch.trim().to_string(),
        };
        let c = cancel.clone();
        std::thread::spawn(move || run_job(settings, tx, c, cmd_rx));
        self.job = Some(JobHandle { rx, cancel, cmds: cmd_tx });
        self.total = 0;
        self.done = 0;
        self.header.clear();
        self.entries.clear();
        self.index.clear();
        self.fresh_from = 0;
        self.summary = None;
        self.watching = None;
        self.last_added = None;
        self.last_secs = None;
        self.ocr_secs_total = 0.0;
        self.busy = Duration::ZERO;
        self.last_tick = Some(Instant::now());
        self.run_started = Some(Instant::now());
        self.run_ended = None;
        self.review = None;
        self.toasts.clear();
        self.last_output = Some(output);
    }

    fn stop(&mut self) {
        if let Some(j) = &self.job {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last_tick {
            if self.running() && self.done < self.total {
                self.busy += now - last;
            }
        }
        self.last_tick = Some(now);
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(12));
    }

    fn push_entry(&mut self, file: String, rows: Vec<Vec<String>>, secs: Option<f64>) {
        if let Some(&i) = self.index.get(&file) {
            self.entries[i].rows = rows;
            self.entries[i].secs = secs;
        } else {
            self.index.insert(file.clone(), self.entries.len());
            self.entries.push(Entry { file, rows, secs });
        }
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let mut msgs = Vec::new();
        while let Ok(m) = job.rx.try_recv() {
            msgs.push(m);
        }
        let mut finished = false;
        for msg in msgs {
            match msg {
                Msg::Header(h) => self.header = h,
                Msg::Existing(rows) => {
                    // Group earlier rows by file, keeping their order
                    let mut grouped: Vec<(String, Vec<Vec<String>>)> = Vec::new();
                    for r in rows {
                        let f = r.first().cloned().unwrap_or_default();
                        match grouped.last_mut() {
                            Some((g, v)) if *g == f => v.push(r),
                            _ => grouped.push((f, vec![r])),
                        }
                    }
                    for (f, rows) in grouped {
                        self.push_entry(f, rows, None);
                    }
                    self.fresh_from = self.entries.len();
                }
                Msg::Queued(n) => {
                    self.total += n;
                    self.watching = None;
                }
                Msg::Watching { folders } => self.watching = Some(folders),
                Msg::Rows { rows, file, secs, .. } => {
                    self.done += 1;
                    self.last_secs = Some(secs);
                    self.ocr_secs_total += secs;
                    self.last_added = Path::new(&file).file_name().map(|n| n.to_string_lossy().to_string());
                    self.push_entry(file.clone(), rows, Some(secs));
                    let i = self.index[&file];
                    let st = self.status(&self.entries[i]).to_string();
                    let k = kind_of(&st);
                    // Only certificates that were actually read count towards today's total.
                    if k != Kind::Err {
                        self.s.count_today();
                    }
                    if k != Kind::Ok {
                        let name = Path::new(&file).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(file.clone());
                        self.toasts.insert(0, Toast { file, kind: k, text: format!("{name}: {}", st.trim_start_matches("error: ")), at: Instant::now() });
                        self.toasts.truncate(3);
                        if self.s.chime {
                            chime(k);
                        }
                    }
                }
                Msg::Notice(n) => self.summary = Some(n),
                Msg::Finished { ok, failed, cancelled } => {
                    self.watching = None;
                    let what = if cancelled { "Stopped" } else { "Finished" };
                    let took = self.run_started.map(|t| format!(" in {}", fmt_duration(t.elapsed()))).unwrap_or_default();
                    let avg = if self.done > 0 {
                        format!(", average read time {}", fmt_duration(Duration::from_secs_f64(self.ocr_secs_total / self.done as f64)))
                    } else {
                        String::new()
                    };
                    self.summary = Some(format!("{what}: {ok} scanned, {failed} failed{took}{avg}. Saved to the CSV; times in the log."));
                    finished = true;
                }
                Msg::Fatal(e) => {
                    self.summary = Some(format!("Error: {e}"));
                    finished = true;
                }
            }
        }
        if finished {
            self.job = None;
            self.run_ended = Some(Instant::now());
        }
    }

    // ----- filters and review -----

    fn needs_check(&self, e: &Entry) -> bool {
        matches!(kind_of(self.status(e)), Kind::Flag | Kind::Err)
    }

    fn in_filter(&self, e: &Entry, f: Filter) -> bool {
        let st = self.status(e);
        match f {
            Filter::All => true,
            Filter::Check => kind_of(st) == Kind::Flag,
            Filter::Dup => kind_of(st) == Kind::Dup,
            Filter::Err => kind_of(st) == Kind::Err,
            Filter::Checked => is_checked(st),
        }
    }

    fn matches_search(&self, e: &Entry) -> bool {
        let q = self.search.trim().to_uppercase();
        if q.is_empty() {
            return true;
        }
        e.file.to_uppercase().contains(&q)
            || ["candidate_name", "certificate_serial", "registration_number", "ucn", "candidate_code"]
                .iter()
                .any(|c| self.cell(e, c).to_uppercase().contains(&q))
    }

    fn visible(&self) -> Vec<usize> {
        (0..self.entries.len())
            .filter(|&i| self.in_filter(&self.entries[i], self.filter) && self.matches_search(&self.entries[i]))
            .collect()
    }

    fn open_review(&mut self, _ctx: &egui::Context, file: &str) {
        let Some(&i) = self.index.get(file) else { return };
        let e = &self.entries[i];
        self.review = Some(Review {
            file: e.file.clone(),
            draft: e.rows.clone(),
            original_status: self.status(e).to_string(),
            scan: viewer::Scan::load(&e.file, &self.engine),
        });
    }

    fn step_review(&mut self, ctx: &egui::Context, d: isize) {
        let Some(r) = &self.review else { return };
        let vis = self.visible();
        let pos = vis.iter().position(|&i| self.entries[i].file == r.file);
        let next = pos.map(|p| p as isize + d).filter(|&p| p >= 0 && (p as usize) < vis.len());
        if let Some(p) = next {
            let f = self.entries[vis[p as usize]].file.clone();
            self.open_review(ctx, &f);
        }
    }

    /// Open the next certificate that needs checking, after the current one. False if none.
    fn next_to_check(&mut self, ctx: &egui::Context, from: Option<&str>) -> bool {
        let n = self.entries.len();
        if n == 0 {
            return false;
        }
        let start = from.and_then(|f| self.index.get(f).copied()).unwrap_or(n - 1);
        let found = (1..=n).map(|k| (start + k) % n).find(|&i| self.needs_check(&self.entries[i]));
        match found {
            Some(i) => {
                let f = self.entries[i].file.clone();
                self.open_review(ctx, &f);
                true
            }
            None => false,
        }
    }

    /// Re-run the checks on the draft and write the status (and counts) into it.
    fn recheck_draft(&mut self) {
        if self.col("exam").is_none() {
            return; // fields.toml mode: no automatic checks
        }
        let header = self.header.clone();
        let Some(r) = &mut self.review else { return };
        let re = cxc::recheck(&header, &r.draft);
        let dup = r
            .original_status
            .starts_with("duplicate of")
            .then(|| r.original_status.split(';').next().unwrap_or("").trim_end_matches(" (reviewed)").to_string());
        let status = match dup {
            Some(d) if re.status == "ok" => d,
            Some(d) => format!("{d}; {}", re.status),
            None => re.status,
        };
        let mut set = |name: &str, v: &str| {
            if let Some(i) = header.iter().position(|h| h == name) {
                for row in r.draft.iter_mut() {
                    if let Some(c) = row.get_mut(i) {
                        *c = v.to_string();
                    }
                }
            }
        };
        set("status", &status);
        set("subjects_found", &re.found.to_string());
        set("passes", &re.passes.to_string());
    }

    /// Save the reviewed certificate into the CSV, marked checked, then open the next to check.
    fn mark_checked(&mut self, ctx: &egui::Context) {
        let Some(r) = self.review.take() else { return };
        let mut rows = r.draft;
        let current = self.col("status").and_then(|i| rows.first().and_then(|x| x.get(i))).cloned().unwrap_or_default();
        let status = if current.starts_with("duplicate of") {
            format!("{} (reviewed)", current.split(';').next().unwrap_or("").trim_end_matches(" (reviewed)"))
        } else {
            "ok (checked)".to_string()
        };
        if let Some(i) = self.col("status") {
            for row in &mut rows {
                if let Some(c) = row.get_mut(i) {
                    *c = status.clone();
                }
            }
        }
        let note = format!("{status} (was: {})", r.original_status);
        if let Some(&i) = self.index.get(&r.file) {
            self.entries[i].rows = rows.clone();
        }
        if let Some(j) = &self.job {
            let _ = j.cmds.send(Cmd::Replace { file: r.file.clone(), rows, note });
        } else if let Some(out) = &self.last_output {
            match replace_file_rows(out, &self.header, &r.file, &rows) {
                Ok(()) => TimingLog::open(out).event("checked", &r.file, None, &note),
                Err(e) => self.summary = Some(format!("Couldn't save the correction ({e:#}). Is the CSV open in Excel?")),
            }
        }
        self.next_to_check(ctx, Some(&r.file));
    }
}

fn auto_workers() -> usize {
    std::thread::available_parallelism().map(|n| n.get().saturating_sub(1)).unwrap_or(1).clamp(1, 4)
}

fn open_path(p: &Path) {
    #[cfg(windows)]
    let _ = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer").arg(p).creation_flags(0x0800_0000).spawn()
    };
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(p).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(p).spawn();
}

fn file_name(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.to_string())
}

const GRADES: [&str; 8] = ["—", "ONE", "TWO", "THREE", "FOUR", "FIVE", "SIX", "SEVEN"];

// ---------- UI ----------

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        if self.applied_theme != self.s.theme {
            ctx.set_theme(match self.s.theme.as_str() {
                "light" => egui::ThemePreference::Light,
                "dark" => egui::ThemePreference::Dark,
                _ => egui::ThemePreference::System,
            });
            self.applied_theme = self.s.theme.clone();
        }
        let pal = palette(&ctx);

        self.tick();
        self.poll();
        if self.running() || !self.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        // Drag-and-drop files/folders onto the window
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() && !self.running() {
            self.add_paths(dropped);
        }

        // Shortcuts: F5 scan · Esc stop / close review · / or Ctrl+F search · ↑↓ in review
        let typing = ctx.egui_wants_keyboard_input();
        let (f5, esc, slash, ctrl_f, up, down) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::F5),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Slash),
                i.modifiers.command && i.key_pressed(egui::Key::F),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
            )
        });
        if f5 {
            self.start();
        }
        if esc && self.review.take().is_none() {
            self.stop();
        }
        if (slash && !typing) || ctrl_f {
            self.focus_search = true;
        }
        if self.review.is_some() && !typing && (up || down) {
            self.step_review(&ctx, if up { -1 } else { 1 });
        }

        // Reviewing: the scan takes the main area with the fields beside it, unless
        // the scan is popped out into its own window (then the list stays visible).
        let docked = self.review.is_some() && !self.s.scan_popped;
        self.top_bar(ui, &pal);
        if !docked {
            self.side_panel(ui, &pal);
        }
        self.bottom_bar(ui, &pal);
        if self.review.is_some() {
            self.review_panel(ui, &ctx, &pal);
        }
        if docked {
            egui::CentralPanel::default().show(ui, |ui| self.scan_view(ui, false));
        } else {
            self.main_area(ui, &ctx, &pal);
            if self.review.is_some() {
                self.scan_window(&ctx);
            }
        }

        if self.s != self.saved {
            self.s.save();
            self.saved = self.s.clone();
        }
    }
}

impl App {
    fn top_bar(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("Certificate Scanner");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("theme")
                        .selected_text(match self.s.theme.as_str() {
                            "light" => "Theme: Light",
                            "dark" => "Theme: Dark",
                            _ => "Theme: Auto",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.s.theme, "auto".to_string(), "Auto (follow Windows)");
                            ui.selectable_value(&mut self.s.theme, "light".to_string(), "Light");
                            ui.selectable_value(&mut self.s.theme, "dark".to_string(), "Dark");
                        });
                    match &self.engine_status {
                        Ok(v) => {
                            let src = if self.engine.portable { "portable engine" } else { "installed engine" };
                            ui.colored_label(pal.ok, format!("● OCRia-nano ready ({src}, LiteParse {v})"));
                        }
                        Err(_) => {
                            ui.colored_label(pal.bad, "● OCR engine not found");
                        }
                    }
                    egui::Frame::new()
                        .fill(pal.accent_bg)
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(10, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("today").color(pal.accent));
                                ui.label(RichText::new(self.s.today_count.to_string()).size(22.0).strong().color(pal.accent));
                            });
                        })
                        .response
                        .on_hover_text("Certificates read today, across sessions");
                });
            });
            if let Err(e) = &self.engine_status {
                ui.label(format!(
                    "{e}\nPut LiteParse in an \"engine\" folder next to this program (see README), or install it and run `lit models pull ocria-nano`."
                ));
            }
            ui.add_space(6.0);
        });
    }

    fn side_panel(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        egui::Panel::left("left").resizable(true).default_size(330.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let running = self.running();
                ui.add_enabled_ui(!running, |ui| {
                    ui.add_space(8.0);
                    ui.strong("1. Certificates");
                    ui.horizontal(|ui| {
                        if ui.button("Add folder…").clicked() {
                            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                                self.add_paths([d]);
                            }
                        }
                        if ui.button("Add files…").clicked() {
                            if let Some(f) = rfd::FileDialog::new().add_filter("Certificates", core::SUPPORTED).pick_files() {
                                self.add_paths(f);
                            }
                        }
                        if ui.button("Clear").clicked() {
                            self.s.inputs.clear();
                        }
                    });
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_height(70.0);
                        ui.set_width(ui.available_width());
                        if self.s.inputs.is_empty() {
                            ui.weak("Drag files or folders here");
                        }
                        let mut remove = None;
                        for (i, p) in self.s.inputs.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui.small_button("✕").clicked() {
                                    remove = Some(i);
                                }
                                let kind = if p.is_dir() { "Folder: " } else { "" };
                                ui.label(format!("{kind}{}", p.display())).on_hover_text(p.display().to_string());
                            });
                        }
                        if let Some(i) = remove {
                            self.s.inputs.remove(i);
                        }
                    });
                    ui.checkbox(&mut self.s.recursive, "Include sub-folders");
                    let has_dir = self.has_folder();
                    ui.add_enabled(has_dir, egui::Checkbox::new(&mut self.s.watch, "Keep watching folders for new scans"))
                        .on_hover_text("After scanning what's there, keep checking the folders every 2 seconds and scan each new certificate. Press Stop to end.")
                        .on_disabled_hover_text("Add a folder (not just files) to watch it.");
                    ui.horizontal(|ui| {
                        ui.label("Box / batch");
                        ui.add(egui::TextEdit::singleline(&mut self.s.batch).hint_text("e.g. Box 03").desired_width(f32::INFINITY))
                            .on_hover_text("Saved on every row, so each record can be traced to its box.");
                    });

                    ui.add_space(10.0);
                    ui.strong("2. Options");
                    egui::Grid::new("opts").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                        ui.label("Certificates");
                        egui::ComboBox::from_id_salt("certtype")
                            .selected_text(if self.s.cxc { "CXC (CSEC / CAPE)" } else { "Other (fields.toml)" })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.s.cxc, true, "CXC (CSEC / CAPE)");
                                ui.selectable_value(&mut self.s.cxc, false, "Other (fields.toml rules)");
                            });
                        ui.end_row();
                        if self.s.cxc {
                            ui.label("CSV layout");
                            egui::ComboBox::from_id_salt("layout")
                                .selected_text(if self.s.per_subject { "One row per subject" } else { "One row per certificate" })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.s.per_subject, true, "One row per subject");
                                    ui.selectable_value(&mut self.s.per_subject, false, "One row per certificate");
                                });
                            ui.end_row();
                        }
                        ui.label("Scan quality");
                        egui::ComboBox::from_id_salt("dpi")
                            .selected_text(match self.s.dpi {
                                None => "Standard (250 dpi)",
                                Some(300) => "High (300 dpi)",
                                _ => "Very high (400 dpi)",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.s.dpi, None, "Standard (250 dpi)");
                                ui.selectable_value(&mut self.s.dpi, Some(300), "High (300 dpi)");
                                ui.selectable_value(&mut self.s.dpi, Some(400), "Very high (400 dpi)");
                            });
                        ui.end_row();
                        ui.label("Read at once");
                        let auto = auto_workers();
                        let label = |w: Option<usize>| match w {
                            None => format!("Auto ({auto})"),
                            Some(1) => "1 certificate".to_string(),
                            Some(n) => format!("{n} certificates"),
                        };
                        egui::ComboBox::from_id_salt("workers")
                            .selected_text(label(self.s.workers))
                            .show_ui(ui, |ui| {
                                for w in [None, Some(1), Some(2), Some(3), Some(4), Some(6), Some(8)] {
                                    ui.selectable_value(&mut self.s.workers, w, label(w));
                                }
                            })
                            .response
                            .on_hover_text("How many certificates are read side by side. Each uses its own memory: choose 1 or 2 on an older PC.");
                        ui.end_row();
                    });
                    ui.checkbox(&mut self.s.chime, "Chime when a certificate is flagged");
                    ui.checkbox(&mut self.s.dump_text, "Save OCR text files (for tuning)");
                    ui.checkbox(&mut self.s.raw_text, "Add full OCR text column");
                    ui.checkbox(&mut self.s.skip_known, "Skip certificates already in the CSV")
                        .on_hover_text("On: new results are added to the existing CSV. Off: the CSV is replaced.");
                    if !self.s.cxc {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Field rules:");
                            match &self.s.fields_path {
                                Some(p) => {
                                    ui.label(p.file_name().unwrap_or_default().to_string_lossy()).on_hover_text(p.display().to_string());
                                }
                                None => {
                                    ui.weak("built-in");
                                }
                            }
                            if ui.small_button("Choose…").clicked() {
                                if let Some(p) = rfd::FileDialog::new().add_filter("TOML", &["toml"]).pick_file() {
                                    self.s.fields_path = Some(p);
                                }
                            }
                        });
                    }

                    ui.add_space(10.0);
                    ui.strong("3. Save CSV to");
                    let out = self.s.output.clone().or_else(|| self.default_output());
                    ui.label(out.map(|p| p.display().to_string()).unwrap_or_else(|| "(certificates.csv in the first folder)".into()));
                    ui.horizontal(|ui| {
                        if ui.button("Choose…").clicked() {
                            if let Some(p) = self.ask_output() {
                                self.s.output = Some(p);
                            }
                        }
                        if self.s.output.is_some() && ui.small_button("Use default").clicked() {
                            self.s.output = None;
                        }
                    });
                });

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(4.0);
                let can_start = !self.s.inputs.is_empty() && self.engine_status.is_ok() && !self.running();
                ui.horizontal_wrapped(|ui| {
                    let label = if self.s.watch && self.has_folder() { "▶  Scan and watch" } else { "▶  Scan certificates" };
                    let start = egui::Button::new(RichText::new(label).size(15.0).strong().color(Color32::WHITE))
                        .fill(pal.accent)
                        .min_size(egui::vec2(170.0, 34.0));
                    if ui.add_enabled(can_start, start).on_hover_text("F5").clicked() {
                        self.start();
                    }
                    if self.running() {
                        let stop = if self.s.watch { "■ Stop watching" } else { "■ Stop" };
                        if ui.button(stop).on_hover_text("Esc").clicked() {
                            self.stop();
                        }
                    }
                });
                ui.weak("Settings are remembered for next time.");
            });
        });
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        egui::Panel::bottom("bottom").show(ui, |ui| {
            ui.add_space(6.0);
            if self.running() || self.total > 0 {
                let frac = if self.total == 0 { 0.0 } else { self.done as f32 / self.total as f32 };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("{} / {}", self.done, self.total))
                        .fill(pal.accent)
                        .animate(self.running() && self.done < self.total),
                );
                if self.done > 0 {
                    let mut parts = Vec::new();
                    if let Some(last) = self.last_secs {
                        parts.push(format!("Last: {}", fmt_duration(Duration::from_secs_f64(last))));
                    }
                    parts.push(format!("Average read time: {}", fmt_duration(Duration::from_secs_f64(self.ocr_secs_total / self.done as f64))));
                    if let Some(r) = timing::rate(self.done, self.total, self.busy) {
                        let at_once = self.workers();
                        let note = if at_once > 1 { format!(" ({at_once} at once)") } else { String::new() };
                        parts.push(format!("{:.0} certificates per hour{note}", r.per_hour));
                        if let Some(left) = r.remaining.filter(|_| self.running()) {
                            parts.push(format!("about {} left", fmt_duration(left)));
                        }
                    }
                    if let Some(t) = self.run_started {
                        let end = self.run_ended.unwrap_or_else(Instant::now);
                        parts.push(format!("Elapsed: {}", fmt_duration(end - t)));
                    }
                    ui.label(RichText::new(parts.join("  ·  ")).weak());
                }
            } else {
                ui.weak("Ready.   F5 scan  ·  Esc stop or close  ·  / search  ·  ↑ ↓ move between certificates in review");
            }
            if let Some(folders) = self.watching {
                ui.horizontal(|ui| {
                    ui.spinner();
                    let f = if folders == 1 { "folder" } else { "folders" };
                    ui.label(RichText::new(format!("Watching {folders} {f} for new scans…")).color(pal.accent));
                    if let Some(n) = &self.last_added {
                        ui.weak(format!("Last added: {n}"));
                    }
                });
            }
            ui.horizontal(|ui| {
                if let Some(s) = &self.summary {
                    ui.label(s);
                }
                if let Some(out) = self.last_output.clone() {
                    if !self.running() && out.is_file() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Open folder").clicked() {
                                if let Some(d) = out.parent() {
                                    open_path(d);
                                }
                            }
                            if ui.button("Open CSV").clicked() {
                                open_path(&out);
                            }
                            let log = timing::log_path_for(&out);
                            if log.is_file() && ui.button("Open log").clicked() {
                                open_path(&log);
                            }
                        });
                    }
                }
            });
            ui.add_space(6.0);
        });
    }

    fn main_area(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, pal: &Palette) {
        egui::CentralPanel::default().show(ui, |ui| {
            // Alerts for flagged certificates
            let mut open = None;
            let mut dismiss = None;
            for (i, t) in self.toasts.iter().enumerate() {
                let (fg, bg, title) = match t.kind {
                    Kind::Err => (pal.bad, pal.bad_bg, "Could not read"),
                    Kind::Dup => (pal.accent, pal.accent_bg, "Duplicate"),
                    _ => (pal.warn, pal.warn_bg, "Needs checking"),
                };
                egui::Frame::new()
                    .fill(bg)
                    .stroke(egui::Stroke::new(1.0, fg))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(title).strong().color(fg));
                            ui.label(&t.text);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("✕").clicked() {
                                    dismiss = Some(i);
                                }
                                if ui.button("Review").clicked() {
                                    open = Some(t.file.clone());
                                }
                            });
                        });
                    });
            }
            if let Some(i) = dismiss {
                self.toasts.remove(i);
            }
            if let Some(f) = open {
                self.open_review(ctx, &f);
            }

            if self.header.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.weak("Add a folder on the left, then press Scan (F5).\nEach certificate appears here as it's read.");
                });
                return;
            }

            // Filters + search
            ui.horizontal_wrapped(|ui| {
                for (f, label) in [
                    (Filter::All, "All"),
                    (Filter::Check, "Needs checking"),
                    (Filter::Dup, "Duplicates"),
                    (Filter::Err, "Errors"),
                    (Filter::Checked, "Checked"),
                ] {
                    let n = self.entries.iter().filter(|e| self.in_filter(e, f)).count();
                    if ui.selectable_label(self.filter == f, format!("{label}  {n}")).clicked() {
                        self.filter = f;
                    }
                }
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search name, serial or registration no.   /")
                        .desired_width(f32::INFINITY),
                );
                if self.focus_search {
                    resp.request_focus();
                    self.focus_search = false;
                }
            });
            ui.add_space(4.0);

            // One row per certificate; ▸ shows its subjects
            let per_subject = self.col("subject").is_some();
            let vis = self.visible();
            let mut lines = Vec::new();
            for &i in &vis {
                lines.push(Line::Cert(i));
                let e = &self.entries[i];
                if self.expanded.contains(&e.file) {
                    let n = if per_subject {
                        e.rows.len()
                    } else {
                        self.cell(e, "subjects").split('|').filter(|s| !s.trim().is_empty()).count()
                    };
                    lines.extend((0..n).map(|k| Line::Sub(i, k)));
                }
            }
            if lines.is_empty() {
                ui.weak("Nothing matches this filter or search.");
                return;
            }

            let cxc_cols = self.col("exam").is_some();
            let extra: Vec<usize> = if cxc_cols {
                Vec::new()
            } else {
                (0..self.header.len())
                    .filter(|&i| !["file", "batch", "status", "raw_text"].contains(&self.header[i].as_str()))
                    .collect()
            };
            let mut heads: Vec<String> = vec![String::new(), "file".into(), "time".into(), "status".into()];
            if cxc_cols {
                heads.extend(["candidate name", "exam", "subjects", "passes", "sitting", "batch", "certificate serial"].map(String::from));
            } else {
                heads.extend(extra.iter().map(|&i| self.header[i].replace('_', " ")));
                heads.push("batch".into());
            }
            let selected = self.review.as_ref().map(|r| r.file.clone());
            let follow = self.running() && self.filter == Filter::All && self.search.is_empty();
            let mut actions: Vec<Action> = Vec::new();

            egui::ScrollArea::horizontal().show(ui, |ui| {
                ui.style_mut().interaction.selectable_labels = false;
                let mut tb = TableBuilder::new(ui).striped(true).resizable(true).sense(egui::Sense::click()).stick_to_bottom(follow);
                tb = tb
                    .column(Column::exact(24.0))
                    .column(Column::initial(150.0).at_least(80.0).clip(true))
                    .column(Column::initial(56.0))
                    .column(Column::initial(220.0).at_least(80.0).clip(true));
                for _ in 4..heads.len() {
                    tb = tb.column(Column::initial(130.0).at_least(50.0).clip(true));
                }
                tb.header(24.0, |mut h| {
                    for t in &heads {
                        h.col(|ui| {
                            ui.strong(t.as_str());
                        });
                    }
                })
                .body(|body| {
                    body.rows(22.0, lines.len(), |mut row| match lines[row.index()] {
                        Line::Cert(i) => {
                            let e = &self.entries[i];
                            let st = self.status(e);
                            let k = kind_of(st);
                            let is_sel = selected.as_deref() == Some(e.file.as_str());
                            row.set_selected(is_sel);
                            row.col(|ui| {
                                let open = self.expanded.contains(&e.file);
                                if ui.add(egui::Button::new(if open { "▾" } else { "▸" }).frame(false)).on_hover_text("Show subjects").clicked() {
                                    actions.push(Action::Toggle(e.file.clone()));
                                }
                            });
                            row.col(|ui| {
                                ui.label(file_name(&e.file)).on_hover_text(&e.file);
                            });
                            row.col(|ui| {
                                if let Some(s) = e.secs {
                                    ui.label(format!("{s:.1} s"));
                                }
                            });
                            row.col(|ui| {
                                // On the blue selected row, plain (white) text reads better than the status colour.
                                let t = if is_sel { RichText::new(st).color(Color32::WHITE) } else { RichText::new(st).color(pal.of(k)) };
                                ui.label(t).on_hover_text(st);
                            });
                            if cxc_cols {
                                let found = {
                                    let f = self.cell(e, "subjects_found");
                                    if f.is_empty() {
                                        let sc = self.col("subject");
                                        e.rows.iter().filter(|r| sc.and_then(|c| r.get(c)).is_some_and(|s| !s.is_empty())).count().to_string()
                                    } else {
                                        f.to_string()
                                    }
                                };
                                let exp = self.cell(e, "subjects_expected");
                                let passes = if self.col("passes").is_some() {
                                    self.cell(e, "passes").to_string()
                                } else {
                                    let max = if self.cell(e, "exam") == "CAPE" { 5 } else { 3 };
                                    let gi = self.col("grade_num");
                                    e.rows
                                        .iter()
                                        .filter(|r| gi.and_then(|c| r.get(c)).and_then(|g| g.parse::<u8>().ok()).is_some_and(|g| g <= max))
                                        .count()
                                        .to_string()
                                };
                                let name = self.cell(e, "candidate_name");
                                for v in [
                                    if name.is_empty() { "—".to_string() } else { name.to_string() },
                                    self.cell(e, "exam").to_string(),
                                    if exp.is_empty() { found } else { format!("{found} of {exp}") },
                                    if k == Kind::Err { String::new() } else { passes },
                                    self.cell(e, "sitting").to_string(),
                                    self.cell(e, "batch").to_string(),
                                    self.cell(e, "certificate_serial").to_string(),
                                ] {
                                    row.col(|ui| {
                                        ui.label(&v).on_hover_text(&v);
                                    });
                                }
                            } else {
                                for &c in &extra {
                                    let v = e.rows.first().and_then(|r| r.get(c)).cloned().unwrap_or_default();
                                    row.col(|ui| {
                                        ui.label(&v).on_hover_text(&v);
                                    });
                                }
                                let b = self.cell(e, "batch").to_string();
                                row.col(|ui| {
                                    ui.label(b);
                                });
                            }
                            if row.response().clicked() {
                                actions.push(Action::Open(e.file.clone()));
                            }
                        }
                        Line::Sub(i, k) => {
                            let e = &self.entries[i];
                            let (subj, level, grade, profile) = if per_subject {
                                let r = &e.rows[k];
                                let g = |n: &str| self.col(n).and_then(|c| r.get(c)).cloned().unwrap_or_default();
                                (g("subject"), g("level"), g("grade"), g("profile"))
                            } else {
                                let part = self.cell(e, "subjects").split('|').map(str::trim).filter(|s| !s.is_empty()).nth(k).unwrap_or("").to_string();
                                (part, String::new(), String::new(), String::new())
                            };
                            for _ in 0..4 {
                                row.col(|_| {});
                            }
                            row.col(|ui| {
                                ui.weak(&subj);
                            });
                            row.col(|ui| {
                                ui.weak(&level);
                            });
                            row.col(|ui| {
                                if grade.is_empty() && per_subject {
                                    ui.colored_label(pal.warn, "unreadable");
                                } else {
                                    ui.weak(&grade);
                                }
                            });
                            row.col(|ui| {
                                ui.weak(&profile).on_hover_text(&profile);
                            });
                            for _ in 8..heads.len() {
                                row.col(|_| {});
                            }
                        }
                    });
                });
            });
            for a in actions {
                match a {
                    Action::Toggle(f) => {
                        if !self.expanded.remove(&f) {
                            self.expanded.insert(f);
                        }
                    }
                    Action::Open(f) => self.open_review(ctx, &f),
                }
            }
        });
    }

    fn review_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, pal: &Palette) {
        let mut close = false;
        let mut step = 0isize;
        let mut check = false;
        let mut next = false;
        let mut changed = false;
        let header = self.header.clone();
        let col = |n: &str| header.iter().position(|h| h == n);
        let per_subject = col("subject").is_some();
        let cxc_cols = col("exam").is_some();

        egui::Panel::right("review").resizable(true).default_size(520.0).min_size(380.0).show(ui, |ui| {
            let Some(r) = self.review.as_mut() else { return };
            let st = col("status").and_then(|i| r.draft.first().and_then(|x| x.get(i))).cloned().unwrap_or_default();
            let k = kind_of(&st);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.strong(file_name(&r.file));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close  Esc").clicked() {
                        close = true;
                    }
                    if ui.button("▶").on_hover_text("Next (↓)").clicked() {
                        step = 1;
                    }
                    if ui.button("◀").on_hover_text("Previous (↑)").clicked() {
                        step = -1;
                    }
                });
            });
            ui.separator();

            egui::Panel::bottom("review-actions").show(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.weak("Saved to the CSV when marked checked.");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let b = egui::Button::new(RichText::new("Mark checked").strong().color(Color32::WHITE)).fill(pal.accent);
                        if ui.add(b).clicked() {
                            check = true;
                        }
                        if ui.button("Next to check").clicked() {
                            next = true;
                        }
                    });
                });
                ui.add_space(4.0);
            });

            egui::ScrollArea::vertical().show(ui, |ui| {
                let why = match k {
                    Kind::Ok if is_checked(&st) => "Checked and saved.".to_string(),
                    Kind::Ok => "Everything was read cleanly.".to_string(),
                    Kind::Dup => format!("{st}. Set the paper aside; nothing needs correcting."),
                    Kind::Err => "The scan could not be read. Rescan the paper, or type the details from it here.".to_string(),
                    Kind::Flag => format!("Check against the scan: {st}."),
                };
                let bg = match k {
                    Kind::Ok | Kind::Dup => pal.accent_bg,
                    Kind::Err => pal.bad_bg,
                    Kind::Flag => pal.warn_bg,
                };
                egui::Frame::new().fill(bg).corner_radius(6.0).inner_margin(8).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(why);
                });
                ui.add_space(6.0);

                // Certificate details: an edit changes every row of the certificate
                let fields: Vec<(String, String)> = if cxc_cols {
                    [
                        ("exam", "Exam"),
                        ("candidate_name", "Candidate name"),
                        ("ucn", "UCN"),
                        ("candidate_code", "Candidate code"),
                        ("date_of_birth", "Date of birth"),
                        ("registration_number", "Registration no."),
                        ("sitting", "Sitting"),
                        ("exam_year", "Exam year"),
                        ("certificate_serial", "Serial"),
                        ("subjects_expected", "Subjects on certificate"),
                    ]
                    .iter()
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .collect()
                } else {
                    header
                        .iter()
                        .filter(|h| !["file", "batch", "status", "raw_text"].contains(&h.as_str()))
                        .map(|h| (h.clone(), h.replace('_', " ")))
                        .collect()
                };
                egui::Grid::new("fields").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    for (name, label) in &fields {
                        let Some(c) = col(name) else { continue };
                        let mut v = r.draft.first().and_then(|x| x.get(c)).cloned().unwrap_or_default();
                        ui.label(label.as_str());
                        let mut te = egui::TextEdit::singleline(&mut v).desired_width(f32::INFINITY);
                        if name == "date_of_birth" {
                            te = te.hint_text("YYYY-MM-DD");
                        }
                        if ui.add(te).changed() {
                            for row in r.draft.iter_mut() {
                                if let Some(x) = row.get_mut(c) {
                                    *x = v.clone();
                                }
                            }
                            changed = true;
                        }
                        ui.end_row();
                    }
                });
                ui.add_space(8.0);

                if per_subject {
                    ui.strong("Subjects");
                    let (cs, cl, cg, cn) = (col("subject"), col("level"), col("grade"), col("grade_num"));
                    let mut remove = None;
                    egui::Grid::new("subs").num_columns(4).striped(true).spacing([6.0, 4.0]).show(ui, |ui| {
                        ui.weak("Subject");
                        ui.weak("Level");
                        ui.weak("Grade");
                        ui.label("");
                        ui.end_row();
                        for (ri, row) in r.draft.iter_mut().enumerate() {
                            if let Some(c) = cs {
                                if ui.add_sized([220.0, 22.0], egui::TextEdit::singleline(&mut row[c]).hint_text("subject")).changed() {
                                    changed = true;
                                }
                            }
                            if let Some(c) = cl {
                                if ui.add_sized([90.0, 22.0], egui::TextEdit::singleline(&mut row[c])).changed() {
                                    changed = true;
                                }
                            }
                            if let Some(c) = cg {
                                let cur = GRADES.iter().position(|g| *g == row[c]).unwrap_or(0);
                                let mut pick = cur;
                                egui::ComboBox::from_id_salt(("grade", ri))
                                    .width(90.0)
                                    .selected_text(RichText::new(GRADES[cur]).color(if cur == 0 { pal.warn } else { ui.visuals().text_color() }))
                                    .show_ui(ui, |ui| {
                                        for (n, g) in GRADES.iter().enumerate() {
                                            ui.selectable_value(&mut pick, n, *g);
                                        }
                                    });
                                if pick != cur {
                                    row[c] = if pick == 0 { String::new() } else { GRADES[pick].to_string() };
                                    if let Some(n) = cn {
                                        row[n] = if pick == 0 { String::new() } else { pick.to_string() };
                                    }
                                    changed = true;
                                }
                            }
                            if ui.small_button("✕").on_hover_text("Remove this subject").clicked() {
                                remove = Some(ri);
                            }
                            ui.end_row();
                        }
                    });
                    if let Some(ri) = remove.filter(|_| r.draft.len() > 1) {
                        r.draft.remove(ri);
                        changed = true;
                    }
                    if ui.button("+ Add a missing subject").clicked() {
                        if let Some(mut nr) = r.draft.first().cloned() {
                            for c in [cs, cg, cn, col("profile")].into_iter().flatten() {
                                nr[c].clear();
                            }
                            r.draft.push(nr);
                            changed = true;
                        }
                    }
                } else if let Some(c) = col("subjects") {
                    ui.strong("Subjects");
                    ui.weak("One per line, e.g. BIOLOGY (GENERAL) 3");
                    let mut v = r.draft[0][c].replace(" | ", "\n");
                    if ui.add(egui::TextEdit::multiline(&mut v).desired_width(f32::INFINITY).desired_rows(6)).changed() {
                        r.draft[0][c] = v.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" | ");
                        changed = true;
                    }
                }
            });
        });

        if changed {
            self.recheck_draft();
        }
        if close {
            self.review = None;
        } else if step != 0 {
            self.step_review(ctx, step);
        } else if next {
            let cur = self.review.as_ref().map(|r| r.file.clone());
            self.next_to_check(ctx, cur.as_deref());
        } else if check {
            self.mark_checked(ctx);
        }
    }

    /// The scan viewer, beside the fields or in its own window.
    fn scan_view(&mut self, ui: &mut egui::Ui, popped: bool) {
        let Some(r) = self.review.as_mut() else { return };
        let asked = r.scan.show(ui, &mut self.view, popped);
        // Remember the view once the mouse is let go, not on every frame of a drag
        if !ui.input(|i| i.pointer.any_down()) && self.s.scan_view != self.view {
            self.s.scan_view = self.view;
        }
        if asked.open_outside {
            open_path(Path::new(&r.file));
        }
        if asked.pop {
            self.s.scan_popped = !self.s.scan_popped;
        }
    }

    /// The popped-out scan window. Closing it puts the scan back beside the fields.
    fn scan_window(&mut self, ctx: &egui::Context) {
        let title = self.review.as_ref().map(|r| format!("Scan · {}", file_name(&r.file))).unwrap_or_default();
        let id = egui::ViewportId::from_hash_of("scan-window");
        let builder = egui::ViewportBuilder::default().with_title(title).with_inner_size([900.0, 1100.0]);
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            egui::CentralPanel::default().show(ui, |ui| self.scan_view(ui, true));
            if ui.input(|i| i.viewport().close_requested()) {
                self.s.scan_popped = false;
            }
        });
    }
}
