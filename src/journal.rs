//! Write-ahead operation journal (`%APPDATA%\Sorta\journal.jsonl`).
//!
//! Every file mutation Sorta performs (a move, an undo, recycling an incoming
//! duplicate, a cleanup recycle) is described by a [`JournalRecord`] that is appended to
//! this append-only JSON-lines file and flushed to disk **before** the
//! filesystem is touched. Each step appends a new record with the same `id`
//! and a later [`JournalPhase`]; the latest record for an `id` is the current
//! state of that operation.
//!
//! Crash safety:
//!
//! * A record is written as one line (JSON + `\n`) and `sync_data` is called
//!   before [`Journal::append`] returns.
//! * A crash can leave at most the last line incomplete. [`Journal::load`]
//!   tolerates that (`partial_tail` / `invalid_lines`) and keeps every valid
//!   record before it, so recovery still sees all operations that were started.
//! * [`Journal::compact`] atomically replaces the file (temp file, `sync_all`,
//!   rename) with the records that must survive (operations still flagged
//!   `NeedsAttention`).
//!
//! The journal is only written by the agent process. [`crate::engine::Engine`]
//! serialises access; do not append to the same file from several threads.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// File name of the journal inside the app data folder.
pub const JOURNAL_FILE: &str = "journal.jsonl";

/// Version written into every record. Records with another version are
/// ignored by [`Journal::load`] (and counted as invalid lines).
pub const JOURNAL_VERSION: u32 = 1;

/// What an operation does to user files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalOp {
    /// Move a file from `source` to `destination` (same-volume rename or
    /// cross-volume copy + verify + rename + recycle source).
    Move,
    /// Move a previously moved file back to its original folder.
    Undo,
    /// Send an incoming duplicate to the Recycle Bin (the original stays).
    RecycleDuplicate,
    /// Cleanup: send an old file from a cleanup folder to the Recycle Bin.
    /// The file is never permanently deleted; if the Recycle Bin is
    /// unavailable the file is left where it is.
    CleanupRecycle,
}

/// Step of an operation, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalPhase {
    /// Written before anything is created or renamed. `destination` is the
    /// candidate target, `temp` (cross-volume) is the temp file we will create.
    Planned,
    /// Cross-volume only: the temp copy exists and its BLAKE3 digest matches
    /// the source. Written before the temp file is renamed into place.
    TempCopied,
    /// The file (or its verified temp copy) is at `destination`, but the source
    /// has not been recycled yet.
    Placed,
    /// Everything finished. Terminal.
    Completed,
    /// Nothing was changed (or the attempt was rolled back); the source file
    /// is where it was. Terminal.
    Aborted,
    /// Automatic recovery could not safely decide; the file needs a human
    /// look. Kept in the journal until resolved.
    NeedsAttention,
}

impl JournalPhase {
    /// True for phases that need no further recovery work.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JournalPhase::Completed | JournalPhase::Aborted | JournalPhase::NeedsAttention
        )
    }
}

/// One line of the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRecord {
    /// Record format version ([`JOURNAL_VERSION`]).
    pub version: u32,
    /// Operation id shared by all records of one operation.
    pub id: String,
    /// Unix timestamp (seconds) when this record was written.
    pub unix: i64,
    /// What the operation does.
    pub op: JournalOp,
    /// Current step of the operation.
    pub phase: JournalPhase,
    /// Id of the rule that scheduled a [`JournalOp::Move`].
    #[serde(default)]
    pub rule_id: Option<u64>,
    /// True when the move goes across volumes (copy, verify, rename, recycle).
    #[serde(default)]
    pub cross_volume: bool,
    /// True when the incoming file is a duplicate (moved to `_Duplicates` or
    /// recycled) rather than a normal move.
    #[serde(default)]
    pub duplicate: bool,
    /// File being moved / recycled / restored to its original folder.
    pub source: PathBuf,
    /// Final target of the move (or `None` for [`JournalOp::RecycleDuplicate`]
    /// and [`JournalOp::CleanupRecycle`]).
    #[serde(default)]
    pub destination: Option<PathBuf>,
    /// Temp copy inside the destination folder (cross-volume moves only).
    #[serde(default)]
    pub temp: Option<PathBuf>,
    /// Size in bytes of the user file being moved.
    #[serde(default)]
    pub size: u64,
    /// BLAKE3 hex digest of the user file recorded at plan time. Recovery
    /// verifies destination copies against it before removing anything.
    #[serde(default)]
    pub blake3: Option<String>,
    /// Reason for an abort or a `NeedsAttention` decision.
    #[serde(default)]
    pub note: Option<String>,
}

impl JournalRecord {
    /// A `Planned` record skeleton; callers fill in the operation fields.
    pub fn planned(id: String, op: JournalOp, source: PathBuf) -> Self {
        Self {
            version: JOURNAL_VERSION,
            id,
            unix: crate::config::now_unix(),
            op,
            phase: JournalPhase::Planned,
            rule_id: None,
            cross_volume: false,
            duplicate: false,
            source,
            destination: None,
            temp: None,
            size: 0,
            blake3: None,
            note: None,
        }
    }

    /// A copy of this record advanced to `phase`, stamped with the current time.
    pub fn advance(&self, phase: JournalPhase, note: Option<String>) -> Self {
        let mut next = self.clone();
        next.phase = phase;
        next.unix = crate::config::now_unix();
        next.note = note;
        next
    }
}

/// Generate a process-unique operation id (hex nanoseconds + counter). The id
/// is also used in temp file names, so it only contains hex digits and `-`.
pub fn new_op_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{seq:x}")
}

/// Result of reading the journal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalContents {
    /// Every valid record, in file order.
    pub records: Vec<JournalRecord>,
    /// Lines that were not valid JSON, had an unsupported version, or were not
    /// valid UTF-8. Usually a torn write from a crash.
    pub invalid_lines: usize,
    /// True when the unterminated last line was unreadable (a torn write).
    pub partial_tail: bool,
}

/// Handle to the append-only journal file.
#[derive(Debug, Clone)]
pub struct Journal {
    path: PathBuf,
}

impl Journal {
    /// Journal at `<dir>/journal.jsonl`.
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(JOURNAL_FILE),
        }
    }

    /// Journal at an explicit file path.
    pub fn from_file(path: PathBuf) -> Self {
        Self { path }
    }

    /// Full path of the journal file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn temp_path(&self) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| OsString::from(JOURNAL_FILE));
        name.push(".tmp");
        self.path.with_file_name(name)
    }

    /// Append one record, flush it and call `sync_data` before returning.
    ///
    /// The engine treats an error here as "do not touch the filesystem": a
    /// mutation is never started when its `Planned` record could not be
    /// persisted.
    pub fn append(&self, record: &JournalRecord) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut line = serde_json::to_string(record)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        file.sync_data()?;
        Ok(())
    }

    /// Read all valid records. A missing journal file is an empty journal.
    /// Torn or corrupt lines are skipped and counted instead of failing the
    /// whole load, so a crash mid-append can never hide earlier operations.
    pub fn load(&self) -> io::Result<JournalContents> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(JournalContents::default());
            }
            Err(err) => return Err(err),
        };
        let mut contents = JournalContents::default();
        if bytes.is_empty() {
            return Ok(contents);
        }
        let ends_with_newline = bytes.ends_with(b"\n");
        let segments: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
        let last_index = segments.len() - 1;
        for (index, raw) in segments.into_iter().enumerate() {
            let unterminated_tail = index == last_index && !ends_with_newline;
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            if raw.is_empty() {
                if unterminated_tail {
                    contents.partial_tail = true;
                    contents.invalid_lines += 1;
                }
                continue;
            }
            let parsed = std::str::from_utf8(raw)
                .ok()
                .and_then(|line| serde_json::from_str::<JournalRecord>(line).ok());
            match parsed {
                Some(record) if record.version == JOURNAL_VERSION => contents.records.push(record),
                _ => {
                    contents.invalid_lines += 1;
                    if unterminated_tail {
                        contents.partial_tail = true;
                    }
                }
            }
        }
        Ok(contents)
    }

    /// Atomically replace the journal with exactly `keep` (usually the latest
    /// records of operations that still need attention). The new content is
    /// written to `journal.jsonl.tmp`, flushed with `sync_all`, and renamed
    /// over the journal.
    pub fn compact(&self, keep: &[JournalRecord]) -> io::Result<()> {
        if keep.is_empty() && !self.path.exists() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut data = Vec::new();
        for record in keep {
            let line = serde_json::to_string(record)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            data.extend_from_slice(line.as_bytes());
            data.push(b'\n');
        }
        let tmp = self.temp_path();
        {
            let mut file = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&tmp)?;
            file.write_all(&data)?;
            file.flush()?;
            file.sync_all()?;
        }
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// Latest record for every operation id, in order of first appearance.
pub fn latest_ops(records: &[JournalRecord]) -> Vec<JournalRecord> {
    let mut order: Vec<&str> = Vec::new();
    let mut latest: std::collections::HashMap<&str, &JournalRecord> =
        std::collections::HashMap::new();
    for record in records {
        let id = record.id.as_str();
        if !latest.contains_key(id) {
            order.push(id);
        }
        latest.insert(id, record);
    }
    order
        .into_iter()
        .filter_map(|id| latest.get(id).map(|record| (*record).clone()))
        .collect()
}

/// Latest records of operations that are not finished yet (`Planned`,
/// `TempCopied`, `Placed`, `NeedsAttention`).
pub fn pending_ops(records: &[JournalRecord]) -> Vec<JournalRecord> {
    latest_ops(records)
        .into_iter()
        .filter(|record| {
            !matches!(
                record.phase,
                JournalPhase::Completed | JournalPhase::Aborted
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> io::Result<Self> {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "sorta_journal_{name}_{}_{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn record(id: &str, phase: JournalPhase) -> JournalRecord {
        JournalRecord {
            version: JOURNAL_VERSION,
            id: id.to_string(),
            unix: 100,
            op: JournalOp::Move,
            phase,
            rule_id: Some(7),
            cross_volume: false,
            duplicate: false,
            source: PathBuf::from(r"C:\Temp\src\a.pdf"),
            destination: Some(PathBuf::from(r"C:\Temp\dst\a.pdf")),
            temp: None,
            size: 5,
            blake3: Some("abc".to_string()),
            note: None,
        }
    }

    #[test]
    fn append_then_load_roundtrips_and_missing_file_is_empty() -> io::Result<()> {
        let dir = TempDir::new("roundtrip")?;
        let journal = Journal::new(dir.path());
        assert_eq!(journal.load()?, JournalContents::default(), "missing file");
        assert_eq!(journal.path(), dir.path().join(JOURNAL_FILE));

        let first = record("op1", JournalPhase::Planned);
        let second = first.advance(JournalPhase::Completed, None);
        journal.append(&first)?;
        journal.append(&second)?;

        let loaded = journal.load()?;
        assert_eq!(loaded.records, vec![first, second]);
        assert_eq!(loaded.invalid_lines, 0);
        assert!(!loaded.partial_tail);
        Ok(())
    }

    #[test]
    fn load_tolerates_torn_trailing_line_and_bad_lines() -> io::Result<()> {
        let dir = TempDir::new("torn")?;
        let journal = Journal::new(dir.path());
        let good = record("op1", JournalPhase::Planned);
        journal.append(&good)?;

        // Blank line, a corrupt complete line, then a torn (unterminated) line.
        let mut bytes = fs::read(journal.path())?;
        bytes.extend_from_slice(b"\r\nnot json at all\n");
        bytes.extend_from_slice(br#"{"version":1,"id":"op2","phase":"pla"#);
        fs::write(journal.path(), &bytes)?;

        let loaded = journal.load()?;
        assert_eq!(loaded.records, vec![good]);
        assert!(loaded.partial_tail, "unterminated tail is reported");
        assert_eq!(loaded.invalid_lines, 2, "corrupt line + torn line");

        // An unterminated last line that is complete JSON is still accepted.
        let complete = record("op3", JournalPhase::Planned);
        let bytes = serde_json::to_vec(&complete)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(journal.path(), &bytes)?;
        let loaded = journal.load()?;
        assert_eq!(loaded.records, vec![complete]);
        assert_eq!(loaded.invalid_lines, 0);
        assert!(!loaded.partial_tail);
        Ok(())
    }

    #[test]
    fn load_skips_unknown_versions_and_non_utf8() -> io::Result<()> {
        let dir = TempDir::new("versions")?;
        let journal = Journal::new(dir.path());
        let mut future = record("future", JournalPhase::Planned);
        future.version = JOURNAL_VERSION + 1;
        let mut bytes = serde_json::to_vec(&future)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        bytes.push(b'\n');
        bytes.extend_from_slice(&[0xff, 0xfe, b'\n']);
        fs::write(journal.path(), &bytes)?;
        let loaded = journal.load()?;
        assert!(loaded.records.is_empty());
        assert_eq!(loaded.invalid_lines, 2);
        assert!(!loaded.partial_tail);
        Ok(())
    }

    #[test]
    fn latest_ops_and_pending_ops_pick_the_last_record_per_id() {
        let records = vec![
            record("a", JournalPhase::Planned),
            record("b", JournalPhase::Planned),
            record("a", JournalPhase::Completed),
            record("b", JournalPhase::Placed),
            record("c", JournalPhase::NeedsAttention),
            record("d", JournalPhase::Aborted),
        ];
        let latest = latest_ops(&records);
        let summary: Vec<(&str, JournalPhase)> = latest
            .iter()
            .map(|r| (r.id.as_str(), r.phase))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("a", JournalPhase::Completed),
                ("b", JournalPhase::Placed),
                ("c", JournalPhase::NeedsAttention),
                ("d", JournalPhase::Aborted),
            ]
        );
        let pending = pending_ops(&records);
        let pending_ids: Vec<&str> = pending.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(pending_ids, vec!["b", "c"]);
    }

    #[test]
    fn compact_replaces_file_with_kept_records_only() -> io::Result<()> {
        let dir = TempDir::new("compact")?;
        let journal = Journal::new(dir.path());
        // Compacting a missing journal with nothing to keep does not create it.
        journal.compact(&[])?;
        assert!(!journal.path().exists());

        journal.append(&record("a", JournalPhase::Planned))?;
        journal.append(&record("b", JournalPhase::Planned))?;
        // Junk tail is removed by compaction too.
        let mut bytes = fs::read(journal.path())?;
        bytes.extend_from_slice(b"{\"torn");
        fs::write(journal.path(), &bytes)?;

        let keep = record("b", JournalPhase::NeedsAttention);
        journal.compact(std::slice::from_ref(&keep))?;
        let loaded = journal.load()?;
        assert_eq!(loaded.records, vec![keep]);
        assert_eq!(loaded.invalid_lines, 0);
        assert!(!loaded.partial_tail);
        assert!(!journal.temp_path().exists(), "temp file renamed away");

        // Appending after compaction still works.
        journal.append(&record("c", JournalPhase::Planned))?;
        assert_eq!(journal.load()?.records.len(), 2);
        Ok(())
    }

    #[test]
    fn op_ids_are_unique_and_filename_safe() {
        let a = new_op_id();
        let b = new_op_id();
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
    }
}
