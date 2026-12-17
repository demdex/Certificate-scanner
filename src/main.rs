//! cert2csv — desktop app: scan certificates with OCRia-nano-1.5, export to CSV.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod core;
mod cxc;
mod timing;

use crate::timing::{TimingLog, fmt_duration};
use crate::core::{CompiledRule, Engine, FolderWatcher, app_dir, collect_files, compile_rules, existing_csv, extract};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::Mutex;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Certificate Scanner — OCRia-nano-1.5")
            .with_inner_size([980.0, 720.0])
            .with_min_inner_size([720.0, 520.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "cert2csv",
        options,
        Box::new(|_cc| Ok(Box::new(App::new()))),
    )
}

// ---------- background job ----------

/// What kind of certificate is being read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// CXC CSEC / CAPE result slips, with the chosen CSV layout
    Cxc(cxc::Layout),
    /// Generic certificates, fields from fields.toml
    Custom,
}

enum Msg {
    Header(Vec<String>),
    /// Rows already in the CSV from earlier runs (shown, not re-scanned)
    Existing(Vec<Vec<String>>),
    /// More files queued for OCR
    Queued(usize),
    /// All CSV rows produced from one file
    Rows { rows: Vec<Vec<String>>, log: String, file: String, secs: f64 },
    /// Watching: idle, waiting for new scans
    Watching { folders: usize },
    Finished { ok: usize, failed: usize, cancelled: bool },
    Fatal(String),
}

struct JobSettings {
    inputs: Vec<PathBuf>,
    recursive: bool,
    raw_text: bool,
    dump_text: bool,
    dpi: Option<u32>,
    rules_src: String,
    mode: Mode,
    output: PathBuf,
    engine: Engine,
    watch: bool,
    skip_known: bool,
    /// How many certificates are OCR'd at the same time
    workers: usize,
}

const POLL_EVERY: Duration = Duration::from_secs(2);

fn run_job(s: JobSettings, tx: Sender<Msg>, cancel: Arc<AtomicBool>) {
    if let Err(e) = run_job_inner(&s, &tx, &cancel) {
        let _ = tx.send(Msg::Fatal(format!("{e:#}")));
    }
}

struct Scanner<'a> {
    s: &'a JobSettings,
    rules: Vec<CompiledRule>,
    header: Vec<String>,
    wtr: csv::Writer<std::fs::File>,
    text_dir: PathBuf,
    timing: TimingLog,
    started: Instant,
    ocr_secs: f64,
    /// Certificates already in the CSV: duplicate key -> (file it first came from, registration number)
    seen: HashMap<String, (String, String)>,
    ok: usize,
    failed: usize,
}

impl Scanner<'_> {
    /// Turn one file's OCR result into CSV rows and write them.
    fn handle(&mut self, file: &Path, ocr: anyhow::Result<String>, secs: f64, tx: &Sender<Msg>) -> anyhow::Result<()> {
        let s = self.s;
        let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
        let path = file.display().to_string();
        let (rows, log) = match ocr {
            Ok(text) => {
                if s.dump_text {
                    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
                    let _ = std::fs::write(self.text_dir.join(format!("{stem}.txt")), &text);
                }
                let mut rows = self.extract_rows(&text, file);
                for r in &mut rows {
                    r.insert(0, path.clone());
                    if s.raw_text {
                        r.push(text.clone());
                    }
                }
                self.ok += 1;
                (rows, format!("✔ {name}"))
            }
            Err(e) => {
                // One row: file name + error in the status column
                let mut r = vec![String::new(); self.header.len()];
                r[0] = path.clone();
                if let Some(i) = self.header.iter().position(|h| h == "status") {
                    r[i] = format!("error: {e:#}");
                }
                self.failed += 1;
                (vec![r], format!("✖ {name}: {e:#}"))
            }
        };
        for r in &rows {
            self.wtr.write_record(r)?;
        }
        self.wtr.flush()?;
        // Timing log: one line per certificate, with its result
        let status_i = self.header.iter().position(|h| h == "status");
        let result = status_i.and_then(|i| rows.first().and_then(|r| r.get(i))).cloned().unwrap_or_default();
        self.timing.event("scanned", &path, Some(secs), &result);
        self.ocr_secs += secs;
        let _ = tx.send(Msg::Rows { rows, log, file: path, secs });
        Ok(())
    }

    /// Rows for one certificate's OCR text, without the file/raw_text columns.
    fn extract_rows(&mut self, text: &str, file: &Path) -> Vec<Vec<String>> {
        match self.s.mode {
            Mode::Cxc(layout) => {
                let cert = cxc::parse(text);
                let mut rows = cxc::rows(&cert, layout);
                if let Some(key) = cert.dup_key() {
                    let path = file.display().to_string();
                    match self.seen.get(&key) {
                        Some((first, reg)) if *first != path && cxc::same_certificate(reg, &cert.registration_number) => {
                            let name = Path::new(first).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(first.clone());
                            cxc::mark_duplicate(&mut rows, &name);
                        }
                        Some(_) => {}
                        None => {
                            self.seen.insert(key, (path, cert.registration_number.clone()));
                        }
                    }
                }
                rows
            }
            Mode::Custom => {
                let mut row = Vec::new();
                let mut missing = Vec::new();
                for rule in &self.rules {
                    let v = extract(text, rule).unwrap_or_default();
                    if v.is_empty() {
                        missing.push(rule.name.as_str());
                    }
                    row.push(v);
                }
                row.push(if missing.is_empty() { "ok".into() } else { format!("missing: {}", missing.join(", ")) });
                vec![row]
            }
        }
    }
}

/// Replace a CSV's contents with `header` + `rows` (written to a temp file first).
fn rewrite_csv(path: &Path, header: &[String], rows: &[Vec<String>]) -> anyhow::Result<()> {
    let tmp = path.with_extension("csv.tmp");
    {
        let mut w = csv::Writer::from_path(&tmp)?;
        w.write_record(header)?;
        for r in rows {
            w.write_record(r)?;
        }
        w.flush()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn run_job_inner(s: &JobSettings, tx: &Sender<Msg>, cancel: &Arc<AtomicBool>) -> anyhow::Result<()> {
    let mut header = vec!["file".to_string()];
    let rules: Vec<CompiledRule> = match s.mode {
        Mode::Cxc(layout) => {
            header.extend(cxc::header(layout));
            Vec::new()
        }
        Mode::Custom => {
            let rules = compile_rules(&s.rules_src)?;
            header.extend(rules.iter().map(|r| r.name.clone()));
            header.push("status".into());
            rules
        }
    };
    if s.raw_text {
        header.push("raw_text".into());
    }
    let _ = tx.send(Msg::Header(header.clone()));

    // Earlier results in the same CSV: keep them and don't scan those files again
    let mut existing = if s.skip_known { existing_csv(&s.output, &header)? } else { None };

    // Files that failed last time are scanned again: drop their old error rows
    if let Some(rows) = &mut existing {
        let status_i = header.iter().position(|h| h == "status");
        let before = rows.len();
        rows.retain(|r| !status_i.and_then(|i| r.get(i)).is_some_and(|st| st.starts_with("error:")));
        if rows.len() != before {
            rewrite_csv(&s.output, &header, rows)
                .map_err(|e| anyhow::anyhow!("Can't update {} ({e}). Is it open in Excel?", s.output.display()))?;
        }
    }
    let known: HashSet<PathBuf> = existing
        .iter()
        .flatten()
        .filter_map(|r| r.first().map(PathBuf::from))
        .collect();

    let files: Vec<PathBuf> = collect_files(&s.inputs, s.recursive)
        .into_iter()
        .filter(|f| !known.contains(f))
        .collect();
    if files.is_empty() && existing.is_none() && !s.watch {
        anyhow::bail!("No supported certificate files found.");
    }

    // Certificates already in the CSV, for the duplicate check
    let mut seen: HashMap<String, (String, String)> = HashMap::new();
    if matches!(s.mode, Mode::Cxc(_)) {
        let reg_i = header.iter().position(|h| h == "registration_number");
        for r in existing.iter().flatten() {
            if let (Some(key), Some(file)) = (cxc::dup_key_from_row(&header, r), r.first()) {
                let reg = reg_i.and_then(|i| r.get(i)).cloned().unwrap_or_default();
                seen.entry(key).or_insert_with(|| (file.clone(), reg));
            }
        }
    }

    let open_err = |e: std::io::Error| anyhow::anyhow!("Can't write {} ({e}). Is it open in Excel?", s.output.display());
    let wtr = if let Some(rows) = existing {
        let _ = tx.send(Msg::Existing(rows));
        let f = std::fs::OpenOptions::new().append(true).open(&s.output).map_err(open_err)?;
        csv::WriterBuilder::new().has_headers(false).from_writer(f)
    } else {
        let f = std::fs::File::create(&s.output).map_err(open_err)?;
        let mut w = csv::WriterBuilder::new().has_headers(false).from_writer(f);
        w.write_record(&header)?;
        w.flush()?;
        w
    };

    let text_dir = s.output.parent().unwrap_or(Path::new(".")).join("ocr_text");
    if s.dump_text {
        std::fs::create_dir_all(&text_dir)?;
    }
    let mut timing = TimingLog::open(&s.output);
    let settings = format!(
        "{} file(s) queued; {} at once; {}; {}",
        files.len(),
        s.workers.max(1),
        s.dpi.map(|d| format!("{d} dpi")).unwrap_or_else(|| "standard dpi".into()),
        if s.watch { "watching folders" } else { "single pass" }
    );
    timing.event("session start", "", None, &settings);
    let mut sc = Scanner { s, rules, header, wtr, text_dir, timing, started: Instant::now(), ocr_secs: 0.0, seen, ok: 0, failed: 0 };

    // OCR runs in `workers` threads (each a separate engine process). Results come
    // back here, so writing the CSV, the duplicate check and folder watching all
    // stay on this one thread.
    let (work_tx, work_rx) = channel::<PathBuf>();
    let work_rx = Arc::new(Mutex::new(work_rx));
    // None = skipped because Stop was pressed (not written, so picked up next time)
    let (res_tx, res_rx) = channel::<(PathBuf, Option<(anyhow::Result<String>, f64)>)>();
    let pool: Vec<_> = (0..s.workers.max(1))
        .map(|_| {
            let (work_rx, res_tx, engine, dpi) = (work_rx.clone(), res_tx.clone(), s.engine.clone(), s.dpi);
            let cancel = cancel.clone();
            std::thread::spawn(move || loop {
                let next = work_rx.lock().ok().and_then(|rx| rx.recv().ok());
                let Some(file) = next else { break };
                // Time from starting to read this certificate to having its text
                let result = (!cancel.load(Ordering::Relaxed)).then(|| {
                    let t = Instant::now();
                    let text = engine.ocr(&file, dpi);
                    (text, t.elapsed().as_secs_f64())
                });
                if res_tx.send((file, result)).is_err() {
                    break;
                }
            })
        })
        .collect();
    drop(res_tx);

    let mut outstanding = files.len();
    let _ = tx.send(Msg::Queued(files.len()));
    for f in &files {
        work_tx.send(f.clone())?;
    }

    let mut watcher = s.watch.then(|| {
        let dirs: Vec<PathBuf> = s.inputs.iter().filter(|p| p.is_dir()).cloned().collect();
        FolderWatcher::new(dirs, s.recursive, known.into_iter().chain(files.iter().cloned()))
    });
    let mut last_poll = Instant::now();
    let mut told_watching = false;

    loop {
        match res_rx.recv_timeout(Duration::from_millis(200)) {
            Ok((file, Some((result, secs)))) => {
                outstanding -= 1;
                sc.handle(&file, result, secs, tx)?;
            }
            Ok((_, None)) => outstanding -= 1,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let cancelled = cancel.load(Ordering::Relaxed);
        if outstanding == 0 && (cancelled || watcher.is_none()) {
            break;
        }
        // Watch mode: look for new scans every couple of seconds, even while busy
        if let Some(w) = watcher.as_mut().filter(|_| !cancelled) {
            if outstanding == 0 && !told_watching {
                let _ = tx.send(Msg::Watching { folders: w.dir_count() });
                told_watching = true;
            }
            if last_poll.elapsed() >= POLL_EVERY {
                last_poll = Instant::now();
                let new = w.poll();
                if !new.is_empty() {
                    let _ = tx.send(Msg::Queued(new.len()));
                    outstanding += new.len();
                    told_watching = false;
                    for f in new {
                        work_tx.send(f)?;
                    }
                }
            }
        }
    }
    drop(work_tx);
    for t in pool {
        let _ = t.join();
    }
    let stopped = s.watch || cancel.load(Ordering::Relaxed);
    let n = sc.ok + sc.failed;
    let wall = sc.started.elapsed().as_secs_f64();
    let avg = if n > 0 {
        format!("; average read time {:.2} s; {:.0} certificates per hour", sc.ocr_secs / n as f64, n as f64 / wall.max(0.001) * 3600.0)
    } else {
        String::new()
    };
    let summary = format!("{} scanned, {} failed in {}{avg}", sc.ok, sc.failed, fmt_duration(sc.started.elapsed()));
    sc.timing.event(if stopped { "session stopped" } else { "session finished" }, "", Some(sc.started.elapsed().as_secs_f64()), &summary);
    let _ = tx.send(Msg::Finished { ok: sc.ok, failed: sc.failed, cancelled: stopped });
    Ok(())
}

// ---------- app state ----------

struct Job {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

struct App {
    engine: Engine,
    engine_status: Result<String, String>,
    inputs: Vec<PathBuf>,
    recursive: bool,
    raw_text: bool,
    dump_text: bool,
    dpi: Option<u32>,
    fields_path: Option<PathBuf>,
    mode: Mode,
    output: Option<PathBuf>,
    job: Option<Job>,
    total: usize,
    done: usize,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    log: Vec<String>,
    summary: Option<String>,
    last_output: Option<PathBuf>,
    watch: bool,
    skip_known: bool,
    /// Certificates read at once; None = automatic
    workers: Option<usize>,
    /// Some(folders) while idle-watching
    watching: Option<usize>,
    earlier_rows: usize,
    last_added: Option<String>,
    /// Processing time per file this session (seconds)
    file_secs: HashMap<String, f64>,
    last_secs: Option<f64>,
    ocr_secs_total: f64,
    /// Time spent with certificates waiting or being read (excludes idle watching)
    busy: Duration,
    last_tick: Option<Instant>,
    run_started: Option<Instant>,
}

impl App {
    fn new() -> Self {
        let engine = Engine::locate();
        let engine_status = engine.check().map_err(|e| format!("{e:#}"));
        let local_fields = app_dir().join("fields.toml");
        let inputs: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).filter(|p| p.exists()).collect();
        App {
            inputs,
            engine,
            engine_status,
            recursive: true,
            raw_text: false,
            dump_text: false,
            dpi: None,
            fields_path: local_fields.is_file().then_some(local_fields),
            mode: Mode::Cxc(cxc::Layout::PerSubject),
            output: None,
            job: None,
            total: 0,
            done: 0,
            header: Vec::new(),
            rows: Vec::new(),
            log: Vec::new(),
            summary: None,
            last_output: None,
            watch: false,
            skip_known: true,
            workers: None,
            watching: None,
            earlier_rows: 0,
            last_added: None,
            file_secs: HashMap::new(),
            last_secs: None,
            ocr_secs_total: 0.0,
            busy: Duration::ZERO,
            last_tick: None,
            run_started: None,
        }
    }

    fn running(&self) -> bool {
        self.job.is_some()
    }

    fn start(&mut self) {
        let rules_src = match self.fields_path.as_ref().filter(|_| self.mode == Mode::Custom) {
            Some(p) => match std::fs::read_to_string(p) {
                Ok(s) => s,
                Err(e) => {
                    self.summary = Some(format!("Can't read field rules: {e}"));
                    return;
                }
            },
            None => core::DEFAULT_FIELDS.to_string(),
        };
        if self.mode == Mode::Custom && let Err(e) = compile_rules(&rules_src) {
            self.summary = Some(format!("Field rules problem: {e:#}"));
            return;
        }
        let output = match self.output.clone().or_else(|| self.default_output()).or_else(|| self.ask_output()) {
            Some(o) => o,
            None => return,
        };
        self.output = Some(output.clone());

        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let settings = JobSettings {
            inputs: self.inputs.clone(),
            recursive: self.recursive,
            raw_text: self.raw_text,
            dump_text: self.dump_text,
            dpi: self.dpi,
            rules_src,
            mode: self.mode,
            output: output.clone(),
            engine: self.engine.clone(),
            watch: self.watch && self.inputs.iter().any(|p| p.is_dir()),
            skip_known: self.skip_known,
            workers: self.workers.unwrap_or_else(auto_workers),
        };
        let c = cancel.clone();
        std::thread::spawn(move || run_job(settings, tx, c));

        self.job = Some(Job { rx, cancel });
        self.total = 0;
        self.done = 0;
        self.rows.clear();
        self.header.clear();
        self.log.clear();
        self.summary = None;
        self.watching = None;
        self.earlier_rows = 0;
        self.last_added = None;
        self.file_secs.clear();
        self.last_secs = None;
        self.ocr_secs_total = 0.0;
        self.busy = Duration::ZERO;
        self.last_tick = Some(Instant::now());
        self.run_started = Some(Instant::now());
        self.last_output = Some(output);
    }

    fn default_output(&self) -> Option<PathBuf> {
        let first = self.inputs.first()?;
        let dir = if first.is_dir() { first.clone() } else { first.parent()?.to_path_buf() };
        Some(dir.join("certificates.csv"))
    }

    fn ask_output(&self) -> Option<PathBuf> {
        let mut d = rfd::FileDialog::new()
            .add_filter("CSV", &["csv"])
            .set_file_name("certificates.csv");
        if let Some(first) = self.inputs.first() {
            let dir = if first.is_dir() { first.clone() } else { first.parent()?.to_path_buf() };
            d = d.set_directory(dir);
        }
        d.save_file().map(|mut p| {
            if p.extension().is_none() {
                p.set_extension("csv");
            }
            p
        })
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last_tick {
            if self.running() && self.done < self.total {
                self.busy += now - last;
            }
        }
        self.last_tick = Some(now);
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let mut finished = false;
        while let Ok(msg) = job.rx.try_recv() {
            match msg {
                Msg::Header(h) => self.header = h,
                Msg::Existing(rows) => {
                    self.earlier_rows = rows.len();
                    self.rows.extend(rows);
                }
                Msg::Queued(n) => {
                    self.total += n;
                    self.watching = None;
                }
                Msg::Watching { folders } => self.watching = Some(folders),
                Msg::Rows { rows, log, file, secs } => {
                    self.done += 1;
                    self.file_secs.insert(file, secs);
                    self.last_secs = Some(secs);
                    self.ocr_secs_total += secs;
                    self.last_added = rows.first().and_then(|r| r.first()).and_then(|f| Path::new(f).file_name()).map(|n| n.to_string_lossy().to_string());
                    self.rows.extend(rows);
                    self.log.push(log);
                }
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
        }
    }

    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for p in paths {
            if !self.inputs.contains(&p) {
                self.inputs.push(p);
            }
        }
    }
}

/// One fewer than the processor cores (keeps the PC responsive), at most 4:
/// each one is a separate OCR engine using its own memory.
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

// ---------- UI ----------

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.tick();
        self.poll();
        if self.running() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        // Drag-and-drop files/folders onto the window
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| Some(f.path().to_path_buf())).collect());
        if !dropped.is_empty() && !self.running() {
            self.add_paths(dropped);
        }

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("Certificate Scanner");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    match &self.engine_status {
                        Ok(v) => {
                            let src = if self.engine.portable { "portable engine" } else { "installed engine" };
                            ui.colored_label(egui::Color32::from_rgb(40, 150, 70), format!("● OCRia-nano ready ({src}, LiteParse {v})"));
                        }
                        Err(_) => {
                            ui.colored_label(egui::Color32::from_rgb(200, 60, 50), "● OCR engine not found");
                        }
                    }
                });
            });
            if let Err(e) = &self.engine_status {
                ui.label(format!(
                    "{e}\nPut LiteParse in an \"engine\" folder next to this program (see README), or install it and run `lit models pull ocria-nano`."
                ));
            }
            ui.add_space(6.0);
        });

        egui::Panel::left("left").resizable(true).default_size(340.0).show(ui, |ui| {
            ui.add_enabled_ui(!self.running(), |ui| {
                ui.add_space(8.0);
                ui.strong("1. Certificates");
                ui.horizontal(|ui| {
                    if ui.button("Add files…").clicked() {
                        if let Some(f) = rfd::FileDialog::new()
                            .add_filter("Certificates", core::SUPPORTED)
                            .pick_files()
                        {
                            self.add_paths(f);
                        }
                    }
                    if ui.button("Add folder…").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.add_paths([d]);
                        }
                    }
                    if ui.button("Clear").clicked() {
                        self.inputs.clear();
                    }
                });
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_height(110.0);
                    ui.set_width(ui.available_width());
                    if self.inputs.is_empty() {
                        ui.weak("Drag files or folders here");
                    }
                    let mut remove = None;
                    egui::ScrollArea::vertical().id_salt("inputs").max_height(160.0).show(ui, |ui| {
                        for (i, p) in self.inputs.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui.small_button("✕").clicked() {
                                    remove = Some(i);
                                }
                                let kind = if p.is_dir() { "Folder: " } else { "" };
                                ui.label(format!("{kind}{}", p.display())).on_hover_text(p.display().to_string());
                            });
                        }
                    });
                    if let Some(i) = remove {
                        self.inputs.remove(i);
                    }
                });
                ui.checkbox(&mut self.recursive, "Include sub-folders");
                let has_dir = self.inputs.iter().any(|p| p.is_dir());
                ui.add_enabled(has_dir, egui::Checkbox::new(&mut self.watch, "👁 Keep watching folders for new scans"))
                    .on_hover_text("After scanning what's there, keep checking the folders every 2 seconds and scan any new certificate that appears. Press Stop to end.")
                    .on_disabled_hover_text("Add a folder (not just files) to watch it.");

                ui.add_space(12.0);
                ui.strong("2. Options");
                ui.horizontal(|ui| {
                    ui.label("Certificate type:");
                    let is_cxc = matches!(self.mode, Mode::Cxc(_));
                    egui::ComboBox::from_id_salt("certtype")
                        .selected_text(if is_cxc { "CXC (CSEC / CAPE)" } else { "Other (fields.toml rules)" })
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(is_cxc, "CXC (CSEC / CAPE)").clicked() && !is_cxc {
                                self.mode = Mode::Cxc(cxc::Layout::PerSubject);
                            }
                            if ui.selectable_label(!is_cxc, "Other (fields.toml rules)").clicked() {
                                self.mode = Mode::Custom;
                            }
                        });
                });
                if let Mode::Cxc(layout) = &mut self.mode {
                    ui.horizontal(|ui| {
                        ui.label("CSV layout:");
                        egui::ComboBox::from_id_salt("layout")
                            .selected_text(match layout {
                                cxc::Layout::PerSubject => "One row per subject",
                                cxc::Layout::PerCertificate => "One row per certificate",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(layout, cxc::Layout::PerSubject, "One row per subject")
                                    .on_hover_text("Each subject on its own row, with the candidate's details repeated. Best for filtering and pivot tables.");
                                ui.selectable_value(layout, cxc::Layout::PerCertificate, "One row per certificate")
                                    .on_hover_text("One row per certificate: subject count, passes, and all subjects and grades in one column.");
                            });
                    });
                }
                ui.horizontal(|ui| {
                    ui.label("Scan quality:");
                    egui::ComboBox::from_id_salt("dpi")
                        .selected_text(match self.dpi {
                            None => "Standard (250 dpi)",
                            Some(300) => "High (300 dpi)",
                            _ => "Very high (400 dpi)",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.dpi, None, "Standard (250 dpi)");
                            ui.selectable_value(&mut self.dpi, Some(300), "High (300 dpi)");
                            ui.selectable_value(&mut self.dpi, Some(400), "Very high (400 dpi)");
                        });
                });
                ui.horizontal(|ui| {
                    ui.label("Read at once:");
                    let auto = auto_workers();
                    let label = |w: Option<usize>| match w {
                        None => format!("Auto ({auto})"),
                        Some(1) => "1 certificate".to_string(),
                        Some(n) => format!("{n} certificates"),
                    };
                    egui::ComboBox::from_id_salt("workers")
                        .selected_text(label(self.workers))
                        .show_ui(ui, |ui| {
                            for w in [None, Some(1), Some(2), Some(3), Some(4), Some(6), Some(8)] {
                                ui.selectable_value(&mut self.workers, w, label(w));
                            }
                        })
                        .response
                        .on_hover_text("How many certificates are read side by side. Faster for a folder that's already full, or several scanners saving to one folder.\nEach one uses its own memory: on an older or low-memory PC choose 1 or 2.");
                });
                ui.checkbox(&mut self.raw_text, "Add full OCR text column");
                ui.checkbox(&mut self.dump_text, "Save OCR text files (for tuning rules)");
                ui.checkbox(&mut self.skip_known, "Skip certificates already in the CSV (add to it)")
                    .on_hover_text("On: new results are added to the existing CSV and files already in it aren't scanned again.\nOff: the CSV is replaced.");
                if self.mode == Mode::Custom { ui.horizontal_wrapped(|ui| {
                    ui.label("Field rules:");
                    match &self.fields_path {
                        Some(p) => {
                            ui.label(p.file_name().unwrap_or_default().to_string_lossy()).on_hover_text(p.display().to_string());
                        }
                        None => {
                            ui.weak("built-in");
                        }
                    }
                    if ui.small_button("Choose…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("TOML", &["toml"]).pick_file() {
                            self.fields_path = Some(p);
                        }
                    }
                    if self.fields_path.is_some() && ui.small_button("Use built-in").clicked() {
                        self.fields_path = None;
                    }
                }); }

                ui.add_space(12.0);
                ui.strong("3. Save CSV to");
                ui.horizontal(|ui| {
                    let txt = self.output.clone().or_else(|| self.default_output()).map(|p| p.display().to_string()).unwrap_or_else(|| "(certificates.csv in the first folder)".into());
                    ui.label(txt);
                });
                if ui.button("Choose…").clicked() {
                    if let Some(p) = self.ask_output() {
                        self.output = Some(p);
                    }
                }
            });

            ui.add_space(16.0);
            ui.separator();
            ui.add_space(6.0);
            let can_start = !self.inputs.is_empty() && self.engine_status.is_ok() && !self.running();
            ui.horizontal(|ui| {
                let label = if self.watch && self.inputs.iter().any(|p| p.is_dir()) { "▶  Scan and watch" } else { "▶  Scan certificates" };
                let start = egui::Button::new(egui::RichText::new(label).size(16.0))
                    .min_size(egui::vec2(180.0, 34.0));
                if ui.add_enabled(can_start, start).clicked() {
                    self.start();
                }
                if let Some(job) = &self.job {
                    let stop = if self.watch { "■ Stop watching" } else { "■ Stop" };
                    if ui.button(stop).clicked() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                }
            });
        });

        egui::Panel::bottom("bottom").show(ui, |ui| {
            ui.add_space(6.0);
            if self.running() || self.total > 0 {
                let frac = if self.total == 0 { 0.0 } else { self.done as f32 / self.total as f32 };
                ui.add(egui::ProgressBar::new(frac).text(format!("{} / {}", self.done, self.total)).animate(self.running() && self.done < self.total));
                if self.done > 0 {
                    let mut parts = Vec::new();
                    if let Some(last) = self.last_secs {
                        parts.push(format!("Last: {}", fmt_duration(Duration::from_secs_f64(last))));
                    }
                    parts.push(format!("Average read time: {}", fmt_duration(Duration::from_secs_f64(self.ocr_secs_total / self.done as f64))));
                    if let Some(r) = timing::rate(self.done, self.total, self.busy) {
                        let at_once = self.workers.unwrap_or_else(auto_workers);
                        let note = if at_once > 1 { format!(" ({at_once} at once)") } else { String::new() };
                        parts.push(format!("{:.0} certificates per hour{note}", r.per_hour));
                        if let Some(left) = r.remaining.filter(|_| self.running()) {
                            parts.push(format!("about {} left", fmt_duration(left)));
                        }
                    }
                    if let Some(t) = self.run_started {
                        parts.push(format!("Elapsed: {}", fmt_duration(t.elapsed())));
                    }
                    ui.label(egui::RichText::new(parts.join("  ·  ")).weak());
                }
            }
            if let Some(folders) = self.watching {
                ui.horizontal(|ui| {
                    ui.spinner();
                    let f = if folders == 1 { "folder" } else { "folders" };
                    ui.colored_label(egui::Color32::from_rgb(60, 140, 220), format!("Watching {folders} {f} for new scans…"));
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
                        });
                    }
                }
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            if self.header.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.weak("Add certificates on the left, then press Scan.\nResults appear here and are saved to the CSV as they're read.");
                });
                return;
            }
            let ok_rows = self.rows.iter().filter(|r| r.iter().any(|c| c == "ok")).count();
            let earlier = if self.earlier_rows > 0 { format!(" ({} from earlier runs)", self.earlier_rows) } else { String::new() };
            ui.label(format!("{} rows{earlier} — {} complete, {} need checking", self.rows.len(), ok_rows, self.rows.len() - ok_rows));
            ui.add_space(4.0);

            // Show every column except the (long) raw text
            let status_idx = self.header.iter().position(|h| h == "status");
            // file, status, then the extracted fields (raw text is too long to show)
            // Most useful columns first; the CSV keeps its own order
            let first = ["file", "status", "candidate_name", "subject", "level", "grade", "subjects_found", "passes"];
            let mut cols: Vec<usize> = first.iter().filter_map(|n| self.header.iter().position(|h| h == n)).collect();
            let rest: Vec<usize> = (0..self.header.len()).filter(|i| !cols.contains(i) && self.header[*i] != "raw_text").collect();
            cols.extend(rest);
            egui::ScrollArea::horizontal().show(ui, |ui| {
                let mut tb = TableBuilder::new(ui).striped(true).resizable(true).stick_to_bottom(true);
                for (n, _) in cols.iter().enumerate() {
                    tb = tb.column(Column::initial(150.0).at_least(60.0).clip(true));
                    if n == 0 {
                        tb = tb.column(Column::initial(64.0).at_least(48.0)); // processing time
                    }
                }
                tb.header(22.0, |mut h| {
                    for (n, &i) in cols.iter().enumerate() {
                        h.col(|ui| {
                            ui.strong(self.header[i].replace('_', " "));
                        });
                        if n == 0 {
                            h.col(|ui| {
                                ui.strong("time").on_hover_text("Seconds taken to read this certificate (this session only)");
                            });
                        }
                    }
                })
                .body(|body| {
                    body.rows(20.0, self.rows.len(), |mut row| {
                        let idx = row.index();
                        let r = &self.rows[idx];
                        // Time shown once per certificate: on its first row
                        let file = r.first().cloned().unwrap_or_default();
                        let first_of_file = idx == 0 || self.rows[idx - 1].first() != Some(&file);
                        let secs = self.file_secs.get(&file).copied().filter(|_| first_of_file);
                        for (n, &i) in cols.iter().enumerate() {
                            let v = r.get(i).cloned().unwrap_or_default();
                            row.col(|ui| {
                                let shown = if i == 0 {
                                    Path::new(&v).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or(v.clone())
                                } else {
                                    v.clone()
                                };
                                if Some(i) == status_idx && v != "ok" {
                                    ui.colored_label(egui::Color32::from_rgb(200, 120, 30), shown).on_hover_text(v);
                                } else {
                                    ui.label(shown).on_hover_text(v);
                                }
                            });
                            if n == 0 {
                                row.col(|ui| {
                                    if let Some(t) = secs {
                                        ui.label(format!("{t:.1} s"));
                                    }
                                });
                            }
                        }
                    });
                });
            });
        });
    }
}
