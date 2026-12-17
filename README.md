# Certificate Scanner (cert2csv)

A portable desktop app. It scans certificate images and PDFs with **OCRia-nano-1.5** and saves the details it finds to a CSV file. Everything runs offline on the CPU, and nothing needs installing on the PC that uses it.

OCRia-nano-1.5 runs inside **LiteParse**, LlamaIndex's open-source parser. The portable folder carries LiteParse, the models and ONNX Runtime with it.

## The portable folder

```
CertificateScanner\
  Certificate Scanner.exe    <- double-click this
  fields.toml                <- the fields to pull out (editable)
  README.md
  engine\
    lit.exe                  <- LiteParse OCR engine
    models\                  <- OCRia-nano-1.5 + ONNX Runtime (~60 MB)
```

You can copy this folder to a USB stick, a network share or another PC. If the `engine` folder is missing, the app falls back to a LiteParse install on the PC (`lit` on PATH).

## Making the portable folder

**Option A: GitHub builds it for you (no Rust needed)**
1. Put this project in a GitHub repository.
2. Go to **Actions → Build portable app → Run workflow**.
3. When the run finishes, download **CertificateScanner-windows-x64** from its Artifacts and unzip it.

**Option B: build on your own Windows PC**
1. Install Rust from https://rustup.rs.
2. In the `cert2csv` folder, run:
   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\make-portable.ps1
   ```
3. The result is in `dist\CertificateScanner` (plus a .zip).

On Mac or Linux, run `bash scripts/make-portable.sh` instead.

## Using it

1. **Add certificates.** Use *Add files…* or *Add folder…*, or drag files and folders onto the window. You can also drop them onto the .exe icon. Supported formats: PDF, JPG, PNG, TIFF, BMP, WebP, GIF.
2. **Options**
   - *Read at once:* how many certificates are read side by side. *Auto* uses one fewer than the PC's processor cores, up to 4. More is faster for a folder that already holds a backlog, or when several scanners save to the same folder (give each scanner its own file-name prefix so names never clash). Each one runs its own OCR engine and uses its own memory, so choose 1 or 2 on an older or low-memory PC. Pressing Stop finishes the certificates already being read; any still waiting are picked up the next time you scan.
   - *Scan quality:* use High or Very high for small print or poor scans. Scanning is slower.
   - *Add full OCR text column:* puts everything the OCR read into the CSV.
   - *Save OCR text files:* writes `ocr_text\*.txt` next to the CSV. These help when tuning the field rules.
   - *Field rules:* uses `fields.toml` beside the app if it's there, otherwise the built-in rules. *Choose…* lets you pick another rules file.
   - *Box / batch:* type the box or batch label (e.g. `Box 03`) before you start a box. It goes into the **batch** column of every row, so any certificate can be traced back to the box it came from.
   - *Chime when a certificate is flagged:* plays a short Windows sound when a certificate needs checking, so you notice without watching the screen.
3. **Save CSV to:** defaults to `certificates.csv` in the first folder you added.
4. Press **Scan certificates**. Rows appear as each certificate is read, and the CSV is saved as it goes, so a crash or *Stop* keeps what's done. When it finishes, use **Open CSV** or **Open folder**.

### Watching a folder for new scans

To watch a folder, add it, tick **Keep watching folders for new scans**, then press **Scan and watch**. The app scans whatever is already in the folder, then checks it every 2 seconds. Each new certificate is OCR'd and added to the table and the CSV as it arrives. This also covers new sub-folders if *Include sub-folders* is ticked. Press **Stop watching** to end.

- **Half-saved files:** a new file is only read once its size has stopped changing for about 4 seconds and no other program is still writing to it.
- **Ignored files:** temp and hidden files (names starting with `~` or `.`) and empty files are skipped.
- **Network folders:** watching works on mapped network drives and scanner "scan to folder" shares.
- **Duplicates:** each file is scanned once. If a scanner later overwrites a file under the same name, it isn't scanned again.
- **Individual files:** files you added one by one are scanned at the start but not watched. Only folders are watched.

### Adding to an existing CSV

**Skip certificates already in the CSV** is on by default. With it on, the app adds new results to the existing CSV and skips any file already listed there. You can stop, close the app, come back tomorrow and press Scan and watch again, and only new certificates get processed. Files that failed with an error last time are scanned again, and their old error rows are removed. Earlier rows show in the table too.

- **Turning it off** replaces the CSV with a fresh one.
- **If the CSV's columns don't match** (for example after you edit `fields.toml`), the app asks you to choose a new CSV name rather than mixing column layouts.

### Processing times

- **On screen:** the **time** column shows how long each certificate took to read. Under the progress bar you'll see the last and average read time, certificates per hour, elapsed time, and an estimate of the time left.
- **Log file:** every session writes a timing log beside the CSV, e.g. `certificates-log.csv`. It has one line per certificate (date and time, file, seconds, result) plus a *session start* line with the settings used and a closing line with the totals and certificates per hour. It's a separate file, so the data CSV's columns don't change. If the log is open in Excel, scanning carries on and only those log lines are skipped.
- **Read time vs. per hour:** *read time* is how long one certificate takes. *Certificates per hour* counts only time spent working, not time spent waiting for new scans, and includes the effect of reading several at once.

The **status** column shows `ok`, `missing: <fields>` or `error: …`. Sort or filter on it to find the certificates that need checking by hand.

### Checking and correcting certificates

- **One line per certificate:** the table shows one row per certificate. Click ▸ to see its subjects and grades.
- **Colours:** green is ok, amber needs checking, blue is a duplicate, red couldn't be read.
- **Filters:** *All*, *Needs checking*, *Duplicates*, *Errors* and *Checked*, each with a count.
- **Search:** the box above the table searches by name, serial or registration number. Press `/` or Ctrl+F to jump to it.
- **Alerts:** a flagged certificate also pops up at the top with a **Review** button.
- **Review screen:** click any row to review it. The scan fills the left of the window and the fields sit on the right, so you can read the paper and type beside it. A note says what to check. Fix the fields or grades, add a missing subject or remove a wrong one. **Close** (or Esc) brings the list back.
- **Looking at the scan:**
  - Scroll to zoom in or out where the mouse is, and drag to move around.
  - Double-click to zoom into a spot; double-click again for the whole page.
  - Use *Fit page*, *Fit width*, − and + to set the zoom, and *Rotate* to turn a sideways photo.
  - The zoom and position stay the same from one certificate to the next, so if you zoom into the subject table, the next certificate opens there too.
  - PDFs are shown inside the app, using the OCR engine's own PDF renderer. A PDF with more than one page gets page buttons.
- **Pop out:** *⧉ Pop out* puts the scan in its own window, for example on a second monitor, and the list comes back beside the fields. *⧉ Put back*, or closing that window, returns it. The app remembers which way you like it.
- **Open in Windows:** opens the scan in the usual photo or PDF program.
- **Mark checked:** saves your corrections into the CSV, in the same place as before, and sets the status to `ok (checked)`. A duplicate you've looked at becomes `duplicate of … (reviewed)`. This works while a scan is running too. The timing log records each check, including what the status was before.
- **Next to check:** moves to the next certificate that still needs checking.
- **Keyboard:** ↑ and ↓ move between certificates. **Esc** closes the panel. **F5** starts a scan, and Esc stops it when no panel is open.

### Themes and settings

- **Theme:** the top-right menu switches between *Auto* (follows Windows), *Light* and *Dark*.
- **Settings:** your folders, options and scan zoom are saved in `settings.json` beside the app and come back the next time you open it.
- **Today counter:** the number beside *today* shows how many certificates have been read today. Failed reads aren't counted.

> **Upgrading from an earlier version:** the CSV now has a **batch** column after **file**. A CSV made by an earlier version has different columns, so the app asks for a new CSV name rather than mixing the two. Use a new name (e.g. `certificates-2.csv`). You can combine the two files in Excel afterwards.

## CXC certificates (CSEC and CAPE)

**Certificate type → CXC (CSEC / CAPE)** is the default. It reads CXC result slips with a dedicated reader rather than the `fields.toml` rules.

From the top of the slip it reads:

- **exam:** CSEC or CAPE
- **candidate_name**
- **candidate_code:** for example `ABCD12345678` (older certificates)
- **ucn:** the Unique Candidate Number, 11 digits starting with the year, e.g. `20160012345` (newer certificates)
- **date_of_birth:** written as `YYYY-MM-DD`
- **registration_number**
- **sitting and exam_year:** for example `JUNE 2011` and `2011`
- **certificate_serial:** the `1C…` number at the bottom
- **subjects_expected and subjects_found:** the count printed on the slip and the count read (a Double Award counts as two). Both layouts include them.

From the subject table it reads every row:

- **subject:** matched to the standard CXC subject name, which fixes small OCR misreadings
- **level:** GENERAL, TECHNICAL or BASIC for CSEC; UNIT 1 or UNIT 2 for CAPE
- **grade:** as printed (ONE, TWO…), plus **grade_num** (1, 2…)
- **profile:** the profile grades, with any wrapped lines joined back up

**CSV layout**

- **One row per subject** (default): the candidate's details are repeated on each subject row. This suits filtering, pivot tables and importing into a database.
- **One row per certificate:** gives subjects expected and found, **passes** (CSEC grades I–III, CAPE grades I–V), and every subject in one column, e.g. `BIOLOGY (GENERAL) 3 | CHEMISTRY (GENERAL) 3`.

**Checks.** The **status** column says `ok`, or lists what needs a human look:

- the number of subjects read doesn't match the count printed on the slip (a Double Award counts as two)
- a grade couldn't be read, or a CSEC grade above SIX was read
- a subject name isn't a known CXC subject
- the name, date of birth, registration number or exam year is missing or unclear

Values that couldn't be read are left blank, not guessed.

**Duplicates.** When the same certificate is scanned twice, the second copy's status starts with **`duplicate of <first file>`**. This works within a session and against everything already in the CSV. Its rows are still written, so nothing is lost; filter on "duplicate" to remove or review them.

- A certificate is identified by its **1C serial number**. If the serial can't be read, the registration number plus the sitting is used instead.
- Matching serials only count as a duplicate when the registration numbers also agree, or one couldn't be read. This stops a misread serial from flagging a different candidate's certificate.
- Re-scanning the same file (e.g. after an error) isn't counted as a duplicate.

**New or renamed subjects.** CXC adds subjects over time. Put a `cxc_subjects.txt` file beside the app with one subject name per line, and those names are recognised too.

**Excel and leading zeros.** Registration numbers can start with 0 (e.g. `0912345678`), and Excel drops the zero when you double-click a CSV. To keep it, open the CSV with *Data → From Text/CSV* and set *registration_number* to *Text*. The CSV file itself is correct; only Excel's display changes it.

## Other certificates (`fields.toml`)

Choose **Certificate type → Other (fields.toml rules)**.

Each `[[field]]` block becomes a CSV column. Its patterns are regexes that are tried in order, and the first `( … )` group is the value. Matching ignores case.

```toml
[[field]]
name = "nic_number"
patterns = ['NIC\s*(?:No\.?)?\s*:?\s*([0-9]{6,})']
```

To tune the rules:
1. Tick *Save OCR text files* and scan a few samples.
2. Open the `.txt` files to see how the OCR laid out the text.
3. Edit `fields.toml` in Notepad, then scan again. No rebuild is needed.

Use `\x27` for an apostrophe inside a pattern.

## Developer notes

- `cargo run --release` runs the app. `cargo test` runs the extraction tests.
- `src/core.rs` holds file discovery, the engine call, folder watching and generic field rules.
- `src/cxc.rs` is the CXC certificate reader; its tests in `src/cxc/tests.rs` use anonymised OCR text from real slips in `tests/fixtures/`.
- `src/main.rs` holds the GUI (egui).
- The OCR engine version is pinned in `scripts/make-portable.ps1` (`$liteparseVersion`), so every build reads certificates the same way. Change it deliberately, and compare a few test scans after upgrading.
- The app calls `lit parse <file> --ocr-backend ocria-nano --format text`, with `LITEPARSE_MODEL_DIR` and `ORT_DYLIB_PATH` pointed into `engine\`.
