//! Reader for CXC certificates: CSEC and CAPE result slips.
//!
//! Works on the plain text that LiteParse produces (one printed row per line,
//! columns separated by spaces) and tolerates common OCR damage: stray border
//! marks, watermark fragments, misspelled words, and subject names or profiles
//! that wrap onto a second line.

use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Exam {
    Csec,
    Cape,
    #[default]
    Unknown,
}

impl Exam {
    pub fn label(self) -> &'static str {
        match self {
            Exam::Csec => "CSEC",
            Exam::Cape => "CAPE",
            Exam::Unknown => "",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Subject {
    /// Standard CXC subject name when recognised, else the OCR text
    pub name: String,
    pub recognised: bool,
    /// CSEC: GENERAL / TECHNICAL / BASIC.  CAPE: UNIT 1 / UNIT 2
    pub level: String,
    /// As printed: ONE, TWO, ...
    pub grade: String,
    pub grade_num: Option<u8>,
    pub profile: String,
    subject_wrapped: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Certificate {
    pub exam: Exam,
    pub candidate_name: String,
    pub candidate_code: String,
    /// Unique Candidate Number: 11 digits starting with the year (newer certificates only)
    pub ucn: String,
    /// ISO date (YYYY-MM-DD) when it could be read cleanly, else as printed
    pub date_of_birth: String,
    pub registration_number: String,
    pub subjects_expected: Option<usize>,
    /// e.g. "JUNE 2011"
    pub sitting: String,
    pub exam_year: String,
    pub serial: String,
    pub subjects: Vec<Subject>,
}

impl Certificate {
    /// Problems worth a human look. Empty = everything read cleanly.
    pub fn issues(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.exam == Exam::Unknown {
            v.push("not recognised as CSEC/CAPE".into());
        }
        if self.candidate_name.is_empty() {
            v.push("name missing".into());
        }
        if self.date_of_birth.is_empty() {
            v.push("date of birth missing".into());
        } else if !self.date_of_birth.starts_with(['1', '2']) || self.date_of_birth.len() != 10 {
            v.push("date of birth unclear".into());
        }
        if self.exam_year.is_empty() {
            v.push("exam year missing".into());
        }
        if self.registration_number.is_empty() {
            v.push("registration number missing".into());
        }
        match self.subjects_expected {
            Some(n) if n != self.subject_count() => v.push(format!(
                "found {} of {} subjects",
                self.subject_count(),
                n
            )),
            None if self.subjects.is_empty() => v.push("no subjects found".into()),
            None => v.push("subject count not read".into()),
            _ => {}
        }
        let ungraded: Vec<&str> = self
            .subjects
            .iter()
            .filter(|s| s.grade_num.is_none())
            .map(|s| s.name.as_str())
            .collect();
        if !ungraded.is_empty() {
            v.push(format!("grade unreadable: {}", ungraded.join(", ")));
        }
        let unknown: Vec<&str> = self
            .subjects
            .iter()
            .filter(|s| !s.recognised)
            .map(|s| s.name.as_str())
            .collect();
        if !unknown.is_empty() {
            v.push(format!("check subject name: {}", unknown.join(", ")));
        }
        v
    }

    /// Subjects as CXC counts them: a Double Award counts as two.
    pub fn subject_count(&self) -> usize {
        self.subjects.iter().map(|s| if s.name.contains("DOUBLE AWARD") { 2 } else { 1 }).sum()
    }

    pub fn status(&self) -> String {
        let i = self.issues();
        if i.is_empty() { "ok".into() } else { i.join("; ") }
    }

    /// What identifies this physical certificate: its 1C serial number,
    /// or failing that the registration number + sitting.
    pub fn dup_key(&self) -> Option<String> {
        dup_key(&self.serial, self.exam.label(), &self.registration_number, &self.sitting)
    }

    /// CSEC grades I–III and CAPE grades I–V are passes.
    pub fn passes(&self) -> usize {
        let max = if self.exam == Exam::Cape { 5 } else { 3 };
        self.subjects
            .iter()
            .filter(|s| s.grade_num.is_some_and(|g| g <= max))
            .count()
    }
}

fn dup_key(serial: &str, exam: &str, reg: &str, sitting: &str) -> Option<String> {
    if !serial.is_empty() {
        Some(format!("serial:{}", serial.to_uppercase()))
    } else if !reg.is_empty() && !sitting.is_empty() {
        Some(format!("reg:{exam}:{reg}:{}", sitting.to_uppercase()))
    } else {
        None
    }
}

/// The same key, read back from a CSV row written by `rows` (with `header`).
pub fn dup_key_from_row(header: &[String], row: &[String]) -> Option<String> {
    let col = |name: &str| {
        header.iter().position(|h| h == name).and_then(|i| row.get(i)).map(String::as_str).unwrap_or("")
    };
    dup_key(col("certificate_serial"), col("exam"), col("registration_number"), col("sitting"))
}

/// Two certificates with the same key are the same one unless their
/// registration numbers were both read and differ (guards against a misread serial).
pub fn same_certificate(reg_a: &str, reg_b: &str) -> bool {
    reg_a.is_empty() || reg_b.is_empty() || reg_a == reg_b
}

/// Mark every row of a certificate as a duplicate of an earlier file.
pub fn mark_duplicate(rows: &mut [Vec<String>], first_file: &str) {
    let note = format!("duplicate of {first_file}");
    for r in rows {
        if let Some(st) = r.last_mut() {
            *st = if st == "ok" { note.clone() } else { format!("{note}; {st}") };
        }
    }
}

// ---------- CSV layouts ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// One row per subject (best for filtering, pivot tables, databases)
    PerSubject,
    /// One row per certificate, subjects summarised in one column
    PerCertificate,
}

pub fn header(layout: Layout) -> Vec<String> {
    let cols: &[&str] = match layout {
        Layout::PerSubject => &[
            "exam", "candidate_name", "ucn", "candidate_code", "date_of_birth", "registration_number",
            "sitting", "exam_year", "subjects_expected", "subjects_found", "subject", "level", "grade",
            "grade_num", "profile", "certificate_serial", "status",
        ],
        Layout::PerCertificate => &[
            "exam", "candidate_name", "ucn", "candidate_code", "date_of_birth", "registration_number",
            "sitting", "exam_year", "subjects_expected", "subjects_found", "passes", "subjects",
            "certificate_serial", "status",
        ],
    };
    cols.iter().map(|s| s.to_string()).collect()
}

/// CSV rows for one certificate (without the leading `file` column).
pub fn rows(c: &Certificate, layout: Layout) -> Vec<Vec<String>> {
    let status = c.status();
    let base = || {
        vec![
            c.exam.label().to_string(),
            c.candidate_name.clone(),
            c.ucn.clone(),
            c.candidate_code.clone(),
            c.date_of_birth.clone(),
            c.registration_number.clone(),
            c.sitting.clone(),
            c.exam_year.clone(),
        ]
    };
    match layout {
        Layout::PerSubject => {
            let counts = [
                c.subjects_expected.map(|n| n.to_string()).unwrap_or_default(),
                c.subject_count().to_string(),
            ];
            let base = || {
                let mut r = base();
                r.extend(counts.iter().cloned());
                r
            };
            if c.subjects.is_empty() {
                let mut r = base();
                r.extend(std::iter::repeat_n(String::new(), 5));
                r.push(c.serial.clone());
                r.push(status);
                return vec![r];
            }
            c.subjects
                .iter()
                .map(|s| {
                    let mut r = base();
                    r.push(s.name.clone());
                    r.push(s.level.clone());
                    r.push(s.grade.clone());
                    r.push(s.grade_num.map(|g| g.to_string()).unwrap_or_default());
                    r.push(s.profile.clone());
                    r.push(c.serial.clone());
                    r.push(status.clone());
                    r
                })
                .collect()
        }
        Layout::PerCertificate => {
            let summary = c
                .subjects
                .iter()
                .map(|s| {
                    let g = s.grade_num.map(|g| g.to_string()).unwrap_or_else(|| "?".into());
                    format!("{} ({}) {}", s.name, s.level, g)
                })
                .collect::<Vec<_>>()
                .join(" | ");
            let mut r = base();
            r.push(c.subjects_expected.map(|n| n.to_string()).unwrap_or_default());
            r.push(c.subject_count().to_string());
            r.push(c.passes().to_string());
            r.push(summary);
            r.push(c.serial.clone());
            r.push(status);
            vec![r]
        }
    }
}

// ---------- parsing ----------

pub fn parse(text: &str) -> Certificate {
    let lines: Vec<String> = text.lines().map(normalise_line).collect();
    let upper = lines.join("\n").to_uppercase();

    let mut c = Certificate {
        exam: if upper.contains("SECONDARY EDUCATION") || upper.contains("SECONDARY") && upper.contains("CERTIFICATE") {
            Exam::Csec
        } else if upper.contains("ADVANCED PROFICIENCY") || upper.contains("ADVANCED") {
            Exam::Cape
        } else {
            Exam::Unknown
        },
        ..Default::default()
    };

    read_header(&lines, &mut c);
    read_subjects(&lines, &mut c);

    // Infer the exam from the table if the title was unreadable
    if c.exam == Exam::Unknown && !c.subjects.is_empty() {
        c.exam = if c.subjects[0].level.starts_with("UNIT") { Exam::Cape } else { Exam::Csec };
    }
    c
}

/// Fix typographic quotes and other characters OCR likes to invent.
fn normalise_line(l: &str) -> String {
    l.chars()
        .map(|ch| match ch {
            '‘' | '’' | '`' | '´' => '\'',
            '“' | '”' => '"',
            '—' | '–' => '-',
            '{' | '[' => '(',
            '}' | ']' => ')',
            c => c,
        })
        .collect()
}

static CODE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b([A-Z]{4})([0-9OIL]{8})\b").unwrap());
static UCN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^0-9])(20\d{9})(?:[^0-9]|$)").unwrap());
static DATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d{1,2})\s+([A-Za-z]{3,10})\s*[,.]?\s*((?:19|20)\d{2})").unwrap());
static REG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\d{8,12})\b").unwrap());
static YEAR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b((?:19|20)\d{2})\b").unwrap());
static SERIAL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b[1IL][CGO0]\s?(\d{7})\b").unwrap());
static PAREN_GRADE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(\s*[A-Z0-9]\s*\)").unwrap());

fn current_year() -> i32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    1970 + (secs / 31_556_952) as i32
}

const MONTHS: [&str; 12] = [
    "JANUARY", "FEBRUARY", "MARCH", "APRIL", "MAY", "JUNE", "JULY", "AUGUST", "SEPTEMBER",
    "OCTOBER", "NOVEMBER", "DECEMBER",
];

fn month_num(word: &str) -> Option<usize> {
    let w = word.to_uppercase();
    let (mut best, mut best_d) = (None, usize::MAX);
    for (i, m) in MONTHS.iter().enumerate() {
        let d = levenshtein(&w, m);
        if d < best_d {
            best_d = d;
            best = Some(i + 1);
        }
    }
    let allowed = if w.len() <= 4 { 1 } else { 2 };
    if best_d <= allowed { best } else { None }
}

/// Words printed around the name that are never part of it.
const NOT_NAME: &[&str] = &[
    "THIS", "IS", "TO", "CERTIFY", "THAT", "UCN", "CARIBBEAN", "EXAMINATIONS", "COUNCIL", "SECONDARY",
    "EDUCATION", "CERTIFICATE", "ADVANCED", "PROFICIENCY", "DATE", "OF", "BIRTH",
];

/// The candidate's name: capitals between "This is to certify that" and "Date of Birth".
/// The name is usually on its own line under "certify that", but OCR can merge it
/// with that line or with the UCN/candidate code, or misread the script heading.
fn find_name(lines: &[String]) -> String {
    let dob = lines.iter().position(|l| {
        let u = l.to_uppercase();
        u.contains("BIRTH") || u.contains("DATE OF") || DATE_RE.is_match(l) && u.contains("REGISTRATION")
    });
    let Some(dob) = dob else { return String::new() };
    let certify = lines[..dob].iter().rposition(|l| {
        let low = l.to_lowercase();
        low.contains("certify") || low.contains("this is to") || low.contains("certif")
    });
    // Look from the line above "Date of Birth" upwards, as far as the certify line
    // (or 3 lines if that heading wasn't read)
    let top = certify.unwrap_or(dob.saturating_sub(3));
    for l in lines[top..dob].iter().rev() {
        // Text after "certify that" when the name shares that line
        let low = l.to_lowercase();
        let text = match low.rfind("that") {
            Some(i) if low.contains("certify") || low.contains("this is") => &l[i + 4..],
            _ => l.as_str(),
        };
        let mut best: Vec<&str> = Vec::new();
        let mut run: Vec<&str> = Vec::new();
        for w in text.split_whitespace() {
            let core = w.trim_matches(|c: char| !c.is_ascii_alphabetic());
            let is_name_word = core.len() >= 2
                && w.chars().all(|c| c.is_ascii_uppercase() || "-'.,".contains(c))
                && !NOT_NAME.contains(&core)
                && !CODE_RE.is_match(w);
            if is_name_word {
                run.push(w.trim_matches(|c: char| c == ',' || c == '.'));
            } else {
                if run.len() > best.len() {
                    best = std::mem::take(&mut run);
                }
                run.clear();
            }
        }
        if run.len() > best.len() {
            best = run;
        }
        if best.len() >= 2 || (best.len() == 1 && best[0].len() >= 4) {
            return best.join(" ");
        }
    }
    String::new()
}

fn read_header(lines: &[String], c: &mut Certificate) {
    // Candidate code, e.g. ABCD12345678 (top left)
    for l in lines.iter().take(15) {
        if let Some(m) = CODE_RE.captures(&l.to_uppercase()) {
            let digits: String = m[2].chars().map(|ch| match ch { 'O' => '0', 'I' | 'L' => '1', d => d }).collect();
            c.candidate_code = format!("{}{}", &m[1], digits);
            break;
        }
    }

    c.candidate_name = find_name(lines);

    // UCN: 11 digits starting with a year, e.g. "UCN: 20160012345" (newer certificates)
    for l in lines.iter().take(15) {
        if let Some(m) = UCN_RE.captures(l) {
            let year: i32 = m[1][..4].parse().unwrap_or(0);
            if (2000..=current_year()).contains(&year) {
                c.ucn = m[1].to_string();
                break;
            }
        }
    }

    for l in lines {
        let lower = l.to_lowercase();

        // Date of birth (+ registration number on the same line)
        if c.date_of_birth.is_empty() && (lower.contains("birth") || lower.contains("date of")) {
            if let Some(m) = DATE_RE.captures(l) {
                let (d, mon, y) = (&m[1], &m[2], &m[3]);
                c.date_of_birth = match (month_num(mon), d.parse::<u32>()) {
                    (Some(mo), Ok(day)) if (1..=31).contains(&day) => format!("{y}-{mo:02}-{day:02}"),
                    _ => format!("{d} {mon} {y}"),
                };
            }
        }
        if c.registration_number.is_empty() && lower.contains("registration") {
            let after = &l[lower.find("registration").unwrap()..];
            if let Some(m) = REG_RE.captures(after) {
                c.registration_number = m[1].to_string();
            }
        }

        // "... the following 8 subject(s) in the year 2011 JUNE"
        if let Some(fi) = lower.find("following") {
            let rest = &l[fi + 9..];
            let stop = rest.to_lowercase().find("subj").unwrap_or(rest.len());
            if c.subjects_expected.is_none() {
                c.subjects_expected = rest[..stop]
                    .split(|ch: char| !ch.is_ascii_digit())
                    .filter(|t| (1..=2).contains(&t.len()))
                    .filter_map(|t| t.parse().ok())
                    .filter(|&n: &usize| (1..=20).contains(&n))
                    .last();
            }
            let tail = &rest[stop..];
            if let Some(y) = YEAR_RE.captures(tail).filter(|y| (1979..=current_year()).contains(&y[1].parse::<i32>().unwrap_or(0))) {
                c.exam_year = y[1].to_string();
                let month = tail
                    .split(|ch: char| !ch.is_ascii_alphabetic())
                    .filter(|w| w.len() >= 3 && !w.eq_ignore_ascii_case("year") && !w.eq_ignore_ascii_case("the"))
                    .filter(|w| !w.to_lowercase().starts_with("subj") && !w.eq_ignore_ascii_case("in"))
                    .find_map(month_num);
                c.sitting = match month {
                    Some(m) => format!("{} {}", MONTHS[m - 1], c.exam_year),
                    None => c.exam_year.clone(),
                };
            }
        }
    }

    // Fallback: a lone 10-digit number anywhere near the top
    if c.registration_number.is_empty() {
        for l in lines.iter().take(15) {
            if let Some(m) = Regex::new(r"\b(\d{10})\b").unwrap().captures(l) {
                c.registration_number = m[1].to_string();
                break;
            }
        }
    }

    // Certificate serial, bottom left: 1C 1234567
    for l in lines.iter().rev().take(12) {
        if let Some(m) = SERIAL_RE.captures(l) {
            c.serial = format!("1C{}", &m[1]);
            break;
        }
    }
}

// ----- subject table -----

const GRADE_WORDS: [&str; 7] = ["ONE", "TWO", "THREE", "FOUR", "FIVE", "SIX", "SEVEN"];
const ROMAN: [&str; 7] = ["I", "II", "III", "IV", "V", "VI", "VII"];

fn letters(t: &str) -> String {
    t.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase()
}

/// Grade from a token: ONE..SEVEN (fuzzy), I..VII, or 1..7.
fn grade_of(token: &str, allow_digit: bool) -> Option<u8> {
    let raw = letters(token);
    if raw.is_empty() {
        return None;
    }
    if allow_digit && raw.len() == 1 {
        if let Some(d) = raw.chars().next().and_then(|c| c.to_digit(10)) {
            return (1..=7).contains(&d).then_some(d as u8);
        }
    }
    let w: String = raw.chars().map(|c| if c == '0' { 'O' } else { c }).collect();
    if let Some(i) = GRADE_WORDS.iter().position(|g| *g == w) {
        return Some(i as u8 + 1);
    }
    if w.len() >= 2 {
        if let Some(i) = ROMAN.iter().position(|g| *g == w) {
            return Some(i as u8 + 1);
        }
    }
    if w.len() >= 3 {
        for (i, g) in GRADE_WORDS.iter().enumerate() {
            if levenshtein(&w, g) <= 1 {
                return Some(i as u8 + 1);
            }
        }
        // Junk glued to the front: "SFIVE"
        for (i, g) in GRADE_WORDS.iter().enumerate() {
            if g.len() >= 4 && w.ends_with(g) {
                return Some(i as u8 + 1);
            }
        }
    }
    None
}

fn proficiency_of(token: &str) -> Option<&'static str> {
    let w = letters(token);
    for (p, tol) in [("GENERAL", 2), ("TECHNICAL", 2), ("BASIC", 1)] {
        if w.len() >= 4 && levenshtein(&w, p) <= tol {
            return Some(p);
        }
    }
    None
}

fn unit_of(token: &str) -> Option<u8> {
    match letters(token).as_str() {
        "1" | "I" | "L" => Some(1),
        "2" | "Z" => Some(2),
        _ => None,
    }
}

fn is_watermark(w: &str) -> bool {
    let u = w.to_uppercase();
    ["COPY", "OPYC", "PYCO", "YCOP", "CXCX", "XCXC"].iter().any(|p| u.contains(p))
}

/// A token that's border noise rather than text.
fn is_junk(t: &str) -> bool {
    let alnum = t.chars().filter(|c| c.is_ascii_alphanumeric()).count();
    alnum == 0 || (t.chars().count() <= 2 && !t.contains('(') && !t.chars().all(|c| c.is_ascii_digit()))
}

/// Tokens with border marks trimmed from both ends.
fn tokens(line: &str) -> Vec<&str> {
    let mut t: Vec<&str> = line.split_whitespace().collect();
    while t.first().is_some_and(|x| is_junk(x)) {
        t.remove(0);
    }
    while t.last().is_some_and(|x| is_junk(x) || (x.len() == 1 && x.chars().all(|c| c.is_ascii_digit()))) {
        t.pop();
    }
    t
}

fn clean_words(ws: &[&str]) -> String {
    ws.iter()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '*' && c != '&' && c != '(' && c != ')'))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn tidy_profile(s: &str) -> String {
    let kept: Vec<&str> = s
        .split_whitespace()
        .filter(|w| !w.chars().any(|c| c.is_ascii_lowercase()))
        .filter(|w| w.chars().any(|c| c.is_ascii_alphabetic()) || w.contains(')') || *w == ",")
        .collect();
    let joined = kept.join(" ");
    let s = joined.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ')');
    let re_space = Regex::new(r"\s*\(\s*").unwrap();
    let re_close = Regex::new(r"\s*\)\s*([,.;-]?)\s*").unwrap();
    let s = re_space.replace_all(s, "(");
    let s = re_close.replace_all(&s, ")$1 ");
    let s = s.replace(") ,", "),").replace(")-", "),").replace(").", "),");
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = Regex::new(r"\)\s+([A-Z])").unwrap().replace_all(&s, "), $1");
    s.trim_end_matches([',', ' ']).to_string()
}

/// Try to read a table row (subject, level, grade, profile) from one line.
fn parse_row(line: &str, exam: Exam) -> Option<Subject> {
    let t = tokens(line);
    if t.len() < 2 {
        return None;
    }
    // CSEC: SUBJECT  GENERAL  TWO  PROFILE...
    if exam != Exam::Cape {
        if let Some(pi) = (1..t.len()).find(|&i| proficiency_of(t[i]).is_some()) {
            let subject = clean_words(&t[..pi]);
            if subject.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 3 {
                let mut gi = pi + 1;
                while gi < t.len() && is_junk(t[gi]) {
                    gi += 1;
                }
                let grade_num = t.get(gi).and_then(|g| grade_of(g, true));
                let (grade, rest) = match grade_num {
                    Some(n) => (GRADE_WORDS[n as usize - 1].to_string(), gi + 1),
                    None => (String::new(), gi),
                };
                return Some(Subject {
                    name: subject,
                    level: proficiency_of(t[pi]).unwrap().to_string(),
                    grade,
                    grade_num,
                    profile: tidy_profile(&t.get(rest..).unwrap_or_default().join(" ")),
                    ..Default::default()
                });
            }
        }
    }
    // CAPE: SUBJECT  1  FIVE  PROFILE...
    if exam != Exam::Csec {
        for gi in 2..t.len() {
            let Some(g) = grade_of(t[gi], false) else { continue };
            // unit within 3 tokens before the grade, skipping junk like "="
            let Some(ui) = (gi.saturating_sub(3)..gi).rev().find(|&i| unit_of(t[i]).is_some()) else { continue };
            if !(ui + 1..gi).all(|i| is_junk(t[i])) {
                continue;
            }
            let subject = clean_words(&t[..ui]);
            if subject.chars().filter(|c| c.is_ascii_alphabetic()).count() < 3 {
                return None;
            }
            return Some(Subject {
                name: subject,
                level: format!("UNIT {}", unit_of(t[ui]).unwrap()),
                grade: GRADE_WORDS[g as usize - 1].to_string(),
                grade_num: Some(g),
                profile: tidy_profile(&t[gi + 1..].join(" ")),
                ..Default::default()
            });
        }
    }
    None
}

fn is_table_end(line: &str) -> bool {
    let l = line.to_lowercase();
    line.matches('*').count() >= 5
        || line.matches(['.', '•', '·']).count() >= 12 && !line.chars().any(|c| c.is_ascii_alphabetic())
        || l.contains("registrar")
        || l.contains("council was")
        || l.contains("chairman")
}

/// Words that are clean capitals, the shape of a wrapped subject name.
fn looks_like_subject_part(seg: &str) -> bool {
    let words: Vec<&str> = seg.split_whitespace().collect();
    !words.is_empty()
        && words.iter().any(|w| w.len() >= 3)
        && words.iter().all(|w| {
            !is_watermark(w) && w.chars().all(|c| c.is_ascii_uppercase() || c == '*' || c == '&' || c == '-')
        })
}

fn read_subjects(lines: &[String], c: &mut Certificate) {
    let split = Regex::new(r"\s{3,}").unwrap();
    let mut in_table = false;
    let mut lines_since_row = 0usize;

    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        if is_table_end(line) && !c.subjects.is_empty() {
            break;
        }
        if let Some(s) = parse_row(line, c.exam) {
            c.subjects.push(s);
            in_table = true;
            lines_since_row = 0;
            continue;
        }
        if !in_table {
            continue;
        }
        lines_since_row += 1;
        let last = c.subjects.last_mut().unwrap();
        let body = tokens(line).join(" ");
        // Keep the original spacing to separate the subject and profile columns
        let start = line.find(tokens(line).first().copied().unwrap_or("")).unwrap_or(0);
        let segments: Vec<&str> = split.split(&line[start..]).map(str::trim).filter(|s| !s.is_empty()).collect();
        if body.is_empty() {
            continue;
        }
        for (si, seg) in segments.iter().enumerate() {
            let seg_clean = tokens(seg).join(" ");
            let seg_clean = seg_clean.trim_matches(|c: char| c == '\'' || c == '"' || c == '|');
            if seg_clean.is_empty() || seg_clean.split_whitespace().any(is_watermark) {
                continue;
            }
            let up = seg_clean.to_uppercase();
            let profile_part = PAREN_GRADE.is_match(&up)
                || (seg_clean.contains(',') && seg_clean.chars().all(|c| !c.is_ascii_lowercase()));
            if profile_part {
                if last.profile.ends_with(',') {
                    last.profile.push(' ');
                } else if !last.profile.is_empty() {
                    last.profile.push_str(", ");
                }
                last.profile.push_str(&tidy_profile(seg_clean));
                last.profile = tidy_profile(&last.profile.replace(",,", ","));
                // An item split over two lines: "USE OF KNOWLEDGE, ENQUIRY," + "COMMUNICATION(B)"
                if !PAREN_GRADE.is_match(&up) {
                    last.profile.push(',');
                }
            } else if si == 0 && lines_since_row <= 1 && !last.subject_wrapped && looks_like_subject_part(seg_clean) {
                last.name = format!("{} {}", last.name, seg_clean);
                last.subject_wrapped = true;
            }
        }
    }

    for s in &mut c.subjects {
        // CSEC grades only go to SIX; anything else is a misread
        if c.exam == Exam::Csec && s.grade_num.is_some_and(|g| g > 6) {
            s.grade_num = None;
            s.grade.clear();
        }
        let (name, ok) = standard_subject(&s.name);
        s.name = name;
        s.recognised = ok;
    }
}

// ----- re-checking a corrected certificate -----

/// Status and counts of a certificate rebuilt from its CSV rows (after a person corrects them).
pub struct Recheck {
    pub status: String,
    pub found: usize,
    pub passes: usize,
}

/// Re-run the checks on CSV rows written by `rows` (with the leading file/batch columns).
pub fn recheck(header: &[String], rows: &[Vec<String>]) -> Recheck {
    let col = |r: &Vec<String>, n: &str| {
        header.iter().position(|h| h == n).and_then(|i| r.get(i)).map(|s| s.trim().to_string()).unwrap_or_default()
    };
    let mut c = Certificate::default();
    if let Some(r) = rows.first() {
        c.exam = match col(r, "exam").to_uppercase().as_str() {
            "CSEC" => Exam::Csec,
            "CAPE" => Exam::Cape,
            _ => Exam::Unknown,
        };
        c.candidate_name = col(r, "candidate_name");
        c.date_of_birth = col(r, "date_of_birth");
        c.registration_number = col(r, "registration_number");
        c.sitting = col(r, "sitting");
        c.exam_year = col(r, "exam_year");
        if c.exam_year.is_empty() {
            c.exam_year = YEAR_RE.captures(&c.sitting).map(|m| m[1].to_string()).unwrap_or_default();
        }
        c.subjects_expected = col(r, "subjects_expected").parse().ok();
    }
    let subject = |name: String, level: String, grade: String| {
        let grade_num = grade_of(&grade, true);
        Subject { recognised: is_known_subject(&name), name, level, grade, grade_num, ..Default::default() }
    };
    if header.iter().any(|h| h == "subject") {
        for r in rows {
            let name = col(r, "subject").to_uppercase();
            let grade = { let g = col(r, "grade"); if g.is_empty() { col(r, "grade_num") } else { g } };
            if name.is_empty() && grade.is_empty() {
                continue;
            }
            c.subjects.push(subject(name, col(r, "level").to_uppercase(), grade));
        }
    } else if let Some(r) = rows.first() {
        // "BIOLOGY (GENERAL) 3 | CHEMISTRY (GENERAL) 3"
        for part in col(r, "subjects").split('|').map(str::trim).filter(|p| !p.is_empty()) {
            let (rest, grade) = part.rsplit_once(' ').unwrap_or((part, ""));
            let (name, level) = match rest.rfind(" (") {
                Some(i) => (rest[..i].trim(), rest[i + 2..].trim_end_matches(')').trim()),
                None => (rest.trim(), ""),
            };
            c.subjects.push(subject(name.to_uppercase(), level.to_uppercase(), grade.to_string()));
        }
    }
    Recheck { status: c.status(), found: c.subject_count(), passes: c.passes() }
}

fn is_known_subject(name: &str) -> bool {
    let key = subject_key(name);
    SUBJECTS.iter().any(|s| *s == key) || EXTRA_SUBJECTS.iter().any(|s| *s == key)
}

// ----- subject names -----

const SUBJECTS: &[&str] = &[
    // CSEC
    "ADDITIONAL MATHEMATICS", "AGRICULTURAL SCIENCE", "AGRICULTURAL SCIENCE SINGLE AWARD",
    "AGRICULTURAL SCIENCE DOUBLE AWARD", "BIOLOGY", "BUILDING TECHNOLOGY", "CARIBBEAN HISTORY",
    "CHEMISTRY", "CLOTHING AND TEXTILES", "ECONOMICS", "ELECTRICAL AND ELECTRONIC TECHNOLOGY",
    "ELECTRONIC DOCUMENT PREPARATION AND MANAGEMENT", "ENGLISH A", "ENGLISH B",
    "FAMILY AND RESOURCE MANAGEMENT", "FOOD AND NUTRITION", "FOOD NUTRITION AND HEALTH", "FRENCH",
    "GEOGRAPHY", "HOME ECONOMICS MANAGEMENT", "HUMAN AND SOCIAL BIOLOGY", "INDUSTRIAL TECHNOLOGY",
    "INFORMATION TECHNOLOGY", "INTEGRATED SCIENCE", "MATHEMATICS", "MECHANICAL ENGINEERING TECHNOLOGY",
    "MUSIC", "OFFICE ADMINISTRATION", "PHYSICAL EDUCATION AND SPORT", "PHYSICS", "PORTUGUESE",
    "PRINCIPLES OF ACCOUNTS", "PRINCIPLES OF BUSINESS", "RELIGIOUS EDUCATION", "SOCIAL STUDIES",
    "SPANISH", "TECHNICAL DRAWING", "TEXTILES CLOTHING AND FASHION", "THEATRE ARTS", "VISUAL ARTS",
    // CAPE
    "ACCOUNTING", "AGRICULTURAL SCIENCE", "ANIMATION AND GAME DESIGN", "APPLIED MATHEMATICS",
    "ART AND DESIGN", "BUILDING AND MECHANICAL ENGINEERING DRAWING", "CARIBBEAN STUDIES",
    "COMMUNICATION STUDIES", "COMPUTER SCIENCE", "DIGITAL MEDIA",
    "ELECTRICAL AND ELECTRONIC ENGINEERING TECHNOLOGY", "ENTREPRENEURSHIP", "ENVIRONMENTAL SCIENCE",
    "FINANCIAL SERVICES STUDIES", "GEOMETRICAL AND MECHANICAL ENGINEERING DRAWING", "GREEN ENGINEERING",
    "HISTORY", "INTEGRATED MATHEMATICS", "LAW", "LITERATURES IN ENGLISH",
    "LOGISTICS AND SUPPLY CHAIN OPERATIONS", "MANAGEMENT OF BUSINESS", "PERFORMING ARTS",
    "PURE MATHEMATICS", "SOCIOLOGY", "TOURISM",
];

/// Extra subject names from `cxc_subjects.txt` beside the app (one per line).
static EXTRA_SUBJECTS: LazyLock<Vec<String>> = LazyLock::new(|| {
    std::fs::read_to_string(crate::core::app_dir().join("cxc_subjects.txt"))
        .map(|s| s.lines().map(|l| l.trim().to_uppercase()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
});

fn subject_key(s: &str) -> String {
    s.to_uppercase()
        .chars()
        .map(|c| if c.is_ascii_alphabetic() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Closest standard subject name, if close enough to trust.
fn standard_subject(raw: &str) -> (String, bool) {
    // ENGLISH A / ENGLISH B: the letter is often misread as a digit
    let words: Vec<String> = raw.split_whitespace().map(letters).filter(|w| !w.is_empty()).collect();
    if words.len() == 2 && levenshtein(&words[0], "ENGLISH") <= 2 {
        match words[1].as_str() {
            "A" | "4" => return ("ENGLISH A".into(), true),
            "B" | "8" | "5" | "3" | "E" => return ("ENGLISH B".into(), true),
            _ => {}
        }
    }
    let key = subject_key(raw);
    if key.is_empty() {
        return (raw.trim().to_string(), false);
    }
    let mut best: Option<(&str, f32)> = None;
    for s in SUBJECTS.iter().copied().chain(EXTRA_SUBJECTS.iter().map(String::as_str)) {
        let d = levenshtein(&key, s) as f32 / key.len().max(s.len()) as f32;
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((s, d));
        }
    }
    match best {
        Some((s, d)) if d <= 0.25 => (s.to_string(), true),
        _ => (key, false),
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests;
