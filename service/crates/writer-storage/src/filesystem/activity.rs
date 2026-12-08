//! `.writer/activity.json`: cumulative per-document active writing seconds,
//! per-local-day workspace writing totals, and idempotent activity records.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use writer_domain::{
    ActivityDump, ActivityId, ActivityRecord, Conflict, DailyActivity, DailyActivityDump,
    DocumentActivityDump, ItemId, LocalDate, RecordedActivity,
};

use super::disk::{self, Disk};
use crate::{Cause, Operation, StoreError};

/// The activity file format this backend writes.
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

#[derive(Debug)]
pub(crate) enum LoadError {
    Io(io::Error),
    Newer(u64),
    Invalid,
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

    /// Validates idempotency against recorded entries and returns either a
    /// replay outcome or the updated state ready to persist atomically.
    pub fn prepare_record(
        &self,
        record: ActivityRecord,
    ) -> Result<Result<(ActivityState, RecordedActivity), RecordedActivity>, Conflict> {
        if let Some(existing) = self.records.get(&record.activity_id) {
            if *existing != record {
                return Err(Conflict::DuplicateActivity);
            }
            let doc_seconds = self.document_seconds(&record.document_id);
            let daily = self.daily(&record.local_date);
            return Ok(Err(RecordedActivity {
                record,
                is_new: false,
                document_active_writing_seconds: doc_seconds,
                daily,
            }));
        }

        let mut next = self.clone();
        let doc_entry = next
            .documents
            .entry(record.document_id.clone())
            .or_insert(0);
        *doc_entry = doc_entry.saturating_add(record.active_seconds);
        let doc_seconds = *doc_entry;

        let daily_entry = next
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

        next.records
            .insert(record.activity_id.clone(), record.clone());
        Ok(Ok((
            next,
            RecordedActivity {
                record,
                is_new: true,
                document_active_writing_seconds: doc_seconds,
                daily,
            },
        )))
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

pub(crate) fn load(path: &Path) -> Result<ActivityState, LoadError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ActivityState::default());
        }
        Err(error) => return Err(LoadError::Io(error)),
    };
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| LoadError::Invalid)?;
    match value.get("format").and_then(serde_json::Value::as_u64) {
        Some(FORMAT) => {}
        Some(format) if format > FORMAT => return Err(LoadError::Newer(format)),
        _ => return Err(LoadError::Invalid),
    }
    let file: ActivityFile = serde_json::from_value(value).map_err(|_| LoadError::Invalid)?;

    let mut state = ActivityState::default();
    for (id_str, seconds) in file.documents {
        let id = ItemId::parse(&id_str).map_err(|_| LoadError::Invalid)?;
        if seconds > 0 {
            state.documents.insert(id, seconds);
        }
    }
    for (date_str, stored) in file.daily {
        let date = LocalDate::parse(&date_str).map_err(|_| LoadError::Invalid)?;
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
        .map_err(|_| LoadError::Invalid)?;
        if state
            .records
            .insert(record.activity_id.clone(), record)
            .is_some()
        {
            return Err(LoadError::Invalid);
        }
    }
    Ok(state)
}

pub(crate) fn save(disk: &Disk, state: &ActivityState) -> io::Result<()> {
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
        records: state
            .records
            .values()
            .map(|rec| StoredRecord {
                activity_id: rec.activity_id.as_str().to_owned(),
                document_id: rec.document_id.as_str().to_owned(),
                local_date: rec.local_date.as_str().to_owned(),
                active_seconds: rec.active_seconds,
                words_written: rec.words_written,
            })
            .collect(),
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
