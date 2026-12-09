//! `.writer/activity.jsonl` (append-only activity record log) and legacy/baseline
//! `.writer/activity.json`: cumulative per-document active writing seconds,
//! per-local-day workspace writing totals, and idempotent activity records.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use writer_domain::{
    ActivityDump, ActivityId, ActivityRecord, Conflict, DailyActivity, DailyActivityDump,
    DocumentActivityDump, ItemId, LocalDate, RecordedActivity,
};

use super::disk::{self, Disk};
use writer_storage::{Cause, Operation, StoreError};

/// The activity snapshot file format this backend writes when storing
/// summary-only imports without individual records.
pub(crate) const FORMAT: u64 = 1;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityFile {
    format: u64,
    #[serde(default)]
    documents: BTreeMap<String, u64>,
    #[serde(default)]
    daily: BTreeMap<String, StoredDaily>,
    #[serde(default)]
    records: Vec<StoredRecord>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredDaily {
    words_written: u64,
    active_writing_seconds: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredRecord {
    activity_id: String,
    document_id: String,
    local_date: String,
    active_seconds: u64,
    words_written: u64,
}

impl From<&ActivityRecord> for StoredRecord {
    fn from(rec: &ActivityRecord) -> Self {
        Self {
            activity_id: rec.activity_id.as_str().to_owned(),
            document_id: rec.document_id.as_str().to_owned(),
            local_date: rec.local_date.as_str().to_owned(),
            active_seconds: rec.active_seconds,
            words_written: rec.words_written,
        }
    }
}

#[derive(Debug)]
pub(crate) enum LoadError {
    Io(PathBuf, io::Error),
    Newer(PathBuf, u64),
    Invalid(PathBuf),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ActivityState {
    documents: BTreeMap<ItemId, u64>,
    daily: BTreeMap<LocalDate, (u64, u64)>,
    records: BTreeMap<ActivityId, ActivityRecord>,
}

impl ActivityState {
    pub fn is_empty(&self) -> bool {
        self.documents.is_empty() && self.daily.is_empty() && self.records.is_empty()
    }

    pub fn document_seconds(&self, id: &ItemId) -> u64 {
        self.documents.get(id).copied().unwrap_or(0)
    }

    pub fn daily(&self, date: &LocalDate) -> DailyActivity {
        let (words_written, active_writing_seconds) =
            self.daily.get(date).copied().unwrap_or((0, 0));
        DailyActivity {
            date: date.clone(),
            words_written,
            active_writing_seconds,
        }
    }

    /// Checks whether `record` is already recorded without mutating or cloning
    /// state. Returns `Ok(Some(replayed))` for an exact idempotent replay,
    /// `Err(Conflict::DuplicateActivity)` for a conflicting replay, or
    /// `Ok(None)` when the record is new.
    pub fn check_record(
        &self,
        record: &ActivityRecord,
    ) -> Result<Option<RecordedActivity>, Conflict> {
        if let Some(existing) = self.records.get(&record.activity_id) {
            if *existing != *record {
                return Err(Conflict::DuplicateActivity);
            }
            let doc_seconds = self.document_seconds(&record.document_id);
            let daily = self.daily(&record.local_date);
            return Ok(Some(RecordedActivity {
                record: record.clone(),
                is_new: false,
                document_active_writing_seconds: doc_seconds,
                daily,
            }));
        }
        Ok(None)
    }

    /// Applies a validated new record in place after it has been durably
    /// appended to `.writer/activity.jsonl`.
    pub fn apply_new(&mut self, record: ActivityRecord) -> RecordedActivity {
        let doc_entry = self
            .documents
            .entry(record.document_id.clone())
            .or_insert(0);
        *doc_entry = doc_entry.saturating_add(record.active_seconds);
        let doc_seconds = *doc_entry;

        let daily_entry = self
            .daily
            .entry(record.local_date.clone())
            .or_insert((0, 0));
        daily_entry.0 = daily_entry.0.saturating_add(record.words_written);
        daily_entry.1 = daily_entry.1.saturating_add(record.active_seconds);
        let daily = DailyActivity {
            date: record.local_date.clone(),
            words_written: daily_entry.0,
            active_writing_seconds: daily_entry.1,
        };

        self.records
            .insert(record.activity_id.clone(), record.clone());
        RecordedActivity {
            record,
            is_new: true,
            document_active_writing_seconds: doc_seconds,
            daily,
        }
    }

    pub fn export(&self) -> ActivityDump {
        let documents = self
            .documents
            .iter()
            .filter(|(_, seconds)| **seconds > 0)
            .map(
                |(document_id, active_writing_seconds)| DocumentActivityDump {
                    document_id: document_id.clone(),
                    active_writing_seconds: *active_writing_seconds,
                },
            )
            .collect();
        let daily = self
            .daily
            .iter()
            .filter(|(_, (words, seconds))| *words > 0 || *seconds > 0)
            .map(
                |(date, (words_written, active_writing_seconds))| DailyActivityDump {
                    date: date.clone(),
                    words_written: *words_written,
                    active_writing_seconds: *active_writing_seconds,
                },
            )
            .collect();
        let records = self.records.values().cloned().collect();
        ActivityDump {
            documents,
            daily,
            records,
        }
    }

    pub fn from_dump(dump: ActivityDump) -> Result<Self, StoreError> {
        let mut state = Self::default();
        for doc in dump.documents {
            if doc.active_writing_seconds > 0 {
                state
                    .documents
                    .insert(doc.document_id, doc.active_writing_seconds);
            }
        }
        for day in dump.daily {
            if day.words_written > 0 || day.active_writing_seconds > 0 {
                state
                    .daily
                    .insert(day.date, (day.words_written, day.active_writing_seconds));
            }
        }
        for rec in dump.records {
            if state.records.insert(rec.activity_id.clone(), rec).is_some() {
                return Err(StoreError::Conflict(Conflict::DuplicateActivity));
            }
        }
        Ok(state)
    }
}

pub(crate) fn load(
    json_path: &Path,
    log_path: &Path,
    recover_truncated_tail: bool,
) -> Result<ActivityState, LoadError> {
    let mut state = load_snapshot(json_path)?;
    load_log(log_path, &mut state, recover_truncated_tail)?;
    Ok(state)
}

fn load_snapshot(path: &Path) -> Result<ActivityState, LoadError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ActivityState::default());
        }
        Err(error) => return Err(LoadError::Io(path.to_owned(), error)),
    };
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| LoadError::Invalid(path.to_owned()))?;
    match value.get("format").and_then(serde_json::Value::as_u64) {
        Some(FORMAT) => {}
        Some(format) if format > FORMAT => return Err(LoadError::Newer(path.to_owned(), format)),
        _ => return Err(LoadError::Invalid(path.to_owned())),
    }
    let file: ActivityFile =
        serde_json::from_value(value).map_err(|_| LoadError::Invalid(path.to_owned()))?;

    let mut state = ActivityState::default();
    for (id_str, seconds) in file.documents {
        let id = ItemId::parse(&id_str).map_err(|_| LoadError::Invalid(path.to_owned()))?;
        if seconds > 0 {
            state.documents.insert(id, seconds);
        }
    }
    for (date_str, stored) in file.daily {
        let date = LocalDate::parse(&date_str).map_err(|_| LoadError::Invalid(path.to_owned()))?;
        if stored.words_written > 0 || stored.active_writing_seconds > 0 {
            state
                .daily
                .insert(date, (stored.words_written, stored.active_writing_seconds));
        }
    }
    for raw in file.records {
        let record = ActivityRecord::parse(
            &raw.activity_id,
            &raw.document_id,
            &raw.local_date,
            raw.active_seconds,
            raw.words_written,
        )
        .map_err(|_| LoadError::Invalid(path.to_owned()))?;
        if state
            .records
            .insert(record.activity_id.clone(), record)
            .is_some()
        {
            return Err(LoadError::Invalid(path.to_owned()));
        }
    }
    Ok(state)
}

fn load_log(
    path: &Path,
    state: &mut ActivityState,
    recover_truncated_tail: bool,
) -> Result<(), LoadError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(LoadError::Io(path.to_owned(), error)),
    };
    if bytes.is_empty() {
        return Ok(());
    }

    // Complete records are newline-terminated single-line JSON objects. A
    // trailing slice without `\n` indicates an interrupted append; truncate
    // it on read-write open or ignore it on read-only open.
    let valid_len = if bytes.last() == Some(&b'\n') {
        bytes.len()
    } else {
        let cut = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        if recover_truncated_tail {
            let file = OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|error| LoadError::Io(path.to_owned(), error))?;
            file.set_len(cut as u64)
                .map_err(|error| LoadError::Io(path.to_owned(), error))?;
            file.sync_all()
                .map_err(|error| LoadError::Io(path.to_owned(), error))?;
        }
        cut
    };

    let complete = &bytes[..valid_len];
    let Some(trimmed) = complete.strip_suffix(b"\n") else {
        return Ok(());
    };
    if trimmed.is_empty() {
        return Err(LoadError::Invalid(path.to_owned()));
    }

    for line in trimmed.split(|&b| b == b'\n') {
        let raw: StoredRecord =
            serde_json::from_slice(line).map_err(|_| LoadError::Invalid(path.to_owned()))?;
        let record = ActivityRecord::parse(
            &raw.activity_id,
            &raw.document_id,
            &raw.local_date,
            raw.active_seconds,
            raw.words_written,
        )
        .map_err(|_| LoadError::Invalid(path.to_owned()))?;
        if let Some(existing) = state.records.get(&record.activity_id) {
            if *existing != record {
                return Err(LoadError::Invalid(path.to_owned()));
            }
            continue;
        }
        state.apply_new(record);
    }
    Ok(())
}

/// Appends one activity record as a single compact JSON line to
/// `.writer/activity.jsonl`, rolling back to the prior length on I/O failure.
pub(crate) fn append_record(disk: &Disk, record: &ActivityRecord) -> io::Result<()> {
    let stored = StoredRecord::from(record);
    let mut line = serde_json::to_vec(&stored).map_err(io::Error::other)?;
    line.push(b'\n');

    let existed = disk.activity_log.exists();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&disk.activity_log)?;
    let prev_len = file.metadata()?.len();

    let write_result = (|| -> io::Result<()> {
        disk.step("activity.append")?;
        file.write_all(&line)?;
        disk.step("activity.sync")?;
        file.sync_all()?;
        if !existed {
            disk.step("activity.dir_sync")?;
            disk::sync_dir(&disk.meta)?;
        }
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = file.set_len(prev_len);
        let _ = file.sync_all();
        return Err(err);
    }
    Ok(())
}

/// Persists an imported activity dump atomically: writes `.writer/activity.jsonl`
/// when individual records are present (since totals derive identically from
/// them), or `.writer/activity.json` for summary-only imports without records.
pub(crate) fn save_import(disk: &Disk, state: &ActivityState) -> io::Result<()> {
    if !state.records.is_empty() {
        disk.step("activity.import.save")?;
        let mut bytes = Vec::new();
        for rec in state.records.values() {
            let stored = StoredRecord::from(rec);
            serde_json::to_writer(&mut bytes, &stored).map_err(io::Error::other)?;
            bytes.push(b'\n');
        }
        return disk::write_atomic(disk, &disk.activity_log, &bytes);
    }
    save_snapshot(disk, state)
}

fn save_snapshot(disk: &Disk, state: &ActivityState) -> io::Result<()> {
    disk.step("activity.save")?;
    let file = ActivityFile {
        format: FORMAT,
        documents: state
            .documents
            .iter()
            .filter(|(_, seconds)| **seconds > 0)
            .map(|(id, seconds)| (id.as_str().to_owned(), *seconds))
            .collect(),
        daily: state
            .daily
            .iter()
            .filter(|(_, (words, seconds))| *words > 0 || *seconds > 0)
            .map(|(date, (words_written, active_writing_seconds))| {
                (
                    date.as_str().to_owned(),
                    StoredDaily {
                        words_written: *words_written,
                        active_writing_seconds: *active_writing_seconds,
                    },
                )
            })
            .collect(),
        records: Vec::new(),
    };
    let mut bytes = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    bytes.push(b'\n');
    disk::write_atomic(disk, &disk.activity, &bytes)
}

pub(crate) fn check_import_consistency(dump: &ActivityDump) -> Result<(), StoreError> {
    let mut doc_totals: BTreeMap<ItemId, u64> = BTreeMap::new();
    let mut daily_totals: BTreeMap<LocalDate, (u64, u64)> = BTreeMap::new();
    for rec in &dump.records {
        let doc = doc_totals.entry(rec.document_id.clone()).or_insert(0);
        *doc = doc.saturating_add(rec.active_seconds);
        let day = daily_totals.entry(rec.local_date.clone()).or_insert((0, 0));
        day.0 = day.0.saturating_add(rec.words_written);
        day.1 = day.1.saturating_add(rec.active_seconds);
    }
    if !dump.records.is_empty() {
        let mut expected_docs: BTreeMap<ItemId, u64> = BTreeMap::new();
        for d in &dump.documents {
            if d.active_writing_seconds > 0 {
                expected_docs.insert(d.document_id.clone(), d.active_writing_seconds);
            }
        }
        doc_totals.retain(|_, v| *v > 0);
        if doc_totals != expected_docs {
            return Err(StoreError::internal(
                Operation::ImportActivity,
                None,
                Cause::Corrupt,
            ));
        }
        let mut expected_daily: BTreeMap<LocalDate, (u64, u64)> = BTreeMap::new();
        for d in &dump.daily {
            if d.words_written > 0 || d.active_writing_seconds > 0 {
                expected_daily.insert(d.date.clone(), (d.words_written, d.active_writing_seconds));
            }
        }
        daily_totals.retain(|_, (w, s)| *w > 0 || *s > 0);
        if daily_totals != expected_daily {
            return Err(StoreError::internal(
                Operation::ImportActivity,
                None,
                Cause::Corrupt,
            ));
        }
    }
    Ok(())
}
