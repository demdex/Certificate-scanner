//! The scan job: OCR workers, CSV writing, duplicate check and folder watching.

use crate::core::{CompiledRule, Engine, FolderWatcher, collect_files, compile_rules, existing_csv, extract};
use crate::cxc;
use crate::timing::{TimingLog, fmt_duration};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------- background job ----------

/// What kind of certificate is being read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// CXC CSEC / CAPE result slips, with the chosen CSV layout
    Cxc(cxc::Layout),
    /// Generic certificates, fields from fields.toml
    Custom,
}

pub enum Msg {
    Header(Vec<String>),
    /// Rows already in the CSV from earlier runs (shown, not re-scanned)
    Existing(Vec<Vec<String>>),
    /// More files queued for OCR
    Queued(usize),
    /// All CSV rows produced from one file
    Rows { rows: Vec<Vec<String>>, file: String, secs: f64 },
    /// Watching: idle, waiting for new scans
    Watching { folders: usize },
    Finished { ok: usize, failed: usize, cancelled: bool },
    Fatal(String),
    /// Something to tell the person that doesn't stop the job
    Notice(String),
}

pub struct JobSettings {
    pub inputs: Vec<PathBuf>,
    pub recursive: bool,
    pub raw_text: bool,
    pub dump_text: bool,
    pub dpi: Option<u32>,
    pub rules_src: String,
    pub mode: Mode,
    pub output: PathBuf,
    pub engine: Engine,
    pub watch: bool,
    pub skip_known: bool,
    /// How many certificates are OCR'd at the same time
    pub workers: usize,
    /// Box / batch label written on every row
    pub batch: String,
}

/// Requests from the window to the running job.
pub enum Cmd {
    /// Replace a certificate's rows in the CSV (a person corrected and checked it)
    Replace { file: String, rows: Vec<Vec<String>>, note: String },
}

const POLL_EVERY: Duration = Duration::from_secs(2);

pub fn run_job(s: JobSettings, tx: Sender<Msg>, cancel: Arc<AtomicBool>, cmds: Receiver<Cmd>) {
    if let Err(e) = run_job_inner(&s, &tx, &cancel, &cmds) {
        let _ = tx.send(Msg::Fatal(format!("{e:#}")));
    }
}

struct Scanner<'a> {
    s: &'a JobSettings,
    rules: Vec<CompiledRule>,
    header: Vec<String>,
    wtr: Option<csv::Writer<std::fs::File>>,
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
        let path = file.display().to_string();
        let rows = match ocr {
            Ok(text) => {
                if s.dump_text {
                    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
                    let _ = std::fs::write(self.text_dir.join(format!("{stem}.txt")), &text);
                }
                let mut rows = self.extract_rows(&text, file);
                for r in &mut rows {
                    r.insert(0, s.batch.clone());
                    r.insert(0, path.clone());
                    if s.raw_text {
                        r.push(text.clone());
                    }
                }
                self.ok += 1;
                rows
            }
            Err(e) => {
                // One row: file name + error in the status column
                let mut r = vec![String::new(); self.header.len()];
                r[0] = path.clone();
                r[1] = s.batch.clone();
                if let Some(i) = self.header.iter().position(|h| h == "status") {
                    r[i] = format!("error: {e:#}");
                }
                self.failed += 1;
                vec![r]
            }
        };
        let w = self.wtr.as_mut().ok_or_else(|| anyhow::anyhow!("CSV not open"))?;
        for r in &rows {
            w.write_record(r)?;
        }
        w.flush()?;
        // Timing log: one line per certificate, with its result
        let status_i = self.header.iter().position(|h| h == "status");
        let result = status_i.and_then(|i| rows.first().and_then(|r| r.get(i))).cloned().unwrap_or_default();
        self.timing.event("scanned", &path, Some(secs), &result);
        self.ocr_secs += secs;
        let _ = tx.send(Msg::Rows { rows, file: path, secs });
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
pub fn rewrite_csv(path: &Path, header: &[String], rows: &[Vec<String>]) -> anyhow::Result<()> {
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

fn run_job_inner(s: &JobSettings, tx: &Sender<Msg>, cancel: &Arc<AtomicBool>, cmds: &Receiver<Cmd>) -> anyhow::Result<()> {
    let mut header = vec!["file".to_string(), "batch".to_string()];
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
        "{} file(s) queued; {} at once; {}; {}; batch '{}'",
        files.len(),
        s.workers.max(1),
        s.dpi.map(|d| format!("{d} dpi")).unwrap_or_else(|| "standard dpi".into()),
        if s.watch { "watching folders" } else { "single pass" },
        s.batch
    );
    timing.event("session start", "", None, &settings);
    let mut sc = Scanner { s, rules, header, wtr: Some(wtr), text_dir, timing, started: Instant::now(), ocr_secs: 0.0, seen, ok: 0, failed: 0 };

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
        while let Ok(cmd) = cmds.try_recv() {
            match cmd {
                Cmd::Replace { file, rows, note } => {
                    // Close our handle, rewrite the file, reopen for appending
                    drop(sc.wtr.take());
                    let result = replace_file_rows(&s.output, &sc.header, &file, &rows);
                    let f = std::fs::OpenOptions::new().append(true).open(&s.output)?;
                    sc.wtr = Some(csv::WriterBuilder::new().has_headers(false).from_writer(f));
                    match result {
                        Ok(()) => sc.timing.event("checked", &file, None, &note),
                        Err(e) => { let _ = tx.send(Msg::Notice(format!("Couldn't save the correction to {file}: {e:#}"))); }
                    }
                }
            }
        }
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


/// Replace every row of `file` in the CSV with `rows` (kept at the same place), via a temp file.
pub fn replace_file_rows(csv_path: &Path, header: &[String], file: &str, rows: &[Vec<String>]) -> anyhow::Result<()> {
    let mut rdr = csv::ReaderBuilder::new().flexible(true).from_path(csv_path)?;
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut placed = false;
    for rec in rdr.records() {
        let r: Vec<String> = rec?.iter().map(str::to_string).collect();
        if r.first().map(String::as_str) == Some(file) {
            if !placed {
                out.extend(rows.iter().cloned());
                placed = true;
            }
        } else {
            out.push(r);
        }
    }
    if !placed {
        out.extend(rows.iter().cloned());
    }
    rewrite_csv(csv_path, header, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_rows_keeps_order_and_others() {
        let p = std::env::temp_dir().join(format!("cert2csv-replace-{}.csv", std::process::id()));
        let h: Vec<String> = ["file", "x", "status"].iter().map(|s| s.to_string()).collect();
        let row = |f: &str, x: &str| vec![f.to_string(), x.to_string(), "flag".to_string()];
        rewrite_csv(&p, &h, &[row("a", "1"), row("b", "1"), row("b", "2"), row("c", "1")]).unwrap();
        replace_file_rows(&p, &h, "b", &[row("b", "9")]).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text, "file,x,status\na,1,flag\nb,9,flag\nc,1,flag\n");
        let _ = std::fs::remove_file(&p);
    }
}
