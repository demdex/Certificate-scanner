//! Tests built from real CXC certificate layouts (personal details replaced).
//!
//! *_clean.txt     — what a good OCR (e.g. OCRia-nano) produces
//! *_tesseract.txt — real Tesseract output from sample scans/photos: noisy on purpose

use super::*;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn names(c: &Certificate) -> Vec<&str> {
    c.subjects.iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn csec_clean() {
    let c = parse(&fixture("csec_clean.txt"));
    assert_eq!(c.exam, Exam::Csec);
    assert_eq!(c.candidate_name, "JANE ALICIA DOE");
    assert_eq!(c.candidate_code, "KXSG09009999");
    assert_eq!(c.date_of_birth, "1993-04-10");
    assert_eq!(c.registration_number, "0900499999");
    assert_eq!(c.subjects_expected, Some(11));
    assert_eq!(c.sitting, "JUNE 2010");
    assert_eq!(c.serial, "1C9999997");
    assert_eq!(
        names(&c),
        [
            "AGRICULTURAL SCIENCE DOUBLE AWARD", "BIOLOGY", "CHEMISTRY",
            "ELECTRONIC DOCUMENT PREPARATION AND MANAGEMENT", "ENGLISH A", "ENGLISH B", "GEOGRAPHY",
            "HUMAN AND SOCIAL BIOLOGY", "MATHEMATICS", "PHYSICS"
        ]
    );
    let edpm = &c.subjects[3];
    assert_eq!((edpm.level.as_str(), edpm.grade_num), ("GENERAL", Some(2)));
    assert_eq!(edpm.profile, "ACCURACY(B), SPEED(A), PRESENTATION AND USE OF TECHNOLOGY(B)");
    assert_eq!(c.subjects[0].profile, "THE BUSINESS OF FARMING(A), CROP PRODUCTION(C), ANIMAL PRODUCTION(B)");
    // 11 subjects on the certificate, 10 rows printed: the Double Award counts twice
    assert_eq!(c.subject_count(), 11);
    assert_eq!(c.status(), "ok");
    assert_eq!(c.passes(), 10);
}

#[test]
fn cape_clean() {
    let c = parse(&fixture("cape_clean.txt"));
    assert_eq!(c.exam, Exam::Cape);
    assert_eq!(c.candidate_name, "MARK ANTHONY DOE");
    assert_eq!(c.date_of_birth, "1994-08-31");
    assert_eq!(c.registration_number, "1300499999");
    assert_eq!(c.sitting, "JUNE 2013");
    assert_eq!(c.serial, "1C9999998");
    assert_eq!(names(&c), ["COMMUNICATION STUDIES", "INFORMATION TECHNOLOGY", "MANAGEMENT OF BUSINESS"]);
    let it = &c.subjects[1];
    assert_eq!((it.level.as_str(), it.grade.as_str(), it.grade_num), ("UNIT 2", "FOUR", Some(4)));
    assert_eq!(
        it.profile,
        "INFORMATION MANAGEMENT(D), USE OF INFORMATION TECHNOLOGY TOOLS(E), SOCIAL, ORGANIZATIONAL AND PERSONAL ISSUES(D)"
    );
    assert_eq!(c.status(), "ok");
    assert_eq!(c.passes(), 3);
}

#[test]
fn csec_noisy_scan() {
    let c = parse(&fixture("csec_scan_tesseract.txt"));
    assert_eq!(c.exam, Exam::Csec);
    assert_eq!(c.candidate_name, "JOHN PETER DOE");
    assert_eq!(c.candidate_code, "LASN16009999");
    assert_eq!(c.date_of_birth, "1995-05-02");
    assert_eq!(c.registration_number, "1600499999");
    assert_eq!(c.sitting, "JUNE 2011");
    assert_eq!(c.serial, "1C9999999");
    assert_eq!(
        names(&c),
        ["BIOLOGY", "CHEMISTRY", "ENGLISH A", "ENGLISH B", "INFORMATION TECHNOLOGY", "MATHEMATICS", "PHYSICS", "SPANISH"]
    );
    let grades: Vec<u8> = c.subjects.iter().map(|s| s.grade_num.unwrap()).collect();
    assert_eq!(grades, [3, 3, 1, 2, 2, 1, 2, 1]);
    assert_eq!(c.subjects[0].profile, "KNOWLEDGE AND COMPREHENSION(C), USE OF KNOWLEDGE(D), EXPERIMENTAL SKILLS(B)");
    assert_eq!(c.subjects[7].profile, "LISTENING(A), READING(B), SPEAKING(A), WRITING(A)");
    assert_eq!(c.status(), "ok");
}

#[test]
fn csec_bad_photo_is_flagged_not_wrong() {
    // Very poor OCR of a phone photo: we can't read it all, but whatever we
    // report must be right, and the row must be flagged for checking.
    let c = parse(&fixture("csec_photo_tesseract.txt"));
    assert_eq!(c.exam, Exam::Csec);
    let n = names(&c);
    for want in ["AGRICULTURAL SCIENCE DOUBLE AWARD", "CHEMISTRY", "ENGLISH A", "ENGLISH B", "HUMAN AND SOCIAL BIOLOGY", "MATHEMATICS"] {
        assert!(n.contains(&want), "missing {want}: {n:?}");
    }
    // Unreadable bits are flagged rather than guessed
    let st = c.status();
    assert!(st.contains("check subject name"), "{st}");
    assert!(st.contains("grade unreadable: AGRICULTURAL SCIENCE DOUBLE AWARD"), "{st}");
}

#[test]
fn watermarked_cape_photo_does_not_invent_rows() {
    let c = parse(&fixture("cape_tesseract.txt"));
    assert_eq!(c.exam, Exam::Cape);
    for s in &c.subjects {
        assert!(s.grade_num.is_some_and(|g| (1..=7).contains(&g)));
        assert!(s.level.starts_with("UNIT"));
    }
    assert!(c.subjects.len() <= 3);
    assert_ne!(c.status(), "ok");
}

#[test]
fn csv_layouts() {
    let c = parse(&fixture("cape_clean.txt"));
    let per_subject = rows(&c, Layout::PerSubject);
    assert_eq!(per_subject.len(), 3);
    assert_eq!(per_subject[0].len(), header(Layout::PerSubject).len());
    assert_eq!(per_subject[2][10], "MANAGEMENT OF BUSINESS");
    assert_eq!((per_subject[0][8].as_str(), per_subject[0][9].as_str()), ("3", "3"));
    let per_cert = rows(&c, Layout::PerCertificate);
    assert_eq!(per_cert.len(), 1);
    assert_eq!(per_cert[0].len(), header(Layout::PerCertificate).len());
    assert_eq!(
        per_cert[0][11],
        "COMMUNICATION STUDIES (UNIT 1) 5 | INFORMATION TECHNOLOGY (UNIT 2) 4 | MANAGEMENT OF BUSINESS (UNIT 2) 5"
    );
}

#[test]
fn grade_words_tolerate_ocr() {
    assert_eq!(grade_of("THO", false), Some(2));
    assert_eq!(grade_of("'TWO", false), Some(2));
    assert_eq!(grade_of("TW0", false), Some(2));
    assert_eq!(grade_of("——s*FIVE", false), Some(5));
    assert_eq!(grade_of("THE", false), None);
    assert_eq!(proficiency_of("(CENERAL"), Some("GENERAL"));
    assert_eq!(standard_subject("ENGLISE 5").0, "ENGLISH B");
    assert_eq!(standard_subject("AGRICULTURAL SCTENCE DOUBLE AWARD *").0, "AGRICULTURAL SCIENCE DOUBLE AWARD");
}



#[test]
fn csec_2016_layout_with_ucn() {
    // Newer layout: UCN top left, name under "This is to certify that"
    let c = parse(&fixture("csec2016_photo_tesseract.txt"));
    assert_eq!(c.exam, Exam::Csec);
    assert_eq!(c.candidate_name, "ANNA MARIE DOE");
    assert_eq!(c.ucn, "20160099999");
    assert_eq!(c.candidate_code, "");
    assert_eq!(c.registration_number, "1001099999");
    assert_eq!(c.serial, "1C9999991");
    assert_eq!(
        names(&c),
        ["CARIBBEAN HISTORY", "ENGLISH A", "ENGLISH B", "MATHEMATICS", "OFFICE ADMINISTRATION",
         "PRINCIPLES OF ACCOUNTS", "PRINCIPLES OF BUSINESS", "RELIGIOUS EDUCATION"]
    );
    // An item wrapped over two lines without its own grade
    assert_eq!(c.subjects[0].profile, "ENOWLEDGE AND COMPREHENSION(B), USE OF KNOWLEDGE, ENQUIRY, COMMUNT.CATION(B)");
    // Comma lost by OCR between items is restored
    assert_eq!(c.subjects[5].profile, "KNOWLEDGE(A), APPLICATION(B), INTERPRETATION(B)");
}

#[test]
fn name_found_wherever_ocr_puts_it() {
    let date = "Date of Birth 3 MARCH, 2000     Registration Number 1001099999\n";
    for top in [
        // own line under the heading
        "UCN: 20160099999   This is to certify that\n   ANNA MARIE DOE\n",
        // merged with the heading
        "UCN: 20160099999   This is to certify that  ANNA MARIE DOE\n",
        // heading misread, name merged with the UCN
        "UCN: 20160099999      ANNA MARIE DOE\n",
        // script heading unreadable
        "UCN: 20160099999   Thia ia tn eertily thnt\n   ANNA MARIE DOE\n",
    ] {
        let c = parse(&format!("CARIBBEAN SECONDARY EDUCATION CERTIFICATE\n{top}{date}"));
        assert_eq!(c.candidate_name, "ANNA MARIE DOE", "for: {top:?}");
        assert_eq!(c.ucn, "20160099999");
    }
    // Older certificates: no UCN, candidate code beside the heading
    let c = parse(&format!("SECONDARY EDUCATION CERTIFICATE\nKXSG09009999   This is to certify that\n   JANE DOE\n{date}"));
    assert_eq!((c.candidate_name.as_str(), c.ucn.as_str(), c.candidate_code.as_str()), ("JANE DOE", "", "KXSG09009999"));
}

#[test]
fn duplicate_keys() {
    let a = parse(&fixture("cape_clean.txt"));
    assert_eq!(a.dup_key().as_deref(), Some("serial:1C9999998"));
    // Same key read back from the CSV row, in either layout
    for layout in [Layout::PerSubject, Layout::PerCertificate] {
        let mut h = vec!["file".to_string()];
        h.extend(header(layout));
        let mut r = rows(&a, layout).remove(0);
        r.insert(0, "a.jpg".into());
        assert_eq!(dup_key_from_row(&h, &r), a.dup_key());
    }
    // No serial: registration number + sitting
    let mut b = a.clone();
    b.serial.clear();
    assert_eq!(b.dup_key().as_deref(), Some("reg:CAPE:1300499999:JUNE 2013"));
    b.registration_number.clear();
    assert_eq!(b.dup_key(), None);

    let mut rs = rows(&a, Layout::PerSubject);
    mark_duplicate(&mut rs, "scan_0001.jpg");
    assert!(rs.iter().all(|r| r.last().unwrap() == "duplicate of scan_0001.jpg"));
}

#[test]
fn serial_match_needs_agreeing_registration() {
    let a = parse(&fixture("cape_clean.txt"));
    let mut b = a.clone();
    assert!(same_certificate(&a.registration_number, &b.registration_number));
    b.registration_number = "1399999999".into(); // OCR misread a serial into another candidate's
    assert!(!same_certificate(&a.registration_number, &b.registration_number));
    b.registration_number.clear(); // unreadable: trust the serial
    assert!(same_certificate(&a.registration_number, &b.registration_number));
}

#[test]
fn recheck_after_corrections() {
    let c = parse(&fixture("csec_photo_tesseract.txt"));
    let mut h = vec!["file".to_string(), "batch".to_string()];
    h.extend(header(Layout::PerSubject));
    let mut rows: Vec<Vec<String>> = rows(&c, Layout::PerSubject)
        .into_iter()
        .map(|mut r| { r.insert(0, "Box 1".into()); r.insert(0, "a.jpg".into()); r })
        .collect();
    assert_ne!(recheck(&h, &rows).status, "ok");
    // A person types in the missing details and fixes the subjects
    let ix = |n: &str| h.iter().position(|x| x == n).unwrap();
    for r in &mut rows {
        r[ix("candidate_name")] = "JANE DOE".into();
        r[ix("date_of_birth")] = "1993-04-10".into();
        r[ix("registration_number")] = "0900499999".into();
        r[ix("sitting")] = "JUNE 2010".into();
        r[ix("exam_year")] = "2010".into();
        r[ix("subjects_expected")] = "".into();
    }
    for r in &mut rows {
        let s = r[ix("subject")].clone();
        let (good, _) = standard_subject(&s);
        r[ix("subject")] = if good.starts_with("ENGLIS") { "ENGLISH B".into() } else if is_known_subject(&good) { good } else { "PHYSICS".into() };
        if r[ix("grade")].is_empty() { r[ix("grade")] = "TWO".into(); }
    }
    let n = rows.len();
    for r in &mut rows { r[ix("subjects_expected")] = (n + 1).to_string(); } // includes a Double Award
    let re = recheck(&h, &rows);
    assert_eq!(re.status, "ok", "{}", re.status);
    assert_eq!(re.found, n + 1);

    // Per-certificate layout: the subjects column is parsed back
    let mut hc = vec!["file".to_string(), "batch".to_string()];
    hc.extend(header(Layout::PerCertificate));
    let a = parse(&fixture("cape_clean.txt"));
    let rc: Vec<Vec<String>> = rows_with(&a, Layout::PerCertificate);
    let re = recheck(&hc, &rc);
    assert_eq!((re.status.as_str(), re.found, re.passes), ("ok", 3, 3));
}

fn rows_with(c: &Certificate, l: Layout) -> Vec<Vec<String>> {
    rows(c, l).into_iter().map(|mut r| { r.insert(0, "Box 1".into()); r.insert(0, "b.jpg".into()); r }).collect()
}
