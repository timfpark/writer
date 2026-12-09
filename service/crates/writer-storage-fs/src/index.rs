//! `.writer/workspace.json`: identifiers, exact titles, sibling order, names
//! on disk, and the record of a structural change in progress.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use writer_domain::{
    CommitId, ItemId, ItemKind, Language, MAX_DEPTH, MAX_ITEMS, Node, Title, Tree,
};

use super::disk::{self, Disk, FileIdentity};
use super::names;

/// The index format this backend writes.
pub(crate) const FORMAT: u64 = 1;

/// The in-memory index: each node's data is its name on disk.
pub(crate) type Index = Tree<String>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexFile {
    format: u64,
    items: Vec<Entry>,
    pending: Option<Pending>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    id: String,
    kind: Kind,
    title: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    items: Option<Vec<Entry>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Folder,
    Document,
}

/// A structural change recorded before its disk mutations.
///
/// Tagged by `"operation"` so existing `format: 1` indexes keep `"create"`,
/// `"rename"`, `"move"`, and `"delete"` unchanged while adding two-phase
/// `"restore"` recovery (ADR 0015).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "lowercase")]
pub(crate) enum Pending {
    Create(PendingMove),
    Rename(PendingMove),
    Move(PendingMove),
    Delete(PendingMove),
    Restore(PendingRestore),
}

/// A single-rename structural change (`create`, `rename`, `move`, or `delete`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingMove {
    pub id: String,
    /// The rename's source and target, as names relative to the workspace.
    pub source: Vec<String>,
    pub target: Vec<String>,
    pub source_identity: FileIdentity,
    /// The item's entry before the change; `None` for a create.
    pub previous: Option<Previous>,
}

/// Phase of a two-phase roll-forward restore recorded in `.writer/workspace.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RestorePhase {
    Vacate,
    Apply,
}

/// A pre-restore file or empty folder to clear during `"vacate"`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VacateEntry {
    pub path: Vec<String>,
    pub identity: FileIdentity,
}

/// A retained folder staged under `.writer/tmp/<stageId>/<itemId>` while its path changes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RetainedFolder {
    pub item_id: String,
    pub path: Vec<String>,
    pub identity: FileIdentity,
}

/// Two-phase roll-forward restore record (ADR 0015).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingRestore {
    pub phase: RestorePhase,
    pub commit_id: String,
    pub item_id: Option<String>,
    pub stage_id: String,
    pub vacate: Vec<VacateEntry>,
    pub retained_folders: Vec<RetainedFolder>,
    #[serde(default)]
    pub remove_folders: Vec<VacateEntry>,
    pub target_items: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Previous {
    pub parent_id: Option<String>,
    pub position: usize,
    pub entry: Entry,
}

/// Why a stored index cannot be used. The service never overwrites it.
#[derive(Debug)]
pub(crate) enum LoadError {
    Io(io::Error),
    Newer(u64),
    Invalid,
}

/// An index read from disk; `trimmed` is set when entries beyond the limits
/// were left out.
pub(crate) struct Loaded {
    pub index: Index,
    pub pending: Option<Pending>,
    pub trimmed: bool,
}

pub(crate) fn load(path: &Path) -> Result<Option<Loaded>, LoadError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(LoadError::Io(error)),
    };
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| LoadError::Invalid)?;
    match value.get("format").and_then(serde_json::Value::as_u64) {
        Some(FORMAT) => {}
        Some(format) if format > FORMAT => return Err(LoadError::Newer(format)),
        _ => return Err(LoadError::Invalid),
    }
    let file: IndexFile = serde_json::from_value(value).map_err(|_| LoadError::Invalid)?;
    if let Some(pending) = &file.pending {
        validate_pending(pending)?;
    }
    let mut seen = HashSet::new();
    let mut budget = MAX_ITEMS;
    let mut trimmed = false;
    let roots = nodes(file.items, 1, &mut seen, &mut budget, &mut trimmed)?;
    Ok(Some(Loaded {
        index: Tree::from_roots(roots),
        pending: file.pending,
        trimmed,
    }))
}

pub(crate) fn save(disk: &Disk, index: &Index, pending: Option<&Pending>) -> io::Result<()> {
    let file = IndexFile {
        format: FORMAT,
        items: entries(index.roots()),
        pending: pending.cloned(),
    };
    let mut bytes = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    bytes.push(b'\n');
    disk::write_atomic(disk, &disk.index, &bytes)
}

pub(crate) fn entry(node: &Node<String>) -> Entry {
    Entry {
        id: node.id.to_string(),
        kind: match node.kind {
            ItemKind::Folder => Kind::Folder,
            ItemKind::Document => Kind::Document,
        },
        title: node.title.as_str().to_owned(),
        name: node.data.clone(),
        language: node.language.map(|language| language.as_str().to_owned()),
        items: (node.kind == ItemKind::Folder).then(|| entries(&node.children)),
    }
}

pub(crate) fn entries_from_index(index: &Index) -> Vec<Entry> {
    entries(index.roots())
}

pub(crate) fn index_from_entries(raw: Vec<Entry>) -> Result<Index, LoadError> {
    let mut seen = HashSet::new();
    let mut budget = MAX_ITEMS;
    let mut trimmed = false;
    let roots = nodes(raw, 1, &mut seen, &mut budget, &mut trimmed)?;
    if trimmed {
        return Err(LoadError::Invalid);
    }
    Ok(Tree::from_roots(roots))
}

fn entries(nodes: &[Node<String>]) -> Vec<Entry> {
    nodes.iter().map(entry).collect()
}

/// The node an entry recorded, as a pending record stores it.
pub(crate) fn node(entry: Entry) -> Result<Node<String>, LoadError> {
    let mut seen = HashSet::new();
    let mut budget = MAX_ITEMS;
    let mut trimmed = false;
    nodes(vec![entry], 1, &mut seen, &mut budget, &mut trimmed)?
        .pop()
        .ok_or(LoadError::Invalid)
}

/// Converts entries, rejecting anything Writer would never write, and leaving
/// out entries deeper than the depth limit or beyond the item limit.
fn nodes(
    entries: Vec<Entry>,
    depth: usize,
    seen: &mut HashSet<ItemId>,
    budget: &mut usize,
    trimmed: &mut bool,
) -> Result<Vec<Node<String>>, LoadError> {
    let mut converted = Vec::with_capacity(entries.len());
    for entry in entries {
        let id = ItemId::parse(&entry.id).map_err(|_| LoadError::Invalid)?;
        let title = Title::parse(entry.title).map_err(|_| LoadError::Invalid)?;
        let kind = match entry.kind {
            Kind::Folder => ItemKind::Folder,
            Kind::Document => ItemKind::Document,
        };
        let valid_name = valid_component(&entry.name)
            && !entry.name.starts_with('.')
            && (kind == ItemKind::Folder || names::is_markdown(&entry.name));
        let valid_items = (kind == ItemKind::Folder) == entry.items.is_some();
        let language = match (kind, entry.language.as_deref()) {
            (ItemKind::Folder, None) => None,
            (ItemKind::Folder, Some(_)) => return Err(LoadError::Invalid),
            (ItemKind::Document, None) => Some(Language::default()),
            (ItemKind::Document, Some(tag)) => {
                Some(Language::parse(tag).map_err(|_| LoadError::Invalid)?)
            }
        };
        if !valid_name || !valid_items || !seen.insert(id.clone()) {
            return Err(LoadError::Invalid);
        }
        if depth > MAX_DEPTH || *budget == 0 {
            *trimmed = true;
            continue;
        }
        *budget -= 1;
        let mut node = Node::new(id, kind, title, entry.name);
        node.language = language;
        node.children = nodes(
            entry.items.unwrap_or_default(),
            depth + 1,
            seen,
            budget,
            trimmed,
        )?;
        converted.push(node);
    }
    Ok(converted)
}

/// A single path component that names an entry inside its directory.
fn valid_component(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

fn validate_pending(pending: &Pending) -> Result<(), LoadError> {
    let valid_path =
        |path: &[String]| !path.is_empty() && path.iter().all(|name| valid_component(name));
    match pending {
        Pending::Create(m) | Pending::Rename(m) | Pending::Move(m) | Pending::Delete(m) => {
            let valid = ItemId::parse(&m.id).is_ok()
                && valid_path(&m.source)
                && valid_path(&m.target)
                && m.previous.as_ref().is_none_or(|previous| {
                    previous
                        .parent_id
                        .as_deref()
                        .is_none_or(|parent| ItemId::parse(parent).is_ok())
                        && node(previous.entry.clone()).is_ok()
                });
            if valid {
                Ok(())
            } else {
                Err(LoadError::Invalid)
            }
        }
        Pending::Restore(r) => {
            let valid = CommitId::parse(&r.commit_id).is_ok()
                && r.item_id
                    .as_deref()
                    .is_none_or(|id| ItemId::parse(id).is_ok())
                && valid_component(&r.stage_id)
                && r.vacate.iter().all(|v| valid_path(&v.path))
                && r.retained_folders
                    .iter()
                    .all(|f| ItemId::parse(&f.item_id).is_ok() && valid_path(&f.path))
                && r.remove_folders.iter().all(|f| valid_path(&f.path))
                && index_from_entries(r.target_items.clone()).is_ok();
            if valid {
                Ok(())
            } else {
                Err(LoadError::Invalid)
            }
        }
    }
}
