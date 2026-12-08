//! Backend-agnostic workspace and agent-state copy with post-copy verification
//! (ADR 0006 and ADR 0014).
//!
//! Copies from any [`WorkspaceStore`] + [`AgentStore`] pair into an empty
//! destination without ever modifying the source, then verifies the
//! destination's tree, document revisions, content bytes, snapshot SHA-256
//! digests, and agent state counts against the source.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use writer_domain::{
    ActivityDump, AgentSettings, AgentStateDump, BlobHash, DocumentContent, HistoryDump, Item,
    ItemId, ItemKind, LocalDate, TreeHash, WorkspaceImportItem,
};

use crate::history::{
    blob_hash_of, canonical_commit_json, canonical_tree_json, collect_reachable_objects,
    commit_id_of, parse_canonical_tree_json, tree_hash_of,
};
use crate::{AgentStore, StoreError, WorkspaceStore, snapshot_id_of};

/// Options controlling what [`copy_workspace`] transfers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyOptions {
    /// When `true`, copy only the workspace folders and Markdown documents,
    /// omitting agent conversations, snapshots, findings, artifacts, settings,
    /// and A/B statistics (ADR 0014 `--workspace-only`).
    pub workspace_only: bool,
}

/// Zero-prose counts verified after a successful copy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CopyReport {
    pub items: usize,
    pub folders: usize,
    pub documents: usize,
    pub commits: usize,
    pub history_trees: usize,
    pub history_blobs: usize,
    pub snapshots: usize,
    pub threads: usize,
    pub turns: usize,
    pub findings: usize,
    pub dismissals: usize,
    pub reviewed_hashes: usize,
    pub artifact_books: usize,
    pub artifact_slices: usize,
}

/// Why a workspace copy could not complete or failed post-copy verification.
#[derive(Debug)]
pub enum CopyError {
    /// The destination already holds workspace items or agent state.
    NonEmptyDestination,
    /// Reading from the source backend failed.
    SourceRead(StoreError),
    /// Writing to or reading back from the destination backend failed.
    DestinationWrite(StoreError),
    /// Post-copy verification detected a mismatch between source and destination.
    VerificationFailed(&'static str),
}

impl fmt::Display for CopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonEmptyDestination => {
                f.write_str("destination is not empty; copy requires an empty destination")
            }
            Self::SourceRead(error) => write!(f, "failed to read source workspace: {error}"),
            Self::DestinationWrite(error) => {
                write!(f, "failed to write destination workspace: {error}")
            }
            Self::VerificationFailed(reason) => {
                write!(f, "post-copy verification failed: {reason}")
            }
        }
    }
}

impl std::error::Error for CopyError {}

fn is_agent_state_empty(dump: &AgentStateDump) -> bool {
    dump.snapshots.is_empty()
        && dump.threads.is_empty()
        && dump.findings.is_empty()
        && dump.artifacts.is_empty()
        && dump.settings == AgentSettings::default()
        && dump.ab_stats.variants.is_empty()
        && dump.ab_stats.matchups.is_empty()
        && dump.ab_stats.finding_outcomes.is_empty()
        && dump.ab_stats.suggestion_outcomes.is_empty()
}

fn canonicalize_dump(dump: &mut AgentStateDump) {
    dump.snapshots
        .sort_by(|a, b| a.snapshot_id.cmp(&b.snapshot_id));
    dump.threads.sort_by(|a, b| a.thread.id.cmp(&b.thread.id));
    for thread in &mut dump.threads {
        thread.turns.sort_by_key(|t| t.turn.sequence);
    }
    dump.findings
        .sort_by(|a, b| a.document_id.cmp(&b.document_id));
    for doc in &mut dump.findings {
        doc.findings.sort_by(|a, b| a.finding.id.cmp(&b.finding.id));
        doc.dismissals.sort_by(|a, b| a.id.cmp(&b.id));
        doc.reviewed_hashes.sort_by(|a, b| {
            a.passage_content_hash
                .cmp(&b.passage_content_hash)
                .then_with(|| a.agent.as_str().cmp(b.agent.as_str()))
                .then_with(|| a.prompt_version.cmp(&b.prompt_version))
        });
    }
    dump.artifacts
        .sort_by(|a, b| a.book_root_id.cmp(&b.book_root_id));
    for book in &mut dump.artifacts {
        book.slices.sort_by(|a, b| {
            a.document_id
                .cmp(&b.document_id)
                .then_with(|| a.artifact_kind.as_str().cmp(b.artifact_kind.as_str()))
        });
        book.overlays.overrides.sort_by(|a, b| {
            a.artifact_kind
                .as_str()
                .cmp(b.artifact_kind.as_str())
                .then_with(|| a.entry_key.cmp(&b.entry_key))
        });
        book.overlays.suppressions.sort_by(|a, b| {
            a.artifact_kind
                .as_str()
                .cmp(b.artifact_kind.as_str())
                .then_with(|| a.entry_key.cmp(&b.entry_key))
        });
        for sup in &mut book.overlays.suppressions {
            sup.suppressed_citations.sort();
        }
        book.overlays
            .open_thread_states
            .sort_by(|a, b| a.entry_key.cmp(&b.entry_key));
    }
}

fn canonicalize_history_dump(dump: &mut HistoryDump) {
    dump.blobs.sort_by(|a, b| a.hash.cmp(&b.hash));
    dump.trees.sort_by(|a, b| a.hash.cmp(&b.hash));
    dump.commits.sort_by_key(|c| c.seq);
    for commit in &mut dump.commits {
        commit.stats.items.sort_by(|a, b| a.item_id.cmp(&b.item_id));
    }
}

fn verify_history_integrity(dump: &HistoryDump) -> Result<(), CopyError> {
    if dump.head.is_none() {
        if !dump.commits.is_empty() {
            return Err(CopyError::VerificationFailed(
                "history has commits without HEAD",
            ));
        }
        return Ok(());
    }

    let mut blobs_by_hash = BTreeMap::new();
    for blob in &dump.blobs {
        if blob_hash_of(blob.markdown.as_str().as_bytes()) != blob.hash {
            return Err(CopyError::VerificationFailed(
                "history blob SHA-256 digest does not match content",
            ));
        }
        blobs_by_hash.insert(blob.hash.clone(), ());
    }

    let mut parsed_trees = BTreeMap::new();
    for tree in &dump.trees {
        let bytes = tree.canonical_json.as_bytes();
        if tree_hash_of(bytes) != tree.hash {
            return Err(CopyError::VerificationFailed(
                "history tree SHA-256 digest does not match canonical JSON",
            ));
        }
        let parsed = parse_canonical_tree_json(bytes).ok_or(CopyError::VerificationFailed(
            "history tree canonical JSON could not be parsed",
        ))?;
        if canonical_tree_json(&parsed) != bytes {
            return Err(CopyError::VerificationFailed(
                "history tree JSON is not RFC 8785 canonical",
            ));
        }
        parsed_trees.insert(tree.hash.clone(), parsed);
    }

    let mut expected_parent = None;
    let mut reachable_trees: BTreeSet<TreeHash> = BTreeSet::new();
    let mut reachable_blobs: BTreeSet<BlobHash> = BTreeSet::new();
    for (idx, commit) in dump.commits.iter().enumerate() {
        if commit.seq != (idx as u64) + 1 {
            return Err(CopyError::VerificationFailed(
                "history commit sequence is not contiguous from 1",
            ));
        }
        if commit.parent_id != expected_parent {
            return Err(CopyError::VerificationFailed(
                "history commit parent chain is broken",
            ));
        }
        let canonical = canonical_commit_json(
            &commit.created_at,
            commit.kind,
            commit.message.as_ref(),
            commit.parent_id.as_ref(),
            &commit.tree_hash,
        );
        if commit_id_of(&canonical) != commit.id {
            return Err(CopyError::VerificationFailed(
                "history commit SHA-256 digest does not match canonical JSON",
            ));
        }
        collect_reachable_objects(
            &commit.tree_hash,
            &mut |hash| {
                parsed_trees
                    .get(hash)
                    .cloned()
                    .ok_or(CopyError::VerificationFailed(
                        "history commit references a missing tree object",
                    ))
            },
            &mut reachable_trees,
            &mut reachable_blobs,
        )?;
        expected_parent = Some(commit.id.clone());
    }

    if dump.head != expected_parent {
        return Err(CopyError::VerificationFailed(
            "history HEAD does not match the last commit in chain",
        ));
    }
    for blob_hash in &reachable_blobs {
        if !blobs_by_hash.contains_key(blob_hash) {
            return Err(CopyError::VerificationFailed(
                "history tree references a missing blob object",
            ));
        }
    }
    Ok(())
}

fn canonicalize_activity_dump(dump: &mut ActivityDump) {
    dump.documents
        .sort_by(|a, b| a.document_id.cmp(&b.document_id));
    dump.daily.sort_by(|a, b| a.date.cmp(&b.date));
    dump.records
        .sort_by(|a, b| a.activity_id.cmp(&b.activity_id));
}

fn verify_activity_integrity(dump: &ActivityDump) -> Result<(), CopyError> {
    let mut doc_totals: BTreeMap<ItemId, u64> = BTreeMap::new();
    let mut daily_totals: BTreeMap<LocalDate, (u64, u64)> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for rec in &dump.records {
        if !seen.insert(rec.activity_id.clone()) {
            return Err(CopyError::VerificationFailed(
                "activity dump contains duplicate activityId",
            ));
        }
        let doc = doc_totals.entry(rec.document_id.clone()).or_insert(0);
        *doc = doc.saturating_add(rec.active_seconds);
        let day = daily_totals.entry(rec.local_date.clone()).or_insert((0, 0));
        day.0 = day.0.saturating_add(rec.words_written);
        day.1 = day.1.saturating_add(rec.active_seconds);
    }
    doc_totals.retain(|_, seconds| *seconds > 0);
    daily_totals.retain(|_, (words, seconds)| *words > 0 || *seconds > 0);
    let expected_docs: BTreeMap<ItemId, u64> = dump
        .documents
        .iter()
        .filter(|d| d.active_writing_seconds > 0)
        .map(|d| (d.document_id.clone(), d.active_writing_seconds))
        .collect();
    if doc_totals != expected_docs {
        return Err(CopyError::VerificationFailed(
            "activity document totals do not match activity records",
        ));
    }
    let expected_daily: BTreeMap<LocalDate, (u64, u64)> = dump
        .daily
        .iter()
        .filter(|d| d.words_written > 0 || d.active_writing_seconds > 0)
        .map(|d| (d.date.clone(), (d.words_written, d.active_writing_seconds)))
        .collect();
    if daily_totals != expected_daily {
        return Err(CopyError::VerificationFailed(
            "activity daily totals do not match activity records",
        ));
    }
    Ok(())
}

/// Copies the workspace tree, commit history, and (unless
/// `options.workspace_only`) agent state from `source` into an empty `dest`,
/// verifying the destination against the source without mutating `source`.
pub async fn copy_workspace(
    source_workspace: &dyn WorkspaceStore,
    source_agent: &dyn AgentStore,
    dest_workspace: &dyn WorkspaceStore,
    dest_agent: &dyn AgentStore,
    options: CopyOptions,
) -> Result<CopyReport, CopyError> {
    // 1. Refuse to overwrite a non-empty destination.
    let existing_items = dest_workspace
        .workspace()
        .await
        .map_err(CopyError::DestinationWrite)?;
    if !existing_items.is_empty() {
        return Err(CopyError::NonEmptyDestination);
    }
    let existing_history = dest_workspace
        .export_history()
        .await
        .map_err(CopyError::DestinationWrite)?;
    if existing_history.head.is_some() || !existing_history.commits.is_empty() {
        return Err(CopyError::NonEmptyDestination);
    }
    let existing_activity = dest_workspace
        .export_activity()
        .await
        .map_err(CopyError::DestinationWrite)?;
    if !existing_activity.is_empty() {
        return Err(CopyError::NonEmptyDestination);
    }
    if !options.workspace_only {
        let existing_agent = dest_agent
            .export_agent_state()
            .await
            .map_err(CopyError::DestinationWrite)?;
        if !is_agent_state_empty(&existing_agent) {
            return Err(CopyError::NonEmptyDestination);
        }
    }

    // 2. Read the complete source workspace tree and every document's bytes.
    let source_tree = source_workspace
        .workspace()
        .await
        .map_err(CopyError::SourceRead)?;
    let mut source_contents: BTreeMap<ItemId, DocumentContent> = BTreeMap::new();
    let mut import_items = Vec::with_capacity(source_tree.len());
    let mut folders = 0usize;
    let mut documents = 0usize;

    for item in &source_tree {
        match item.kind {
            ItemKind::Folder => {
                folders += 1;
                import_items.push(WorkspaceImportItem::Folder {
                    id: item.id.clone(),
                    parent_id: item.parent_id.clone(),
                    title: item.title.clone(),
                });
            }
            ItemKind::Document => {
                documents += 1;
                let content = source_workspace
                    .content(item.id.clone())
                    .await
                    .map_err(CopyError::SourceRead)?;
                import_items.push(WorkspaceImportItem::Document {
                    id: item.id.clone(),
                    parent_id: item.parent_id.clone(),
                    title: item.title.clone(),
                    language: item.language.unwrap_or_default(),
                    markdown: content.markdown.clone(),
                });
                source_contents.insert(item.id.clone(), content);
            }
        }
    }

    // 3. Export source history and activity, and verify integrity before writing.
    let mut source_history = source_workspace
        .export_history()
        .await
        .map_err(CopyError::SourceRead)?;
    canonicalize_history_dump(&mut source_history);
    verify_history_integrity(&source_history)?;

    let mut source_activity = source_workspace
        .export_activity()
        .await
        .map_err(CopyError::SourceRead)?;
    canonicalize_activity_dump(&mut source_activity);
    verify_activity_integrity(&source_activity)?;

    // 4. Export source agent state (if requested) and verify its snapshot digests
    //    before writing anything to the destination.
    let mut source_dump = if options.workspace_only {
        None
    } else {
        let mut dump = source_agent
            .export_agent_state()
            .await
            .map_err(CopyError::SourceRead)?;
        for snap in &dump.snapshots {
            if snapshot_id_of(snap.content.as_str().as_bytes()) != snap.snapshot_id {
                return Err(CopyError::VerificationFailed(
                    "source snapshot digest does not match content",
                ));
            }
        }
        canonicalize_dump(&mut dump);
        Some(dump)
    };

    // 5. Import workspace, history, and agent state into the destination.
    dest_workspace
        .import_workspace(import_items)
        .await
        .map_err(CopyError::DestinationWrite)?;

    if source_history.head.is_some() {
        dest_workspace
            .import_history(source_history.clone())
            .await
            .map_err(CopyError::DestinationWrite)?;
    }

    if !source_activity.is_empty() {
        dest_workspace
            .import_activity(source_activity.clone())
            .await
            .map_err(CopyError::DestinationWrite)?;
    }

    if let Some(ref dump) = source_dump {
        dest_agent
            .import_agent_state(dump.clone())
            .await
            .map_err(CopyError::DestinationWrite)?;
    }

    // 6. Verify destination tree, document revisions, content bytes, history
    //    hashes/HEAD/stats, snapshot SHA-256 digests, and agent counts against
    //    the source.
    let dest_tree = dest_workspace
        .workspace()
        .await
        .map_err(CopyError::DestinationWrite)?;
    if dest_tree != source_tree {
        return Err(CopyError::VerificationFailed(
            "destination workspace tree does not match source",
        ));
    }

    for (doc_id, expected) in &source_contents {
        let actual = dest_workspace
            .content(doc_id.clone())
            .await
            .map_err(CopyError::DestinationWrite)?;
        if actual.revision != expected.revision {
            return Err(CopyError::VerificationFailed(
                "destination document revision does not match source",
            ));
        }
        if actual.markdown != expected.markdown {
            return Err(CopyError::VerificationFailed(
                "destination document content does not match source",
            ));
        }
    }

    let mut actual_history = dest_workspace
        .export_history()
        .await
        .map_err(CopyError::DestinationWrite)?;
    canonicalize_history_dump(&mut actual_history);
    verify_history_integrity(&actual_history)?;
    if actual_history.head != source_history.head {
        return Err(CopyError::VerificationFailed(
            "destination history HEAD does not match source",
        ));
    }
    if actual_history != source_history {
        return Err(CopyError::VerificationFailed(
            "destination history does not match source",
        ));
    }

    let mut actual_activity = dest_workspace
        .export_activity()
        .await
        .map_err(CopyError::DestinationWrite)?;
    canonicalize_activity_dump(&mut actual_activity);
    verify_activity_integrity(&actual_activity)?;
    if actual_activity != source_activity {
        return Err(CopyError::VerificationFailed(
            "destination activity metadata does not match source",
        ));
    }
    let expected_doc_seconds: BTreeMap<ItemId, u64> = source_activity
        .documents
        .iter()
        .map(|d| (d.document_id.clone(), d.active_writing_seconds))
        .collect();
    for doc_id in source_contents.keys() {
        let item = dest_workspace
            .item(doc_id.clone(), ItemKind::Document)
            .await
            .map_err(CopyError::DestinationWrite)?;
        let expected_seconds = expected_doc_seconds.get(doc_id).copied().unwrap_or(0);
        match item {
            Item::Document(doc) if doc.active_writing_seconds == expected_seconds => {}
            _ => {
                return Err(CopyError::VerificationFailed(
                    "destination document activeWritingSeconds does not match source",
                ));
            }
        }
    }

    let mut report = CopyReport {
        items: source_tree.len(),
        folders,
        documents,
        commits: actual_history.commits.len(),
        history_trees: actual_history.trees.len(),
        history_blobs: actual_history.blobs.len(),
        ..CopyReport::default()
    };

    if let Some(ref mut expected_dump) = source_dump {
        let mut actual_dump = dest_agent
            .export_agent_state()
            .await
            .map_err(CopyError::DestinationWrite)?;
        for snap in &actual_dump.snapshots {
            if snapshot_id_of(snap.content.as_str().as_bytes()) != snap.snapshot_id {
                return Err(CopyError::VerificationFailed(
                    "destination snapshot SHA-256 digest does not match content",
                ));
            }
        }
        canonicalize_dump(&mut actual_dump);

        if actual_dump.snapshots.len() != expected_dump.snapshots.len() {
            return Err(CopyError::VerificationFailed(
                "destination snapshot count does not match source",
            ));
        }
        if actual_dump.threads.len() != expected_dump.threads.len() {
            return Err(CopyError::VerificationFailed(
                "destination thread count does not match source",
            ));
        }
        let expected_turns: usize = expected_dump.threads.iter().map(|t| t.turns.len()).sum();
        let actual_turns: usize = actual_dump.threads.iter().map(|t| t.turns.len()).sum();
        if actual_turns != expected_turns {
            return Err(CopyError::VerificationFailed(
                "destination turn count does not match source",
            ));
        }
        let expected_findings: usize = expected_dump
            .findings
            .iter()
            .map(|d| d.findings.len())
            .sum();
        let actual_findings: usize = actual_dump.findings.iter().map(|d| d.findings.len()).sum();
        if actual_findings != expected_findings {
            return Err(CopyError::VerificationFailed(
                "destination finding count does not match source",
            ));
        }
        let expected_dismissals: usize = expected_dump
            .findings
            .iter()
            .map(|d| d.dismissals.len())
            .sum();
        let actual_dismissals: usize = actual_dump
            .findings
            .iter()
            .map(|d| d.dismissals.len())
            .sum();
        if actual_dismissals != expected_dismissals {
            return Err(CopyError::VerificationFailed(
                "destination dismissal count does not match source",
            ));
        }
        let expected_reviewed: usize = expected_dump
            .findings
            .iter()
            .map(|d| d.reviewed_hashes.len())
            .sum();
        let actual_reviewed: usize = actual_dump
            .findings
            .iter()
            .map(|d| d.reviewed_hashes.len())
            .sum();
        if actual_reviewed != expected_reviewed {
            return Err(CopyError::VerificationFailed(
                "destination reviewed-hash count does not match source",
            ));
        }
        let expected_slices: usize = expected_dump.artifacts.iter().map(|b| b.slices.len()).sum();
        let actual_slices: usize = actual_dump.artifacts.iter().map(|b| b.slices.len()).sum();
        if actual_slices != expected_slices {
            return Err(CopyError::VerificationFailed(
                "destination artifact slice count does not match source",
            ));
        }
        if actual_dump != *expected_dump {
            return Err(CopyError::VerificationFailed(
                "destination agent state does not match source",
            ));
        }

        report.snapshots = actual_dump.snapshots.len();
        report.threads = actual_dump.threads.len();
        report.turns = actual_turns;
        report.findings = actual_findings;
        report.dismissals = actual_dismissals;
        report.reviewed_hashes = actual_reviewed;
        report.artifact_books = actual_dump.artifacts.len();
        report.artifact_slices = actual_slices;
    }

    Ok(report)
}
