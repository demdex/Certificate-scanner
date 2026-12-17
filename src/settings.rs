//! Settings remembered between launches, kept in `settings.json` beside the app
//! so they travel with the portable folder. Also holds today's certificate count.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Settings {
    pub inputs: Vec<PathBuf>,
    pub recursive: bool,
    pub watch: bool,
    pub batch: String,
    /// true = CXC reader, false = fields.toml rules
    pub cxc: bool,
    /// CXC CSV layout: true = one row per subject
    pub per_subject: bool,
    pub dpi: Option<u32>,
    /// Certificates read at once; None = automatic
    pub workers: Option<usize>,
    pub chime: bool,
    pub raw_text: bool,
    pub dump_text: bool,
    pub skip_known: bool,
    /// "auto", "light" or "dark"
    pub theme: String,
    pub output: Option<PathBuf>,
    pub fields_path: Option<PathBuf>,
    pub today_date: String,
    pub today_count: u64,
    /// Scan viewer zoom and position, kept between certificates and launches
    pub scan_view: crate::viewer::View,
    /// Scan shown in its own window instead of beside the fields
    pub scan_popped: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            inputs: Vec::new(),
            recursive: true,
            watch: false,
            batch: String::new(),
            cxc: true,
            per_subject: true,
            dpi: None,
            workers: None,
            chime: true,
            raw_text: false,
            dump_text: false,
            skip_known: true,
            theme: "auto".into(),
            output: None,
            fields_path: None,
            today_date: String::new(),
            today_count: 0,
            scan_view: Default::default(),
            scan_popped: false,
        }
    }
}

fn path() -> PathBuf {
    crate::core::app_dir().join("settings.json")
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

impl Settings {
    pub fn load() -> Self {
        let mut s: Settings = std::fs::read_to_string(path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        // Folders that no longer exist (e.g. a USB stick on another PC) are dropped
        s.inputs.retain(|p| p.exists());
        s.roll_day();
        s
    }

    /// Best effort: a read-only folder just means settings aren't remembered.
    pub fn save(&self) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path(), text);
        }
    }

    fn roll_day(&mut self) {
        let d = today();
        if self.today_date != d {
            self.today_date = d;
            self.today_count = 0;
        }
    }

    pub fn count_today(&mut self) {
        self.roll_day();
        self.today_count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_or_partial_files_still_load() {
        let s: Settings = serde_json::from_str(r#"{"batch":"Box 7","theme":"dark"}"#).unwrap();
        assert_eq!(s.batch, "Box 7");
        assert_eq!(s.theme, "dark");
        assert!(s.cxc && s.skip_known && s.chime);
        let mut t = Settings { today_date: "2000-01-01".into(), today_count: 40, ..Default::default() };
        t.count_today();
        assert_eq!(t.today_count, 1);
    }
}
