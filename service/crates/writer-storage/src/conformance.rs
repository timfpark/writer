//! The conformance suite every backend passes. A backend's test target
//! enables the `conformance` feature, implements [`Harness`], and expands
//! every case with [`conformance_tests!`](crate::conformance_tests):
//!
//! ```ignore
//! writer_storage::conformance_tests!(MyHarness);
//! ```
//!
//! Each case becomes its own `#[tokio::test]`, so a failure names the case
//! and the backend. Every title and document is synthetic.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;

use writer_domain::{
    ActivityId, ActivityRecord, CommitId, CommitKind, CommitListQuery, CommitMessage, Conflict,
    HistoryBlobDump, HistoryCommitDump, HistoryDump, HistoryTree, HistoryTreeDump,
    HistoryTreeEntry, Item, ItemId, ItemKind, Language, LocalDate, MAX_CONTENT_BYTES, MAX_DEPTH,
    Markdown, NewItem, Placement, ProgressGroupBy, ProseCounts, Revision, Title, TreeHash,
    Violation, WorkspaceImportItem, WorkspaceItem, compute_commit_stats, parse_utc_rfc3339_millis,
    resolve_progress_query,
};

use crate::history::{
    blob_hash_of, canonical_commit_json, canonical_tree_json, commit_id_of, tree_hash_of,
};
use crate::{Created, StoreError, WorkspaceStore, revision_of};

/// Opens a backend in an isolated location for one case.
pub trait Harness: Sized + Send + 'static {
    /// A fresh, empty store in a new isolated location.
    fn open() -> impl Future<Output = Self> + Send;

    /// The open store.
    fn store(&self) -> Arc<dyn WorkspaceStore>;

    /// Closes the store and opens it again from the same location.
    fn reopen(self) -> impl Future<Output = Self> + Send;
}

/// Expands every conformance case into a `#[tokio::test]` for a harness. The
/// calling crate needs Tokio with the `macros` and `rt-multi-thread`
/// features.
#[macro_export]
macro_rules! conformance_tests {
    ($harness:ty) => {
        $crate::conformance_tests!(@cases $harness;
            a_new_store_is_empty,
            creates_each_kind_at_the_top_level,
            creates_inside_a_folder_before_a_sibling_and_at_the_end,
            a_repeated_create_returns_the_existing_item_unchanged,
            a_create_reusing_an_identifier_of_the_other_kind_conflicts,
            creates_conflict_with_a_missing_parent_or_sibling,
            moves_between_folders,
            reorders_within_a_parent,
            a_move_before_itself_changes_nothing,
            moves_conflict_with_a_missing_parent_or_sibling,
            a_folder_cannot_move_into_itself_or_a_descendant,
            the_depth_limit_reaches_the_store,
            missing_items_and_the_other_kind_are_not_found,
            renaming_keeps_the_identifier_and_revision,
            stress_titles_read_back_exactly,
            content_round_trips_byte_for_byte,
            saving_follows_the_stale_write_rule,
            concurrent_saves_from_one_base_let_exactly_one_succeed,
            revisions_change_exactly_when_content_changes,
            deletes_documents_and_folders_with_their_subtrees,
            reopening_finds_the_same_workspace,
            document_language_defaults_updates_and_survives_changes,
            imports_a_workspace_preserving_ids_titles_order_languages_and_revisions,
            import_rejects_non_empty_destination_and_invalid_trees,
            history_golden_test_vectors_match_rfc8785_and_sha256,
            commits_snapshots_no_op_rules_and_workspace_history_status,
            commit_list_paginates_with_filter_bound_cursors_and_tracks_items_across_rename_and_move,
            commit_reads_and_structural_sharing_store_unchanged_objects_once,
            restore_whole_workspace_single_document_and_deleted_items_with_safety_snapshots,
            sparse_commit_stats_record_exact_deltas_for_affected_items_and_ancestors,
            history_export_and_import_round_trip,
            progress_aggregates_ranges_timezones_folder_rollups_renames_moves_and_deletions,
            activity_records_credit_documents_and_days_atomically_with_idempotent_retries,
            activity_survives_rename_move_delete_recovery_restore_reopen_and_export_import,
        );
    };
    (@cases $harness:ty; $($case:ident),+ $(,)?) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $case() {
                $crate::conformance::$case::<$harness>().await;
            }
        )+
    };
}

/// A synthetic identifier numbered `n`.
pub fn id(n: u32) -> ItemId {
    ItemId::parse(&format!("c0f0a000-0000-4000-8000-{n:012x}")).expect("a valid identifier")
}

fn title(text: &str) -> Title {
    Title::parse(text).expect("a valid title")
}

fn markdown(text: &str) -> Markdown {
    Markdown::parse(text).expect("valid content")
}

fn at(parent: Option<&ItemId>, before: Option<&ItemId>) -> Placement {
    Placement {
        parent_id: parent.cloned(),
        before_id: before.cloned(),
    }
}

async fn new_folder(store: &dyn WorkspaceStore, n: u32, text: &str, placement: Placement) -> Item {
    let created = store
        .create(NewItem::folder(id(n), title(text), placement))
        .await
        .expect("the folder is created");
    assert!(created.is_new());
    created.into_item()
}

async fn new_document(
    store: &dyn WorkspaceStore,
    n: u32,
    text: &str,
    placement: Placement,
    content: &str,
) -> Item {
    let created = store
        .create(NewItem::document(
            id(n),
            title(text),
            placement,
            markdown(content),
            Language::default(),
        ))
        .await
        .expect("the document is created");
    assert!(created.is_new());
    created.into_item()
}

async fn revision(store: &dyn WorkspaceStore, n: u32) -> Revision {
    store
        .content(id(n))
        .await
        .expect("the content is readable")
        .revision
}

async fn text(store: &dyn WorkspaceStore, n: u32) -> String {
    store
        .content(id(n))
        .await
        .expect("the content is readable")
        .markdown
        .into_string()
}

/// The tree as (parent, identifier, title) in pre-order.
fn shape(items: &[WorkspaceItem]) -> Vec<(Option<ItemId>, ItemId, String)> {
    items
        .iter()
        .map(|item| {
            (
                item.parent_id.clone(),
                item.id.clone(),
                item.title.as_str().to_owned(),
            )
        })
        .collect()
}

async fn ids(store: &dyn WorkspaceStore) -> Vec<(Option<ItemId>, ItemId)> {
    store
        .workspace()
        .await
        .expect("the tree is readable")
        .into_iter()
        .map(|item| (item.parent_id, item.id))
        .collect()
}

fn top(n: u32) -> (Option<ItemId>, ItemId) {
    (None, id(n))
}

fn under(parent: u32, n: u32) -> (Option<ItemId>, ItemId) {
    (Some(id(parent)), id(n))
}

macro_rules! assert_err {
    ($result:expr, $pattern:pat) => {
        match $result {
            Err($pattern) => {}
            other => panic!("expected {}, got {other:?}", stringify!($pattern)),
        }
    };
}

pub async fn a_new_store_is_empty<H: Harness>() {
    let harness = H::open().await;
    assert!(harness.store().workspace().await.unwrap().is_empty());
}

pub async fn creates_each_kind_at_the_top_level<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    let folder = new_folder(&*store, 1, "The lighthouse", at(None, None)).await;
    let content = "The keeper climbed the stairs twice before lighting the lamp.\n";
    let document = new_document(&*store, 2, "Chapter one", at(None, None), content).await;

    assert_eq!(folder.id(), &id(1));
    assert_eq!(folder.kind(), ItemKind::Folder);
    assert_eq!(folder.parent_id(), None);
    assert_eq!(folder.title().as_str(), "The lighthouse");
    assert_eq!(document.kind(), ItemKind::Document);
    assert_eq!(document.revision(), Some(&revision_of(content.as_bytes())));

    assert_eq!(ids(&*store).await, vec![top(1), top(2)]);
    assert_eq!(store.item(id(1), ItemKind::Folder).await.unwrap(), folder);
    assert_eq!(
        store.item(id(2), ItemKind::Document).await.unwrap(),
        document
    );
    assert_eq!(text(&*store, 2).await, content);
}

pub async fn creates_inside_a_folder_before_a_sibling_and_at_the_end<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    let first = new_document(&*store, 2, "First", at(Some(&id(1)), None), "").await;
    new_document(&*store, 3, "Third", at(Some(&id(1)), None), "").await;
    new_document(&*store, 4, "Second", at(Some(&id(1)), Some(&id(3))), "").await;
    new_folder(&*store, 5, "Research", at(None, Some(&id(1)))).await;
    new_folder(&*store, 6, "Nested", at(Some(&id(1)), Some(&id(2)))).await;

    assert_eq!(first.parent_id(), Some(&id(1)));
    assert_eq!(
        ids(&*store).await,
        vec![
            top(5),
            top(1),
            under(1, 6),
            under(1, 2),
            under(1, 4),
            under(1, 3)
        ]
    );
}

pub async fn a_repeated_create_returns_the_existing_item_unchanged<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    new_document(&*store, 2, "Draft", at(None, None), "First words.\n").await;
    store
        .rename(id(2), ItemKind::Document, title("Renamed draft"))
        .await
        .unwrap();
    store
        .place(id(2), ItemKind::Document, at(Some(&id(1)), None))
        .await
        .unwrap();
    let base = revision(&*store, 2).await;
    store
        .replace_content(id(2), markdown("Later words.\n"), base)
        .await
        .unwrap();

    let replay = NewItem::document(
        id(2),
        title("Draft"),
        at(None, None),
        markdown("First words.\n"),
        Language::Es,
    );
    let created = store.create(replay).await.unwrap();
    let Created::Existing(Item::Document(document)) = created else {
        panic!("expected the existing document, got {created:?}");
    };
    assert_eq!(document.title.as_str(), "Renamed draft");
    assert_eq!(document.parent_id, Some(id(1)));
    assert_eq!(document.revision, revision_of(b"Later words.\n"));
    assert_eq!(text(&*store, 2).await, "Later words.\n");

    let created = store
        .create(NewItem::folder(
            id(1),
            title("Other"),
            at(Some(&id(9)), None),
        ))
        .await
        .unwrap();
    assert!(!created.is_new());
    assert_eq!(created.item().title().as_str(), "Drafts");
    assert_eq!(ids(&*store).await, vec![top(1), under(1, 2)]);
}

pub async fn a_create_reusing_an_identifier_of_the_other_kind_conflicts<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    new_document(&*store, 2, "Draft", at(None, None), "").await;
    assert_err!(
        store
            .create(NewItem::document(
                id(1),
                title("Draft"),
                at(None, None),
                markdown(""),
                Language::default(),
            ))
            .await,
        StoreError::Conflict(Conflict::OtherKind)
    );
    assert_err!(
        store
            .create(NewItem::folder(id(2), title("Drafts"), at(None, None)))
            .await,
        StoreError::Conflict(Conflict::OtherKind)
    );
    assert_eq!(ids(&*store).await, vec![top(1), top(2)]);
}

pub async fn creates_conflict_with_a_missing_parent_or_sibling<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    new_document(&*store, 2, "Draft", at(Some(&id(1)), None), "").await;
    new_document(&*store, 3, "Notes", at(None, None), "").await;
    let attempt = |placement| store.create(NewItem::folder(id(9), title("New"), placement));
    assert_err!(
        attempt(at(Some(&id(8)), None)).await,
        StoreError::Conflict(Conflict::MissingParent)
    );
    assert_err!(
        attempt(at(Some(&id(3)), None)).await,
        StoreError::Conflict(Conflict::MissingParent)
    );
    assert_err!(
        attempt(at(None, Some(&id(8)))).await,
        StoreError::Conflict(Conflict::MissingSibling)
    );
    assert_err!(
        attempt(at(None, Some(&id(2)))).await,
        StoreError::Conflict(Conflict::MissingSibling)
    );
    assert_eq!(ids(&*store).await, vec![top(1), under(1, 2), top(3)]);
}

pub async fn moves_between_folders<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    new_folder(&*store, 2, "Archive", at(None, None)).await;
    new_document(
        &*store,
        3,
        "Chapter",
        at(Some(&id(1)), None),
        "The tide turned.\n",
    )
    .await;
    let before = revision(&*store, 3).await;

    let moved = store
        .place(id(3), ItemKind::Document, at(Some(&id(2)), None))
        .await
        .unwrap();
    assert_eq!(moved.parent_id(), Some(&id(2)));
    assert_eq!(moved.revision(), Some(&before));
    assert_eq!(text(&*store, 3).await, "The tide turned.\n");

    let moved = store
        .place(id(2), ItemKind::Folder, at(Some(&id(1)), None))
        .await
        .unwrap();
    assert_eq!(moved.parent_id(), Some(&id(1)));
    assert_eq!(ids(&*store).await, vec![top(1), under(1, 2), under(2, 3)]);

    store
        .place(id(3), ItemKind::Document, at(None, Some(&id(1))))
        .await
        .unwrap();
    assert_eq!(ids(&*store).await, vec![top(3), top(1), under(1, 2)]);
    assert_eq!(text(&*store, 3).await, "The tide turned.\n");
}

pub async fn reorders_within_a_parent<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_document(&*store, 1, "One", at(None, None), "").await;
    new_folder(&*store, 2, "Two", at(None, None)).await;
    new_document(&*store, 3, "Three", at(None, None), "").await;

    store
        .place(id(3), ItemKind::Document, at(None, Some(&id(1))))
        .await
        .unwrap();
    assert_eq!(ids(&*store).await, vec![top(3), top(1), top(2)]);
    store
        .place(id(3), ItemKind::Document, at(None, None))
        .await
        .unwrap();
    assert_eq!(ids(&*store).await, vec![top(1), top(2), top(3)]);
    store
        .place(id(2), ItemKind::Folder, at(None, Some(&id(1))))
        .await
        .unwrap();
    assert_eq!(ids(&*store).await, vec![top(2), top(1), top(3)]);
    // Before the next sibling is where it already is.
    store
        .place(id(1), ItemKind::Document, at(None, Some(&id(3))))
        .await
        .unwrap();
    assert_eq!(ids(&*store).await, vec![top(2), top(1), top(3)]);
}

pub async fn a_move_before_itself_changes_nothing<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    new_document(&*store, 2, "One", at(Some(&id(1)), None), "").await;
    new_document(&*store, 3, "Two", at(Some(&id(1)), None), "").await;
    let item = store
        .place(id(2), ItemKind::Document, at(Some(&id(1)), Some(&id(2))))
        .await
        .unwrap();
    assert_eq!(item.parent_id(), Some(&id(1)));
    assert_eq!(ids(&*store).await, vec![top(1), under(1, 2), under(1, 3)]);
    assert_err!(
        store
            .place(id(2), ItemKind::Document, at(None, Some(&id(2))))
            .await,
        StoreError::Conflict(Conflict::MissingSibling)
    );
}

pub async fn moves_conflict_with_a_missing_parent_or_sibling<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    new_document(&*store, 2, "Draft", at(Some(&id(1)), None), "").await;
    new_document(&*store, 3, "Notes", at(None, None), "").await;
    let attempt = |placement| store.place(id(3), ItemKind::Document, placement);
    assert_err!(
        attempt(at(Some(&id(8)), None)).await,
        StoreError::Conflict(Conflict::MissingParent)
    );
    assert_err!(
        attempt(at(Some(&id(2)), None)).await,
        StoreError::Conflict(Conflict::MissingParent)
    );
    assert_err!(
        attempt(at(None, Some(&id(8)))).await,
        StoreError::Conflict(Conflict::MissingSibling)
    );
    assert_err!(
        attempt(at(None, Some(&id(2)))).await,
        StoreError::Conflict(Conflict::MissingSibling)
    );
    assert_eq!(ids(&*store).await, vec![top(1), under(1, 2), top(3)]);
}

pub async fn a_folder_cannot_move_into_itself_or_a_descendant<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Book", at(None, None)).await;
    new_folder(&*store, 2, "Part", at(Some(&id(1)), None)).await;
    new_folder(&*store, 3, "Chapter", at(Some(&id(2)), None)).await;
    for parent in [1, 2, 3] {
        assert_err!(
            store
                .place(id(1), ItemKind::Folder, at(Some(&id(parent)), None))
                .await,
            StoreError::Conflict(Conflict::Cycle)
        );
    }
    assert_eq!(ids(&*store).await, vec![top(1), under(1, 2), under(2, 3)]);
}

pub async fn the_depth_limit_reaches_the_store<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    let mut parent = None;
    for n in 1..=16 {
        new_folder(&*store, n, &format!("Level {n}"), at(parent.as_ref(), None)).await;
        parent = Some(id(n));
    }
    new_document(&*store, 100, "Deepest", at(Some(&id(15)), None), "").await;
    assert_err!(
        store
            .create(NewItem::document(
                id(101),
                title("Too deep"),
                at(Some(&id(16)), None),
                markdown(""),
                Language::default(),
            ))
            .await,
        StoreError::Invalid(Violation::DepthLimit)
    );

    new_folder(&*store, 200, "Box", at(None, None)).await;
    new_folder(&*store, 201, "Inner box", at(Some(&id(200)), None)).await;
    assert!(
        store
            .place(id(200), ItemKind::Folder, at(Some(&id(14)), None))
            .await
            .is_ok()
    );
    assert_err!(
        store
            .place(id(200), ItemKind::Folder, at(Some(&id(15)), None))
            .await,
        StoreError::Invalid(Violation::DepthLimit)
    );
    assert_eq!(store.workspace().await.unwrap().len(), 19);
}

pub async fn missing_items_and_the_other_kind_are_not_found<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    new_document(&*store, 2, "Draft", at(None, None), "Words.\n").await;
    let base = revision(&*store, 2).await;
    for (n, kind) in [
        (9, ItemKind::Folder),
        (9, ItemKind::Document),
        (1, ItemKind::Document),
        (2, ItemKind::Folder),
    ] {
        assert_err!(store.item(id(n), kind).await, StoreError::NotFound);
        assert_err!(
            store.rename(id(n), kind, title("New")).await,
            StoreError::NotFound
        );
        assert_err!(
            store.place(id(n), kind, at(None, None)).await,
            StoreError::NotFound
        );
        assert_err!(store.delete(id(n), kind).await, StoreError::NotFound);
    }
    for n in [1, 9] {
        assert_err!(store.content(id(n)).await, StoreError::NotFound);
        assert_err!(
            store
                .replace_content(id(n), markdown("Other.\n"), base.clone())
                .await,
            StoreError::NotFound
        );
        assert_err!(
            store.replace_language(id(n), Language::Es).await,
            StoreError::NotFound
        );
    }
    assert_eq!(ids(&*store).await, vec![top(1), top(2)]);
}

pub async fn renaming_keeps_the_identifier_and_revision<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    new_document(&*store, 2, "Draft", at(Some(&id(1)), None), "Words.\n").await;
    let before = revision(&*store, 2).await;

    let renamed = store
        .rename(id(2), ItemKind::Document, title("Final"))
        .await
        .unwrap();
    assert_eq!(renamed.id(), &id(2));
    assert_eq!(renamed.title().as_str(), "Final");
    assert_eq!(renamed.parent_id(), Some(&id(1)));
    assert_eq!(renamed.revision(), Some(&before));
    let renamed = store
        .rename(id(1), ItemKind::Folder, title("Finished"))
        .await
        .unwrap();
    assert_eq!(renamed.title().as_str(), "Finished");

    let items = store.workspace().await.unwrap();
    assert_eq!(
        shape(&items),
        vec![
            (None, id(1), "Finished".into()),
            (Some(id(1)), id(2), "Final".into())
        ]
    );
    assert_eq!(revision(&*store, 2).await, before);
    assert_eq!(text(&*store, 2).await, "Words.\n");
}

/// Titles that file systems reject, reserve, fold, or normalize.
fn stress_titles() -> Vec<String> {
    vec![
        "Act 1: Arrival?".into(),
        "con".into(),
        "NUL.txt".into(),
        ".plan".into(),
        "Part I.".into(),
        "灯".repeat(200),
        "🌊 Tide 🐚".into(),
        "Cafe\u{301}".into(),
        "Caf\u{e9}".into(),
        "Notes".into(),
        "notes".into(),
        "Notes".into(),
        "NOTES".into(),
        "\u{3a3}".into(),
        "\u{3c2}".into(),
        "a<b>c:d\"e/f\\g|h?i*j".into(),
    ]
}

pub async fn stress_titles_read_back_exactly<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    let titles = stress_titles();
    let mut expected = Vec::new();
    let mut n = 0;
    for text_title in &titles {
        n += 1;
        new_document(
            &*store,
            n,
            text_title,
            at(None, None),
            &format!("Document {n}.\n"),
        )
        .await;
        expected.push((None, id(n), text_title.clone()));
        n += 1;
        new_folder(&*store, n, text_title, at(None, None)).await;
        expected.push((None, id(n), text_title.clone()));
    }
    // Renaming into each title, inside a folder that already holds it.
    n += 1;
    let renamed = n;
    new_document(
        &*store,
        renamed,
        "Placeholder",
        at(Some(&id(2)), None),
        "Renamed.\n",
    )
    .await;
    for text_title in &titles {
        let item = store
            .rename(id(renamed), ItemKind::Document, title(text_title))
            .await
            .unwrap();
        assert_eq!(item.title().as_str(), text_title);
    }
    expected.insert(
        2,
        (Some(id(2)), id(renamed), titles.last().unwrap().clone()),
    );

    assert_eq!(shape(&store.workspace().await.unwrap()), expected);
    for document in (1..renamed).step_by(2) {
        assert_eq!(
            text(&*store, document).await,
            format!("Document {document}.\n")
        );
    }
    drop(store);
    let harness = harness.reopen().await;
    let store = harness.store();
    assert_eq!(shape(&store.workspace().await.unwrap()), expected);
    assert_eq!(text(&*store, renamed).await, "Renamed.\n");
}

pub async fn content_round_trips_byte_for_byte<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    let contents = [
        String::new(),
        "x".repeat(MAX_CONTENT_BYTES),
        "Line one\r\nLine two\r\n".into(),
        "Cafe\u{301} au lait, nai\u{308}ve\n".into(),
        "\u{feff}# Heading\n\nA paragraph without a final newline".into(),
        "Mixed\nendings\r\nand\rreturns".into(),
    ];
    for (n, content) in (1..).zip(&contents) {
        let created = new_document(&*store, n, "Sample", at(None, None), content).await;
        assert_eq!(created.revision(), Some(&revision_of(content.as_bytes())));
        assert_eq!(&text(&*store, n).await, content);
    }
    // Saving each content over another one stores it exactly too.
    let last = contents.len() as u32;
    for content in contents.iter().rev() {
        let base = revision(&*store, last).await;
        let saved = store
            .replace_content(id(last), markdown(content), base)
            .await
            .unwrap();
        assert_eq!(saved.revision, revision_of(content.as_bytes()));
        assert_eq!(&text(&*store, last).await, content);
    }
}

pub async fn saving_follows_the_stale_write_rule<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_document(&*store, 1, "Chapter", at(None, None), "").await;
    let empty = revision(&*store, 1).await;

    let first = "The keeper climbed the stairs twice before lighting the lamp.\n";
    let saved = store
        .replace_content(id(1), markdown(first), empty.clone())
        .await
        .unwrap();
    assert_eq!(saved.id, id(1));
    assert_eq!(saved.title.as_str(), "Chapter");
    assert_eq!(saved.revision, revision_of(first.as_bytes()));

    // A stale base with different content changes nothing.
    assert_err!(
        store
            .replace_content(
                id(1),
                markdown("The keeper waited for the tide.\n"),
                empty.clone()
            )
            .await,
        StoreError::Conflict(Conflict::StaleRevision)
    );
    assert_eq!(text(&*store, 1).await, first);

    // Identical content succeeds whatever the base.
    for base in [
        empty,
        Revision::new("not-a-revision"),
        saved.revision.clone(),
    ] {
        let again = store
            .replace_content(id(1), markdown(first), base)
            .await
            .unwrap();
        assert_eq!(again.revision, saved.revision);
    }
    assert_eq!(text(&*store, 1).await, first);
}

pub async fn concurrent_saves_from_one_base_let_exactly_one_succeed<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_document(&*store, 1, "Chapter", at(None, None), "Base.\n").await;
    let base = revision(&*store, 1).await;

    let mut saves = tokio::task::JoinSet::new();
    for n in 0..8 {
        let (store, base) = (store.clone(), base.clone());
        saves.spawn(async move {
            let content = format!("Version {n}.\n");
            let result = store.replace_content(id(1), markdown(&content), base).await;
            (content, result)
        });
    }
    let mut winners = Vec::new();
    while let Some(joined) = saves.join_next().await {
        let (content, result) = joined.unwrap();
        match result {
            Ok(_) => winners.push(content),
            Err(StoreError::Conflict(Conflict::StaleRevision)) => {}
            Err(other) => panic!("unexpected error {other:?}"),
        }
    }
    assert_eq!(winners.len(), 1, "{winners:?}");
    assert_eq!(text(&*store, 1).await, winners[0]);

    let base = revision(&*store, 1).await;
    let mut saves = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (store, base) = (store.clone(), base.clone());
        saves.spawn(async move {
            store
                .replace_content(id(1), markdown("Same.\n"), base)
                .await
        });
    }
    while let Some(joined) = saves.join_next().await {
        assert_eq!(joined.unwrap().unwrap().revision, revision_of(b"Same.\n"));
    }
}

pub async fn revisions_change_exactly_when_content_changes<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Drafts", at(None, None)).await;
    let created = new_document(&*store, 2, "Draft", at(None, None), "").await;
    let empty = created.revision().unwrap().clone();
    assert_eq!(empty.as_str(), "e3b0c44298fc1c149afbf4c8996fb924");

    let a = store
        .replace_content(id(2), markdown("A.\n"), empty.clone())
        .await
        .unwrap()
        .revision;
    assert_ne!(a, empty);
    let b = store
        .replace_content(id(2), markdown("B.\n"), a.clone())
        .await
        .unwrap()
        .revision;
    assert_ne!(b, a);
    let back = store
        .replace_content(id(2), markdown("A.\n"), b)
        .await
        .unwrap()
        .revision;
    assert_eq!(back, a);

    store
        .rename(id(2), ItemKind::Document, title("Renamed"))
        .await
        .unwrap();
    store
        .place(id(2), ItemKind::Document, at(Some(&id(1)), None))
        .await
        .unwrap();
    let item = store.item(id(2), ItemKind::Document).await.unwrap();
    assert_eq!(item.revision(), Some(&a));
    assert_eq!(revision(&*store, 2).await, a);
}

pub async fn deletes_documents_and_folders_with_their_subtrees<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Book", at(None, None)).await;
    new_folder(&*store, 2, "Part", at(Some(&id(1)), None)).await;
    new_document(&*store, 3, "Chapter", at(Some(&id(2)), None), "Words.\n").await;
    new_document(&*store, 4, "Preface", at(Some(&id(1)), None), "").await;
    new_document(&*store, 5, "Notes", at(None, None), "Notes.\n").await;

    store.delete(id(5), ItemKind::Document).await.unwrap();
    assert_err!(
        store.item(id(5), ItemKind::Document).await,
        StoreError::NotFound
    );
    assert_err!(store.content(id(5)).await, StoreError::NotFound);
    assert_err!(
        store.delete(id(5), ItemKind::Document).await,
        StoreError::NotFound
    );

    store.delete(id(1), ItemKind::Folder).await.unwrap();
    assert!(store.workspace().await.unwrap().is_empty());
    for n in [2, 3, 4] {
        assert_err!(store.content(id(n)).await, StoreError::NotFound);
    }
    assert_err!(
        store.item(id(2), ItemKind::Folder).await,
        StoreError::NotFound
    );
    assert_err!(
        store.delete(id(1), ItemKind::Folder).await,
        StoreError::NotFound
    );
}

pub async fn reopening_finds_the_same_workspace<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "The lighthouse", at(None, None)).await;
    new_document(
        &*store,
        2,
        "Chapter one",
        at(Some(&id(1)), None),
        "The keeper climbed.\n",
    )
    .await;
    new_folder(&*store, 3, "Drafts", at(Some(&id(1)), None)).await;
    new_document(
        &*store,
        4,
        "Notes",
        at(None, Some(&id(1))),
        "Tide tables.\n",
    )
    .await;
    new_document(
        &*store,
        5,
        "Chapter two",
        at(Some(&id(1)), Some(&id(3))),
        "",
    )
    .await;
    store
        .rename(id(3), ItemKind::Folder, title("Earlier drafts"))
        .await
        .unwrap();
    store
        .place(id(2), ItemKind::Document, at(Some(&id(3)), None))
        .await
        .unwrap();

    let before = store.workspace().await.unwrap();
    let mut contents = BTreeMap::new();
    for n in [2, 4, 5] {
        contents.insert(n, store.content(id(n)).await.unwrap());
    }
    drop(store);

    let harness = harness.reopen().await;
    let store = harness.store();
    assert_eq!(store.workspace().await.unwrap(), before);
    for (n, content) in contents {
        assert_eq!(store.content(id(n)).await.unwrap(), content);
    }
}

pub async fn document_language_defaults_updates_and_survives_changes<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();
    new_folder(&*store, 1, "Relatos", at(None, None)).await;

    let prose = "¿Quién dejó la lámpara encendida? ¡Qué silencio sobre la bahía!\n";
    let english = new_document(
        &*store,
        2,
        "Harbor",
        at(None, None),
        "Dawn over the quay.\n",
    )
    .await;
    assert_eq!(english.language(), Some(Language::En));

    let spanish = store
        .create(NewItem::document(
            id(3),
            title("Capítulo uno"),
            at(None, None),
            markdown(prose),
            Language::Es,
        ))
        .await
        .unwrap()
        .into_item();
    assert_eq!(spanish.language(), Some(Language::Es));

    let before_rev = revision(&*store, 2).await;
    let switched = store.replace_language(id(2), Language::Es).await.unwrap();
    assert_eq!(switched.id, id(2));
    assert_eq!(switched.language, Language::Es);
    assert_eq!(switched.revision, before_rev);
    assert_eq!(text(&*store, 2).await, "Dawn over the quay.\n");

    // Switching back and forth and repeating the same language is idempotent.
    let same = store.replace_language(id(2), Language::Es).await.unwrap();
    assert_eq!(same.language, Language::Es);
    assert_eq!(same.revision, before_rev);

    // Language survives rename, move, content save, and reopening the store.
    store
        .rename(id(2), ItemKind::Document, title("¿Dónde está el faro?"))
        .await
        .unwrap();
    store
        .place(id(2), ItemKind::Document, at(Some(&id(1)), None))
        .await
        .unwrap();
    let saved = store
        .replace_content(id(2), markdown(prose), before_rev)
        .await
        .unwrap();
    assert_eq!(saved.language, Language::Es);

    let items = store.workspace().await.unwrap();
    let languages: Vec<_> = items
        .iter()
        .map(|item| (item.id.clone(), item.language))
        .collect();
    assert_eq!(
        languages,
        vec![
            (id(1), None),
            (id(2), Some(Language::Es)),
            (id(3), Some(Language::Es)),
        ]
    );

    drop(store);
    let harness = harness.reopen().await;
    let store = harness.store();
    assert_eq!(
        store
            .item(id(2), ItemKind::Document)
            .await
            .unwrap()
            .language(),
        Some(Language::Es)
    );
    assert_eq!(text(&*store, 2).await, prose);
    assert_eq!(
        store
            .item(id(3), ItemKind::Document)
            .await
            .unwrap()
            .language(),
        Some(Language::Es)
    );
}

pub async fn imports_a_workspace_preserving_ids_titles_order_languages_and_revisions<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();

    let chapter_text = "The keeper climbed the stairs twice before lighting the lamp.\n";
    let spanish_text = "¿Quién dejó la lámpara encendida?\r\n";
    let items = vec![
        WorkspaceImportItem::Folder {
            id: id(1),
            parent_id: None,
            title: title("Act 1: The Lighthouse?"),
        },
        WorkspaceImportItem::Document {
            id: id(2),
            parent_id: Some(id(1)),
            title: title("Notes"),
            language: Language::En,
            markdown: markdown(chapter_text),
        },
        WorkspaceImportItem::Folder {
            id: id(3),
            parent_id: Some(id(1)),
            title: title("Drafts"),
        },
        WorkspaceImportItem::Document {
            id: id(4),
            parent_id: Some(id(3)),
            title: title("notes"),
            language: Language::Es,
            markdown: markdown(spanish_text),
        },
        WorkspaceImportItem::Document {
            id: id(5),
            parent_id: None,
            title: title("Empty"),
            language: Language::En,
            markdown: markdown(""),
        },
    ];

    store.import_workspace(items).await.unwrap();

    let tree = store.workspace().await.unwrap();
    assert_eq!(
        shape(&tree),
        vec![
            (None, id(1), "Act 1: The Lighthouse?".into()),
            (Some(id(1)), id(2), "Notes".into()),
            (Some(id(1)), id(3), "Drafts".into()),
            (Some(id(3)), id(4), "notes".into()),
            (None, id(5), "Empty".into()),
        ]
    );
    assert_eq!(tree[1].language, Some(Language::En));
    assert_eq!(tree[3].language, Some(Language::Es));
    assert_eq!(
        revision(&*store, 2).await,
        revision_of(chapter_text.as_bytes())
    );
    assert_eq!(text(&*store, 2).await, chapter_text);
    assert_eq!(
        revision(&*store, 4).await,
        revision_of(spanish_text.as_bytes())
    );
    assert_eq!(text(&*store, 4).await, spanish_text);
    assert_eq!(revision(&*store, 5).await, revision_of(b""));

    // Subsequent mutations work normally on imported items, and reopening keeps everything.
    store
        .rename(id(5), ItemKind::Document, title("Still empty"))
        .await
        .unwrap();
    let expected = store.workspace().await.unwrap();

    drop(store);
    let harness = harness.reopen().await;
    let store = harness.store();
    assert_eq!(store.workspace().await.unwrap(), expected);
    assert_eq!(text(&*store, 2).await, chapter_text);
    assert_eq!(text(&*store, 4).await, spanish_text);
}

pub async fn import_rejects_non_empty_destination_and_invalid_trees<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();

    // Missing parent fails without populating the store.
    assert_err!(
        store
            .import_workspace(vec![WorkspaceImportItem::Document {
                id: id(2),
                parent_id: Some(id(99)),
                title: title("Orphan"),
                language: Language::En,
                markdown: markdown(""),
            }])
            .await,
        StoreError::Conflict(Conflict::MissingParent)
    );
    assert!(store.workspace().await.unwrap().is_empty());

    // Duplicate identifier fails without populating the store.
    assert_err!(
        store
            .import_workspace(vec![
                WorkspaceImportItem::Folder {
                    id: id(1),
                    parent_id: None,
                    title: title("First"),
                },
                WorkspaceImportItem::Document {
                    id: id(1),
                    parent_id: None,
                    title: title("Duplicate"),
                    language: Language::En,
                    markdown: markdown(""),
                },
            ])
            .await,
        StoreError::Conflict(Conflict::DuplicateItem)
    );
    assert!(store.workspace().await.unwrap().is_empty());

    // Depth limit fails without populating the store.
    let mut deep = Vec::new();
    let mut parent = None;
    for n in 1..=(MAX_DEPTH as u32 + 1) {
        deep.push(WorkspaceImportItem::Folder {
            id: id(n),
            parent_id: parent.clone(),
            title: title(&format!("Level {n}")),
        });
        parent = Some(id(n));
    }
    assert_err!(
        store.import_workspace(deep).await,
        StoreError::Invalid(Violation::DepthLimit)
    );
    assert!(store.workspace().await.unwrap().is_empty());

    // Once populated, a second import fails with NonEmptyDestination and changes nothing.
    new_document(&*store, 1, "Existing", at(None, None), "Keep me.\n").await;
    assert_err!(
        store
            .import_workspace(vec![WorkspaceImportItem::Document {
                id: id(2),
                parent_id: None,
                title: title("Incoming"),
                language: Language::En,
                markdown: markdown("Overwrite?\n"),
            }])
            .await,
        StoreError::Conflict(Conflict::NonEmptyDestination)
    );
    assert_eq!(ids(&*store).await, vec![top(1)]);
    assert_eq!(text(&*store, 1).await, "Keep me.\n");
}

// --- ADR 0015 history conformance cases ---

fn commit_msg(text: &str) -> CommitMessage {
    CommitMessage::parse(text).expect("valid commit message")
}

pub async fn history_golden_test_vectors_match_rfc8785_and_sha256<H: Harness>() {
    // 1. Golden blob hashes (and ADR 0006 128-bit revision prefix invariant).
    let empty_blob = blob_hash_of(b"");
    assert_eq!(
        empty_blob.as_str(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(empty_blob.revision(), revision_of(b""));

    let prose = "The keeper climbed the stairs twice before lighting the lamp.\n";
    let prose_blob = blob_hash_of(prose.as_bytes());
    assert_eq!(
        prose_blob.as_str(),
        "50a52a64cb33d03e10dc09540168aec73a593f86b8d7d0f17f69380b43364885"
    );
    assert_eq!(prose_blob.revision(), revision_of(prose.as_bytes()));

    // 2. Golden empty tree hash.
    let empty_tree_json = canonical_tree_json(&HistoryTree::default());
    assert_eq!(empty_tree_json, br#"{"entries":[]}"#);
    assert_eq!(
        tree_hash_of(&empty_tree_json).as_str(),
        "eb6327fab14e858a477259b984c578f1269b0eeabd204455986e20fa822710ea"
    );

    // 3. Golden nested tree hash with quotes, backslashes, and non-ASCII Unicode.
    let folder_id = ItemId::parse("3f2c8a10-6b1e-4d4a-9c55-0e7b2d9a41f3").unwrap();
    let doc_id = ItemId::parse("5b9d1f3e-7a2c-4c6e-8b0a-2d4f6e8a0c1b").unwrap();
    let special_title = "El corazón \"A\\B\"";

    let child_tree = HistoryTree {
        entries: vec![HistoryTreeEntry::Document {
            id: doc_id.clone(),
            title: title(special_title),
            language: Language::Es,
            blob: prose_blob.clone(),
        }],
    };
    let child_json = canonical_tree_json(&child_tree);
    assert_eq!(
        std::str::from_utf8(&child_json).unwrap(),
        r#"{"entries":[{"blob":"50a52a64cb33d03e10dc09540168aec73a593f86b8d7d0f17f69380b43364885","id":"5b9d1f3e-7a2c-4c6e-8b0a-2d4f6e8a0c1b","kind":"document","language":"es","title":"El corazón \"A\\B\""}]}"#
    );
    let child_hash = tree_hash_of(&child_json);
    assert_eq!(
        child_hash.as_str(),
        "424bfe3d45a5a7fc3753bccce8e5fe1d703be1d41d39ba9f22baa6347bee6bf0"
    );

    let root_tree = HistoryTree {
        entries: vec![HistoryTreeEntry::Folder {
            id: folder_id.clone(),
            title: title("The lighthouse"),
            tree: child_hash.clone(),
        }],
    };
    let root_json = canonical_tree_json(&root_tree);
    assert_eq!(
        std::str::from_utf8(&root_json).unwrap(),
        r#"{"entries":[{"id":"3f2c8a10-6b1e-4d4a-9c55-0e7b2d9a41f3","kind":"folder","title":"The lighthouse","tree":"424bfe3d45a5a7fc3753bccce8e5fe1d703be1d41d39ba9f22baa6347bee6bf0"}]}"#
    );
    let root_hash = tree_hash_of(&root_json);
    assert_eq!(
        root_hash.as_str(),
        "0dd574d9b5473b6544a910c1b9f9e42b885a6df78f41729da6ea42b4c4067ef3"
    );

    // 4. Golden commit hashes (snapshot + explicit commit with escaped message).
    let snap_json = canonical_commit_json(
        "2026-11-29T14:30:00.123Z",
        CommitKind::Snapshot,
        None,
        None,
        &root_hash,
    );
    assert_eq!(
        std::str::from_utf8(&snap_json).unwrap(),
        r#"{"createdAt":"2026-11-29T14:30:00.123Z","kind":"snapshot","message":null,"parent":null,"tree":"0dd574d9b5473b6544a910c1b9f9e42b885a6df78f41729da6ea42b4c4067ef3"}"#
    );
    let snap_id = commit_id_of(&snap_json);
    assert_eq!(
        snap_id.as_str(),
        "3f5aae085d0fc0934f164c3ea9d78996d8643647cfe0eba3f8a4ae910ffcb2ed"
    );

    let msg = commit_msg("Draft \"chapter\" one\nLine 2");
    let commit_json = canonical_commit_json(
        "2026-11-29T14:35:00.456Z",
        CommitKind::Commit,
        Some(&msg),
        Some(&snap_id),
        &root_hash,
    );
    assert_eq!(
        std::str::from_utf8(&commit_json).unwrap(),
        r#"{"createdAt":"2026-11-29T14:35:00.456Z","kind":"commit","message":"Draft \"chapter\" one\nLine 2","parent":"3f5aae085d0fc0934f164c3ea9d78996d8643647cfe0eba3f8a4ae910ffcb2ed","tree":"0dd574d9b5473b6544a910c1b9f9e42b885a6df78f41729da6ea42b4c4067ef3"}"#
    );
    assert_eq!(
        commit_id_of(&commit_json).as_str(),
        "806d01d60bf3f488f64e463286914c41212291a69841d9e579d5c84617d3361c"
    );

    // 5. Verify the backend computes the exact same golden root treeHash and commitId derivation.
    let harness = H::open().await;
    let store = harness.store();
    store
        .create(NewItem::folder(
            folder_id.clone(),
            title("The lighthouse"),
            at(None, None),
        ))
        .await
        .unwrap();
    store
        .create(NewItem::document(
            doc_id.clone(),
            title(special_title),
            at(Some(&folder_id), None),
            markdown(prose),
            Language::Es,
        ))
        .await
        .unwrap();
    let rec = store
        .create_commit(Some(msg.clone()))
        .await
        .expect("creates commit");
    assert_eq!(rec.tree_hash, root_hash);
    let expected_id = commit_id_of(&canonical_commit_json(
        &rec.created_at,
        CommitKind::Commit,
        Some(&msg),
        None,
        &root_hash,
    ));
    assert_eq!(rec.id, expected_id);
}

pub async fn commits_snapshots_no_op_rules_and_workspace_history_status<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();

    // Fresh empty workspace has no history and is clean.
    let (items, status) = store.workspace_with_history().await.unwrap();
    assert!(items.is_empty());
    assert_eq!(status.head_commit_id, None);
    assert_eq!(status.latest_manual_commit_id, None);
    assert!(!status.has_uncommitted_changes);

    // Empty initial workspace: explicit commit conflicts, snapshot is a no-op.
    assert_err!(
        store.create_commit(Some(commit_msg("Empty"))).await,
        StoreError::Conflict(Conflict::NothingToCommit)
    );
    assert_eq!(store.create_snapshot().await.unwrap(), None);

    // Add a document: now dirty.
    new_document(&*store, 1, "Chapter One", at(None, None), "First draft.\n").await;
    let (_, status) = store.workspace_with_history().await.unwrap();
    assert!(status.has_uncommitted_changes);

    // Automatic snapshot captures the state; still uncommitted relative to manual commit.
    let snap1 = store
        .create_snapshot()
        .await
        .unwrap()
        .expect("snapshot created");
    assert_eq!(snap1.kind, CommitKind::Snapshot);
    assert_eq!(snap1.message, None);
    assert_eq!(snap1.parent_id, None);

    let (_, status) = store.workspace_with_history().await.unwrap();
    assert_eq!(status.head_commit_id, Some(snap1.id.clone()));
    assert_eq!(status.latest_manual_commit_id, None);
    assert!(status.has_uncommitted_changes);

    // Second snapshot with no changes is a no-op.
    assert_eq!(store.create_snapshot().await.unwrap(), None);

    // Explicit commit on top of identical snapshot succeeds so writer can name/checkpoint it.
    let c1 = store
        .create_commit(Some(commit_msg("First checkpoint")))
        .await
        .unwrap();
    assert_eq!(c1.kind, CommitKind::Commit);
    assert_eq!(c1.parent_id, Some(snap1.id.clone()));
    assert_eq!(c1.tree_hash, snap1.tree_hash);
    assert!(c1.created_at > snap1.created_at);

    let (_, status) = store.workspace_with_history().await.unwrap();
    assert_eq!(status.head_commit_id, Some(c1.id.clone()));
    assert_eq!(status.latest_manual_commit_id, Some(c1.id.clone()));
    assert!(!status.has_uncommitted_changes);

    // Explicit commit immediately after identical explicit commit conflicts.
    assert_err!(
        store.create_commit(Some(commit_msg("Duplicate"))).await,
        StoreError::Conflict(Conflict::NothingToCommit)
    );

    // Reopen preserves history status and commits.
    drop(store);
    let harness = harness.reopen().await;
    let store = harness.store();
    let (_, status) = store.workspace_with_history().await.unwrap();
    assert_eq!(status.head_commit_id, Some(c1.id.clone()));
    assert_eq!(status.latest_manual_commit_id, Some(c1.id.clone()));
    assert!(!status.has_uncommitted_changes);
    assert_eq!(store.commit(c1.id.clone()).await.unwrap(), c1);
}

pub async fn commit_list_paginates_with_filter_bound_cursors_and_tracks_items_across_rename_and_move<
    H: Harness,
>() {
    let harness = H::open().await;
    let store = harness.store();

    // Commit 1: Create Folder A, Folder B, Doc 1 (in A), Doc 2 (in B).
    new_folder(&*store, 1, "Folder A", at(None, None)).await;
    new_folder(&*store, 2, "Folder B", at(None, None)).await;
    new_document(&*store, 3, "Scene 1", at(Some(&id(1)), None), "One two.\n").await;
    new_document(
        &*store,
        4,
        "Scene 2",
        at(Some(&id(2)), None),
        "Three four.\n",
    )
    .await;
    let c1 = store
        .create_commit(Some(commit_msg("Initial")))
        .await
        .unwrap();

    // Snapshot 2: Edit Doc 1.
    let r1 = revision(&*store, 3).await;
    store
        .replace_content(id(3), markdown("One two five.\n"), r1)
        .await
        .unwrap();
    let s2 = store.create_snapshot().await.unwrap().unwrap();

    // Commit 3: Rename Doc 1 (still in Folder A).
    store
        .rename(id(3), ItemKind::Document, title("Scene 1 Revised"))
        .await
        .unwrap();
    let c3 = store
        .create_commit(Some(commit_msg("Rename scene")))
        .await
        .unwrap();

    // Commit 4: Edit Doc 2 only (Doc 1 and Folder A untouched).
    let r2 = revision(&*store, 4).await;
    store
        .replace_content(id(4), markdown("Three four six.\n"), r2)
        .await
        .unwrap();
    let c4 = store
        .create_commit(Some(commit_msg("Edit scene 2")))
        .await
        .unwrap();

    // Commit 5: Move Doc 1 from Folder A to Folder B.
    store
        .place(id(3), ItemKind::Document, at(Some(&id(2)), None))
        .await
        .unwrap();
    let c5 = store
        .create_commit(Some(commit_msg("Move scene 1")))
        .await
        .unwrap();

    // Paginate all commits with limit = 2; verify cursor stability when a new commit arrives mid-walk.
    let page1 = store
        .list_commits(CommitListQuery {
            limit: Some(2),
            ..CommitListQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        page1.items.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        vec![c5.id.clone(), c4.id.clone()]
    );
    let cursor1 = page1.next_cursor.clone().expect("has next page");

    // Append Commit 6 (delete Doc 1) while paginating.
    store.delete(id(3), ItemKind::Document).await.unwrap();
    let c6 = store
        .create_commit(Some(commit_msg("Delete scene 1")))
        .await
        .unwrap();

    // Reusing cursor1 with a different filter must fail with InvalidCursor.
    assert_err!(
        store
            .list_commits(CommitListQuery {
                cursor: Some(cursor1.clone()),
                kind: Some(CommitKind::Commit),
                ..CommitListQuery::default()
            })
            .await,
        StoreError::InvalidCursor(_)
    );
    assert_err!(
        store
            .list_commits(CommitListQuery {
                cursor: Some(cursor1.clone()),
                item_id: Some(id(3)),
                ..CommitListQuery::default()
            })
            .await,
        StoreError::InvalidCursor(_)
    );

    // Continuing with cursor1 returns [c3, s2] with no duplicates or drift from c6.
    let page2 = store
        .list_commits(CommitListQuery {
            cursor: Some(cursor1),
            limit: Some(2),
            ..CommitListQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        page2.items.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        vec![c3.id.clone(), s2.id.clone()]
    );
    let page3 = store
        .list_commits(CommitListQuery {
            cursor: page2.next_cursor,
            limit: Some(2),
            ..CommitListQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        page3.items.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        vec![c1.id.clone()]
    );
    assert_eq!(page3.next_cursor, None);

    // Filter by kind = Snapshot.
    let snaps = store
        .list_commits(CommitListQuery {
            kind: Some(CommitKind::Snapshot),
            ..CommitListQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        snaps.items.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        vec![s2.id.clone()]
    );

    // Filter by itemId = Doc 1 follows it across create, edit, rename, move, and delete (omits c4!).
    let doc1_history = store
        .list_commits(CommitListQuery {
            item_id: Some(id(3)),
            ..CommitListQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        doc1_history
            .items
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>(),
        vec![
            c6.id.clone(),
            c5.id.clone(),
            c3.id.clone(),
            s2.id.clone(),
            c1.id.clone()
        ]
    );

    // Filter by itemId = Folder A includes c5 (moved out), c3 (renamed inside), s2 (edited inside), c1 (created), omits c4 and c6.
    let folder_a_history = store
        .list_commits(CommitListQuery {
            item_id: Some(id(1)),
            ..CommitListQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        folder_a_history
            .items
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>(),
        vec![c5.id.clone(), c3.id.clone(), s2.id.clone(), c1.id.clone()]
    );
}

pub async fn commit_reads_and_structural_sharing_store_unchanged_objects_once<H: Harness>() {
    let harness = H::open().await;
    let store = harness.store();

    new_folder(&*store, 1, "Static Folder", at(None, None)).await;
    new_document(
        &*store,
        2,
        "Static Doc",
        at(Some(&id(1)), None),
        "Unchanged prose.\n",
    )
    .await;
    new_folder(&*store, 3, "Active Folder", at(None, None)).await;
    new_document(
        &*store,
        4,
        "Active Doc",
        at(Some(&id(3)), None),
        "Draft v1.\n",
    )
    .await;
    let c1 = store.create_commit(Some(commit_msg("v1"))).await.unwrap();

    let r4 = revision(&*store, 4).await;
    store
        .replace_content(id(4), markdown("Draft v2.\n"), r4)
        .await
        .unwrap();
    store.replace_language(id(4), Language::Es).await.unwrap();
    let c2 = store.create_commit(Some(commit_msg("v2"))).await.unwrap();

    // Historical reads return exact earlier tree, title, language, and Markdown.
    let doc_at_c1 = store.commit_document(c1.id.clone(), id(4)).await.unwrap();
    assert_eq!(doc_at_c1.title.as_str(), "Active Doc");
    assert_eq!(doc_at_c1.language, Language::En);
    assert_eq!(doc_at_c1.markdown.as_str(), "Draft v1.\n");

    let doc_at_c2 = store.commit_document(c2.id.clone(), id(4)).await.unwrap();
    assert_eq!(doc_at_c2.language, Language::Es);
    assert_eq!(doc_at_c2.markdown.as_str(), "Draft v2.\n");

    // Folder or missing ID returns NotFound for commit_document.
    assert_err!(
        store.commit_document(c1.id.clone(), id(1)).await,
        StoreError::NotFound
    );
    let missing_commit = CommitId::parse(&"0".repeat(64)).unwrap();
    assert_err!(
        store.commit_tree(missing_commit.clone()).await,
        StoreError::NotFound
    );
    assert_err!(store.commit(missing_commit).await, StoreError::NotFound);

    // Structural sharing: 2 commits with 1 unchanged folder + 1 unchanged doc store:
    // - 3 blobs total (Static Doc once, Draft v1, Draft v2)
    // - 5 trees total (Static Folder once, Active Folder v1/v2, Root v1/v2)
    let dump = store.export_history().await.unwrap();
    assert_eq!(dump.commits.len(), 2);
    assert_eq!(dump.blobs.len(), 3);
    assert_eq!(dump.trees.len(), 5);
}

pub async fn restore_whole_workspace_single_document_and_deleted_items_with_safety_snapshots<
    H: Harness,
>() {
    let harness = H::open().await;
    let store = harness.store();

    // Commit 1: Book { Chapter 1 (En), Chapter 2 (Es) }, Notes.
    new_folder(&*store, 1, "Book", at(None, None)).await;
    new_document(
        &*store,
        2,
        "Chapter 1",
        at(Some(&id(1)), None),
        "Chapter one original.\n",
    )
    .await;
    store
        .create(NewItem::document(
            id(3),
            title("Chapter 2"),
            at(Some(&id(1)), None),
            markdown("Capítulo dos original.\n"),
            Language::Es,
        ))
        .await
        .unwrap();
    new_document(&*store, 4, "Notes", at(None, None), "Original notes.\n").await;
    let c1 = store
        .create_commit(Some(commit_msg("Baseline")))
        .await
        .unwrap();

    // Mutate Chapter 1's prose, language, title, and placement.
    let r2 = revision(&*store, 2).await;
    store
        .replace_content(id(2), markdown("Chapter one rewritten.\n"), r2)
        .await
        .unwrap();
    store.replace_language(id(2), Language::Es).await.unwrap();
    store
        .rename(id(2), ItemKind::Document, title("Chapter 1 Renamed"))
        .await
        .unwrap();
    store
        .place(id(2), ItemKind::Document, at(None, Some(&id(4))))
        .await
        .unwrap();

    // 1. Existing single-document restore updates content & language, keeping current title & placement,
    //    and takes a pre-restore safety snapshot of the dirty working state.
    let outcome = store
        .restore_commit(c1.id.clone(), Some(id(2)))
        .await
        .unwrap();
    assert_eq!(outcome.restored_commit_id, c1.id);
    assert_eq!(outcome.restored_item_id, Some(id(2)));
    let safety1 = outcome
        .safety_snapshot_id
        .expect("dirty working tree gets safety snapshot");
    assert_eq!(
        store
            .commit_document(safety1.clone(), id(2))
            .await
            .unwrap()
            .markdown
            .as_str(),
        "Chapter one rewritten.\n"
    );

    let doc2 = store.item(id(2), ItemKind::Document).await.unwrap();
    assert_eq!(doc2.title().as_str(), "Chapter 1 Renamed");
    assert_eq!(doc2.parent_id(), None);
    assert_eq!(doc2.language(), Some(Language::En));
    assert_eq!(text(&*store, 2).await, "Chapter one original.\n");

    // 2. Restoring an existing folder fails with RestoreTargetConflict without creating a snapshot.
    let head_before = store
        .workspace_with_history()
        .await
        .unwrap()
        .1
        .head_commit_id;
    assert_err!(
        store.restore_commit(c1.id.clone(), Some(id(1))).await,
        StoreError::Conflict(Conflict::RestoreTargetConflict)
    );
    assert_eq!(
        store
            .workspace_with_history()
            .await
            .unwrap()
            .1
            .head_commit_id,
        head_before
    );

    // 3. Delete Notes and Book (note: Chapter 1 was moved out of Book earlier!).
    store.delete(id(4), ItemKind::Document).await.unwrap();
    store.delete(id(1), ItemKind::Folder).await.unwrap();
    assert_eq!(ids(&*store).await, vec![top(2)]);

    // Recover deleted document Notes -> reappears with original ID, title, content.
    let rec_doc = store
        .restore_commit(c1.id.clone(), Some(id(4)))
        .await
        .unwrap();
    assert_eq!(rec_doc.restored_item_id, Some(id(4)));
    assert_eq!(text(&*store, 4).await, "Original notes.\n");

    // Recover deleted folder Book -> restores Book + deleted Chapter 2,
    // while leaving Chapter 1 (which still exists at top level!) where it is without duplicating it.
    let rec_folder = store
        .restore_commit(c1.id.clone(), Some(id(1)))
        .await
        .unwrap();
    assert_eq!(rec_folder.restored_item_id, Some(id(1)));
    let tree_after_folder_rec = store.workspace().await.unwrap();
    let doc2_occurrences = tree_after_folder_rec
        .iter()
        .filter(|i| i.id == id(2))
        .count();
    assert_eq!(
        doc2_occurrences, 1,
        "existing descendant must not be duplicated"
    );
    assert_eq!(
        store
            .item(id(3), ItemKind::Document)
            .await
            .unwrap()
            .parent_id(),
        Some(&id(1))
    );
    assert_eq!(text(&*store, 3).await, "Capítulo dos original.\n");

    // 4. Whole-workspace restore returns exact baseline tree and content,
    //    and restoring straight back to the safety snapshot recovers the pre-restore state.
    let extra = new_document(&*store, 9, "Extra", at(None, None), "Temporary.\n").await;
    assert_eq!(extra.id(), &id(9));
    let whole = store.restore_commit(c1.id.clone(), None).await.unwrap();
    assert_eq!(whole.restored_item_id, None);
    let safety_whole = whole.safety_snapshot_id.expect("takes safety snapshot");

    assert_eq!(
        store.workspace().await.unwrap(),
        store.commit_tree(c1.id.clone()).await.unwrap()
    );
    assert_eq!(text(&*store, 2).await, "Chapter one original.\n");
    assert_eq!(text(&*store, 3).await, "Capítulo dos original.\n");
    assert_eq!(text(&*store, 4).await, "Original notes.\n");
    assert_err!(
        store.item(id(9), ItemKind::Document).await,
        StoreError::NotFound
    );

    // Restore back to the safety snapshot -> Extra reappears.
    let rollback = store.restore_commit(safety_whole, None).await.unwrap();
    assert_eq!(rollback.restored_item_id, None);
    assert_eq!(text(&*store, 9).await, "Temporary.\n");

    // Clean restore (working tree already equals HEAD) creates no redundant safety snapshot.
    let head_now = store
        .workspace_with_history()
        .await
        .unwrap()
        .1
        .head_commit_id
        .unwrap();
    let snap = store.create_snapshot().await.unwrap();
    let clean_target = snap.map_or(head_now, |s| s.id);
    let clean_restore = store.restore_commit(clean_target, None).await.unwrap();
    assert_eq!(clean_restore.safety_snapshot_id, None);
}

pub async fn sparse_commit_stats_record_exact_deltas_for_affected_items_and_ancestors<
    H: Harness,
>() {
    let harness = H::open().await;
    let store = harness.store();

    new_folder(&*store, 1, "Part One", at(None, None)).await;
    new_folder(&*store, 2, "Part Two", at(None, None)).await;
    new_document(
        &*store,
        3,
        "Chapter 1",
        at(Some(&id(1)), None),
        "One two three.\n",
    )
    .await; // 3 words, 11 chars
    new_document(
        &*store,
        4,
        "Chapter 2",
        at(Some(&id(2)), None),
        "Four five.\n",
    )
    .await; // 2 words, 8 chars

    let c1 = store
        .create_commit(Some(commit_msg("Start")))
        .await
        .unwrap();
    assert_eq!(c1.stats.words_added, 5);
    assert_eq!(c1.stats.words_removed, 0);
    assert_eq!(c1.stats.total_words, 5);
    assert_eq!(c1.stats.total_chars, 19);

    // Edit Chapter 1 only -> Part Two and Chapter 2 must NOT appear in sparse stats.
    let r3 = revision(&*store, 3).await;
    store
        .replace_content(id(3), markdown("One two four six.\n"), r3)
        .await
        .unwrap();
    let c2 = store
        .create_commit(Some(commit_msg("Revise")))
        .await
        .unwrap();
    assert_eq!(c2.stats.words_added, 2);
    assert_eq!(c2.stats.words_removed, 1);
    assert_eq!(c2.stats.total_words, 6);

    let s2 = store.commit_stats(c2.id.clone()).await.unwrap();
    let s2_ids: BTreeSet<_> = s2.items.iter().map(|i| i.item_id.clone()).collect();
    assert_eq!(s2_ids, BTreeSet::from([id(1), id(3)]));

    // Move Chapter 1 from Part One to Part Two without editing -> zero words added/removed,
    // Part One drops to 0 words and Part Two rises to 6 words.
    store
        .place(id(3), ItemKind::Document, at(Some(&id(2)), None))
        .await
        .unwrap();
    let c3 = store.create_commit(Some(commit_msg("Move"))).await.unwrap();
    assert_eq!(c3.stats.words_added, 0);
    assert_eq!(c3.stats.words_removed, 0);
    assert_eq!(c3.stats.total_words, 6);

    let s3 = store.commit_stats(c3.id.clone()).await.unwrap();
    let by_id: BTreeMap<_, _> = s3.items.iter().map(|i| (i.item_id.clone(), i)).collect();
    assert_eq!(by_id[&id(1)].word_count, 0);
    assert_eq!(by_id[&id(2)].word_count, 6);
    assert_eq!(by_id[&id(3)].word_count, 4);
    assert!(!by_id.contains_key(&id(4)));
}

pub async fn history_export_and_import_round_trip<H: Harness>() {
    let source = H::open().await;
    let src = source.store();

    new_folder(&*src, 1, "Book", at(None, None)).await;
    new_document(
        &*src,
        2,
        "Prologue",
        at(Some(&id(1)), None),
        "Mist lay across the harbor.\n",
    )
    .await;
    let c1 = src.create_commit(Some(commit_msg("First"))).await.unwrap();
    let r2 = revision(&*src, 2).await;
    src.replace_content(id(2), markdown("Mist lifted from the harbor.\n"), r2)
        .await
        .unwrap();
    let s2 = src.create_snapshot().await.unwrap().unwrap();

    let dump = src.export_history().await.unwrap();
    assert_eq!(dump.head, Some(s2.id.clone()));
    assert_eq!(dump.commits.len(), 2);

    let dest = H::open().await;
    let dst = dest.store();
    dst.import_history(dump.clone()).await.unwrap();

    // Importing again into non-empty history fails with NonEmptyDestination.
    assert_err!(
        dst.import_history(dump.clone()).await,
        StoreError::Conflict(Conflict::NonEmptyDestination)
    );

    assert_eq!(dst.commit(c1.id.clone()).await.unwrap(), c1);
    assert_eq!(dst.commit(s2.id.clone()).await.unwrap(), s2);
    assert_eq!(
        dst.commit_document(c1.id.clone(), id(2))
            .await
            .unwrap()
            .markdown
            .as_str(),
        "Mist lay across the harbor.\n"
    );
    assert_eq!(
        dst.commit_stats(s2.id.clone()).await.unwrap(),
        src.commit_stats(s2.id.clone()).await.unwrap()
    );
}

pub async fn progress_aggregates_ranges_timezones_folder_rollups_renames_moves_and_deletions<
    H: Harness,
>() {
    let harness = H::open().await;
    let store = harness.store();

    // Synthetic multi-day history with known word/char counts:
    //   Folder A (id 1), Folder B (id 2)
    //   Doc 1 (id 3): created in Folder A on Nov 1, edited on Nov 1 late UTC (crosses midnight at +120),
    //                 renamed + moved to Folder B on Nov 2 (zero diff!), edited inside Folder B on Nov 4.
    //   Doc 2 (id 4): created in Folder A on Nov 1, deleted on Nov 4 (removes words from Doc 2 & Folder A).
    //   Doc 3 (id 5): created in working state only (never committed) -> 200 with zero totals.
    let folder_a = id(1);
    let folder_b = id(2);
    let doc_1 = id(3);
    let doc_2 = id(4);
    let doc_3_uncommitted = id(5);
    let unknown_id = id(999);

    let d1_v1 = "One two three.\n"; // 3 words, 11 chars
    let d1_v2 = "One two four five six.\n"; // +3 words (four,five,six=11 chars), -1 word (three=5 chars) => 5 words, 17 chars
    let d1_v3 = "One two four five six seven eight.\n"; // +2 words (seven,eight=10 chars), -0 => 7 words, 27 chars
    let d2_v1 = "Alpha beta.\n"; // 2 words, 9 chars

    let b1_v1 = blob_hash_of(d1_v1.as_bytes());
    let b1_v2 = blob_hash_of(d1_v2.as_bytes());
    let b1_v3 = blob_hash_of(d1_v3.as_bytes());
    let b2_v1 = blob_hash_of(d2_v1.as_bytes());

    let mut blobs_map = BTreeMap::new();
    blobs_map.insert(b1_v1.clone(), d1_v1.to_owned());
    blobs_map.insert(b1_v2.clone(), d1_v2.to_owned());
    blobs_map.insert(b1_v3.clone(), d1_v3.to_owned());
    blobs_map.insert(b2_v1.clone(), d2_v1.to_owned());

    let mut trees_map: BTreeMap<TreeHash, (HistoryTree, String)> = BTreeMap::new();
    let mut put_tree = |entries: Vec<HistoryTreeEntry>| -> TreeHash {
        let tree = HistoryTree { entries };
        let bytes = canonical_tree_json(&tree);
        let hash = tree_hash_of(&bytes);
        let json = String::from_utf8(bytes).unwrap();
        trees_map.insert(hash.clone(), (tree, json));
        hash
    };

    let empty_t = put_tree(vec![]);

    // C1 (2026-11-01T10:00:00.000Z): Folder A { Doc 1 (v1), Doc 2 (v1) }, Folder B {}
    let fa_1 = put_tree(vec![
        HistoryTreeEntry::Document {
            id: doc_1.clone(),
            title: title("Scene One"),
            language: Language::En,
            blob: b1_v1.clone(),
        },
        HistoryTreeEntry::Document {
            id: doc_2.clone(),
            title: title("Scratchpad"),
            language: Language::En,
            blob: b2_v1.clone(),
        },
    ]);
    let root_1 = put_tree(vec![
        HistoryTreeEntry::Folder {
            id: folder_a.clone(),
            title: title("Part One"),
            tree: fa_1,
        },
        HistoryTreeEntry::Folder {
            id: folder_b.clone(),
            title: title("Part Two"),
            tree: empty_t.clone(),
        },
    ]);

    // C2 (2026-11-01T23:30:00.000Z, snapshot): edit Doc 1 to v2 inside Folder A.
    let fa_2 = put_tree(vec![
        HistoryTreeEntry::Document {
            id: doc_1.clone(),
            title: title("Scene One"),
            language: Language::En,
            blob: b1_v2.clone(),
        },
        HistoryTreeEntry::Document {
            id: doc_2.clone(),
            title: title("Scratchpad"),
            language: Language::En,
            blob: b2_v1.clone(),
        },
    ]);
    let root_2 = put_tree(vec![
        HistoryTreeEntry::Folder {
            id: folder_a.clone(),
            title: title("Part One"),
            tree: fa_2,
        },
        HistoryTreeEntry::Folder {
            id: folder_b.clone(),
            title: title("Part Two"),
            tree: empty_t.clone(),
        },
    ]);

    // C3 (2026-11-02T12:00:00.000Z): rename Doc 1 -> "Opening Harbor" & move to Folder B (no text edit!).
    let fa_3 = put_tree(vec![HistoryTreeEntry::Document {
        id: doc_2.clone(),
        title: title("Scratchpad"),
        language: Language::En,
        blob: b2_v1.clone(),
    }]);
    let fb_3 = put_tree(vec![HistoryTreeEntry::Document {
        id: doc_1.clone(),
        title: title("Opening Harbor"),
        language: Language::En,
        blob: b1_v2.clone(),
    }]);
    let root_3 = put_tree(vec![
        HistoryTreeEntry::Folder {
            id: folder_a.clone(),
            title: title("Part One"),
            tree: fa_3,
        },
        HistoryTreeEntry::Folder {
            id: folder_b.clone(),
            title: title("Part Two"),
            tree: fb_3,
        },
    ]);

    // C4 (2026-11-04T15:00:00.000Z): edit Doc 1 -> v3 in Folder B, and delete Doc 2 from Folder A.
    let fb_4 = put_tree(vec![HistoryTreeEntry::Document {
        id: doc_1.clone(),
        title: title("Opening Harbor"),
        language: Language::En,
        blob: b1_v3.clone(),
    }]);
    let root_4 = put_tree(vec![
        HistoryTreeEntry::Folder {
            id: folder_a.clone(),
            title: title("Part One"),
            tree: empty_t.clone(),
        },
        HistoryTreeEntry::Folder {
            id: folder_b.clone(),
            title: title("Part Two"),
            tree: fb_4,
        },
    ]);

    let commit_specs = [
        (
            "2026-11-01T10:00:00.000Z",
            CommitKind::Commit,
            Some("Initial scenes"),
            root_1,
        ),
        (
            "2026-11-01T23:30:00.000Z",
            CommitKind::Snapshot,
            None,
            root_2,
        ),
        (
            "2026-11-02T12:00:00.000Z",
            CommitKind::Commit,
            Some("Move scene one"),
            root_3,
        ),
        (
            "2026-11-04T15:00:00.000Z",
            CommitKind::Commit,
            Some("Expand opening and cut scratchpad"),
            root_4,
        ),
    ];

    let mut commits = Vec::new();
    let mut prev_id: Option<CommitId> = None;
    let mut prev_tree: Option<TreeHash> = None;
    let mut prev_total = ProseCounts::default();
    let mut latest_counts: BTreeMap<ItemId, ProseCounts> = BTreeMap::new();

    for (idx, (created_at, kind, msg_opt, root_hash)) in commit_specs.into_iter().enumerate() {
        let message = msg_opt.map(commit_msg);
        let commit_bytes = canonical_commit_json(
            created_at,
            kind,
            message.as_ref(),
            prev_id.as_ref(),
            &root_hash,
        );
        let cid = commit_id_of(&commit_bytes);
        let stats = compute_commit_stats(
            prev_tree.as_ref(),
            &root_hash,
            prev_total,
            |h| Ok::<_, ()>(trees_map[h].0.clone()),
            |h| Ok(blobs_map[h].clone()),
            |item| Ok(latest_counts.get(item).copied()),
        )
        .unwrap();
        for item in &stats.items {
            latest_counts.insert(
                item.item_id.clone(),
                ProseCounts {
                    words: item.word_count,
                    chars: item.char_count,
                },
            );
        }
        prev_total = ProseCounts {
            words: stats.delta.total_words,
            chars: stats.delta.total_chars,
        };
        commits.push(HistoryCommitDump {
            id: cid.clone(),
            seq: (idx as u64) + 1,
            tree_hash: root_hash.clone(),
            parent_id: prev_id,
            kind,
            message,
            created_at: created_at.to_owned(),
            stats,
        });
        prev_id = Some(cid);
        prev_tree = Some(root_hash);
    }

    // Populate working tree matching C4 + one extra uncommitted document (Doc 3).
    new_folder(&*store, 1, "Part One", at(None, None)).await;
    new_folder(&*store, 2, "Part Two", at(None, None)).await;
    new_document(
        &*store,
        3,
        "Opening Harbor",
        at(Some(&folder_b), None),
        d1_v3,
    )
    .await;
    new_document(
        &*store,
        5,
        "Uncommitted Draft",
        at(None, None),
        "Drafting locally.\n",
    )
    .await;

    store
        .import_history(HistoryDump {
            head: prev_id,
            blobs: blobs_map
                .into_iter()
                .map(|(hash, text)| HistoryBlobDump {
                    hash,
                    markdown: markdown(&text),
                })
                .collect(),
            trees: trees_map
                .into_iter()
                .map(|(hash, (_, canonical_json))| HistoryTreeDump {
                    hash,
                    canonical_json,
                })
                .collect(),
            commits,
        })
        .await
        .unwrap();

    let now = parse_utc_rfc3339_millis("2026-11-10T12:00:00.000Z").unwrap();

    // 1. Workspace daily progress in UTC across 2026-11-01..=2026-11-04.
    let q_ws = resolve_progress_query(
        Some("2026-11-01"),
        Some("2026-11-04"),
        None,
        ProgressGroupBy::Day,
        0,
        now,
    )
    .unwrap();
    let r_ws = store.progress(q_ws).await.unwrap();
    // Workspace totals:
    //   C1: +5/-0 (total 5)
    //   C2: +3/-1 (total 7)
    //   C3: +0/-0 (total 7)
    //   C4: +2/-2 (total 7)
    //   Sum: +10/-3, net +7, totalWords 7, commitCount 4
    assert_eq!(r_ws.totals.words_added, 10);
    assert_eq!(r_ws.totals.words_removed, 3);
    assert_eq!(r_ws.totals.net_words, 7);
    assert_eq!(r_ws.totals.total_words, 7);
    assert_eq!(r_ws.totals.commit_count, 4);
    assert_eq!(r_ws.buckets.len(), 4);
    assert_eq!(r_ws.buckets[0].date, "2026-11-01");
    assert_eq!(r_ws.buckets[0].words_added, 8);
    assert_eq!(r_ws.buckets[0].words_removed, 1);
    assert_eq!(r_ws.buckets[0].total_words, 7);
    assert_eq!(r_ws.buckets[0].commit_count, 2);
    assert_eq!(r_ws.buckets[1].date, "2026-11-02");
    assert_eq!(r_ws.buckets[1].words_added, 0);
    assert_eq!(r_ws.buckets[1].words_removed, 0);
    assert_eq!(r_ws.buckets[1].total_words, 7);
    assert_eq!(r_ws.buckets[1].commit_count, 1);
    assert_eq!(r_ws.buckets[2].date, "2026-11-03");
    assert_eq!(r_ws.buckets[2].words_added, 0);
    assert_eq!(r_ws.buckets[2].total_words, 7);
    assert_eq!(r_ws.buckets[2].commit_count, 0);
    assert_eq!(r_ws.buckets[3].date, "2026-11-04");
    assert_eq!(r_ws.buckets[3].words_added, 2);
    assert_eq!(r_ws.buckets[3].words_removed, 2);
    assert_eq!(r_ws.buckets[3].total_words, 7);
    assert_eq!(r_ws.buckets[3].commit_count, 1);

    // Check byItem includes renamed+moved Doc 1, deleted Doc 2 (with last known title), Folder A, Folder B.
    let by_id: BTreeMap<_, _> = r_ws
        .by_item
        .iter()
        .map(|i| (i.item_id.clone(), i))
        .collect();
    assert_eq!(by_id[&doc_1].title.as_str(), "Opening Harbor");
    assert!(!by_id[&doc_1].deleted);
    assert_eq!(by_id[&doc_1].words_added, 8);
    assert_eq!(by_id[&doc_1].words_removed, 1);
    assert_eq!(by_id[&doc_1].word_count, 7);
    assert_eq!(by_id[&doc_2].title.as_str(), "Scratchpad");
    assert!(by_id[&doc_2].deleted);
    assert_eq!(by_id[&doc_2].words_added, 2);
    assert_eq!(by_id[&doc_2].words_removed, 2);
    assert_eq!(by_id[&doc_2].word_count, 0);

    // 2. Timezone shift (+120 = UTC+2): C2 (2026-11-01T23:30Z) moves to 2026-11-02!
    let q_tz = resolve_progress_query(
        Some("2026-11-01"),
        Some("2026-11-02"),
        None,
        ProgressGroupBy::Day,
        120,
        now,
    )
    .unwrap();
    let r_tz = store.progress(q_tz).await.unwrap();
    assert_eq!(r_tz.buckets[0].date, "2026-11-01");
    assert_eq!(r_tz.buckets[0].words_added, 5);
    assert_eq!(r_tz.buckets[0].words_removed, 0);
    assert_eq!(r_tz.buckets[1].date, "2026-11-02");
    assert_eq!(r_tz.buckets[1].words_added, 3);
    assert_eq!(r_tz.buckets[1].words_removed, 1);

    // 3. Document scope follows Doc 1 continuously across rename and move (C1, C2, C3, C4).
    let q_doc1 = resolve_progress_query(
        Some("2026-11-01"),
        Some("2026-11-04"),
        Some(doc_1.clone()),
        ProgressGroupBy::Commit,
        0,
        now,
    )
    .unwrap();
    let r_doc1 = store.progress(q_doc1).await.unwrap();
    assert_eq!(r_doc1.totals.words_added, 8);
    assert_eq!(r_doc1.totals.words_removed, 1);
    assert_eq!(r_doc1.totals.total_words, 7);
    assert_eq!(r_doc1.buckets.len(), 4);
    // C3 (rename+move) recorded zero words added/removed and kept word count 5.
    assert_eq!(r_doc1.buckets[2].words_added, 0);
    assert_eq!(r_doc1.buckets[2].words_removed, 0);
    assert_eq!(r_doc1.buckets[2].total_words, 5);
    assert_eq!(r_doc1.by_item.len(), 1);
    assert_eq!(r_doc1.by_item[0].item_id, doc_1);

    // 4. Folder A rollup:
    //   C1: +5 (Doc 1 +3, Doc 2 +2), total 5
    //   C2: +3/-1 (Doc 1), total 7
    //   C3: +0/-0 (Doc 1 moved out), total 2
    //   C4: +0/-2 (Doc 2 deleted), total 0
    //   Folder A totals: +8/-3, totalWords 0!
    //   And Folder A's byItem must NOT include Doc 1's C4 edit (+2 inside Folder B)!
    let q_fa = resolve_progress_query(
        Some("2026-11-01"),
        Some("2026-11-04"),
        Some(folder_a.clone()),
        ProgressGroupBy::Day,
        0,
        now,
    )
    .unwrap();
    let r_fa = store.progress(q_fa).await.unwrap();
    assert_eq!(r_fa.totals.words_added, 8);
    assert_eq!(r_fa.totals.words_removed, 3);
    assert_eq!(r_fa.totals.total_words, 0);
    let fa_items: BTreeMap<_, _> = r_fa
        .by_item
        .iter()
        .map(|i| (i.item_id.clone(), i))
        .collect();
    assert_eq!(fa_items.len(), 2);
    assert_eq!(fa_items[&doc_1].words_added, 6);
    assert_eq!(fa_items[&doc_1].words_removed, 1);
    assert_eq!(fa_items[&doc_2].words_added, 2);
    assert_eq!(fa_items[&doc_2].words_removed, 2);

    // 5. Folder B rollup:
    //   C1: created empty (+0/-0, total 0)
    //   C3: Doc 1 moved in (+0/-0, total 5)
    //   C4: Doc 1 edited (+2/-0, total 7)
    let q_fb = resolve_progress_query(
        Some("2026-11-01"),
        Some("2026-11-04"),
        Some(folder_b.clone()),
        ProgressGroupBy::Day,
        0,
        now,
    )
    .unwrap();
    let r_fb = store.progress(q_fb).await.unwrap();
    assert_eq!(r_fb.totals.words_added, 2);
    assert_eq!(r_fb.totals.words_removed, 0);
    assert_eq!(r_fb.totals.total_words, 7);
    assert_eq!(r_fb.by_item.len(), 1);
    assert_eq!(r_fb.by_item[0].item_id, doc_1);
    assert_eq!(r_fb.by_item[0].words_added, 2);

    // 6. Deleted Doc 2 is still queryable by itemId (200), and unchanged range carries prior totalWords.
    let q_del = resolve_progress_query(
        Some("2026-11-02"),
        Some("2026-11-03"),
        Some(doc_2.clone()),
        ProgressGroupBy::Day,
        0,
        now,
    )
    .unwrap();
    let r_del = store.progress(q_del).await.unwrap();
    assert_eq!(r_del.totals.words_added, 0);
    assert_eq!(r_del.totals.words_removed, 0);
    assert_eq!(r_del.totals.total_words, 2);
    assert!(r_del.by_item.is_empty());

    // 7. Working-only uncommitted item returns 200 with zero totals; unknown item returns NotFound.
    let q_uncommitted = resolve_progress_query(
        Some("2026-11-01"),
        Some("2026-11-04"),
        Some(doc_3_uncommitted),
        ProgressGroupBy::Day,
        0,
        now,
    )
    .unwrap();
    let r_uncommitted = store.progress(q_uncommitted).await.unwrap();
    assert_eq!(r_uncommitted.totals.words_added, 0);
    assert_eq!(r_uncommitted.totals.total_words, 0);

    let q_unknown = resolve_progress_query(
        Some("2026-11-01"),
        Some("2026-11-04"),
        Some(unknown_id),
        ProgressGroupBy::Day,
        0,
        now,
    )
    .unwrap();
    assert_err!(store.progress(q_unknown).await, StoreError::NotFound);
}

fn activity_id(n: u32) -> ActivityId {
    ActivityId::parse(&format!("a0f0a000-0000-4000-8000-{n:012x}")).expect("valid activity id")
}

fn local_date(raw: &str) -> LocalDate {
    LocalDate::parse(raw).expect("valid local date")
}

pub async fn activity_records_credit_documents_and_days_atomically_with_idempotent_retries<
    H: Harness,
>() {
    let harness = H::open().await;
    let store = harness.store();

    new_folder(&*store, 1, "Chapter Folder", at(None, None)).await;
    let doc1 = new_document(&*store, 2, "Scene One", at(Some(&id(1)), None), "Draft.\n").await;
    let doc2 = new_document(&*store, 3, "Scene Two", at(None, None), "Another.\n").await;

    // New documents default to 0 active writing seconds, and empty days return 0.
    match doc1 {
        Item::Document(ref d) => assert_eq!(d.active_writing_seconds, 0),
        _ => panic!("expected document"),
    }
    match doc2 {
        Item::Document(ref d) => assert_eq!(d.active_writing_seconds, 0),
        _ => panic!("expected document"),
    }
    let day1 = local_date("2026-12-06");
    let day2 = local_date("2026-12-07");
    let empty = store.daily_activity(day1.clone()).await.unwrap();
    assert_eq!(empty.words_written, 0);
    assert_eq!(empty.active_writing_seconds, 0);

    // Commit so we can assert activity-only writes never dirty the workspace or alter revisions.
    let c1 = store
        .create_commit(Some(commit_msg("Baseline")))
        .await
        .unwrap();
    let doc1_rev_before = revision(&*store, 2).await;

    // Folder id is rejected with Conflict::OtherKind.
    assert_err!(
        store
            .record_activity(ActivityRecord {
                activity_id: activity_id(1),
                document_id: id(1),
                local_date: day1.clone(),
                active_seconds: 10,
                words_written: 5,
            })
            .await,
        StoreError::Conflict(Conflict::OtherKind)
    );

    // Record activity on doc 1 for day 1.
    let rec1 = ActivityRecord {
        activity_id: activity_id(10),
        document_id: id(2),
        local_date: day1.clone(),
        active_seconds: 45,
        words_written: 30,
    };
    let applied = store.record_activity(rec1.clone()).await.unwrap();
    assert!(applied.is_new);
    assert_eq!(applied.document_active_writing_seconds, 45);
    assert_eq!(applied.daily.words_written, 30);
    assert_eq!(applied.daily.active_writing_seconds, 45);

    // Exact replay is idempotent and does not double-credit.
    let replayed = store.record_activity(rec1.clone()).await.unwrap();
    assert!(!replayed.is_new);
    assert_eq!(replayed.document_active_writing_seconds, 45);
    assert_eq!(replayed.daily.words_written, 30);
    assert_eq!(replayed.daily.active_writing_seconds, 45);

    // Conflicting replay with same activityId fails with DuplicateActivity.
    assert_err!(
        store
            .record_activity(ActivityRecord {
                active_seconds: 99,
                ..rec1.clone()
            })
            .await,
        StoreError::Conflict(Conflict::DuplicateActivity)
    );

    // Record activity on doc 2 for day 1 (workspace daily sums both docs) and doc 1 for day 2
    // (doc lifetime sums both days while daily totals stay separate).
    let rec2 = store
        .record_activity(ActivityRecord {
            activity_id: activity_id(11),
            document_id: id(3),
            local_date: day1.clone(),
            active_seconds: 20,
            words_written: 0,
        })
        .await
        .unwrap();
    assert!(rec2.is_new);
    assert_eq!(rec2.document_active_writing_seconds, 20);
    assert_eq!(rec2.daily.words_written, 30);
    assert_eq!(rec2.daily.active_writing_seconds, 65);

    let rec3 = store
        .record_activity(ActivityRecord {
            activity_id: activity_id(12),
            document_id: id(2),
            local_date: day2.clone(),
            active_seconds: 35,
            words_written: 18,
        })
        .await
        .unwrap();
    assert!(rec3.is_new);
    assert_eq!(rec3.document_active_writing_seconds, 80);
    assert_eq!(rec3.daily.words_written, 18);
    assert_eq!(rec3.daily.active_writing_seconds, 35);

    // Activity-only writes never alter revision, hasUncommittedChanges, or commit history.
    assert_eq!(revision(&*store, 2).await, doc1_rev_before);
    let (_, status) = store.workspace_with_history().await.unwrap();
    assert_eq!(status.head_commit_id, Some(c1.id));
    assert!(!status.has_uncommitted_changes);

    match store.item(id(2), ItemKind::Document).await.unwrap() {
        Item::Document(d) => assert_eq!(d.active_writing_seconds, 80),
        _ => panic!("expected document"),
    }
    match store.item(id(3), ItemKind::Document).await.unwrap() {
        Item::Document(d) => assert_eq!(d.active_writing_seconds, 20),
        _ => panic!("expected document"),
    }
    let summary_day1 = store.daily_activity(day1).await.unwrap();
    assert_eq!(summary_day1.words_written, 30);
    assert_eq!(summary_day1.active_writing_seconds, 65);
    let summary_day2 = store.daily_activity(day2).await.unwrap();
    assert_eq!(summary_day2.words_written, 18);
    assert_eq!(summary_day2.active_writing_seconds, 35);
}

pub async fn activity_survives_rename_move_delete_recovery_restore_reopen_and_export_import<
    H: Harness,
>() {
    let harness = H::open().await;
    let store = harness.store();

    new_folder(&*store, 1, "Part One", at(None, None)).await;
    new_folder(&*store, 2, "Part Two", at(None, None)).await;
    new_document(
        &*store,
        3,
        "Chapter",
        at(Some(&id(1)), None),
        "Version 1.\n",
    )
    .await;
    let c1 = store.create_commit(Some(commit_msg("V1"))).await.unwrap();

    let day = local_date("2026-12-07");
    store
        .record_activity(ActivityRecord {
            activity_id: activity_id(20),
            document_id: id(3),
            local_date: day.clone(),
            active_seconds: 120,
            words_written: 55,
        })
        .await
        .unwrap();

    // Rename, move, language update, and content edit all preserve activeWritingSeconds.
    let renamed = store
        .rename(id(3), ItemKind::Document, title("Chapter Renamed"))
        .await
        .unwrap();
    match renamed {
        Item::Document(d) => assert_eq!(d.active_writing_seconds, 120),
        _ => panic!("expected document"),
    }
    let moved = store
        .place(id(3), ItemKind::Document, at(Some(&id(2)), None))
        .await
        .unwrap();
    match moved {
        Item::Document(d) => assert_eq!(d.active_writing_seconds, 120),
        _ => panic!("expected document"),
    }
    let lang = store.replace_language(id(3), Language::Es).await.unwrap();
    assert_eq!(lang.active_writing_seconds, 120);
    let rev = revision(&*store, 3).await;
    let saved = store
        .replace_content(id(3), markdown("Version 2.\n"), rev)
        .await
        .unwrap();
    assert_eq!(saved.active_writing_seconds, 120);

    // Deleting the document preserves daily credit; recovering it via restore restores its lifetime seconds.
    store.delete(id(3), ItemKind::Document).await.unwrap();
    let daily_after_delete = store.daily_activity(day.clone()).await.unwrap();
    assert_eq!(daily_after_delete.words_written, 55);
    assert_eq!(daily_after_delete.active_writing_seconds, 120);

    // Whole-workspace restore to c1 recovers doc 3 without rolling back or duplicating activity.
    store.restore_commit(c1.id.clone(), None).await.unwrap();
    match store.item(id(3), ItemKind::Document).await.unwrap() {
        Item::Document(d) => assert_eq!(d.active_writing_seconds, 120),
        _ => panic!("expected document"),
    }
    let daily_after_restore = store.daily_activity(day.clone()).await.unwrap();
    assert_eq!(daily_after_restore.words_written, 55);
    assert_eq!(daily_after_restore.active_writing_seconds, 120);

    // Reopen preserves everything including idempotency records.
    drop(store);
    let harness = harness.reopen().await;
    let store = harness.store();
    match store.item(id(3), ItemKind::Document).await.unwrap() {
        Item::Document(d) => assert_eq!(d.active_writing_seconds, 120),
        _ => panic!("expected document"),
    }
    let replayed = store
        .record_activity(ActivityRecord {
            activity_id: activity_id(20),
            document_id: id(3),
            local_date: day.clone(),
            active_seconds: 120,
            words_written: 55,
        })
        .await
        .unwrap();
    assert!(!replayed.is_new);

    // Export / import into a fresh store preserves totals and deduplication.
    let dump = store.export_activity().await.unwrap();
    let other_harness = H::open().await;
    let other = other_harness.store();
    new_document(&*other, 3, "Chapter", at(None, None), "Version 1.\n").await;
    other.import_activity(dump.clone()).await.unwrap();
    assert_err!(
        other.import_activity(dump).await,
        StoreError::Conflict(Conflict::NonEmptyDestination)
    );
    match other.item(id(3), ItemKind::Document).await.unwrap() {
        Item::Document(d) => assert_eq!(d.active_writing_seconds, 120),
        _ => panic!("expected document"),
    }
    let other_daily = other.daily_activity(day.clone()).await.unwrap();
    assert_eq!(other_daily.words_written, 55);
    assert_eq!(other_daily.active_writing_seconds, 120);
    let other_replay = other
        .record_activity(ActivityRecord {
            activity_id: activity_id(20),
            document_id: id(3),
            local_date: day,
            active_seconds: 120,
            words_written: 55,
        })
        .await
        .unwrap();
    assert!(!other_replay.is_new);
}
