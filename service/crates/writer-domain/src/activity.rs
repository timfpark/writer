//! Live writing activity domain types and validation rules (ADR 0005, ADR 0006, ADR 0015).
//!
//! Tracks cumulative per-document active writing time, per-local-day workspace
//! gross words written and active time, and idempotent activity records with
//! stable client-generated identifiers and original local calendar dates.

use std::fmt;

use crate::history::parse_calendar_date;
use crate::values::is_lowercase_uuid;
use crate::{InvalidId, ItemId, Violation};

/// Maximum active writing seconds accepted in a single activity record
/// (25 hours, covering an entire daylight-saving fall-back local day).
pub const MAX_ACTIVITY_SECONDS_PER_RECORD: u64 = 90_000;

/// Maximum gross words written accepted in a single activity record.
pub const MAX_ACTIVITY_WORDS_PER_RECORD: u64 = 100_000;

/// An activity record's idempotency identifier: a lowercase hyphenated UUID.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActivityId(String);

impl ActivityId {
    /// Accepts exactly the form `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` in
    /// lowercase hexadecimal.
    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        if is_lowercase_uuid(value) {
            Ok(Self(value.to_owned()))
        } else {
            Err(InvalidId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ActivityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A validated local calendar date in `YYYY-MM-DD` form.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LocalDate(String);

impl LocalDate {
    /// Validates `YYYY-MM-DD` including month length and leap-year rules.
    pub fn parse(value: &str) -> Result<Self, Violation> {
        if parse_calendar_date(value).is_some() {
            Ok(Self(value.to_owned()))
        } else {
            Err(Violation::LocalDate)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LocalDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One validated, idempotent writing activity increment attributed to a single
/// document and the writer's local calendar day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityRecord {
    pub activity_id: ActivityId,
    pub document_id: ItemId,
    pub local_date: LocalDate,
    pub active_seconds: u64,
    pub words_written: u64,
}

impl ActivityRecord {
    /// Parses and validates all fields of an activity record, returning every
    /// broken rule at once.
    pub fn parse(
        activity_id: &str,
        document_id: &str,
        local_date: &str,
        active_seconds: u64,
        words_written: u64,
    ) -> Result<Self, Vec<Violation>> {
        let mut violations = Vec::new();
        let activity_id = match ActivityId::parse(activity_id) {
            Ok(id) => Some(id),
            Err(_) => {
                violations.push(Violation::ActivityId);
                None
            }
        };
        let document_id = match ItemId::parse(document_id) {
            Ok(id) => Some(id),
            Err(_) => {
                violations.push(Violation::ActivityDocumentId);
                None
            }
        };
        let local_date = match LocalDate::parse(local_date) {
            Ok(date) => Some(date),
            Err(violation) => {
                violations.push(violation);
                None
            }
        };
        if active_seconds > MAX_ACTIVITY_SECONDS_PER_RECORD {
            violations.push(Violation::ActiveSeconds);
        }
        if words_written > MAX_ACTIVITY_WORDS_PER_RECORD {
            violations.push(Violation::WordsWritten);
        }
        if active_seconds == 0 && words_written == 0 {
            violations.push(Violation::EmptyActivity);
        }
        if !violations.is_empty() {
            return Err(violations);
        }
        Ok(Self {
            activity_id: activity_id.expect("validated"),
            document_id: document_id.expect("validated"),
            local_date: local_date.expect("validated"),
            active_seconds,
            words_written,
        })
    }
}

/// Workspace-wide writing activity totals for one local calendar day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DailyActivity {
    pub date: LocalDate,
    pub words_written: u64,
    pub active_writing_seconds: u64,
}

impl DailyActivity {
    pub fn empty(date: LocalDate) -> Self {
        Self {
            date,
            words_written: 0,
            active_writing_seconds: 0,
        }
    }
}

/// The outcome of persisting one [`ActivityRecord`]: whether it was newly
/// applied or deduplicated, plus the authoritative updated totals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedActivity {
    pub record: ActivityRecord,
    pub is_new: bool,
    pub document_active_writing_seconds: u64,
    pub daily: DailyActivity,
}

/// Per-document cumulative active writing seconds for cross-backend export/import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentActivityDump {
    pub document_id: ItemId,
    pub active_writing_seconds: u64,
}

/// Per-local-day workspace writing activity totals for cross-backend export/import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DailyActivityDump {
    pub date: LocalDate,
    pub words_written: u64,
    pub active_writing_seconds: u64,
}

/// Complete portable dump of workspace writing activity metadata for
/// `copy_workspace` / `import_activity`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityDump {
    pub documents: Vec<DocumentActivityDump>,
    pub daily: Vec<DailyActivityDump>,
    pub records: Vec<ActivityRecord>,
}

impl ActivityDump {
    pub fn is_empty(&self) -> bool {
        self.documents.is_empty() && self.daily.is_empty() && self.records.is_empty()
    }
}
