//! OCR + field extraction, independent of the GUI.

use anyhow::{Context, Result, bail};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;
use walkdir::WalkDir;

pub const SUPPORTED: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp", "webp", "gif",
];

pub const DEFAULT_FIELDS: &str = include_str!("../fields.toml");

#[derive(Deserialize)]
struct FieldFile {
    field: Vec<FieldRule>,
}

#[derive(Deserialize)]
struct FieldRule {
    name: String,
    patterns: Vec<String>,
}

pub struct CompiledRule {
    pub name: String,
    patterns: Vec<Regex>,
}

pub fn compile_rules(src: &str) -> Result<Vec<CompiledRule>> {
    let parsed: FieldFile = toml::from_str(src).context("parsing field rules TOML")?;
    parsed
        .field
        .into_iter()
        .map(|f| {
            let patterns = f
                .patterns
                .iter()
                .map(|p| {
                    RegexBuilder::new(p)
                        .case_insensitive(true)
                        .multi_line(true)
                        .build()
                        .with_context(|| format!("bad regex for '{}': {p}", f.name))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(CompiledRule { name: f.name, patterns })
        })
        .collect()
}

pub fn extract(text: &str, rule: &CompiledRule) -> Option<String> {
    for re in &rule.patterns {
        if let Some(c) = re.captures(text) {
            let m = c.get(1).or_else(|| c.get(0))?;
            let v = clean(m.as_str());
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

fn clean(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, ':' | ';' | ',' | '.' | '-' | '|' | '_'))
        .trim()
        .to_string()
}

pub fn is_supported(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| SUPPORTED.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn collect_files(inputs: &[PathBuf], recursive: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for input in inputs {
        if input.is_file() {
            if is_supported(input) {
                files.push(input.clone());
            }
            continue;
        }
        let depth = if recursive { usize::MAX } else { 1 };
        for entry in WalkDir::new(input).max_depth(depth).into_iter().flatten() {
            let p = entry.path();
            if p.is_file() && is_supported(p) {
                files.push(p.to_path_buf());
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Folder holding the running program (the portable root).
pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Where the OCR engine lives. Portable layout first, then system install.
#[derive(Clone, Debug)]
pub struct Engine {
    pub lit: PathBuf,
    pub model_dir: Option<PathBuf>,
    pub ort_lib: Option<PathBuf>,
    pub portable: bool,
}

impl Engine {
    pub fn locate() -> Self {
        let engine = app_dir().join("engine");
        let exe = if cfg!(windows) { "lit.exe" } else { "lit" };
        let bundled = engine.join(exe);
        if bundled.is_file() {
            let models = engine.join("models");
            Engine {
                lit: bundled,
                ort_lib: find_ort(&engine),
                model_dir: models.is_dir().then_some(models),
                portable: true,
            }
        } else {
            Engine { lit: PathBuf::from("lit"), model_dir: None, ort_lib: None, portable: false }
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.lit);
        if let Some(m) = &self.model_dir {
            cmd.env("LITEPARSE_MODEL_DIR", m);
        }
        if let Some(o) = &self.ort_lib {
            cmd.env("ORT_DYLIB_PATH", o);
        }
        // pdfium.dll / libpdfium sits next to the bundled lit executable
        if self.portable {
            if let Some(dir) = self.lit.parent() {
                cmd.env("PDFIUM_LIB_PATH", dir);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    /// Returns the LiteParse version string if the engine runs.
    pub fn check(&self) -> Result<String> {
        let out = self.command().arg("--version").output().with_context(|| {
            format!("could not start the OCR engine ({})", self.lit.display())
        })?;
        if !out.status.success() {
            bail!("OCR engine failed to start");
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// OCR one file with OCRia-nano and return plain text.
    pub fn ocr(&self, file: &Path, dpi: Option<u32>) -> Result<String> {
        let mut cmd = self.command();
        cmd.arg("parse")
            .arg(file)
            .args(["--ocr-backend", "ocria-nano", "--format", "text", "-q"]);
        if let Some(d) = dpi {
            cmd.args(["--dpi", &d.to_string()]);
        }
        let out = cmd.output().context("running OCR engine")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            bail!("{}", err.trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Draw the pages of a PDF as PNG images in `out_dir` (page_1.png, page_2.png, …),
    /// using the engine's own PDF renderer. Returns the images in page order.
    pub fn render_pages(&self, file: &Path, out_dir: &Path, dpi: u32) -> Result<Vec<PathBuf>> {
        std::fs::create_dir_all(out_dir).context("making the preview folder")?;
        let out = self
            .command()
            .arg("screenshot")
            .arg(file)
            .arg("-o")
            .arg(out_dir)
            .args(["--dpi", &dpi.to_string(), "-q"])
            .output()
            .context("running the page renderer")?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let mut pages: Vec<(u32, PathBuf)> = std::fs::read_dir(out_dir)?
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let n = p.file_stem()?.to_str()?.strip_prefix("page_")?.parse().ok()?;
                Some((n, p))
            })
            .collect();
        pages.sort();
        if pages.is_empty() {
            bail!("the PDF has no pages to show");
        }
        Ok(pages.into_iter().map(|(_, p)| p).collect())
    }
}

/// Find a bundled ONNX Runtime library anywhere under the engine folder.
fn find_ort(engine: &Path) -> Option<PathBuf> {
    WalkDir::new(engine)
        .max_depth(5)
        .into_iter()
        .flatten()
        .map(|e| e.into_path())
        .find(|p| {
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
            n == "onnxruntime.dll"
                || (n.starts_with("libonnxruntime") && (n.ends_with(".so") || n.contains(".so.") || n.ends_with(".dylib")))
        })
}

// ---------- folder watching ----------

/// Polls folders for new certificate files and reports each one once,
/// only after it has finished being written.
pub struct FolderWatcher {
    dirs: Vec<PathBuf>,
    recursive: bool,
    seen: HashSet<PathBuf>,
    /// path -> (size, modified, consecutive unchanged polls)
    pending: HashMap<PathBuf, (u64, Option<SystemTime>, u8)>,
}

/// Unchanged polls needed before a file counts as finished (with 2 s polls ≈ 4 s).
const STABLE_POLLS: u8 = 2;

impl FolderWatcher {
    /// `already_known` files are never reported (e.g. already OCR'd or already in the CSV).
    pub fn new(dirs: Vec<PathBuf>, recursive: bool, already_known: impl IntoIterator<Item = PathBuf>) -> Self {
        FolderWatcher {
            dirs,
            recursive,
            seen: already_known.into_iter().collect(),
            pending: HashMap::new(),
        }
    }

    pub fn dir_count(&self) -> usize {
        self.dirs.len()
    }

    pub fn mark_seen(&mut self, p: PathBuf) {
        self.pending.remove(&p);
        self.seen.insert(p);
    }

    /// Check the folders once. Returns files that are new and finished writing.
    pub fn poll(&mut self) -> Vec<PathBuf> {
        let current = collect_files(&self.dirs, self.recursive);
        let mut ready = Vec::new();
        for p in current {
            if self.seen.contains(&p) || is_temp_name(&p) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&p) else { continue };
            let (size, modified) = (meta.len(), meta.modified().ok());
            let entry = self.pending.entry(p.clone()).or_insert((size, modified, 0));
            if entry.0 == size && entry.1 == modified && size > 0 {
                entry.2 = entry.2.saturating_add(1);
            } else {
                *entry = (size, modified, 0);
            }
            if entry.2 >= STABLE_POLLS && !is_locked(&p) {
                ready.push(p);
            }
        }
        // Forget pending files that were deleted or renamed away
        self.pending.retain(|p, _| p.exists());
        for p in &ready {
            self.mark_seen(p.clone());
        }
        ready
    }
}

/// Office/scanner temp and hidden files.
fn is_temp_name(p: &Path) -> bool {
    let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    n.starts_with('~') || n.starts_with('.')
}

/// True while another program still has the file open for writing (Windows).
fn is_locked(p: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(p)
            .is_err()
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open(p).is_err()
    }
}

/// Files already listed in an existing CSV, if its columns match `header`.
/// Ok(None) = no CSV yet. Err = CSV exists but has different columns.
pub fn existing_csv(path: &Path, header: &[String]) -> Result<Option<Vec<Vec<String>>>> {
    if !path.is_file() || std::fs::metadata(path)?.len() == 0 {
        return Ok(None);
    }
    let mut rdr = csv::ReaderBuilder::new().flexible(true).from_path(path)?;
    let found: Vec<String> = rdr.headers()?.iter().map(str::to_string).collect();
    if found != header {
        bail!(
            "{} already exists with different columns. Choose a new CSV name, \
             or turn off \"Skip certificates already in the CSV\" to replace it.",
            path.display()
        );
    }
    let mut rows = Vec::new();
    for r in rdr.records() {
        rows.push(r?.iter().map(str::to_string).collect());
    }
    Ok(Some(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_reports_new_finished_files_once() {
        let dir = std::env::temp_dir().join(format!("cert2csv-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old.pdf");
        std::fs::write(&old, b"x").unwrap();

        let mut w = FolderWatcher::new(vec![dir.clone()], true, [old.clone()]);
        assert!(w.poll().is_empty());

        // New file: reported only after it stays unchanged for STABLE_POLLS polls
        let new = dir.join("scan1.jpg");
        std::fs::write(&new, b"partial").unwrap();
        assert!(w.poll().is_empty()); // first sighting
        std::fs::write(&new, b"partial, still writing").unwrap();
        assert!(w.poll().is_empty()); // changed -> counter reset
        assert!(w.poll().is_empty()); // unchanged 1
        assert_eq!(w.poll(), vec![new.clone()]); // unchanged 2 -> ready
        assert!(w.poll().is_empty()); // never reported twice

        // Temp files, empty files and unsupported types are ignored
        std::fs::write(dir.join("~scan2.pdf"), b"x").unwrap();
        std::fs::write(dir.join("empty.png"), b"").unwrap();
        std::fs::write(dir.join("notes.docx"), b"x").unwrap();
        for _ in 0..4 {
            assert!(w.poll().is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_csv_checks_columns() {
        let p = std::env::temp_dir().join(format!("cert2csv-test-{}.csv", std::process::id()));
        std::fs::write(&p, "file,name,status\na.pdf,Jo,ok\n").unwrap();
        let h = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let rows = existing_csv(&p, &h(&["file", "name", "status"])).unwrap().unwrap();
        assert_eq!(rows[0][0], "a.pdf");
        assert!(existing_csv(&p, &h(&["file", "status"])).is_err());
        let _ = std::fs::remove_file(&p);
    }

    const SAMPLE: &str = "SAINT LUCIA TRAINING INSTITUTE\n\
        CERTIFICATE OF COMPLETION\n\
        This is to certify that\n\
        JANE M. DOE\n\
        has successfully completed the course\n\
        Basic Computer Literacy\n\
        Certificate No: STI-2026-00417\n\
        Date of Issue: 14 November 2026\n\
        Grade: Distinction\n";

    #[test]
    fn default_rules_extract_sample() {
        let rules = compile_rules(DEFAULT_FIELDS).unwrap();
        let get = |n: &str| {
            let r = rules.iter().find(|r| r.name == n).unwrap();
            extract(SAMPLE, r).unwrap_or_default()
        };
        assert_eq!(get("recipient_name"), "JANE M. DOE");
        assert_eq!(get("certificate_number"), "STI-2026-00417");
        assert_eq!(get("issue_date"), "14 November 2026");
        assert_eq!(get("course_or_title"), "Basic Computer Literacy");
        assert_eq!(get("grade"), "Distinction");
        assert_eq!(get("issuer"), "SAINT LUCIA TRAINING INSTITUTE");
    }
}
