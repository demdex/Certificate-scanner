//! Processing times: the timing log written beside the CSV, and time formatting.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const LOG_HEADER: [&str; 5] = ["time", "event", "file", "seconds", "result"];

/// `certificates.csv` -> `certificates-log.csv` in the same folder.
pub fn log_path_for(csv: &Path) -> PathBuf {
    let stem = csv.file_stem().unwrap_or_default().to_string_lossy();
    csv.with_file_name(format!("{stem}-log.csv"))
}

/// Appends one line per event to the timing log. Never stops a scan:
/// if the log can't be written (e.g. open in Excel), lines are skipped.
pub struct TimingLog {
    wtr: Option<csv::Writer<File>>,
}

impl TimingLog {
    pub fn open(csv: &Path) -> Self {
        let path = log_path_for(csv);
        let is_new = std::fs::metadata(&path).map(|m| m.len() == 0).unwrap_or(true);
        let wtr = OpenOptions::new().create(true).append(true).open(&path).ok().map(|f| {
            let mut w = csv::WriterBuilder::new().has_headers(false).from_writer(f);
            if is_new {
                let _ = w.write_record(LOG_HEADER);
                let _ = w.flush();
            }
            w
        });
        TimingLog { wtr }
    }

    pub fn event(&mut self, event: &str, file: &str, seconds: Option<f64>, result: &str) {
        if let Some(w) = &mut self.wtr {
            let secs = seconds.map(|s| format!("{s:.2}")).unwrap_or_default();
            let _ = w.write_record([now_local().as_str(), event, file, secs.as_str(), result]);
            let _ = w.flush();
        }
    }
}

pub fn now_local() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 4.2 s · 12m 31s · 1h 02m
pub fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s < 60.0 {
        format!("{s:.1} s")
    } else if s < 3600.0 {
        format!("{}m {:02}s", (s / 60.0) as u64, (s % 60.0) as u64)
    } else {
        format!("{}h {:02}m", (s / 3600.0) as u64, ((s % 3600.0) / 60.0) as u64)
    }
}

/// Throughput and estimate from certificates done in a given amount of busy time.
pub struct Rate {
    pub per_hour: f64,
    pub remaining: Option<Duration>,
}

pub fn rate(done: usize, total: usize, busy: Duration) -> Option<Rate> {
    if done == 0 || busy.is_zero() {
        return None;
    }
    let per_sec = done as f64 / busy.as_secs_f64();
    let left = total.saturating_sub(done);
    Some(Rate {
        per_hour: per_sec * 3600.0,
        remaining: (left > 0).then(|| Duration::from_secs_f64(left as f64 / per_sec)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_rates() {
        assert_eq!(fmt_duration(Duration::from_millis(4210)), "4.2 s");
        assert_eq!(fmt_duration(Duration::from_secs(751)), "12m 31s");
        assert_eq!(fmt_duration(Duration::from_secs(3725)), "1h 02m");
        // 10 done in 40 s of busy time, 30 to go -> 900/hour, 2 minutes left
        let r = rate(10, 40, Duration::from_secs(40)).unwrap();
        assert_eq!(r.per_hour.round(), 900.0);
        assert_eq!(r.remaining, Some(Duration::from_secs(120)));
        assert!(rate(0, 5, Duration::from_secs(3)).is_none());
        assert_eq!(log_path_for(Path::new("/x/certificates.csv")), PathBuf::from("/x/certificates-log.csv"));
    }

    #[test]
    fn log_appends_with_one_header() {
        let csv = std::env::temp_dir().join(format!("cert2csv-timing-{}.csv", std::process::id()));
        let log = log_path_for(&csv);
        let _ = std::fs::remove_file(&log);
        TimingLog::open(&csv).event("scanned", "a.jpg", Some(3.456), "ok");
        TimingLog::open(&csv).event("scanned", "b.jpg", Some(1.0), "error: x");
        let text = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "time,event,file,seconds,result");
        assert!(lines[1].ends_with(",scanned,a.jpg,3.46,ok"));
        let _ = std::fs::remove_file(&log);
    }
}
