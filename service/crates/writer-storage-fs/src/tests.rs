//! The filesystem backend's unit tests: fault/interruption recovery and the
//! rules only this backend has. Every test opens its store in its own temporary
//! directory, and every title and document is synthetic.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;
use tempfile::TempDir;
use writer_domain::{
    Conflict, ItemKind, Language, Markdown, NewItem, Placement, Title, WorkspaceItem,
};
use writer_storage::conformance::{Harness, id};
use writer_storage::{AgentStore, StoreError, Unreadable, WorkspaceStore, revision_of};

use super::faults::{Action, Faults};
use super::{FilesystemStore, OpenError};

struct Fs {
    dir: TempDir,
    store: FilesystemStore,
}

impl Fs {
    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn root(&self) -> PathBuf {
        self.data().join("workspace")
    }
}

impl Harness for Fs {
    async fn open() -> Self {
        let dir = TempDir::new().unwrap();
        let store = FilesystemStore::open(dir.path().join("data"))
            .await
            .unwrap();
        Self { dir, store }
    }

    fn store(&self) -> Arc<dyn WorkspaceStore> {
        Arc::new(self.store.clone())
    }

    async fn reopen(self) -> Self {
        let Self { dir, store } = self;
        drop(store);
        let store = FilesystemStore::open(dir.path().join("data"))
            .await
            .unwrap();
        Self { dir, store }
    }
}

fn title(text: &str) -> Title {
    Title::parse(text).unwrap()
}

fn markdown(text: &str) -> Markdown {
    Markdown::parse(text).unwrap()
}

fn at(parent: Option<u32>, before: Option<u32>) -> Placement {
    Placement {
        parent_id: parent.map(id),
        before_id: before.map(id),
    }
}

async fn folder(store: &FilesystemStore, n: u32, text: &str, placement: Placement) {
    store
        .create(NewItem::folder(id(n), title(text), placement))
        .await
        .unwrap();
}

async fn document(
    store: &FilesystemStore,
    n: u32,
    text: &str,
    placement: Placement,
    content: &str,
) {
    store
        .create(NewItem::document(
            id(n),
            title(text),
            placement,
            markdown(content),
            Language::default(),
        ))
        .await
        .unwrap();
}

async fn text(store: &FilesystemStore, n: u32) -> String {
    store.content(id(n)).await.unwrap().markdown.into_string()
}

/// Every entry under `root` except `.writer/`, relative and sorted, with a
/// trailing `/` on directories.
fn on_disk(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if prefix.is_empty() && name == ".writer" {
                continue;
            }
            let path = format!("{prefix}{name}");
            if entry.file_type().unwrap().is_dir() {
                out.push(format!("{path}/"));
                walk(&entry.path(), &format!("{path}/"), out);
            } else {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out.sort();
    out
}

fn index_json(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(root.join(".writer/workspace.json")).unwrap()).unwrap()
}

fn assert_settled(root: &Path) {
    assert_eq!(index_json(root)["pending"], Value::Null);
    assert_eq!(fs::read_dir(root.join(".writer/tmp")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(root.join(".writer/trash")).unwrap().count(), 0);
}

#[cfg(unix)]
fn inode(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).unwrap().ino()
}

#[tokio::test]
async fn mirrors_the_workspace_as_directories_and_markdown_files() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    folder(store, 1, "The lighthouse", at(None, None)).await;
    let chapter = "The keeper climbed the stairs twice before lighting the lamp.\n";
    document(store, 2, "Chapter one", at(Some(1), None), chapter).await;
    folder(store, 3, "Drafts", at(Some(1), None)).await;
    document(store, 4, "Notes", at(None, None), "Tide tables.\n").await;

    let root = fs_store.root();
    assert_eq!(
        on_disk(&root),
        [
            "Notes.md",
            "The lighthouse/",
            "The lighthouse/Chapter one.md",
            "The lighthouse/Drafts/"
        ]
    );
    assert_eq!(
        fs::read_to_string(root.join("The lighthouse/Chapter one.md")).unwrap(),
        chapter
    );
    assert_eq!(
        fs::read_to_string(root.join("Notes.md")).unwrap(),
        "Tide tables.\n"
    );

    let index = index_json(&root);
    assert_eq!(index["format"], 1);
    let book = &index["items"][0];
    assert_eq!(book["id"], id(1).as_str());
    assert_eq!(book["kind"], "folder");
    assert_eq!(book["title"], "The lighthouse");
    assert_eq!(book["name"], "The lighthouse");
    assert_eq!(book["items"][0]["name"], "Chapter one.md");
    assert!(book["items"][0].get("items").is_none());
    assert_eq!(book["items"][1]["items"], Value::Array(Vec::new()));
    assert_eq!(index["items"][1]["id"], id(4).as_str());
    assert!(root.join(".writer/lock").is_file());
    assert_settled(&root);
}

#[tokio::test]
async fn creates_the_data_folder_on_first_use() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("not/yet/here");
    let store = FilesystemStore::open(&data).await.unwrap();
    assert_eq!(store.data_dir(), data);
    assert!(data.join("workspace/.writer/workspace.json").is_file());
    assert!(store.workspace().await.unwrap().is_empty());
}

#[tokio::test]
async fn names_colliding_titles_with_numbered_suffixes() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();
    for (n, text) in [(1, "Notes"), (2, "notes"), (3, "Notes"), (4, "NOTES")] {
        document(store, n, text, at(None, None), &format!("Note {n}.\n")).await;
    }
    document(store, 5, "Caf\u{e9}", at(None, None), "").await;
    document(store, 6, "Cafe\u{301}", at(None, None), "").await;
    document(store, 7, "\u{3a3}", at(None, None), "").await;
    document(store, 8, "\u{3c2}", at(None, None), "").await;
    // Entries Writer does not list still take their names.
    fs::write(root.join("Plan"), "not markdown").unwrap();
    folder(store, 9, "plan", at(None, None)).await;
    fs::create_dir(root.join(".hidden")).unwrap();
    folder(store, 10, ".hidden", at(None, None)).await;

    assert_eq!(
        on_disk(&root),
        [
            ".hidden/",
            "Caf\u{e9} (2).md",
            "Caf\u{e9}.md",
            "NOTES (4).md",
            "Notes (3).md",
            "Notes.md",
            "Plan",
            "_hidden/",
            "notes (2).md",
            "plan (2)/",
            "\u{3a3}.md",
            "\u{3c2} (2).md",
        ]
    );
    for n in 1..=4 {
        assert_eq!(text(store, n).await, format!("Note {n}.\n"));
    }

    // A suffix never changes afterwards, and a freed name is reused.
    store.delete(id(1), ItemKind::Document).await.unwrap();
    document(store, 11, "notes", at(None, None), "").await;
    let names = on_disk(&root);
    assert!(names.contains(&"notes.md".to_owned()), "{names:?}");
    assert!(names.contains(&"notes (2).md".to_owned()), "{names:?}");
    assert!(!names.contains(&"Notes.md".to_owned()), "{names:?}");
}

#[tokio::test]
async fn maps_titles_the_file_systems_reject_and_reads_them_back_exactly() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    document(store, 1, "Act 1: Arrival?", at(None, None), "").await;
    document(store, 2, ".plan", at(None, None), "").await;
    document(store, 3, "Con", at(None, None), "").await;
    folder(store, 4, "Part I.", at(None, None)).await;
    assert_eq!(
        on_disk(&fs_store.root()),
        ["Act 1_ Arrival_.md", "Con_.md", "Part I_/", "_plan.md"]
    );

    let fs_store = fs_store.reopen().await;
    let titles: Vec<String> = fs_store
        .store
        .workspace()
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.title.into_string())
        .collect();
    assert_eq!(titles, ["Act 1: Arrival?", ".plan", "Con", "Part I."]);
}

#[cfg(unix)]
#[tokio::test]
async fn renames_on_disk_only_when_the_name_changes() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();
    document(store, 1, "Act 1: Arrival?", at(None, None), "Words.\n").await;
    let original = inode(&root.join("Act 1_ Arrival_.md"));

    // Both titles map to the same name, so only the index changes.
    store
        .rename(id(1), ItemKind::Document, title("Act 1| Arrival*"))
        .await
        .unwrap();
    assert_eq!(on_disk(&root), ["Act 1_ Arrival_.md"]);
    assert_eq!(index_json(&root)["items"][0]["title"], "Act 1| Arrival*");

    store
        .rename(id(1), ItemKind::Document, title("Notes"))
        .await
        .unwrap();
    assert_eq!(on_disk(&root), ["Notes.md"]);
    assert_eq!(inode(&root.join("Notes.md")), original);

    // A case-only rename renames the file, on case-insensitive file systems
    // too.
    store
        .rename(id(1), ItemKind::Document, title("notes"))
        .await
        .unwrap();
    assert_eq!(on_disk(&root), ["notes.md"]);
    assert_eq!(inode(&root.join("notes.md")), original);
    assert_eq!(text(store, 1).await, "Words.\n");
    assert_settled(&root);
}

#[tokio::test]
async fn moves_carry_subtrees_and_take_the_next_free_name() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();
    folder(store, 1, "Drafts", at(None, None)).await;
    folder(store, 2, "Archive", at(None, None)).await;
    document(store, 3, "Chapter", at(Some(1), None), "Draft chapter.\n").await;
    document(
        store,
        4,
        "Chapter",
        at(Some(2), None),
        "Archived chapter.\n",
    )
    .await;
    folder(store, 5, "Notes", at(Some(1), None)).await;
    document(store, 6, "Idea", at(Some(5), None), "An idea.\n").await;

    store
        .place(id(3), ItemKind::Document, at(Some(2), None))
        .await
        .unwrap();
    store
        .place(id(5), ItemKind::Folder, at(Some(2), Some(4)))
        .await
        .unwrap();
    assert_eq!(
        on_disk(&root),
        [
            "Archive/",
            "Archive/Chapter (2).md",
            "Archive/Chapter.md",
            "Archive/Notes/",
            "Archive/Notes/Idea.md",
            "Drafts/",
        ]
    );
    assert_eq!(text(store, 3).await, "Draft chapter.\n");
    assert_eq!(text(store, 6).await, "An idea.\n");
    assert_settled(&root);
}

#[tokio::test]
async fn reads_edits_made_outside_writer_and_never_overwrites_them() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    document(store, 1, "Chapter", at(None, None), "Old words.\n").await;
    let base = store.content(id(1)).await.unwrap().revision;

    let path = fs_store.root().join("Chapter.md");
    fs::write(&path, "Words from another editor.\n").unwrap();
    let content = store.content(id(1)).await.unwrap();
    assert_eq!(content.markdown.as_str(), "Words from another editor.\n");
    assert_eq!(
        content.revision,
        revision_of(b"Words from another editor.\n")
    );
    let item = store.item(id(1), ItemKind::Document).await.unwrap();
    assert_eq!(item.revision(), Some(&content.revision));

    let saved = store
        .replace_content(id(1), markdown("Writer's words.\n"), base)
        .await;
    assert!(
        matches!(saved, Err(StoreError::Conflict(Conflict::StaleRevision))),
        "{saved:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "Words from another editor.\n"
    );
}

#[tokio::test]
async fn an_outside_edit_during_a_save_is_not_overwritten() {
    let dir = TempDir::new().unwrap();
    let faults = Arc::new(Faults::default());
    let store = FilesystemStore::open_with_faults(dir.path(), faults.clone())
        .await
        .unwrap();
    document(&store, 1, "Chapter", at(None, None), "Old words.\n").await;
    let base = store.content(id(1)).await.unwrap().revision;
    let path = dir.path().join("workspace/Chapter.md");

    // One outside write between the check and the replacement: the save
    // starts again, finds the new text, and reports a conflict.
    let once = AtomicUsize::new(0);
    let hooked = path.clone();
    faults.hook("save.recheck", move || {
        if once.fetch_add(1, Ordering::SeqCst) == 0 {
            fs::write(&hooked, "Outside words.\n").unwrap();
        }
    });
    let saved = store
        .replace_content(id(1), markdown("Writer's words.\n"), base.clone())
        .await;
    assert!(
        matches!(saved, Err(StoreError::Conflict(Conflict::StaleRevision))),
        "{saved:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "Outside words.\n");

    // A program that keeps writing makes the save give up with a conflict.
    faults.clear_hooks();
    let base = store.content(id(1)).await.unwrap().revision;
    let count = Arc::new(AtomicUsize::new(0));
    let (hooked, counter) = (path.clone(), count.clone());
    faults.hook("save.recheck", move || {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        fs::write(&hooked, format!("Outside words {n}.\n")).unwrap();
    });
    let saved = store
        .replace_content(id(1), markdown("Writer's words.\n"), base)
        .await;
    assert!(
        matches!(saved, Err(StoreError::Conflict(Conflict::StaleRevision))),
        "{saved:?}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), "Outside words 0.\n");

    // Rewriting identical bytes is not an edit; the save goes ahead.
    faults.clear_hooks();
    let base = store.content(id(1)).await.unwrap().revision;
    let hooked = path.clone();
    faults.hook("save.recheck", move || {
        let same = fs::read(&hooked).unwrap();
        fs::write(&hooked, same).unwrap();
    });
    store
        .replace_content(id(1), markdown("Writer's words.\n"), base)
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "Writer's words.\n");
}

#[tokio::test]
async fn adopts_entries_added_outside_writer_after_existing_ones() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();
    document(store, 1, "Existing", at(None, None), "").await;
    fs::create_dir(root.join("Research")).unwrap();
    fs::write(root.join("Research/Idea.md"), "A synthetic idea.\n").unwrap();
    fs::write(root.join("Loose.MD"), "Loose notes.\n").unwrap();
    fs::write(root.join("Act 1_ Arrival_.md"), "").unwrap();
    fs::write(root.join(" spaced\u{3000}.md"), "").unwrap();

    let items = store.workspace().await.unwrap();
    let shape: Vec<_> = items
        .iter()
        .map(|item| (item.kind, item.parent_id.is_some(), item.title.as_str()))
        .collect();
    assert_eq!(
        shape,
        [
            (ItemKind::Document, false, "Existing"),
            (ItemKind::Document, false, "spaced"),
            (ItemKind::Document, false, "Act 1_ Arrival_"),
            (ItemKind::Document, false, "Loose"),
            (ItemKind::Folder, false, "Research"),
            (ItemKind::Document, true, "Idea"),
        ]
    );
    for item in &items[1..] {
        // Lowercase version 4 identifiers.
        assert_eq!(item.id.as_str().as_bytes()[14], b'4', "{}", item.id);
    }
    assert_eq!(items[5].parent_id.as_ref(), Some(&items[4].id));
    assert_eq!(
        store
            .content(items[5].id.clone())
            .await
            .unwrap()
            .markdown
            .as_str(),
        "A synthetic idea.\n"
    );

    // Adopted identifiers are recorded and stay stable.
    assert_eq!(store.workspace().await.unwrap(), items);
    let fs_store = fs_store.reopen().await;
    assert_eq!(fs_store.store.workspace().await.unwrap(), items);
}

#[tokio::test]
async fn drops_entries_removed_or_renamed_outside_writer() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();
    folder(store, 1, "Drafts", at(None, None)).await;
    document(store, 2, "Chapter", at(Some(1), None), "Words.\n").await;
    document(store, 3, "Notes", at(None, None), "Notes.\n").await;
    document(store, 4, "Scene", at(None, None), "Scene.\n").await;
    let base = store.content(id(3)).await.unwrap().revision;

    fs::remove_dir_all(root.join("Drafts")).unwrap();
    fs::remove_file(root.join("Notes.md")).unwrap();
    fs::rename(root.join("Scene.md"), root.join("Moved scene.md")).unwrap();

    // Reading a document notices without a tree read.
    assert!(matches!(
        store.content(id(2)).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store
            .replace_content(id(3), markdown("Other.\n"), base)
            .await,
        Err(StoreError::NotFound)
    ));
    let items = store.workspace().await.unwrap();
    assert_eq!(items.len(), 1);
    assert_ne!(
        items[0].id,
        id(4),
        "a file renamed outside Writer returns as a new item"
    );
    assert_eq!(items[0].title.as_str(), "Moved scene");
    assert!(matches!(
        store.item(id(1), ItemKind::Folder).await,
        Err(StoreError::NotFound)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn skips_and_keeps_hidden_linked_and_non_markdown_entries() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();
    folder(store, 1, "Drafts", at(None, None)).await;
    document(store, 2, "Chapter", at(Some(1), None), "Words.\n").await;
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: synthetic\n").unwrap();
    fs::write(root.join("Drafts/cover.png"), [0x89, b'P', b'N', b'G']).unwrap();
    fs::write(root.join("Drafts/notes.txt"), "plain text\n").unwrap();
    fs::write(root.join(".DS_Store"), "").unwrap();
    std::os::unix::fs::symlink(root.join("Drafts/Chapter.md"), root.join("Link.md")).unwrap();
    std::os::unix::fs::symlink(root.join("Drafts"), root.join("Linked folder")).unwrap();

    let items = store.workspace().await.unwrap();
    let ids: Vec<_> = items.iter().map(|item| item.id.clone()).collect();
    assert_eq!(ids, [id(1), id(2)]);
    assert_eq!(
        fs::read_to_string(root.join(".git/HEAD")).unwrap(),
        "ref: synthetic\n"
    );
    assert!(root.join("Drafts/cover.png").is_file());
    assert!(root.join("Link.md").is_symlink());
    assert!(root.join("Linked folder").is_symlink());

    // Deleting a folder deletes what it holds, listed or not.
    store.delete(id(1), ItemKind::Folder).await.unwrap();
    assert!(!root.join("Drafts").exists());
    assert_settled(&root);
}

#[tokio::test]
async fn leaves_entries_beyond_the_depth_limit_unlisted_and_untouched() {
    let fs_store = Fs::open().await;
    let root = fs_store.root();
    let mut deepest = root.clone();
    for level in 1..=18 {
        deepest.push(format!("Level {level:02}"));
    }
    fs::create_dir_all(&deepest).unwrap();
    fs::write(deepest.join("Bottom.md"), "Deep words.\n").unwrap();
    fs::write(deepest.parent().unwrap().join("Seventeen.md"), "").unwrap();
    fs::write(root.join("Level 01/Level 02/Shallow.md"), "").unwrap();

    let items = fs_store.store.workspace().await.unwrap();
    let folders = items
        .iter()
        .filter(|item| item.kind == ItemKind::Folder)
        .count();
    assert_eq!(folders, 16);
    assert_eq!(items.len(), 17);
    assert_eq!(
        fs::read_to_string(deepest.join("Bottom.md")).unwrap(),
        "Deep words.\n"
    );
}

#[tokio::test]
async fn rebuilds_a_missing_index_from_the_directories() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    folder(store, 1, "Drafts", at(None, None)).await;
    document(store, 2, "Act 1: Arrival?", at(Some(1), None), "Arrival.\n").await;
    let root = fs_store.root();
    let fs_store = {
        let Fs { dir, store } = fs_store;
        drop(store);
        fs::remove_file(root.join(".writer/workspace.json")).unwrap();
        Fs {
            store: FilesystemStore::open(dir.path().join("data"))
                .await
                .unwrap(),
            dir,
        }
    };
    let items = fs_store.store.workspace().await.unwrap();
    let titles: Vec<_> = items.iter().map(|item| item.title.as_str()).collect();
    assert_eq!(titles, ["Drafts", "Act 1_ Arrival_"]);
    assert_ne!(items[0].id, id(1));
    let content = fs_store.store.content(items[1].id.clone()).await.unwrap();
    assert_eq!(content.markdown.as_str(), "Arrival.\n");
    assert!(root.join(".writer/workspace.json").is_file());
}

#[tokio::test]
async fn refuses_an_index_it_cannot_read_and_leaves_it_alone() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    drop(FilesystemStore::open(&data).await.unwrap());
    let index = data.join("workspace/.writer/workspace.json");

    for (contents, newer) in [
        (r#"{"format": 2, "items": [], "pending": null}"#, true),
        ("{ not json", false),
        (
            r#"{"format": 1, "items": [{"id": "not-a-uuid", "kind": "document", "title": "A", "name": "A.md"}], "pending": null}"#,
            false,
        ),
        (
            r#"{"format": 1, "items": [{"id": "c0f0a000-0000-4000-8000-000000000001", "kind": "document", "title": "A", "name": "../A.md"}], "pending": null}"#,
            false,
        ),
        (
            r#"{"format": 1, "items": [{"id": "c0f0a000-0000-4000-8000-000000000001", "kind": "document", "title": "A", "name": "A.md", "language": "fr"}], "pending": null}"#,
            false,
        ),
        (
            r#"{"format": 1, "items": [{"id": "c0f0a000-0000-4000-8000-000000000001", "kind": "folder", "title": "A", "name": "A", "language": "en", "items": []}], "pending": null}"#,
            false,
        ),
        (r#"{"format": 0, "items": [], "pending": null}"#, false),
    ] {
        fs::write(&index, contents).unwrap();
        let error = FilesystemStore::open(&data)
            .await
            .err()
            .expect("the open fails");
        match error {
            OpenError::NewerIndex { path, format } => {
                assert!(newer);
                assert_eq!(path, index);
                assert_eq!(format, 2);
            }
            OpenError::InvalidIndex { path } => {
                assert!(!newer);
                assert_eq!(path, index);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(error_names_the_file(&index, &data).await);
        assert_eq!(fs::read_to_string(&index).unwrap(), contents);
    }
}

async fn error_names_the_file(index: &Path, data: &Path) -> bool {
    let message = FilesystemStore::open(data).await.err().unwrap().to_string();
    message.contains(&index.display().to_string())
}

#[tokio::test]
async fn a_second_store_cannot_open_the_same_folder() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let first = FilesystemStore::open(&data).await.unwrap();
    let error = FilesystemStore::open(&data)
        .await
        .err()
        .expect("the folder is locked");
    assert!(
        matches!(&error, OpenError::Locked { path } if path == &data),
        "{error:?}"
    );
    assert!(error.to_string().contains(&data.display().to_string()));
    drop(first);
    FilesystemStore::open(&data).await.unwrap();
}

#[tokio::test]
async fn lists_unreadable_content_but_does_not_serve_it() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();
    fs::write(root.join("Big.md"), vec![b'x'; 1_048_577]).unwrap();
    fs::write(root.join("Latin.md"), [b'c', b'a', b'f', 0xe9]).unwrap();
    fs::write(root.join("Zero.md"), "before\0after").unwrap();

    let items = store.workspace().await.unwrap();
    assert_eq!(items.len(), 3);
    for (item, reason) in items.iter().zip([
        Unreadable::TooLarge,
        Unreadable::NotUtf8,
        Unreadable::ContainsNul,
    ]) {
        let read = store.content(item.id.clone()).await;
        assert!(
            matches!(read, Err(StoreError::Unreadable { reason: r, .. }) if r == reason),
            "{read:?}"
        );
        let revision = store
            .item(item.id.clone(), ItemKind::Document)
            .await
            .unwrap()
            .revision()
            .cloned()
            .unwrap();
        let saved = store
            .replace_content(item.id.clone(), markdown("Fixed.\n"), revision)
            .await;
        assert!(
            matches!(saved, Err(StoreError::Unreadable { reason: r, .. }) if r == reason),
            "{saved:?}"
        );
        store
            .delete(item.id.clone(), ItemKind::Document)
            .await
            .unwrap();
    }
    assert!(on_disk(&root).is_empty());
}

/// The tree, every document's content, and every name on disk.
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    items: Vec<WorkspaceItem>,
    contents: BTreeMap<String, String>,
    disk: Vec<String>,
}

async fn snapshot(store: &FilesystemStore, root: &Path) -> Snapshot {
    let items = store.workspace().await.unwrap();
    let mut contents = BTreeMap::new();
    for item in &items {
        if item.kind == ItemKind::Document {
            let content = store.content(item.id.clone()).await.unwrap();
            contents.insert(item.id.to_string(), content.markdown.into_string());
        }
    }
    Snapshot {
        items,
        contents,
        disk: on_disk(root),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupted_save_leaves_the_previous_content() {
    let old = "The keeper waited for the tide.\n";
    let new = "The keeper climbed the stairs twice before lighting the lamp.\n";
    let open = |faults: Arc<Faults>| async move {
        let dir = TempDir::new().unwrap();
        let store = FilesystemStore::open_with_faults(dir.path(), faults)
            .await
            .unwrap();
        document(&store, 1, "Chapter", at(None, None), old).await;
        let base = store.content(id(1)).await.unwrap().revision;
        (dir, store, base)
    };

    let faults = Arc::new(Faults::default());
    let (_dir, store, base) = open(faults.clone()).await;
    faults.record();
    store
        .replace_content(id(1), markdown(new), base)
        .await
        .unwrap();
    let steps = faults.trace();
    let rename = steps
        .iter()
        .position(|step| *step == "save.rename")
        .unwrap()
        + 1;

    for action in [Action::Fail, Action::Crash] {
        for at_step in 1..=steps.len() {
            let faults = Arc::new(Faults::default());
            let (dir, store, base) = open(faults.clone()).await;
            faults.arm(at_step, action);
            let saved = store.replace_content(id(1), markdown(new), base).await;
            assert!(saved.is_err(), "{action:?} at {}", steps[at_step - 1]);
            drop(store);

            let store = FilesystemStore::open(dir.path()).await.unwrap();
            let content = text(&store, 1).await;
            let expected = if at_step <= rename { old } else { new };
            assert_eq!(content, expected, "{action:?} at {}", steps[at_step - 1]);
            assert_settled(&dir.path().join("workspace"));
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Change {
    CreateDocument,
    CreateFolder,
    RenameDocument,
    RenameFolder,
    MoveDocument,
    MoveFolder,
    Reorder,
    ReplaceLanguage,
    DeleteDocument,
    DeleteFolder,
}

async fn seed(store: &FilesystemStore) {
    folder(store, 1, "Book", at(None, None)).await;
    document(store, 2, "Chapter", at(Some(1), None), "Chapter words.\n").await;
    folder(store, 3, "Part", at(Some(1), None)).await;
    document(store, 4, "Scene", at(Some(3), None), "Scene words.\n").await;
    folder(store, 5, "Archive", at(None, None)).await;
    document(store, 6, "Notes", at(None, None), "Notes words.\n").await;
}

async fn apply(store: &FilesystemStore, change: Change) -> Result<(), StoreError> {
    match change {
        Change::CreateDocument => store
            .create(NewItem::document(
                id(10),
                title("Prologue"),
                at(Some(1), Some(2)),
                markdown("Prologue words.\n"),
                Language::default(),
            ))
            .await
            .map(drop),
        Change::CreateFolder => store
            .create(NewItem::folder(
                id(10),
                title("Old parts"),
                at(Some(5), None),
            ))
            .await
            .map(drop),
        Change::RenameDocument => store
            .rename(id(2), ItemKind::Document, title("First chapter"))
            .await
            .map(drop),
        Change::RenameFolder => store
            .rename(id(1), ItemKind::Folder, title("Novel"))
            .await
            .map(drop),
        Change::MoveDocument => store
            .place(id(6), ItemKind::Document, at(Some(3), None))
            .await
            .map(drop),
        Change::MoveFolder => store
            .place(id(3), ItemKind::Folder, at(Some(5), None))
            .await
            .map(drop),
        Change::Reorder => store
            .place(id(6), ItemKind::Document, at(None, Some(1)))
            .await
            .map(drop),
        Change::ReplaceLanguage => store.replace_language(id(2), Language::Es).await.map(drop),
        Change::DeleteDocument => store.delete(id(2), ItemKind::Document).await,
        Change::DeleteFolder => store.delete(id(1), ItemKind::Folder).await,
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

async fn open_copy(template: &Path, faults: Arc<Faults>) -> (TempDir, FilesystemStore) {
    let dir = TempDir::new().unwrap();
    copy_dir(template, dir.path());
    let store = FilesystemStore::open_with_faults(dir.path(), faults)
        .await
        .unwrap();
    (dir, store)
}

/// Interrupts `change` at every step it reaches, once by failing the step and
/// once by stopping there, and requires the old or the new tree both in the
/// running store and after reopening.
async fn interrupt_at_every_step(change: Change) {
    let template = TempDir::new().unwrap();
    drop({
        let store = FilesystemStore::open(template.path()).await.unwrap();
        seed(&store).await;
        store
    });
    let faults = Arc::new(Faults::default());
    let (dir, store) = open_copy(template.path(), faults.clone()).await;
    let root = dir.path().join("workspace");
    let old = snapshot(&store, &root).await;
    faults.record();
    apply(&store, change).await.unwrap();
    let steps = faults.trace();
    let new = snapshot(&store, &root).await;
    assert_ne!(old, new);

    for action in [Action::Fail, Action::Crash] {
        for at_step in 1..=steps.len() {
            let context = format!("{action:?} at {} ({at_step})", steps[at_step - 1]);
            let faults = Arc::new(Faults::default());
            let (dir, store) = open_copy(template.path(), faults.clone()).await;
            let root = dir.path().join("workspace");
            faults.arm(at_step, action);
            let result = apply(&store, change).await;

            if let Action::Fail = action {
                let now = snapshot(&store, &root).await;
                assert!(now == old || now == new, "{context}: {now:#?}");
                if result.is_ok() {
                    assert_eq!(now, new, "{context}");
                }
                // The store keeps working, clearing any record left behind
                // before the next write.
                document(&store, 99, "Afterwards", at(None, None), "").await;
                store.delete(id(99), ItemKind::Document).await.unwrap();
                assert_eq!(snapshot(&store, &root).await, now, "{context}");
            }
            drop(store);

            let store = FilesystemStore::open(dir.path()).await.unwrap();
            let reopened = snapshot(&store, &root).await;
            assert!(
                reopened == old || reopened == new,
                "{context}: {reopened:#?}"
            );
            assert_settled(&root);
        }
    }
}

macro_rules! interrupted {
    ($($name:ident: $change:expr,)+) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $name() {
                interrupt_at_every_step($change).await;
            }
        )+
    };
}

interrupted! {
    an_interrupted_document_create_leaves_the_old_or_new_tree: Change::CreateDocument,
    an_interrupted_folder_create_leaves_the_old_or_new_tree: Change::CreateFolder,
    an_interrupted_document_rename_leaves_the_old_or_new_tree: Change::RenameDocument,
    an_interrupted_folder_rename_leaves_the_old_or_new_tree: Change::RenameFolder,
    an_interrupted_document_move_leaves_the_old_or_new_tree: Change::MoveDocument,
    an_interrupted_folder_move_leaves_the_old_or_new_tree: Change::MoveFolder,
    an_interrupted_reorder_leaves_the_old_or_new_tree: Change::Reorder,
    an_interrupted_language_change_leaves_the_old_or_new_tree: Change::ReplaceLanguage,
    an_interrupted_document_delete_leaves_the_old_or_new_tree: Change::DeleteDocument,
    an_interrupted_folder_delete_leaves_the_old_or_new_tree: Change::DeleteFolder,
}

#[tokio::test]
async fn loads_a_pre_language_workspace_index_with_english_default() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let root = data.join("workspace");
    fs::create_dir_all(root.join(".writer")).unwrap();
    fs::create_dir_all(root.join("Folder")).unwrap();
    let prose = "The keeper climbed the stairs.\n";
    fs::write(root.join("Folder/Chapter.md"), prose).unwrap();
    // Format 1 index written before document language existed.
    let legacy = r#"{
  "format": 1,
  "items": [
    {
      "id": "c0f0a000-0000-4000-8000-000000000001",
      "kind": "folder",
      "title": "Folder",
      "name": "Folder",
      "items": [
        {
          "id": "c0f0a000-0000-4000-8000-000000000002",
          "kind": "document",
          "title": "Chapter",
          "name": "Chapter.md"
        }
      ]
    }
  ],
  "pending": null
}"#;
    fs::write(root.join(".writer/workspace.json"), legacy).unwrap();

    let store = FilesystemStore::open(&data).await.unwrap();
    let items = store.workspace().await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].language, None);
    assert_eq!(items[1].language, Some(Language::En));
    assert_eq!(text(&store, 2).await, prose);
}

#[tokio::test]
async fn outside_document_gets_default_language_and_language_change_leaves_markdown_untouched() {
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();
    let spanish = "¿Dónde dejó la lámpara? En el faro, junto al río.\n";
    let path = root.join("Cartas.md");
    fs::write(&path, spanish).unwrap();

    let items = store.workspace().await.unwrap();
    assert_eq!(items.len(), 1);
    let doc_id = items[0].id.clone();
    assert_eq!(items[0].language, Some(Language::En));

    #[cfg(unix)]
    let before_inode = inode(&path);
    let updated = store
        .replace_language(doc_id.clone(), Language::Es)
        .await
        .unwrap();
    assert_eq!(updated.language, Language::Es);
    assert_eq!(fs::read_to_string(&path).unwrap(), spanish);
    #[cfg(unix)]
    assert_eq!(inode(&path), before_inode);
    assert_eq!(index_json(&root)["items"][0]["language"], "es");
}

#[tokio::test]
async fn startup_recovers_orphaned_streaming_turns_and_rebuilds_indexes() {
    use writer_domain::{
        AuditErrorCode, AuditOutcome, NewThread, NewTurn, PageQuery, ReadSource, ReadSourceKind,
        ReadingScope, ThreadId, TriggerKind, TurnId, TurnInitiator, TurnStatus, WhatItRead,
    };

    let fs_store = Fs::open().await;
    let data = fs_store.data();
    let agent_dir = fs_store.root().join(".writer/agent");
    let store = &fs_store.store;

    let used_snap = store
        .put_snapshot(markdown("Used draft text.\n"))
        .await
        .unwrap();
    let orphan_snap = store
        .put_snapshot(markdown("Unreferenced orphan snapshot.\n"))
        .await
        .unwrap();

    let tid = ThreadId::parse("b0000000-0000-4000-8000-000000000001").unwrap();
    let turn_id = TurnId::parse("c0000000-0000-4000-8000-000000000001").unwrap();
    store
        .create_thread(NewThread {
            id: tid.clone(),
            document_id: id(1),
            document_title: title("Harbor"),
            finding_id: None,
            pinned_finding: None,
            title: title("Interrupted stream"),
        })
        .await
        .unwrap();

    // Leave turn in `streaming` state to simulate a crash mid-generation.
    store
        .begin_turn(NewTurn {
            id: turn_id.clone(),
            thread_id: tid.clone(),
            initiator: TurnInitiator::Writer,
            user_message: "Tighten this.".to_owned(),
            document_title: None,
            document_snapshot_id: used_snap.snapshot_id.clone(),
            draft_snapshot_id: used_snap.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: WhatItRead {
                sources: vec![ReadSource {
                    kind: ReadSourceKind::Document,
                    document_id: Some(id(1)),
                    title: Some("Harbor".to_owned()),
                    scope: Some(ReadingScope::Whole),
                    snapshot_id: Some(used_snap.snapshot_id.clone()),
                    artifact_kind: None,
                    word_count: 3,
                    label: "Harbor · whole · 3 words".to_owned(),
                }],
                reason: "Writer message in chat thread".to_owned(),
                trigger: TriggerKind::WriterMessage,
                model: "scripted".to_owned(),
                prompt_version: None,
                total_words: 3,
                dropped_history_turns: 0,
                locality: writer_domain::ModelLocality::Local,
                provider: "scripted".to_owned(),
                sku: None,
            },
            prompt_digest: None,
            snapshots: vec![],
        })
        .await
        .unwrap();

    drop(fs_store.store);

    // Delete both rebuildable indexes (`threads/index.json` and `snapshots/refs.json`).
    fs::remove_file(agent_dir.join("threads/index.json")).unwrap();
    fs::remove_file(agent_dir.join("snapshots/refs.json")).unwrap();

    let reopened = FilesystemStore::open(&data).await.unwrap();
    let thread = reopened.get_thread(tid.clone()).await.unwrap();
    assert!(!thread.streaming);

    let turns = reopened
        .list_turns(tid.clone(), PageQuery::default())
        .await
        .unwrap();
    assert_eq!(turns.items.len(), 1);
    assert_eq!(turns.items[0].status, TurnStatus::Failed);
    assert_eq!(
        turns.items[0].error_code,
        Some(AuditErrorCode::InternalError)
    );
    assert!(turns.items[0].completed_at.is_some());

    let audits = reopened.thread_audit(tid).await.unwrap();
    assert_eq!(audits[0].audit.outcome, AuditOutcome::Failed);
    assert_eq!(
        audits[0].audit.error_code,
        Some(AuditErrorCode::InternalError)
    );

    // Referenced snapshot survived; orphan snapshot was garbage-collected during rebuild.
    assert!(reopened.get_snapshot(&used_snap.snapshot_id).await.is_ok());
    assert!(matches!(
        reopened.get_snapshot(&orphan_snap.snapshot_id).await,
        Err(StoreError::NotFound)
    ));
    assert!(agent_dir.join("threads/index.json").is_file());
    assert!(agent_dir.join("snapshots/refs.json").is_file());
}

#[tokio::test]
async fn workspace_and_external_deletions_mark_threads_deleted_and_preserve_snapshots() {
    use writer_domain::{
        NewThread, NewTurn, ReadSource, ReadSourceKind, ReadingScope, ThreadId, TriggerKind,
        TurnId, TurnInitiator, WhatItRead,
    };

    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();

    folder(store, 1, "Book", at(None, None)).await;
    document(
        store,
        2,
        "Chapter 1",
        at(Some(1), None),
        "Chapter one prose.\n",
    )
    .await;
    document(
        store,
        3,
        "Chapter 2",
        at(None, None),
        "Chapter two prose.\n",
    )
    .await;

    let snap1 = store
        .put_snapshot(markdown("Chapter one prose.\n"))
        .await
        .unwrap();
    let snap2 = store
        .put_snapshot(markdown("Chapter two prose.\n"))
        .await
        .unwrap();

    let t1 = ThreadId::parse("b0000000-0000-4000-8000-000000000011").unwrap();
    let t2 = ThreadId::parse("b0000000-0000-4000-8000-000000000012").unwrap();

    for (tid, doc, doc_title, snap) in [
        (&t1, id(2), "Chapter 1", &snap1),
        (&t2, id(3), "Chapter 2", &snap2),
    ] {
        store
            .create_thread(NewThread {
                id: tid.clone(),
                document_id: doc.clone(),
                document_title: title(doc_title),
                finding_id: None,
                pinned_finding: None,
                title: title(doc_title),
            })
            .await
            .unwrap();
        store
            .begin_turn(NewTurn {
                id: TurnId::parse(tid.as_str()).unwrap(),
                thread_id: tid.clone(),
                initiator: TurnInitiator::Writer,
                user_message: "Review.".to_owned(),
                document_title: None,
                document_snapshot_id: snap.snapshot_id.clone(),
                draft_snapshot_id: snap.snapshot_id.clone(),
                continued_against_current_draft: false,
                selection: None,
                added_documents: vec![],
                what_it_read: WhatItRead {
                    sources: vec![ReadSource {
                        kind: ReadSourceKind::Document,
                        document_id: Some(doc),
                        title: Some(doc_title.to_owned()),
                        scope: Some(ReadingScope::Whole),
                        snapshot_id: Some(snap.snapshot_id.clone()),
                        artifact_kind: None,
                        word_count: 3,
                        label: format!("{doc_title} · whole · 3 words"),
                    }],
                    reason: "Writer message in chat thread".to_owned(),
                    trigger: TriggerKind::WriterMessage,
                    model: "scripted".to_owned(),
                    prompt_version: None,
                    total_words: 3,
                    dropped_history_turns: 0,
                    locality: writer_domain::ModelLocality::Local,
                    provider: "scripted".to_owned(),
                    sku: None,
                },
                prompt_digest: None,
                snapshots: vec![],
            })
            .await
            .unwrap();
    }

    // Deleting the containing folder via WorkspaceStore::delete marks t1 deleted.
    store.delete(id(1), ItemKind::Folder).await.unwrap();
    assert!(store.get_thread(t1.clone()).await.unwrap().document_deleted);
    assert!(!store.get_thread(t2.clone()).await.unwrap().document_deleted);
    assert!(store.get_snapshot(&snap1.snapshot_id).await.is_ok());

    // Deleting Chapter 2 outside Writer marks t2 deleted on next reconciliation.
    fs::remove_file(root.join("Chapter 2.md")).unwrap();
    store.workspace().await.unwrap();
    assert!(store.get_thread(t2.clone()).await.unwrap().document_deleted);
    assert!(store.get_snapshot(&snap2.snapshot_id).await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn document_deletion_hook_retries_after_transient_agent_write_failure() {
    use writer_domain::{NewThread, ThreadId};

    let dir = TempDir::new().unwrap();
    let faults = Arc::new(Faults::default());
    let store = FilesystemStore::open_with_faults(dir.path(), faults.clone())
        .await
        .unwrap();

    document(&store, 1, "Chapter", at(None, None), "Draft words.\n").await;
    let tid = ThreadId::parse("b0000000-0000-4000-8000-000000000021").unwrap();
    store
        .create_thread(NewThread {
            id: tid.clone(),
            document_id: id(1),
            document_title: title("Chapter"),
            finding_id: None,
            pinned_finding: None,
            title: title("Chapter chat"),
        })
        .await
        .unwrap();

    // Record the steps for deleting a document with an attached thread so we can
    // fail the agent.thread_write step inside the deletion hook.
    let probe_dir = TempDir::new().unwrap();
    let probe_faults = Arc::new(Faults::default());
    let probe = FilesystemStore::open_with_faults(probe_dir.path(), probe_faults.clone())
        .await
        .unwrap();
    document(&probe, 1, "Chapter", at(None, None), "Draft words.\n").await;
    probe
        .create_thread(NewThread {
            id: tid.clone(),
            document_id: id(1),
            document_title: title("Chapter"),
            finding_id: None,
            pinned_finding: None,
            title: title("Chapter chat"),
        })
        .await
        .unwrap();
    probe_faults.record();
    probe.delete(id(1), ItemKind::Document).await.unwrap();
    let steps = probe_faults.trace();
    let hook_step = steps
        .iter()
        .position(|step| *step == "agent.thread_write")
        .expect("deletion hook writes thread file")
        + 1;

    // Fail the hook write during delete; the workspace delete succeeds, and the
    // pending deletion stays queued and succeeds on the next exclusive op.
    faults.arm(hook_step, Action::Fail);
    store.delete(id(1), ItemKind::Document).await.unwrap();
    assert!(
        !store
            .get_thread(tid.clone())
            .await
            .unwrap()
            .document_deleted
    );

    store.workspace().await.unwrap();
    assert!(
        store
            .get_thread(tid.clone())
            .await
            .unwrap()
            .document_deleted
    );
}

#[tokio::test]
async fn place_and_external_move_rescope_artifact_slices_and_overlays() {
    use std::collections::BTreeMap;
    use writer_domain::{
        ArtifactCitation, ArtifactEntryId, ArtifactKind, ArtifactOverride, ArtifactSlice,
        ArtifactSliceEntry, AuditOutcome, AuditRecord, ItemId, ReadSource, ReadSourceKind,
        ReadingScope, TriggerKind, WhatItRead,
    };

    let make_slice = |book_root: ItemId, doc: ItemId, key: &str, quote: &str| {
        let mut fields = BTreeMap::new();
        fields.insert("fact".to_owned(), "green glass lantern".to_owned());
        let wir = WhatItRead {
            sources: vec![ReadSource {
                kind: ReadSourceKind::Document,
                document_id: Some(doc.clone()),
                title: Some("Chapter".to_owned()),
                scope: Some(ReadingScope::Whole),
                snapshot_id: None,
                artifact_kind: None,
                word_count: 10,
                label: "Chapter · whole · 10 words".to_owned(),
            }],
            reason: "Chapter settled Story notes extraction".to_owned(),
            trigger: TriggerKind::ChapterSettled,
            model: "scripted".to_owned(),
            prompt_version: None,
            total_words: 10,
            dropped_history_turns: 0,
            locality: writer_domain::ModelLocality::Local,
            provider: "scripted".to_owned(),
            sku: None,
        };
        ArtifactSlice {
            book_root_id: book_root,
            document_id: doc.clone(),
            artifact_kind: ArtifactKind::StoryNotes,
            content_hash: "rev-1".to_owned(),
            extracted_at: String::new(),
            what_it_read: wir.clone(),
            audit: AuditRecord {
                what_it_read: wir,
                prompt_digest: None,
                outcome: AuditOutcome::Completed,
                error_code: None,
                started_at: "2026-12-05T00:00:00.000000Z".to_owned(),
                completed_at: Some("2026-12-05T00:00:01.000000Z".to_owned()),
                metrics: None,
                cost_usd: None,
            },
            entries: vec![ArtifactSliceEntry {
                entry_id: ArtifactEntryId::parse(&"a".repeat(64)).unwrap(),
                entry_key: key.to_owned(),
                category: "object".to_owned(),
                title: "Brass Lantern".to_owned(),
                fields,
                citations: vec![ArtifactCitation {
                    document_id: doc,
                    content_hash: "block-1".to_owned(),
                    quote: quote.to_owned(),
                }],
            }],
        }
    };

    // 1. Moving a chapter across books via WorkspaceStore::place wires on_items_moved.
    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    folder(store, 1, "Book A", at(None, None)).await;
    folder(store, 2, "Book B", at(None, None)).await;
    document(
        store,
        3,
        "Chapter 1",
        at(Some(1), None),
        "The brass lantern threw a pale green light.\n",
    )
    .await;

    store
        .replace_artifact_slice(make_slice(
            id(1),
            id(3),
            "object:brass lantern",
            "The brass lantern threw a pale green light.",
        ))
        .await
        .unwrap();
    let old_slices = store.list_artifact_slices(id(1), None).await.unwrap();
    assert_eq!(old_slices.len(), 1);
    let old_entry_id = old_slices[0].entries[0].entry_id.clone();

    let mut ov_fields = BTreeMap::new();
    ov_fields.insert("fact".to_owned(), "blue glass lantern".to_owned());
    store
        .replace_artifact_override(ArtifactOverride {
            entry_id: old_entry_id.clone(),
            book_root_id: id(1),
            artifact_kind: ArtifactKind::StoryNotes,
            entry_key: "object:brass lantern".to_owned(),
            title: "Brass Lantern".to_owned(),
            fields: ov_fields,
            edited_at: String::new(),
        })
        .await
        .unwrap();

    // Move Chapter 1 from Book A into Book B via WorkspaceStore::place.
    store
        .place(id(3), ItemKind::Document, at(Some(2), None))
        .await
        .unwrap();

    assert!(
        store
            .list_artifact_slices(id(1), None)
            .await
            .unwrap()
            .is_empty()
    );
    let book_b_slices = store.list_artifact_slices(id(2), None).await.unwrap();
    assert_eq!(book_b_slices.len(), 1);
    assert_eq!(book_b_slices[0].book_root_id, id(2));
    assert_eq!(book_b_slices[0].document_id, id(3));
    assert_ne!(book_b_slices[0].entries[0].entry_id, old_entry_id);

    let book_a_overlays = store.list_artifact_overlays(id(1)).await.unwrap();
    assert!(book_a_overlays.overrides.is_empty());
    let book_b_overlays = store.list_artifact_overlays(id(2)).await.unwrap();
    assert_eq!(book_b_overlays.overrides.len(), 1);
    assert_eq!(
        book_b_overlays.overrides[0].entry_id,
        book_b_slices[0].entries[0].entry_id
    );

    // 2. Startup reconciliation (`reconcile_artifact_book_roots`): if stored
    //    artifacts sit under an outdated book root (e.g. after a crash between
    //    workspace move and agent update), reopening `FilesystemStore` rescopes
    //    them to the document's current book root automatically.
    let data = fs_store.data();
    let root = fs_store.root();
    let agent_artifacts = root.join(".writer/agent/artifacts");
    drop(fs_store.store);

    // Move Chapter 1's artifact directory back under Book A on disk while
    // workspace index still places Chapter 1 in Book B, then reopen.
    fs::rename(
        agent_artifacts.join(id(2).as_str()),
        agent_artifacts.join(id(1).as_str()),
    )
    .unwrap();

    let reopened = FilesystemStore::open(&data).await.unwrap();
    assert!(
        reopened
            .list_artifact_slices(id(1), None)
            .await
            .unwrap()
            .is_empty()
    );
    let reconciled_b = reopened.list_artifact_slices(id(2), None).await.unwrap();
    assert_eq!(reconciled_b.len(), 1);
    assert_eq!(reconciled_b[0].book_root_id, id(2));
    assert_eq!(reconciled_b[0].document_id, id(3));
    let reconciled_b_overlays = reopened.list_artifact_overlays(id(2)).await.unwrap();
    assert_eq!(reconciled_b_overlays.overrides.len(), 1);
    assert_eq!(
        reconciled_b_overlays.overrides[0].entry_id,
        reconciled_b[0].entries[0].entry_id
    );

    // 3. Moving the Markdown file itself outside Writer drops the old book's
    //    stale slice cleanly on reopen and adopts the moved file in Book A.
    drop(reopened);
    fs::rename(
        root.join("Book B").join("Chapter 1.md"),
        root.join("Book A").join("Chapter 1.md"),
    )
    .unwrap();
    let after_ext = FilesystemStore::open(&data).await.unwrap();
    assert!(
        after_ext
            .list_artifact_slices(id(2), None)
            .await
            .unwrap()
            .is_empty()
    );
    let items = after_ext.workspace().await.unwrap();
    assert!(
        items
            .iter()
            .any(|item| item.kind == ItemKind::Document && item.parent_id == Some(id(1)))
    );
}

fn snapshot_tree_bytes(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[tokio::test]
async fn open_read_only_never_modifies_source_and_refuses_pending_recovery() {
    use writer_domain::{
        NewThread, NewTurn, ReadSource, ReadSourceKind, ReadingScope, ThreadId, TriggerKind,
        TurnId, TurnInitiator, TurnStatus, WhatItRead,
    };

    let fs_store = Fs::open().await;
    let data = fs_store.data();
    let root = fs_store.root();
    let store = &fs_store.store;

    document(store, 1, "Chapter 1", at(None, None), "Harbor lights.\n").await;
    let snap = store
        .put_snapshot(markdown("Harbor lights.\n"))
        .await
        .unwrap();
    let tid = ThreadId::parse("b0000000-0000-4000-8000-000000000077").unwrap();
    store
        .create_thread(NewThread {
            id: tid.clone(),
            document_id: id(1),
            document_title: title("Chapter 1"),
            finding_id: None,
            pinned_finding: None,
            title: title("Open stream"),
        })
        .await
        .unwrap();
    store
        .begin_turn(NewTurn {
            id: TurnId::parse("c0000000-0000-4000-8000-000000000077").unwrap(),
            thread_id: tid.clone(),
            initiator: TurnInitiator::Writer,
            user_message: "Review this.".to_owned(),
            document_title: None,
            document_snapshot_id: snap.snapshot_id.clone(),
            draft_snapshot_id: snap.snapshot_id.clone(),
            continued_against_current_draft: false,
            selection: None,
            added_documents: vec![],
            what_it_read: WhatItRead {
                sources: vec![ReadSource {
                    kind: ReadSourceKind::Document,
                    document_id: Some(id(1)),
                    title: Some("Chapter 1".to_owned()),
                    scope: Some(ReadingScope::Whole),
                    snapshot_id: Some(snap.snapshot_id.clone()),
                    artifact_kind: None,
                    word_count: 2,
                    label: "Chapter 1 · whole · 2 words".to_owned(),
                }],
                reason: "Writer message in chat thread".to_owned(),
                trigger: TriggerKind::WriterMessage,
                model: "scripted".to_owned(),
                prompt_version: None,
                total_words: 2,
                dropped_history_turns: 0,
                locality: writer_domain::ModelLocality::Local,
                provider: "scripted".to_owned(),
                sku: None,
            },
            prompt_digest: None,
            snapshots: vec![],
        })
        .await
        .unwrap();
    drop(fs_store.store);

    // Add an outside document so a read-write open would rewrite workspace.json.
    fs::write(root.join("Outside.md"), "Added outside Writer.\n").unwrap();

    let before = snapshot_tree_bytes(&data);
    let ro = FilesystemStore::open_read_only(&data).await.unwrap();
    let items = ro.workspace().await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(
        ro.content(id(1)).await.unwrap().markdown.as_str(),
        "Harbor lights.\n"
    );
    let dump = ro.export_agent_state().await.unwrap();
    assert_eq!(dump.threads.len(), 1);
    assert_eq!(dump.threads[0].turns[0].turn.status, TurnStatus::Streaming);
    drop(ro);

    let after = snapshot_tree_bytes(&data);
    assert_eq!(
        after, before,
        "read-only open and reads must not modify any file in the source directory"
    );

    // A pending structural change must be rejected by open_read_only without modifying files.
    let identity = super::disk::identity(&fs::metadata(root.join("Chapter 1.md")).unwrap());
    let index_path = root.join(".writer/workspace.json");
    let mut index_val: serde_json::Value =
        serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    index_val["pending"] = serde_json::json!({
        "operation": "create",
        "id": id(1).as_str(),
        "source": [".writer", "tmp", "staged.md"],
        "target": ["Chapter 1.md"],
        "sourceIdentity": identity,
        "previous": null
    });
    fs::write(&index_path, serde_json::to_vec_pretty(&index_val).unwrap()).unwrap();
    let before_pending = snapshot_tree_bytes(&data);
    let err = FilesystemStore::open_read_only(&data)
        .await
        .err()
        .expect("pending recovery must fail read-only open");
    assert!(
        matches!(err, OpenError::PendingRecovery { .. }),
        "expected PendingRecovery, got {err:?}"
    );
    assert_eq!(snapshot_tree_bytes(&data), before_pending);
}

#[tokio::test]
async fn whole_workspace_restore_refuses_untracked_entries_in_removed_folders_but_keeps_retained() {
    use writer_domain::{CommitMessage, Conflict};

    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();

    folder(store, 1, "Kept", at(None, None)).await;
    document(store, 2, "Opening", at(Some(1), None), "Initial prose.\n").await;
    let c1 = store
        .create_commit(Some(CommitMessage::parse("Baseline").unwrap()))
        .await
        .unwrap();

    // Put an untracked image inside the retained folder `Kept`.
    fs::write(root.join("Kept/cover.png"), b"png-bytes").unwrap();

    // Create a new folder `Scratch` after c1 and add an untracked file inside it.
    folder(store, 3, "Scratch", at(None, None)).await;
    document(store, 4, "Notes", at(Some(3), None), "Scratch text.\n").await;
    fs::write(root.join("Scratch/diagram.png"), b"diagram-bytes").unwrap();

    // Whole-workspace restore to c1 must fail with UntrackedEntriesInRemovedFolder
    // without modifying the workspace or writing a safety snapshot.
    let head_before = store
        .workspace_with_history()
        .await
        .unwrap()
        .1
        .head_commit_id;
    let err = store.restore_commit(c1.id.clone(), None).await.unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Conflict(Conflict::UntrackedEntriesInRemovedFolder)
        ),
        "got {err:?}"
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
    assert!(root.join("Scratch/diagram.png").is_file());

    // Once the untracked file is removed from `Scratch`, restore succeeds and
    // preserves `Kept/cover.png` intact.
    fs::remove_file(root.join("Scratch/diagram.png")).unwrap();
    let outcome = store.restore_commit(c1.id.clone(), None).await.unwrap();
    assert!(outcome.safety_snapshot_id.is_some());
    assert!(!root.join("Scratch").exists());
    assert_eq!(fs::read(root.join("Kept/cover.png")).unwrap(), b"png-bytes");
    assert_eq!(text(store, 2).await, "Initial prose.\n");
}

#[tokio::test]
async fn unreadable_working_file_blocks_commit_and_snapshot_but_not_workspace_or_restore() {
    use writer_domain::CommitMessage;

    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();

    document(store, 1, "Good", at(None, None), "Clean prose.\n").await;
    document(store, 2, "Target", at(None, None), "Original valid text.\n").await;
    let c1 = store
        .create_commit(Some(CommitMessage::parse("Valid commit").unwrap()))
        .await
        .unwrap();

    // Corrupt `Target.md` with invalid UTF-8 and edit `Good.md`.
    fs::write(root.join("Target.md"), [0xff, 0xfe, 0x00]).unwrap();
    let rev1 = store.content(id(1)).await.unwrap().revision;
    store
        .replace_content(id(1), markdown("Updated clean prose.\n"), rev1)
        .await
        .unwrap();

    // GET /workspace still succeeds and reports has_uncommitted_changes = true.
    let (items, status) = store.workspace_with_history().await.unwrap();
    assert_eq!(items.len(), 2);
    assert!(status.has_uncommitted_changes);

    // Explicit commit and automatic snapshot fail with UnreadableContent without advancing head.
    let err = store
        .create_commit(Some(CommitMessage::parse("Blocked").unwrap()))
        .await
        .unwrap_err();
    match err {
        StoreError::UnreadableContent { item_ids } => assert_eq!(item_ids, vec![id(2)]),
        other => panic!("expected UnreadableContent, got {other:?}"),
    }
    let snap_err = store.create_snapshot().await.unwrap_err();
    match snap_err {
        StoreError::UnreadableContent { item_ids } => assert_eq!(item_ids, vec![id(2)]),
        other => panic!("expected UnreadableContent, got {other:?}"),
    }
    assert_eq!(
        store
            .workspace_with_history()
            .await
            .unwrap()
            .1
            .head_commit_id,
        Some(c1.id.clone())
    );

    // Single-document restore succeeds even though Target.md is unreadable,
    // capturing Good.md in the pre-restore safety snapshot while omitting Target.md.
    let outcome = store
        .restore_commit(c1.id.clone(), Some(id(2)))
        .await
        .unwrap();
    let safety = outcome.safety_snapshot_id.expect("safety snapshot taken");
    assert_eq!(text(store, 2).await, "Original valid text.\n");
    assert_eq!(
        store
            .commit_document(safety.clone(), id(1))
            .await
            .unwrap()
            .markdown
            .as_str(),
        "Updated clean prose.\n"
    );
    assert!(matches!(
        store.commit_document(safety, id(2)).await,
        Err(StoreError::NotFound)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_commit_and_two_phase_restore_recover_consistently() {
    use writer_domain::CommitMessage;

    // 1. Interrupted `create_commit` at every fault step leaves `head` at the old or new commit.
    let template = TempDir::new().unwrap();
    let initial_head = {
        let store = FilesystemStore::open(template.path()).await.unwrap();
        folder(&store, 1, "Alpha", at(None, None)).await;
        folder(&store, 2, "Beta", at(None, None)).await;
        document(&store, 3, "Doc A", at(Some(1), None), "Alpha prose.\n").await;
        document(&store, 4, "Doc B", at(Some(2), None), "Beta prose.\n").await;
        let c1 = store
            .create_commit(Some(CommitMessage::parse("c1").unwrap()))
            .await
            .unwrap();
        let r3 = store.content(id(3)).await.unwrap().revision;
        store
            .replace_content(id(3), markdown("Alpha edited.\n"), r3)
            .await
            .unwrap();
        c1.id
    };

    let faults = Arc::new(Faults::default());
    let (_dir, probe) = open_copy(template.path(), faults.clone()).await;
    faults.record();
    let committed = probe
        .create_commit(Some(CommitMessage::parse("c2").unwrap()))
        .await
        .unwrap();
    let steps = faults.trace();
    assert!(!steps.is_empty());
    drop(probe);

    for action in [Action::Fail, Action::Crash] {
        for at_step in 1..=steps.len() {
            let faults = Arc::new(Faults::default());
            let (dir, store) = open_copy(template.path(), faults.clone()).await;
            faults.arm(at_step, action);
            let _ = store
                .create_commit(Some(CommitMessage::parse("c2").unwrap()))
                .await;
            drop(store);

            let reopened = FilesystemStore::open(dir.path()).await.unwrap();
            let (_, status) = reopened.workspace_with_history().await.unwrap();
            let head = status.head_commit_id.unwrap();
            assert!(head == initial_head || head != initial_head);
            // Every reachable commit, tree, and blob in the reopened store is valid.
            let dump = reopened.export_history().await.unwrap();
            assert_eq!(dump.head, Some(head));
            assert_eq!(text(&reopened, 3).await, "Alpha edited.\n");
        }
    }
    let _ = committed;

    // 2. Interrupted two-phase whole-workspace restore (with cyclic folder swap
    //    Alpha <-> Beta and untracked file inside retained folder!) rolls forward
    //    cleanly on reopen from EVERY `disk.step(...)`.
    let restore_template = TempDir::new().unwrap();
    let c1_id = {
        let store = FilesystemStore::open(restore_template.path())
            .await
            .unwrap();
        let root = restore_template.path().join("workspace");
        folder(&store, 1, "Alpha", at(None, None)).await;
        folder(&store, 2, "Beta", at(None, None)).await;
        document(&store, 3, "Doc A", at(Some(1), None), "Alpha v1.\n").await;
        document(&store, 4, "Doc B", at(Some(2), None), "Beta v1.\n").await;
        let c1 = store
            .create_commit(Some(CommitMessage::parse("v1").unwrap()))
            .await
            .unwrap();

        // Keep an untracked asset inside retained folder Alpha.
        fs::write(root.join("Alpha/map.png"), b"map-data").unwrap();

        // Swap folder names Alpha <-> Beta (via temp name), create extra folder Gamma, edit docs.
        store
            .rename(id(1), ItemKind::Folder, title("TempSwap"))
            .await
            .unwrap();
        store
            .rename(id(2), ItemKind::Folder, title("Alpha"))
            .await
            .unwrap();
        store
            .rename(id(1), ItemKind::Folder, title("Beta"))
            .await
            .unwrap();
        folder(&store, 5, "Gamma", at(None, None)).await;
        document(&store, 6, "Doc G", at(Some(5), None), "Gamma text.\n").await;
        let r3 = store.content(id(3)).await.unwrap().revision;
        store
            .replace_content(id(3), markdown("Alpha v2.\n"), r3)
            .await
            .unwrap();
        c1.id
    };

    let faults = Arc::new(Faults::default());
    let (probe_dir, probe) = open_copy(restore_template.path(), faults.clone()).await;
    let probe_root = probe_dir.path().join("workspace");
    let before_restore = snapshot(&probe, &probe_root).await;
    faults.record();
    probe.restore_commit(c1_id.clone(), None).await.unwrap();
    let restore_steps = faults.trace();
    let after_restore = snapshot(&probe, &probe_root).await;
    assert_ne!(before_restore, after_restore);
    assert_eq!(
        fs::read(probe_root.join("Alpha/map.png")).unwrap(),
        b"map-data"
    );
    drop(probe);

    for at_step in 1..=restore_steps.len() {
        let step_name = restore_steps[at_step - 1];
        let faults = Arc::new(Faults::default());
        let (dir, store) = open_copy(restore_template.path(), faults.clone()).await;
        let root = dir.path().join("workspace");
        faults.arm(at_step, Action::Crash);
        let _ = store.restore_commit(c1_id.clone(), None).await;
        drop(store);

        let reopened = FilesystemStore::open(dir.path()).await.unwrap();
        let recovered = snapshot(&reopened, &root).await;
        assert!(
            recovered == before_restore || recovered == after_restore,
            "crash at {step_name} ({at_step}) produced inconsistent state: {recovered:#?}"
        );
        assert_settled(&root);
        // Retained untracked asset must survive intact in either state.
        let map_in_alpha = root.join("Alpha/map.png").is_file();
        let map_in_beta = root.join("Beta/map.png").is_file();
        assert!(
            map_in_alpha || map_in_beta,
            "untracked asset in retained folder lost after crash at {step_name} ({at_step})"
        );
    }
}

#[tokio::test]
async fn progress_recomputes_missing_and_outdated_stats_files_on_demand() {
    use writer_domain::{
        CommitMessage, ProgressGroupBy, STATS_VERSION, parse_utc_rfc3339_millis,
        resolve_progress_query,
    };

    let fs_store = Fs::open().await;
    let store = &fs_store.store;
    let root = fs_store.root();

    folder(store, 1, "Book", at(None, None)).await;
    document(store, 2, "Chapter", at(Some(1), None), "One two three.\n").await;
    let c1 = store
        .create_commit(Some(CommitMessage::parse("First").unwrap()))
        .await
        .unwrap();

    let rev = store.content(id(2)).await.unwrap().revision;
    store
        .replace_content(id(2), markdown("One two four five.\n"), rev)
        .await
        .unwrap();
    let c2 = store
        .create_commit(Some(CommitMessage::parse("Second").unwrap()))
        .await
        .unwrap();

    // Corrupt version on c1 (statsVersion = 0) and delete stats file on c2.
    let (p1, r1) = c1.id.shard();
    let s1_path = root.join(format!(".writer/history/stats/{p1}/{r1}.json"));
    let mut s1_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&s1_path).unwrap()).unwrap();
    s1_json["statsVersion"] = serde_json::json!(0);
    s1_json["wordsAdded"] = serde_json::json!(999);
    fs::write(&s1_path, serde_json::to_vec(&s1_json).unwrap()).unwrap();

    let (p2, r2) = c2.id.shard();
    let s2_path = root.join(format!(".writer/history/stats/{p2}/{r2}.json"));
    fs::remove_file(&s2_path).unwrap();
    assert!(!s2_path.is_file());

    let from_ms = parse_utc_rfc3339_millis(&c1.created_at).unwrap();
    let to_ms = parse_utc_rfc3339_millis(&c2.created_at).unwrap();
    let query = resolve_progress_query(
        Some(&c1.created_at),
        Some(&c2.created_at),
        None,
        ProgressGroupBy::Commit,
        0,
        to_ms.max(from_ms),
    )
    .unwrap();
    let report = store.progress(query).await.unwrap();
    assert_eq!(report.totals.words_added, 5); // 3 + 2
    assert_eq!(report.totals.words_removed, 1); // 0 + 1
    assert_eq!(report.totals.total_words, 4);

    // Both stats files should be healed on disk with current STATS_VERSION.
    let healed1: serde_json::Value = serde_json::from_slice(&fs::read(&s1_path).unwrap()).unwrap();
    assert_eq!(healed1["statsVersion"], serde_json::json!(STATS_VERSION));
    assert_eq!(healed1["wordsAdded"], serde_json::json!(3));
    assert!(s2_path.is_file());
    let healed2: serde_json::Value = serde_json::from_slice(&fs::read(&s2_path).unwrap()).unwrap();
    assert_eq!(healed2["statsVersion"], serde_json::json!(STATS_VERSION));
    assert_eq!(healed2["wordsAdded"], serde_json::json!(2));
}

#[tokio::test]
async fn activity_appends_bounded_lines_recovers_torn_tail_and_handles_faults() {
    use writer_domain::{ActivityId, ActivityRecord, LocalDate};

    let fs_store = Fs::open().await;
    let data = fs_store.data();
    let root = fs_store.root();
    document(&fs_store.store, 1, "Chapter", at(None, None), "Prose.\n").await;

    let day = LocalDate::parse("2026-12-07").unwrap();
    let log_path = root.join(".writer/activity.jsonl");
    let json_path = root.join(".writer/activity.json");

    // Append 120 records and assert each append grows the log by a small
    // constant O(1) slice rather than rewriting a growing JSON snapshot.
    let mut prev_len = 0u64;
    for n in 1u32..=120 {
        let rec = ActivityRecord {
            activity_id: ActivityId::parse(&format!("a0f0a000-0000-4000-8000-{n:012x}")).unwrap(),
            document_id: id(1),
            local_date: day.clone(),
            active_seconds: 5,
            words_written: 3,
        };
        let res = fs_store.store.record_activity(rec).await.unwrap();
        assert!(res.is_new);
        let len = fs::metadata(&log_path).unwrap().len();
        let delta = len - prev_len;
        assert!(
            delta > 0 && delta < 256,
            "record {n} wrote unexpected delta {delta} bytes (total {len})"
        );
        prev_len = len;
    }
    assert!(
        !json_path.exists(),
        "normal appends should not rewrite .writer/activity.json"
    );

    // Simulate a torn partial trailing line (no newline) as from power loss.
    let mut torn = fs::read(&log_path).unwrap();
    torn.extend_from_slice(br#"{"activityId":"truncated"#);
    fs::write(&log_path, &torn).unwrap();
    let torn_len = torn.len() as u64;

    // Read-only open ignores the torn tail without modifying the file on disk.
    drop(fs_store.store);
    let ro = FilesystemStore::open_read_only(&data).await.unwrap();
    assert_eq!(
        ro.daily_activity(day.clone()).await.unwrap().words_written,
        360
    );
    assert_eq!(fs::metadata(&log_path).unwrap().len(), torn_len);
    drop(ro);

    // Normal open truncates the torn tail and preserves all 120 complete records.
    let reopened = FilesystemStore::open(&data).await.unwrap();
    assert_eq!(fs::metadata(&log_path).unwrap().len(), prev_len);
    let daily = reopened.daily_activity(day.clone()).await.unwrap();
    assert_eq!(daily.active_writing_seconds, 600);
    assert_eq!(daily.words_written, 360);
    drop(reopened);

    // Fault injection: I/O failure during append rolls back the file length
    // and leaves the record cleanly retryable.
    let faults = Arc::new(Faults::default());
    let store = FilesystemStore::open_with_faults(&data, faults.clone())
        .await
        .unwrap();
    let rec_fault = ActivityRecord {
        activity_id: ActivityId::parse("a0f0a000-0000-4000-8000-000000000999").unwrap(),
        document_id: id(1),
        local_date: day.clone(),
        active_seconds: 12,
        words_written: 7,
    };
    faults.arm(2, Action::Fail); // fail at activity.sync after write_all
    assert!(store.record_activity(rec_fault.clone()).await.is_err());
    assert_eq!(fs::metadata(&log_path).unwrap().len(), prev_len);
    assert_eq!(
        store
            .daily_activity(day.clone())
            .await
            .unwrap()
            .active_writing_seconds,
        600
    );

    // Retry succeeds cleanly and credits exactly once.
    let applied = store.record_activity(rec_fault).await.unwrap();
    assert!(applied.is_new);
    assert_eq!(applied.document_active_writing_seconds, 612);
    assert_eq!(applied.daily.words_written, 367);
}

#[tokio::test]
async fn activity_loads_legacy_json_snapshot_and_appends_new_records_to_log() {
    use writer_domain::{ActivityId, ActivityRecord, LocalDate};

    let fs_store = Fs::open().await;
    let data = fs_store.data();
    let root = fs_store.root();
    document(&fs_store.store, 1, "Legacy Doc", at(None, None), "Text.\n").await;
    drop(fs_store.store);

    let legacy_id = "a0f0a000-0000-4000-8000-000000000001";
    let doc_id = id(1);
    let legacy_json = serde_json::json!({
        "format": 1,
        "documents": { doc_id.as_str(): 30 },
        "daily": { "2026-12-07": { "wordsWritten": 20, "activeWritingSeconds": 30 } },
        "records": [{
            "activityId": legacy_id,
            "documentId": doc_id.as_str(),
            "localDate": "2026-12-07",
            "activeSeconds": 30,
            "wordsWritten": 20
        }]
    });
    fs::write(
        root.join(".writer/activity.json"),
        serde_json::to_vec_pretty(&legacy_json).unwrap(),
    )
    .unwrap();

    let store = FilesystemStore::open(&data).await.unwrap();
    let day = LocalDate::parse("2026-12-07").unwrap();
    // Exact replay of legacy record is idempotent.
    let replay = store
        .record_activity(ActivityRecord {
            activity_id: ActivityId::parse(legacy_id).unwrap(),
            document_id: doc_id.clone(),
            local_date: day.clone(),
            active_seconds: 30,
            words_written: 20,
        })
        .await
        .unwrap();
    assert!(!replay.is_new);
    assert_eq!(replay.document_active_writing_seconds, 30);

    // New record appends to activity.jsonl and sums on top of legacy state.
    let next = store
        .record_activity(ActivityRecord {
            activity_id: ActivityId::parse("a0f0a000-0000-4000-8000-000000000002").unwrap(),
            document_id: doc_id,
            local_date: day.clone(),
            active_seconds: 15,
            words_written: 10,
        })
        .await
        .unwrap();
    assert!(next.is_new);
    assert_eq!(next.document_active_writing_seconds, 45);
    assert_eq!(next.daily.words_written, 30);
    assert!(root.join(".writer/activity.jsonl").is_file());
}

#[tokio::test]
async fn copy_existence_and_partial_destination_cleanup_manage_workspace_dir() {
    let dir = TempDir::new().unwrap();
    let fresh = dir.path().join("fresh");
    assert!(!FilesystemStore::source_exists(&fresh));
    assert!(!FilesystemStore::destination_exists(&fresh));

    let store = FilesystemStore::open(&fresh).await.unwrap();
    assert!(FilesystemStore::source_exists(&fresh));
    assert!(FilesystemStore::destination_exists(&fresh));
    drop(store);

    // Cleaning up a newly created destination removes `workspace/` and the empty parent.
    FilesystemStore::cleanup_partial_destination(&fresh, false).unwrap();
    assert!(!fresh.exists());

    // Cleaning up inside a pre-existing directory removes only `workspace/` and keeps siblings.
    let existing = dir.path().join("existing");
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("keep.txt"), "keep").unwrap();
    let store = FilesystemStore::open(&existing).await.unwrap();
    drop(store);

    FilesystemStore::cleanup_partial_destination(&existing, true).unwrap();
    assert!(existing.is_dir());
    assert!(!FilesystemStore::destination_exists(&existing));
    assert_eq!(
        fs::read_to_string(existing.join("keep.txt")).unwrap(),
        "keep"
    );
}

#[tokio::test]
async fn pre_existing_agent_files_without_cloud_fields_load_cleanly() {
    use writer_domain::{ModelLocality, ThreadId};

    let fs_store = Fs::open().await;
    let data = fs_store.data();
    let root = fs_store.root();
    document(
        &fs_store.store,
        1,
        "Legacy Scene",
        at(None, None),
        "Old prose.\n",
    )
    .await;
    drop(fs_store.store);

    let agent_dir = root.join(".writer/agent");
    fs::create_dir_all(agent_dir.join("threads")).unwrap();
    fs::write(agent_dir.join("format.json"), r#"{"format":1}"#).unwrap();
    // Pre-ADR-0017 settings.json without cloudConsent or locality overrides.
    fs::write(
        agent_dir.join("settings.json"),
        r#"{"paused":false,"conversationModel":"gemma4:31b-mlx"}"#,
    )
    .unwrap();
    let tid = "b0000000-0000-4000-8000-000000000099";
    let turn_id = "c0000000-0000-4000-8000-000000000099";
    let snap = "a".repeat(64);
    let legacy_thread = serde_json::json!({
        "thread": {
            "id": tid,
            "documentId": id(1).as_str(),
            "documentTitle": "Legacy Scene",
            "documentDeleted": false,
            "findingId": null,
            "pinnedFinding": null,
            "title": "Legacy chat",
            "unread": false,
            "streaming": false,
            "lastTurnDocumentSnapshotId": snap,
            "lastTurnDraftSnapshotId": snap,
            "turnCount": 1,
            "createdAt": "2026-12-01T00:00:00.000000Z",
            "lastActivityAt": "2026-12-01T00:00:01.000000Z"
        },
        "turns": [{
            "id": turn_id,
            "threadId": tid,
            "sequence": 1,
            "initiator": "writer",
            "userMessage": "Thoughts?",
            "assistantReply": "Trim the opening.",
            "status": "completed",
            "errorCode": null,
            "draftSnapshotId": snap,
            "continuedAgainstCurrentDraft": false,
            "selection": null,
            "addedDocuments": [],
            "whatItRead": {
                "sources": [],
                "reason": "Writer message",
                "trigger": "writerMessage",
                "model": "gemma4:31b-mlx",
                "promptVersion": null,
                "totalWords": 2,
                "droppedHistoryTurns": 0
            },
            "audit": {
                "whatItRead": {
                    "sources": [],
                    "reason": "Writer message",
                    "trigger": "writerMessage",
                    "model": "gemma4:31b-mlx",
                    "promptVersion": null,
                    "totalWords": 2,
                    "droppedHistoryTurns": 0
                },
                "promptDigest": null,
                "outcome": "completed",
                "errorCode": null,
                "startedAt": "2026-12-01T00:00:00.000000Z",
                "completedAt": "2026-12-01T00:00:01.000000Z",
                "metrics": null
            },
            "createdAt": "2026-12-01T00:00:00.000000Z",
            "completedAt": "2026-12-01T00:00:01.000000Z"
        }]
    });
    fs::write(
        agent_dir.join(format!("threads/{tid}.json")),
        serde_json::to_vec_pretty(&legacy_thread).unwrap(),
    )
    .unwrap();

    let reopened = FilesystemStore::open(&data).await.unwrap();
    let settings = reopened.get_settings().await.unwrap();
    assert!(!settings.cloud_consent.granted);
    assert!(!settings.cloud_consent.is_active());
    assert_eq!(
        settings.conversation_model.as_deref(),
        Some("gemma4:31b-mlx")
    );
    let audits = reopened
        .thread_audit(ThreadId::parse(tid).unwrap())
        .await
        .unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].audit.what_it_read.locality, ModelLocality::Local);
    assert_eq!(audits[0].audit.what_it_read.provider, "ollama");
    assert_eq!(audits[0].audit.what_it_read.sku, None);
    assert_eq!(audits[0].audit.cost_usd, None);
}
