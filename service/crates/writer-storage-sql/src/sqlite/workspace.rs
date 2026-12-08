//! `WorkspaceStore` implementation on SQLite (ADR 0006).
//!
//! Structural writes validate against `writer-domain`'s `Tree` inside the
//! same `BEGIN IMMEDIATE` transaction as the mutation, and propagate book-root
//! moves and deletions to the `agent_*` tables atomically inside that
//! transaction (ADR 0014).

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use writer_domain::{
    ActivityDump, ActivityId, ActivityRecord, BookScopeChange, CommitDocument, CommitId,
    CommitListQuery, CommitMessage, CommitRecord, CommitStats, Conflict, CreateCheck,
    DailyActivity, DailyActivityDump, Document, DocumentActivityDump, DocumentContent, Folder,
    HistoryDump, Item, ItemId, ItemKind, Language, LocalDate, MAX_CONTENT_BYTES, Markdown, NewItem,
    Node, Page, Placement, RecordedActivity, RestoreOutcome, Revision, Title, Tree,
    WorkspaceHistoryStatus, WorkspaceImportItem, WorkspaceItem, book_root_map,
};
use writer_storage::{
    Cause, Created, Operation, StoreError, StoreFuture, Unreadable, WorkspaceStore, blob_hash_of,
};

use super::agent::{on_documents_deleted_tx, on_items_moved_tx};
use super::{SqliteStore, db_err};

pub(super) fn kind_to_str(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Folder => "folder",
        ItemKind::Document => "document",
    }
}

pub(super) fn kind_from_str(raw: &str) -> Option<ItemKind> {
    match raw {
        "folder" => Some(ItemKind::Folder),
        "document" => Some(ItemKind::Document),
        _ => None,
    }
}

fn decode_markdown(id: &ItemId, raw: String) -> Result<Markdown, StoreError> {
    if raw.len() > MAX_CONTENT_BYTES {
        tracing::warn!(%id, reason = %Unreadable::TooLarge, "stored content cannot be served");
        return Err(StoreError::Unreadable {
            id: id.clone(),
            reason: Unreadable::TooLarge,
        });
    }
    if raw.contains('\0') {
        tracing::warn!(%id, reason = %Unreadable::ContainsNul, "stored content cannot be served");
        return Err(StoreError::Unreadable {
            id: id.clone(),
            reason: Unreadable::ContainsNul,
        });
    }
    Markdown::parse(raw).map_err(|_| StoreError::Unreadable {
        id: id.clone(),
        reason: Unreadable::TooLarge,
    })
}

struct ItemRow {
    id: ItemId,
    kind: ItemKind,
    title: Title,
    language: Option<Language>,
}

pub(super) async fn load_tree(
    conn: &mut SqliteConnection,
    op: Operation,
) -> Result<Tree<()>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, kind, parent_id, title, language
         FROM items
         ORDER BY parent_id ASC, position ASC",
    )
    .fetch_all(conn)
    .await
    .map_err(|error| db_err(op, None, &error))?;

    let mut by_parent: BTreeMap<Option<ItemId>, Vec<ItemRow>> = BTreeMap::new();
    for row in rows {
        let id_str: String = row.try_get("id").map_err(|e| db_err(op, None, &e))?;
        let kind_str: String = row
            .try_get("kind")
            .map_err(|e| db_err(op, Some(&id_str), &e))?;
        let parent_str: Option<String> = row
            .try_get("parent_id")
            .map_err(|e| db_err(op, Some(&id_str), &e))?;
        let title_str: String = row
            .try_get("title")
            .map_err(|e| db_err(op, Some(&id_str), &e))?;
        let lang_str: Option<String> = row
            .try_get("language")
            .map_err(|e| db_err(op, Some(&id_str), &e))?;

        let id = ItemId::parse(&id_str)
            .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
        let kind = kind_from_str(&kind_str)
            .ok_or_else(|| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
        let parent_id = parent_str
            .as_deref()
            .map(ItemId::parse)
            .transpose()
            .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
        let title = Title::parse(title_str)
            .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?;
        let language = match (kind, lang_str.as_deref()) {
            (ItemKind::Folder, None) => None,
            (ItemKind::Document, Some(raw)) => Some(
                Language::parse(raw)
                    .map_err(|_| StoreError::internal(op, Some(&id_str), Cause::Corrupt))?,
            ),
            _ => return Err(StoreError::internal(op, Some(&id_str), Cause::Corrupt)),
        };

        by_parent.entry(parent_id).or_default().push(ItemRow {
            id,
            kind,
            title,
            language,
        });
    }

    fn build(
        parent: &Option<ItemId>,
        by_parent: &mut BTreeMap<Option<ItemId>, Vec<ItemRow>>,
    ) -> Vec<Node<()>> {
        let Some(rows) = by_parent.remove(parent) else {
            return Vec::new();
        };
        rows.into_iter()
            .map(|row| {
                let mut node = Node::new(row.id.clone(), row.kind, row.title, ());
                if let Some(language) = row.language {
                    node = node.with_language(language);
                }
                node.children = build(&Some(row.id), by_parent);
                node
            })
            .collect()
    }

    let roots = build(&None, &mut by_parent);
    Ok(Tree::from_roots(roots))
}

async fn fetch_item(
    conn: &mut SqliteConnection,
    id: &ItemId,
    kind: ItemKind,
    op: Operation,
) -> Result<Item, StoreError> {
    let row = sqlx::query(
        "SELECT i.kind, i.parent_id, i.title, i.language, c.revision,
                COALESCE(a.active_writing_seconds, 0) AS active_writing_seconds
         FROM items i
         LEFT JOIN contents c ON c.item_id = i.id
         LEFT JOIN activity_documents a ON a.document_id = i.id
         WHERE i.id = ?",
    )
    .bind(id.as_str())
    .fetch_optional(conn)
    .await
    .map_err(|error| db_err(op, Some(id.as_str()), &error))?
    .ok_or(StoreError::NotFound)?;

    let stored_kind_str: String = row
        .try_get("kind")
        .map_err(|e| db_err(op, Some(id.as_str()), &e))?;
    let stored_kind = kind_from_str(&stored_kind_str)
        .ok_or_else(|| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))?;
    if stored_kind != kind {
        return Err(StoreError::NotFound);
    }
    let parent_str: Option<String> = row
        .try_get("parent_id")
        .map_err(|e| db_err(op, Some(id.as_str()), &e))?;
    let parent_id = parent_str
        .as_deref()
        .map(ItemId::parse)
        .transpose()
        .map_err(|_| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))?;
    let title_str: String = row
        .try_get("title")
        .map_err(|e| db_err(op, Some(id.as_str()), &e))?;
    let title = Title::parse(title_str)
        .map_err(|_| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))?;

    match kind {
        ItemKind::Folder => Ok(Item::Folder(Folder {
            id: id.clone(),
            parent_id,
            title,
        })),
        ItemKind::Document => {
            let lang_str: Option<String> = row
                .try_get("language")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?;
            let language = lang_str
                .as_deref()
                .ok_or_else(|| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))
                .and_then(|raw| {
                    Language::parse(raw)
                        .map_err(|_| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))
                })?;
            let rev_str: Option<String> = row
                .try_get("revision")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?;
            let revision = Revision::new(
                rev_str
                    .ok_or_else(|| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))?,
            );
            let active_seconds_i64: i64 = row
                .try_get("active_writing_seconds")
                .map_err(|e| db_err(op, Some(id.as_str()), &e))?;
            let active_writing_seconds = u64::try_from(active_seconds_i64)
                .map_err(|_| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt))?;
            Ok(Item::Document(Document {
                id: id.clone(),
                parent_id,
                title,
                language,
                revision,
                active_writing_seconds,
            }))
        }
    }
}

pub(super) async fn renumber_siblings(
    tx: &mut Transaction<'_, Sqlite>,
    children: &[Node<()>],
    parent_id: Option<&ItemId>,
    op: Operation,
    op_id: Option<&str>,
) -> Result<(), StoreError> {
    let parent_str = parent_id.map(ItemId::as_str);
    for (idx, child) in children.iter().enumerate() {
        let pos = i64::try_from(idx).unwrap_or(i64::MAX);
        sqlx::query("UPDATE items SET parent_id = ?, position = ? WHERE id = ?")
            .bind(parent_str)
            .bind(pos)
            .bind(child.id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|error| db_err(op, op_id, &error))?;
    }
    Ok(())
}

fn collect_subtree_documents(node: &Node<()>, out: &mut Vec<ItemId>) {
    if node.kind == ItemKind::Document {
        out.push(node.id.clone());
    }
    for child in &node.children {
        collect_subtree_documents(child, out);
    }
}

impl WorkspaceStore for SqliteStore {
    fn workspace(&self) -> StoreFuture<'_, Vec<WorkspaceItem>> {
        Box::pin(async move {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|error| db_err(Operation::Workspace, None, &error))?;
            let tree = load_tree(&mut conn, Operation::Workspace).await?;
            Ok(tree.items())
        })
    }

    fn item(&self, id: ItemId, kind: ItemKind) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|error| db_err(Operation::Item, Some(id.as_str()), &error))?;
            fetch_item(&mut conn, &id, kind, Operation::Item).await
        })
    }

    fn content(&self, id: ItemId) -> StoreFuture<'_, DocumentContent> {
        Box::pin(async move {
            const OP: Operation = Operation::Content;
            let row = sqlx::query(
                "SELECT c.markdown, c.revision
                 FROM items i
                 JOIN contents c ON c.item_id = i.id
                 WHERE i.id = ? AND i.kind = 'document'",
            )
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| db_err(OP, Some(id.as_str()), &error))?
            .ok_or(StoreError::NotFound)?;

            let raw_markdown: String = row
                .try_get("markdown")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let rev_str: String = row
                .try_get("revision")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let markdown = decode_markdown(&id, raw_markdown)?;
            Ok(DocumentContent {
                markdown,
                revision: Revision::new(rev_str),
            })
        })
    }

    fn create(&self, item: NewItem) -> StoreFuture<'_, Created> {
        Box::pin(async move {
            const OP: Operation = Operation::Create;
            let id = item.id().clone();
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            let mut tree = load_tree(&mut tx, OP).await?;
            let position = match tree.check_create(&item)? {
                CreateCheck::Exists => {
                    let existing = fetch_item(&mut tx, &id, item.kind(), OP).await?;
                    tx.commit(OP, Some(id.as_str())).await?;
                    return Ok(Created::Existing(existing));
                }
                CreateCheck::Insert(position) => position,
            };

            let mut node = Node::new(id.clone(), item.kind(), item.title().clone(), ());
            if item.kind() == ItemKind::Document {
                node = node.with_language(item.language());
            }
            if tree.insert(&position, node).is_err() {
                return Err(StoreError::Conflict(Conflict::MissingParent));
            }

            let language_str =
                (item.kind() == ItemKind::Document).then(|| item.language().as_str());
            let pos = i64::try_from(position.index).unwrap_or(i64::MAX);
            sqlx::query(
                "INSERT INTO items (id, kind, parent_id, position, title, language)
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(id.as_str())
            .bind(kind_to_str(item.kind()))
            .bind(position.parent_id.as_ref().map(ItemId::as_str))
            .bind(pos)
            .bind(item.title().as_str())
            .bind(language_str)
            .execute(&mut **tx)
            .await
            .map_err(|error| db_err(OP, Some(id.as_str()), &error))?;

            if let Some(siblings) = tree.children(position.parent_id.as_ref()) {
                renumber_siblings(
                    &mut tx,
                    siblings,
                    position.parent_id.as_ref(),
                    OP,
                    Some(id.as_str()),
                )
                .await?;
            }

            if item.kind() == ItemKind::Document {
                let blob_hash = blob_hash_of(item.markdown().as_str().as_bytes());
                let rev = blob_hash.revision();
                sqlx::query(
                    "INSERT INTO contents (item_id, markdown, revision, blob_hash)
                     VALUES (?, ?, ?, ?)",
                )
                .bind(id.as_str())
                .bind(item.markdown().as_str())
                .bind(rev.as_str())
                .bind(blob_hash.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(id.as_str()), &error))?;
            }

            let created = fetch_item(&mut tx, &id, item.kind(), OP).await?;
            tx.commit(OP, Some(id.as_str())).await?;
            Ok(Created::New(created))
        })
    }

    fn rename(&self, id: ItemId, kind: ItemKind, title: Title) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            const OP: Operation = Operation::Rename;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            // Verify existence and kind before updating.
            let _ = fetch_item(&mut tx, &id, kind, OP).await?;

            sqlx::query("UPDATE items SET title = ? WHERE id = ?")
                .bind(title.as_str())
                .bind(id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(id.as_str()), &error))?;

            let updated = fetch_item(&mut tx, &id, kind, OP).await?;
            tx.commit(OP, Some(id.as_str())).await?;
            Ok(updated)
        })
    }

    fn place(&self, id: ItemId, kind: ItemKind, to: Placement) -> StoreFuture<'_, Item> {
        Box::pin(async move {
            const OP: Operation = Operation::Place;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            let mut tree = load_tree(&mut tx, OP).await?;
            let check = tree.check_place(&id, kind, &to)?;
            if check.is_unchanged() {
                let current = fetch_item(&mut tx, &id, kind, OP).await?;
                tx.commit(OP, Some(id.as_str())).await?;
                return Ok(current);
            }

            let old_roots = book_root_map(&tree.items());
            let old_top_level: BTreeSet<ItemId> =
                tree.roots().iter().map(|node| node.id.clone()).collect();

            tree.relocate(&id, &check.to);

            if let Some(siblings) = tree.children(check.from.parent_id.as_ref()) {
                renumber_siblings(
                    &mut tx,
                    siblings,
                    check.from.parent_id.as_ref(),
                    OP,
                    Some(id.as_str()),
                )
                .await?;
            }
            if check.to.parent_id != check.from.parent_id
                && let Some(siblings) = tree.children(check.to.parent_id.as_ref())
            {
                renumber_siblings(
                    &mut tx,
                    siblings,
                    check.to.parent_id.as_ref(),
                    OP,
                    Some(id.as_str()),
                )
                .await?;
            }

            // Propagate book-scope changes atomically in the same SQL transaction (ADR 0014).
            if check.to.parent_id != check.from.parent_id {
                let new_roots = book_root_map(&tree.items());
                let new_top_level: BTreeSet<ItemId> =
                    tree.roots().iter().map(|node| node.id.clone()).collect();
                let mut changes = Vec::new();
                for (doc_id, old_root) in &old_roots {
                    if let Some(new_root) = new_roots.get(doc_id)
                        && new_root != old_root
                    {
                        changes.push(BookScopeChange {
                            document_id: doc_id.clone(),
                            old_book_root_id: old_root.clone(),
                            new_book_root_id: new_root.clone(),
                        });
                    }
                }
                let retired: Vec<ItemId> = old_top_level
                    .into_iter()
                    .filter(|root_id| !new_top_level.contains(root_id))
                    .collect();
                if !changes.is_empty() || !retired.is_empty() {
                    on_items_moved_tx(&mut tx, &changes, &retired).await?;
                }
            }

            let moved = fetch_item(&mut tx, &id, kind, OP).await?;
            tx.commit(OP, Some(id.as_str())).await?;
            Ok(moved)
        })
    }

    fn replace_content(
        &self,
        id: ItemId,
        markdown: Markdown,
        base: Revision,
    ) -> StoreFuture<'_, Document> {
        Box::pin(async move {
            const OP: Operation = Operation::ReplaceContent;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            let row = sqlx::query(
                "SELECT i.parent_id, i.title, i.language, c.markdown, c.revision,
                        COALESCE(a.active_writing_seconds, 0) AS active_writing_seconds
                 FROM items i
                 JOIN contents c ON c.item_id = i.id
                 LEFT JOIN activity_documents a ON a.document_id = i.id
                 WHERE i.id = ? AND i.kind = 'document'",
            )
            .bind(id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|error| db_err(OP, Some(id.as_str()), &error))?
            .ok_or(StoreError::NotFound)?;

            let parent_str: Option<String> = row
                .try_get("parent_id")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let parent_id = parent_str
                .as_deref()
                .map(ItemId::parse)
                .transpose()
                .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
            let title_str: String = row
                .try_get("title")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let title = Title::parse(title_str)
                .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
            let lang_str: String = row
                .try_get("language")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let language = Language::parse(&lang_str)
                .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
            let stored_markdown: String = row
                .try_get("markdown")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let stored_revision: String = row
                .try_get("revision")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let active_seconds_i64: i64 = row
                .try_get("active_writing_seconds")
                .map_err(|e| db_err(OP, Some(id.as_str()), &e))?;
            let active_writing_seconds = u64::try_from(active_seconds_i64)
                .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;

            if stored_markdown == markdown.as_str() {
                tx.commit(OP, Some(id.as_str())).await?;
                return Ok(Document {
                    id,
                    parent_id,
                    title,
                    language,
                    revision: Revision::new(stored_revision),
                    active_writing_seconds,
                });
            }

            if stored_revision != base.as_str() {
                return Err(StoreError::Conflict(Conflict::StaleRevision));
            }

            let next_blob = blob_hash_of(markdown.as_str().as_bytes());
            let next_revision = next_blob.revision();
            let result = sqlx::query(
                "UPDATE contents
                 SET markdown = ?, revision = ?, blob_hash = ?
                 WHERE item_id = ? AND revision = ?",
            )
            .bind(markdown.as_str())
            .bind(next_revision.as_str())
            .bind(next_blob.as_str())
            .bind(id.as_str())
            .bind(base.as_str())
            .execute(&mut **tx)
            .await
            .map_err(|error| db_err(OP, Some(id.as_str()), &error))?;

            if result.rows_affected() != 1 {
                return Err(StoreError::Conflict(Conflict::StaleRevision));
            }

            tx.commit(OP, Some(id.as_str())).await?;
            Ok(Document {
                id,
                parent_id,
                title,
                language,
                revision: next_revision,
                active_writing_seconds,
            })
        })
    }

    fn replace_language(&self, id: ItemId, language: Language) -> StoreFuture<'_, Document> {
        Box::pin(async move {
            const OP: Operation = Operation::ReplaceLanguage;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            let _ = fetch_item(&mut tx, &id, ItemKind::Document, OP).await?;

            sqlx::query("UPDATE items SET language = ? WHERE id = ?")
                .bind(language.as_str())
                .bind(id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(id.as_str()), &error))?;

            let updated = match fetch_item(&mut tx, &id, ItemKind::Document, OP).await? {
                Item::Document(doc) => doc,
                Item::Folder(_) => return Err(StoreError::NotFound),
            };
            tx.commit(OP, Some(id.as_str())).await?;
            Ok(updated)
        })
    }

    fn delete(&self, id: ItemId, kind: ItemKind) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::Delete;
            let mut tx = self.begin_write(OP, Some(id.as_str())).await?;

            let mut tree = load_tree(&mut tx, OP).await?;
            tree.find(&id, kind)?;
            let Some((position, removed)) = tree.remove(&id) else {
                return Err(StoreError::NotFound);
            };

            let mut deleted_docs = Vec::new();
            collect_subtree_documents(&removed, &mut deleted_docs);
            let deleted_book_roots = if position.parent_id.is_none() {
                vec![removed.id.clone()]
            } else {
                Vec::new()
            };

            // ON DELETE CASCADE removes descendants in `items` and document rows in `contents`.
            sqlx::query("DELETE FROM items WHERE id = ?")
                .bind(id.as_str())
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(id.as_str()), &error))?;

            if let Some(siblings) = tree.children(position.parent_id.as_ref()) {
                renumber_siblings(
                    &mut tx,
                    siblings,
                    position.parent_id.as_ref(),
                    OP,
                    Some(id.as_str()),
                )
                .await?;
            }

            if !deleted_docs.is_empty() || !deleted_book_roots.is_empty() {
                on_documents_deleted_tx(&mut tx, &deleted_docs, &deleted_book_roots).await?;
            }

            tx.commit(OP, Some(id.as_str())).await?;
            Ok(())
        })
    }

    fn import_workspace(&self, items: Vec<WorkspaceImportItem>) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::ImportWorkspace;
            let mut tx = self.begin_write(OP, None).await?;

            let existing_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM items")
                .fetch_one(&mut **tx)
                .await
                .map_err(|error| db_err(OP, None, &error))?;
            if existing_count > 0 {
                return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
            }

            Tree::from_import(&items)?;

            let mut next_position: BTreeMap<Option<ItemId>, i64> = BTreeMap::new();
            for item in &items {
                let parent_key = item.parent_id().cloned();
                let pos = next_position.entry(parent_key).or_insert(0);
                let current_pos = *pos;
                *pos += 1;

                let language_str = item.language().map(Language::as_str);
                sqlx::query(
                    "INSERT INTO items (id, kind, parent_id, position, title, language)
                     VALUES (?, ?, ?, ?, ?, ?)",
                )
                .bind(item.id().as_str())
                .bind(kind_to_str(item.kind()))
                .bind(item.parent_id().map(ItemId::as_str))
                .bind(current_pos)
                .bind(item.title().as_str())
                .bind(language_str)
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(item.id().as_str()), &error))?;

                if let WorkspaceImportItem::Document { id, markdown, .. } = item {
                    let blob_hash = blob_hash_of(markdown.as_str().as_bytes());
                    let rev = blob_hash.revision();
                    sqlx::query(
                        "INSERT INTO contents (item_id, markdown, revision, blob_hash)
                         VALUES (?, ?, ?, ?)",
                    )
                    .bind(id.as_str())
                    .bind(markdown.as_str())
                    .bind(rev.as_str())
                    .bind(blob_hash.as_str())
                    .execute(&mut **tx)
                    .await
                    .map_err(|error| db_err(OP, Some(id.as_str()), &error))?;
                }
            }

            tx.commit(OP, None).await?;
            Ok(())
        })
    }

    fn workspace_with_history(
        &self,
    ) -> StoreFuture<'_, (Vec<WorkspaceItem>, WorkspaceHistoryStatus)> {
        Box::pin(self.workspace_with_history_impl())
    }

    fn create_commit(&self, message: Option<CommitMessage>) -> StoreFuture<'_, CommitRecord> {
        Box::pin(self.create_commit_impl(message))
    }

    fn create_snapshot(&self) -> StoreFuture<'_, Option<CommitRecord>> {
        Box::pin(self.create_snapshot_impl())
    }

    fn list_commits(&self, query: CommitListQuery) -> StoreFuture<'_, Page<CommitRecord>> {
        Box::pin(self.list_commits_impl(query))
    }

    fn commit(&self, id: CommitId) -> StoreFuture<'_, CommitRecord> {
        Box::pin(self.commit_impl(id))
    }

    fn commit_tree(&self, id: CommitId) -> StoreFuture<'_, Vec<WorkspaceItem>> {
        Box::pin(self.commit_tree_impl(id))
    }

    fn commit_document(
        &self,
        commit_id: CommitId,
        doc_id: ItemId,
    ) -> StoreFuture<'_, CommitDocument> {
        Box::pin(self.commit_document_impl(commit_id, doc_id))
    }

    fn commit_stats(&self, id: CommitId) -> StoreFuture<'_, CommitStats> {
        Box::pin(self.commit_stats_impl(id))
    }

    fn progress(
        &self,
        query: writer_domain::ProgressQuery,
    ) -> StoreFuture<'_, writer_domain::ProgressReport> {
        Box::pin(self.progress_impl(query))
    }

    fn restore_commit(
        &self,
        commit_id: CommitId,
        item_id: Option<ItemId>,
    ) -> StoreFuture<'_, RestoreOutcome> {
        Box::pin(self.restore_commit_impl(commit_id, item_id))
    }

    fn export_history(&self) -> StoreFuture<'_, HistoryDump> {
        Box::pin(self.export_history_impl())
    }

    fn import_history(&self, dump: HistoryDump) -> StoreFuture<'_, ()> {
        Box::pin(self.import_history_impl(dump))
    }

    fn record_activity(&self, record: ActivityRecord) -> StoreFuture<'_, RecordedActivity> {
        Box::pin(async move {
            const OP: Operation = Operation::RecordActivity;
            let doc_id_str = record.document_id.as_str().to_owned();
            let mut tx = self.begin_write(OP, Some(&doc_id_str)).await?;

            // Reject crediting an existing folder identifier.
            if let Some(kind_row) = sqlx::query("SELECT kind FROM items WHERE id = ?")
                .bind(record.document_id.as_str())
                .fetch_optional(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(&doc_id_str), &error))?
            {
                let kind_str: String = kind_row
                    .try_get("kind")
                    .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
                if kind_str == "folder" {
                    return Err(StoreError::Conflict(Conflict::OtherKind));
                }
            }

            let existing = sqlx::query(
                "SELECT document_id, local_date, active_seconds, words_written
                 FROM activity_records
                 WHERE activity_id = ?",
            )
            .bind(record.activity_id.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|error| db_err(OP, Some(&doc_id_str), &error))?;

            let is_new = if let Some(row) = existing {
                let existing_doc: String = row
                    .try_get("document_id")
                    .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
                let existing_date: String = row
                    .try_get("local_date")
                    .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
                let existing_seconds: i64 = row
                    .try_get("active_seconds")
                    .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
                let existing_words: i64 = row
                    .try_get("words_written")
                    .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
                let same = existing_doc == record.document_id.as_str()
                    && existing_date == record.local_date.as_str()
                    && u64::try_from(existing_seconds).ok() == Some(record.active_seconds)
                    && u64::try_from(existing_words).ok() == Some(record.words_written);
                if !same {
                    return Err(StoreError::Conflict(Conflict::DuplicateActivity));
                }
                false
            } else {
                let sec_i64 = i64::try_from(record.active_seconds)
                    .map_err(|_| StoreError::internal(OP, Some(&doc_id_str), Cause::Corrupt))?;
                let words_i64 = i64::try_from(record.words_written)
                    .map_err(|_| StoreError::internal(OP, Some(&doc_id_str), Cause::Corrupt))?;
                sqlx::query(
                    "INSERT INTO activity_records (activity_id, document_id, local_date, active_seconds, words_written)
                     VALUES (?, ?, ?, ?, ?)",
                )
                .bind(record.activity_id.as_str())
                .bind(record.document_id.as_str())
                .bind(record.local_date.as_str())
                .bind(sec_i64)
                .bind(words_i64)
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(&doc_id_str), &error))?;

                if record.active_seconds > 0 {
                    sqlx::query(
                        "INSERT INTO activity_documents (document_id, active_writing_seconds)
                         VALUES (?, ?)
                         ON CONFLICT(document_id) DO UPDATE
                         SET active_writing_seconds = active_writing_seconds + excluded.active_writing_seconds",
                    )
                    .bind(record.document_id.as_str())
                    .bind(sec_i64)
                    .execute(&mut **tx)
                    .await
                    .map_err(|error| db_err(OP, Some(&doc_id_str), &error))?;
                }

                sqlx::query(
                    "INSERT INTO activity_daily (local_date, words_written, active_writing_seconds)
                     VALUES (?, ?, ?)
                     ON CONFLICT(local_date) DO UPDATE
                     SET words_written = words_written + excluded.words_written,
                         active_writing_seconds = active_writing_seconds + excluded.active_writing_seconds",
                )
                .bind(record.local_date.as_str())
                .bind(words_i64)
                .bind(sec_i64)
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(&doc_id_str), &error))?;

                true
            };

            let doc_seconds_i64: i64 = sqlx::query(
                "SELECT COALESCE((SELECT active_writing_seconds FROM activity_documents WHERE document_id = ?), 0) AS total",
            )
            .bind(record.document_id.as_str())
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| db_err(OP, Some(&doc_id_str), &error))?
            .try_get("total")
            .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
            let document_active_writing_seconds = u64::try_from(doc_seconds_i64)
                .map_err(|_| StoreError::internal(OP, Some(&doc_id_str), Cause::Corrupt))?;

            let daily_row = sqlx::query(
                "SELECT words_written, active_writing_seconds
                 FROM activity_daily
                 WHERE local_date = ?",
            )
            .bind(record.local_date.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|error| db_err(OP, Some(&doc_id_str), &error))?;

            let daily = match daily_row {
                Some(row) => {
                    let words: i64 = row
                        .try_get("words_written")
                        .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
                    let seconds: i64 = row
                        .try_get("active_writing_seconds")
                        .map_err(|e| db_err(OP, Some(&doc_id_str), &e))?;
                    DailyActivity {
                        date: record.local_date.clone(),
                        words_written: u64::try_from(words).map_err(|_| {
                            StoreError::internal(OP, Some(&doc_id_str), Cause::Corrupt)
                        })?,
                        active_writing_seconds: u64::try_from(seconds).map_err(|_| {
                            StoreError::internal(OP, Some(&doc_id_str), Cause::Corrupt)
                        })?,
                    }
                }
                None => DailyActivity::empty(record.local_date.clone()),
            };

            tx.commit(OP, Some(&doc_id_str)).await?;
            Ok(RecordedActivity {
                record,
                is_new,
                document_active_writing_seconds,
                daily,
            })
        })
    }

    fn daily_activity(&self, date: LocalDate) -> StoreFuture<'_, DailyActivity> {
        Box::pin(async move {
            const OP: Operation = Operation::DailyActivity;
            let row = sqlx::query(
                "SELECT words_written, active_writing_seconds
                 FROM activity_daily
                 WHERE local_date = ?",
            )
            .bind(date.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| db_err(OP, None, &error))?;

            let Some(row) = row else {
                return Ok(DailyActivity::empty(date));
            };
            let words: i64 = row
                .try_get("words_written")
                .map_err(|e| db_err(OP, None, &e))?;
            let seconds: i64 = row
                .try_get("active_writing_seconds")
                .map_err(|e| db_err(OP, None, &e))?;
            Ok(DailyActivity {
                date,
                words_written: u64::try_from(words)
                    .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?,
                active_writing_seconds: u64::try_from(seconds)
                    .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?,
            })
        })
    }

    fn export_activity(&self) -> StoreFuture<'_, ActivityDump> {
        Box::pin(async move {
            const OP: Operation = Operation::ExportActivity;
            let doc_rows = sqlx::query(
                "SELECT document_id, active_writing_seconds
                 FROM activity_documents
                 WHERE active_writing_seconds > 0
                 ORDER BY document_id ASC",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|error| db_err(OP, None, &error))?;

            let mut documents = Vec::with_capacity(doc_rows.len());
            for row in doc_rows {
                let id_str: String = row
                    .try_get("document_id")
                    .map_err(|e| db_err(OP, None, &e))?;
                let seconds: i64 = row
                    .try_get("active_writing_seconds")
                    .map_err(|e| db_err(OP, Some(&id_str), &e))?;
                documents.push(DocumentActivityDump {
                    document_id: ItemId::parse(&id_str)
                        .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                    active_writing_seconds: u64::try_from(seconds)
                        .map_err(|_| StoreError::internal(OP, Some(&id_str), Cause::Corrupt))?,
                });
            }

            let daily_rows = sqlx::query(
                "SELECT local_date, words_written, active_writing_seconds
                 FROM activity_daily
                 WHERE words_written > 0 OR active_writing_seconds > 0
                 ORDER BY local_date ASC",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|error| db_err(OP, None, &error))?;

            let mut daily = Vec::with_capacity(daily_rows.len());
            for row in daily_rows {
                let date_str: String = row
                    .try_get("local_date")
                    .map_err(|e| db_err(OP, None, &e))?;
                let words: i64 = row
                    .try_get("words_written")
                    .map_err(|e| db_err(OP, None, &e))?;
                let seconds: i64 = row
                    .try_get("active_writing_seconds")
                    .map_err(|e| db_err(OP, None, &e))?;
                daily.push(DailyActivityDump {
                    date: LocalDate::parse(&date_str)
                        .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?,
                    words_written: u64::try_from(words)
                        .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?,
                    active_writing_seconds: u64::try_from(seconds)
                        .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?,
                });
            }

            let record_rows = sqlx::query(
                "SELECT activity_id, document_id, local_date, active_seconds, words_written
                 FROM activity_records
                 ORDER BY activity_id ASC",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|error| db_err(OP, None, &error))?;

            let mut records = Vec::with_capacity(record_rows.len());
            for row in record_rows {
                let act_str: String = row
                    .try_get("activity_id")
                    .map_err(|e| db_err(OP, None, &e))?;
                let doc_str: String = row
                    .try_get("document_id")
                    .map_err(|e| db_err(OP, Some(&act_str), &e))?;
                let date_str: String = row
                    .try_get("local_date")
                    .map_err(|e| db_err(OP, Some(&act_str), &e))?;
                let seconds: i64 = row
                    .try_get("active_seconds")
                    .map_err(|e| db_err(OP, Some(&act_str), &e))?;
                let words: i64 = row
                    .try_get("words_written")
                    .map_err(|e| db_err(OP, Some(&act_str), &e))?;
                records.push(ActivityRecord {
                    activity_id: ActivityId::parse(&act_str)
                        .map_err(|_| StoreError::internal(OP, Some(&act_str), Cause::Corrupt))?,
                    document_id: ItemId::parse(&doc_str)
                        .map_err(|_| StoreError::internal(OP, Some(&act_str), Cause::Corrupt))?,
                    local_date: LocalDate::parse(&date_str)
                        .map_err(|_| StoreError::internal(OP, Some(&act_str), Cause::Corrupt))?,
                    active_seconds: u64::try_from(seconds)
                        .map_err(|_| StoreError::internal(OP, Some(&act_str), Cause::Corrupt))?,
                    words_written: u64::try_from(words)
                        .map_err(|_| StoreError::internal(OP, Some(&act_str), Cause::Corrupt))?,
                });
            }

            Ok(ActivityDump {
                documents,
                daily,
                records,
            })
        })
    }

    fn import_activity(&self, dump: ActivityDump) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            const OP: Operation = Operation::ImportActivity;
            let mut tx = self.begin_write(OP, None).await?;

            let existing_count: i64 = sqlx::query(
                "SELECT (SELECT COUNT(*) FROM activity_documents)
                      + (SELECT COUNT(*) FROM activity_daily)
                      + (SELECT COUNT(*) FROM activity_records) AS total",
            )
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| db_err(OP, None, &error))?
            .try_get("total")
            .map_err(|e| db_err(OP, None, &e))?;
            if existing_count > 0 {
                return Err(StoreError::Conflict(Conflict::NonEmptyDestination));
            }
            if dump.is_empty() {
                tx.commit(OP, None).await?;
                return Ok(());
            }

            for doc in dump.documents {
                if doc.active_writing_seconds == 0 {
                    continue;
                }
                let sec = i64::try_from(doc.active_writing_seconds)
                    .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?;
                sqlx::query(
                    "INSERT INTO activity_documents (document_id, active_writing_seconds)
                     VALUES (?, ?)",
                )
                .bind(doc.document_id.as_str())
                .bind(sec)
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(doc.document_id.as_str()), &error))?;
            }

            for day in dump.daily {
                if day.words_written == 0 && day.active_writing_seconds == 0 {
                    continue;
                }
                let words = i64::try_from(day.words_written)
                    .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?;
                let sec = i64::try_from(day.active_writing_seconds)
                    .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?;
                sqlx::query(
                    "INSERT INTO activity_daily (local_date, words_written, active_writing_seconds)
                     VALUES (?, ?, ?)",
                )
                .bind(day.date.as_str())
                .bind(words)
                .bind(sec)
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, None, &error))?;
            }

            for rec in dump.records {
                let sec = i64::try_from(rec.active_seconds)
                    .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?;
                let words = i64::try_from(rec.words_written)
                    .map_err(|_| StoreError::internal(OP, None, Cause::Corrupt))?;
                sqlx::query(
                    "INSERT INTO activity_records (activity_id, document_id, local_date, active_seconds, words_written)
                     VALUES (?, ?, ?, ?, ?)",
                )
                .bind(rec.activity_id.as_str())
                .bind(rec.document_id.as_str())
                .bind(rec.local_date.as_str())
                .bind(sec)
                .bind(words)
                .execute(&mut **tx)
                .await
                .map_err(|error| db_err(OP, Some(rec.activity_id.as_str()), &error))?;
            }

            tx.commit(OP, None).await?;
            Ok(())
        })
    }
}
