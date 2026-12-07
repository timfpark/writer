//! Shared RFC 8785 JCS canonical serialization, SHA-256 object hashing,
//! tree flattening, and sparse stats JSON codec for ADR 0015 history.

use std::collections::{BTreeMap, BTreeSet};

use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use writer_domain::{
    BlobHash, CommitDelta, CommitId, CommitKind, CommitMessage, CommitStats, HistoryTree,
    HistoryTreeEntry, ItemCommitStats, ItemId, ItemKind, Language, Node, Title, Tree, TreeHash,
    WorkspaceItem,
};

const TREE_DOMAIN_PREFIX: &[u8] = b"writer-tree-v1\n";
const COMMIT_DOMAIN_PREFIX: &[u8] = b"writer-commit-v1\n";

fn sha256_hex_prefixed(prefix: &[u8], payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix);
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        hex.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0'));
    }
    hex
}

/// Full 64-character lowercase hexadecimal SHA-256 digest of a document's UTF-8 bytes.
pub fn blob_hash_of(bytes: &[u8]) -> BlobHash {
    BlobHash::parse(&sha256_hex_prefixed(b"", bytes))
        .expect("SHA-256 hex digest is 64 lowercase hex characters")
}

/// Domain-separated SHA-256 digest of a canonical RFC 8785 tree object (`writer-tree-v1\n`).
pub fn tree_hash_of(canonical_json: &[u8]) -> TreeHash {
    TreeHash::parse(&sha256_hex_prefixed(TREE_DOMAIN_PREFIX, canonical_json))
        .expect("SHA-256 hex digest is 64 lowercase hex characters")
}

/// Domain-separated SHA-256 digest of a canonical RFC 8785 commit object (`writer-commit-v1\n`).
pub fn commit_id_of(canonical_json: &[u8]) -> CommitId {
    CommitId::parse(&sha256_hex_prefixed(COMMIT_DOMAIN_PREFIX, canonical_json))
        .expect("SHA-256 hex digest is 64 lowercase hex characters")
}

// --- RFC 8785 JCS Canonical Tree Serialization ---

struct CanonicalEntryRef<'a>(&'a HistoryTreeEntry);

impl Serialize for CanonicalEntryRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            // Exact RFC 8785 key order: id, kind, title, tree
            HistoryTreeEntry::Folder { id, title, tree } => {
                let mut map = serializer.serialize_map(Some(4))?;
                map.serialize_entry("id", id.as_str())?;
                map.serialize_entry("kind", "folder")?;
                map.serialize_entry("title", title.as_str())?;
                map.serialize_entry("tree", tree.as_str())?;
                map.end()
            }
            // Exact RFC 8785 key order: blob, id, kind, language, title
            HistoryTreeEntry::Document {
                id,
                title,
                language,
                blob,
            } => {
                let mut map = serializer.serialize_map(Some(5))?;
                map.serialize_entry("blob", blob.as_str())?;
                map.serialize_entry("id", id.as_str())?;
                map.serialize_entry("kind", "document")?;
                map.serialize_entry("language", language.as_str())?;
                map.serialize_entry("title", title.as_str())?;
                map.end()
            }
        }
    }
}

struct CanonicalTreeRef<'a>(&'a HistoryTree);

impl Serialize for CanonicalTreeRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1))?;
        let entries: Vec<CanonicalEntryRef<'_>> =
            self.0.entries.iter().map(CanonicalEntryRef).collect();
        map.serialize_entry("entries", &entries)?;
        map.end()
    }
}

/// Serializes `tree` as RFC 8785 JCS canonical JSON bytes (no whitespace, exact key order).
pub fn canonical_tree_json(tree: &HistoryTree) -> Vec<u8> {
    serde_json::to_vec(&CanonicalTreeRef(tree))
        .expect("canonical history tree always serializes to JSON")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTreeFile {
    entries: Vec<RawTreeEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTreeEntry {
    id: String,
    kind: String,
    title: String,
    tree: Option<String>,
    blob: Option<String>,
    language: Option<String>,
}

/// Parses a stored canonical tree JSON document back into a [`HistoryTree`].
pub fn parse_canonical_tree_json(bytes: &[u8]) -> Option<HistoryTree> {
    let raw: RawTreeFile = serde_json::from_slice(bytes).ok()?;
    let mut entries = Vec::with_capacity(raw.entries.len());
    for entry in raw.entries {
        let id = ItemId::parse(&entry.id).ok()?;
        let title = Title::parse(entry.title).ok()?;
        match entry.kind.as_str() {
            "folder" => {
                if entry.blob.is_some() || entry.language.is_some() {
                    return None;
                }
                let tree = TreeHash::parse(&entry.tree?).ok()?;
                entries.push(HistoryTreeEntry::Folder { id, title, tree });
            }
            "document" => {
                if entry.tree.is_some() {
                    return None;
                }
                let blob = BlobHash::parse(&entry.blob?).ok()?;
                let language = Language::parse(&entry.language?).ok()?;
                entries.push(HistoryTreeEntry::Document {
                    id,
                    title,
                    language,
                    blob,
                });
            }
            _ => return None,
        }
    }
    Some(HistoryTree { entries })
}

// --- RFC 8785 JCS Canonical Commit Serialization ---

/// Exact RFC 8785 key order: createdAt, kind, message, parent, tree.
#[derive(Serialize)]
struct CanonicalCommitRef<'a> {
    #[serde(rename = "createdAt")]
    created_at: &'a str,
    kind: &'a str,
    message: Option<&'a str>,
    parent: Option<&'a str>,
    tree: &'a str,
}

/// Serializes a commit object as RFC 8785 JCS canonical JSON bytes.
pub fn canonical_commit_json(
    created_at: &str,
    kind: CommitKind,
    message: Option<&CommitMessage>,
    parent: Option<&CommitId>,
    tree: &TreeHash,
) -> Vec<u8> {
    let payload = CanonicalCommitRef {
        created_at,
        kind: kind.as_str(),
        message: message.map(CommitMessage::as_str),
        parent: parent.map(CommitId::as_str),
        tree: tree.as_str(),
    };
    serde_json::to_vec(&payload).expect("canonical commit object always serializes to JSON")
}

/// Decoded canonical commit object (without derived stats).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCommitObject {
    pub created_at: String,
    pub kind: CommitKind,
    pub message: Option<CommitMessage>,
    pub parent_id: Option<CommitId>,
    pub tree_hash: TreeHash,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCommitFile {
    created_at: String,
    kind: String,
    message: Option<String>,
    parent: Option<String>,
    tree: String,
}

/// Parses a stored canonical commit JSON object.
pub fn parse_canonical_commit_json(bytes: &[u8]) -> Option<ParsedCommitObject> {
    let raw: RawCommitFile = serde_json::from_slice(bytes).ok()?;
    let kind = CommitKind::parse(&raw.kind)?;
    let message = match raw.message {
        None => None,
        Some(_) if kind == CommitKind::Snapshot => return None,
        Some(text) => Some(CommitMessage::parse(text).ok()?),
    };
    let parent_id = match raw.parent {
        None => None,
        Some(id) => Some(CommitId::parse(&id).ok()?),
    };
    let tree_hash = TreeHash::parse(&raw.tree).ok()?;
    Some(ParsedCommitObject {
        created_at: raw.created_at,
        kind,
        message,
        parent_id,
        tree_hash,
    })
}

// --- Sparse Stats JSON Codec (ADR 0015 `.writer/history/stats/<2>/<62>.json`) ---

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredStatsFile {
    stats_version: u32,
    words_added: u64,
    words_removed: u64,
    chars_added: u64,
    chars_removed: u64,
    total_words: u64,
    total_chars: u64,
    items: Vec<StoredItemStats>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredItemStats {
    item_id: String,
    kind: String,
    words_added: u64,
    words_removed: u64,
    chars_added: u64,
    chars_removed: u64,
    word_count: u64,
    char_count: u64,
}

/// Encodes [`CommitStats`] into ADR 0015's JSON format.
pub fn encode_commit_stats_json(stats: &CommitStats) -> Vec<u8> {
    let raw = StoredStatsFile {
        stats_version: stats.stats_version,
        words_added: stats.delta.words_added,
        words_removed: stats.delta.words_removed,
        chars_added: stats.delta.chars_added,
        chars_removed: stats.delta.chars_removed,
        total_words: stats.delta.total_words,
        total_chars: stats.delta.total_chars,
        items: stats
            .items
            .iter()
            .map(|item| StoredItemStats {
                item_id: item.item_id.as_str().to_owned(),
                kind: match item.kind {
                    ItemKind::Folder => "folder".to_owned(),
                    ItemKind::Document => "document".to_owned(),
                },
                words_added: item.words_added,
                words_removed: item.words_removed,
                chars_added: item.chars_added,
                chars_removed: item.chars_removed,
                word_count: item.word_count,
                char_count: item.char_count,
            })
            .collect(),
    };
    let mut bytes = serde_json::to_vec(&raw).expect("commit stats serialize to JSON");
    bytes.push(b'\n');
    bytes
}

/// Decodes ADR 0015's stored stats JSON into [`CommitStats`].
pub fn decode_commit_stats_json(bytes: &[u8]) -> Option<CommitStats> {
    let raw: StoredStatsFile = serde_json::from_slice(bytes).ok()?;
    let mut items = Vec::with_capacity(raw.items.len());
    for item in raw.items {
        let item_id = ItemId::parse(&item.item_id).ok()?;
        let kind = match item.kind.as_str() {
            "folder" => ItemKind::Folder,
            "document" => ItemKind::Document,
            _ => return None,
        };
        items.push(ItemCommitStats {
            item_id,
            kind,
            words_added: item.words_added,
            words_removed: item.words_removed,
            chars_added: item.chars_added,
            chars_removed: item.chars_removed,
            word_count: item.word_count,
            char_count: item.char_count,
        });
    }
    Some(CommitStats {
        stats_version: raw.stats_version,
        delta: CommitDelta {
            words_added: raw.words_added,
            words_removed: raw.words_removed,
            chars_added: raw.chars_added,
            chars_removed: raw.chars_removed,
            total_words: raw.total_words,
            total_chars: raw.total_chars,
        },
        items,
    })
}

// --- Tree Building and Flattening Helpers ---

/// One built canonical tree object ready to persist.
#[derive(Clone, Debug)]
pub struct BuiltTreeObject {
    pub hash: TreeHash,
    pub canonical_json: Vec<u8>,
    pub tree: HistoryTree,
}

/// Builds every canonical tree object bottom-up from a workspace [`Tree`].
/// Documents absent from `doc_blobs` (used when omitting unreadable files during
/// a pre-restore safety snapshot) are omitted from their parent folder's entries.
pub fn build_tree_objects<T>(
    tree: &Tree<T>,
    doc_blobs: &BTreeMap<ItemId, BlobHash>,
) -> (TreeHash, Vec<BuiltTreeObject>) {
    let mut objects: BTreeMap<TreeHash, BuiltTreeObject> = BTreeMap::new();
    let root_hash = build_nodes(tree.roots(), doc_blobs, &mut objects);
    (root_hash, objects.into_values().collect())
}

fn build_nodes<T>(
    nodes: &[Node<T>],
    doc_blobs: &BTreeMap<ItemId, BlobHash>,
    objects: &mut BTreeMap<TreeHash, BuiltTreeObject>,
) -> TreeHash {
    let mut entries = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node.kind {
            ItemKind::Folder => {
                let child_hash = build_nodes(&node.children, doc_blobs, objects);
                entries.push(HistoryTreeEntry::Folder {
                    id: node.id.clone(),
                    title: node.title.clone(),
                    tree: child_hash,
                });
            }
            ItemKind::Document => {
                if let Some(blob) = doc_blobs.get(&node.id) {
                    entries.push(HistoryTreeEntry::Document {
                        id: node.id.clone(),
                        title: node.title.clone(),
                        language: node.language.unwrap_or_default(),
                        blob: blob.clone(),
                    });
                }
            }
        }
    }
    let history_tree = HistoryTree { entries };
    let canonical_json = canonical_tree_json(&history_tree);
    let hash = tree_hash_of(&canonical_json);
    objects
        .entry(hash.clone())
        .or_insert_with(|| BuiltTreeObject {
            hash: hash.clone(),
            canonical_json,
            tree: history_tree,
        });
    hash
}

/// Flattened item from a historical commit tree, carrying `blob` for documents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlattenedCommitItem {
    pub id: ItemId,
    pub kind: ItemKind,
    pub parent_id: Option<ItemId>,
    pub title: Title,
    pub language: Option<Language>,
    pub blob: Option<BlobHash>,
}

impl FlattenedCommitItem {
    pub fn into_workspace_item(self) -> WorkspaceItem {
        WorkspaceItem {
            id: self.id,
            kind: self.kind,
            parent_id: self.parent_id,
            title: self.title,
            language: self.language,
        }
    }
}

/// Walks a historical root [`TreeHash`] in pre-order to produce all items.
pub fn flatten_commit_tree<E, FT>(
    root_hash: &TreeHash,
    mut load_tree: FT,
) -> Result<Vec<FlattenedCommitItem>, E>
where
    FT: FnMut(&TreeHash) -> Result<HistoryTree, E>,
{
    let mut out = Vec::new();
    flatten_rec(root_hash, None, &mut load_tree, &mut out)?;
    Ok(out)
}

fn flatten_rec<E, FT>(
    tree_hash: &TreeHash,
    parent_id: Option<ItemId>,
    load_tree: &mut FT,
    out: &mut Vec<FlattenedCommitItem>,
) -> Result<(), E>
where
    FT: FnMut(&TreeHash) -> Result<HistoryTree, E>,
{
    let tree = load_tree(tree_hash)?;
    for entry in tree.entries {
        match entry {
            HistoryTreeEntry::Folder { id, title, tree } => {
                out.push(FlattenedCommitItem {
                    id: id.clone(),
                    kind: ItemKind::Folder,
                    parent_id: parent_id.clone(),
                    title,
                    language: None,
                    blob: None,
                });
                flatten_rec(&tree, Some(id), load_tree, out)?;
            }
            HistoryTreeEntry::Document {
                id,
                title,
                language,
                blob,
            } => {
                out.push(FlattenedCommitItem {
                    id,
                    kind: ItemKind::Document,
                    parent_id: parent_id.clone(),
                    title,
                    language: Some(language),
                    blob: Some(blob),
                });
            }
        }
    }
    Ok(())
}

/// Collects every reachable `TreeHash` and `BlobHash` from `root_hash`.
pub fn collect_reachable_objects<E, FT>(
    root_hash: &TreeHash,
    load_tree: &mut FT,
    seen_trees: &mut BTreeSet<TreeHash>,
    seen_blobs: &mut BTreeSet<BlobHash>,
) -> Result<(), E>
where
    FT: FnMut(&TreeHash) -> Result<HistoryTree, E>,
{
    if !seen_trees.insert(root_hash.clone()) {
        return Ok(());
    }
    let tree = load_tree(root_hash)?;
    for entry in tree.entries {
        match entry {
            HistoryTreeEntry::Folder { tree, .. } => {
                collect_reachable_objects(&tree, load_tree, seen_trees, seen_blobs)?;
            }
            HistoryTreeEntry::Document { blob, .. } => {
                seen_blobs.insert(blob);
            }
        }
    }
    Ok(())
}

/// Collects every `ItemId` in `root_hash` and, if `folder_id` exists in the
/// tree, every descendant `ItemId` strictly inside `folder_id`'s subtree.
pub fn collect_tree_membership<E, FT>(
    root_hash: &TreeHash,
    folder_id: &ItemId,
    load_tree: &mut FT,
) -> Result<(BTreeSet<ItemId>, BTreeSet<ItemId>), E>
where
    FT: FnMut(&TreeHash) -> Result<HistoryTree, E>,
{
    fn walk<E, FT>(
        tree_hash: &TreeHash,
        folder_id: &ItemId,
        inside_folder: bool,
        load_tree: &mut FT,
        all_ids: &mut BTreeSet<ItemId>,
        descendants: &mut BTreeSet<ItemId>,
    ) -> Result<(), E>
    where
        FT: FnMut(&TreeHash) -> Result<HistoryTree, E>,
    {
        let tree = load_tree(tree_hash)?;
        for entry in tree.entries {
            let id = entry.id().clone();
            all_ids.insert(id.clone());
            if inside_folder {
                descendants.insert(id.clone());
            }
            if let HistoryTreeEntry::Folder { id, tree, .. } = entry {
                let child_inside = inside_folder || &id == folder_id;
                walk(
                    &tree,
                    folder_id,
                    child_inside,
                    load_tree,
                    all_ids,
                    descendants,
                )?;
            }
        }
        Ok(())
    }

    let mut all_ids = BTreeSet::new();
    let mut descendants = BTreeSet::new();
    walk(
        root_hash,
        folder_id,
        false,
        load_tree,
        &mut all_ids,
        &mut descendants,
    )?;
    Ok((all_ids, descendants))
}

/// Looks up an item's [`Title`] inside a historical commit tree, returning
/// `None` if the item is not present in that tree.
pub fn find_item_title_in_tree<E, FT>(
    root_hash: &TreeHash,
    target_id: &ItemId,
    load_tree: &mut FT,
) -> Result<Option<Title>, E>
where
    FT: FnMut(&TreeHash) -> Result<HistoryTree, E>,
{
    let tree = load_tree(root_hash)?;
    for entry in tree.entries {
        match entry {
            HistoryTreeEntry::Folder { id, title, tree } => {
                if &id == target_id {
                    return Ok(Some(title));
                }
                if let Some(found) = find_item_title_in_tree(&tree, target_id, load_tree)? {
                    return Ok(Some(found));
                }
            }
            HistoryTreeEntry::Document { id, title, .. } => {
                if &id == target_id {
                    return Ok(Some(title));
                }
            }
        }
    }
    Ok(None)
}
