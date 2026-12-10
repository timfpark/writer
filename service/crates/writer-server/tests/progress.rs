//! Writing progress endpoint exercised through the served router against
//! the filesystem backend in a temporary directory (ADR 0015).
//!
//! Titles, commit messages, and document content carry a synthetic marker.
//! Every error response is checked for it, and every test asserts on drop
//! that no log line at any level contains it.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use serde::de::DeserializeOwned;
use tempfile::TempDir;
use tower::ServiceExt;
use writer_agent::AgentCoordinator;
use writer_agent_contract::AgentServices;
use writer_api::{ItemKind, Problem, ProblemCode, ProgressGroupBy, ProgressReport};
use writer_domain::{
    CommitId, CommitKind, CommitMessage, HistoryBlobDump, HistoryCommitDump, HistoryDump,
    HistoryTree, HistoryTreeDump, HistoryTreeEntry, ItemId, Language, Markdown, NewItem, Placement,
    ProseCounts, Title, TreeHash, compute_commit_stats,
};
use writer_snapshots::SnapshotCoordinator;
use writer_storage::WorkspaceStore;
use writer_storage::history::{
    blob_hash_of, canonical_commit_json, canonical_tree_json, commit_id_of, tree_hash_of,
};
use writer_storage_fs::FilesystemStore;

const MARKER: &str = "SYNTHETICPROGRESSMARKER7c3e1b";

static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct LogWriter;

impl io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        LOGS.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capture_logs() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(|| LogWriter)
            .init();
    });
}

fn logs() -> String {
    String::from_utf8_lossy(&LOGS.lock().unwrap()).into_owned()
}

fn item_id(n: u16) -> ItemId {
    ItemId::parse(&format!("d1000000-0000-4000-8000-{n:012}")).unwrap()
}

fn title(text: &str) -> Title {
    Title::parse(text).unwrap()
}

fn markdown(text: &str) -> Markdown {
    Markdown::parse(text).unwrap()
}

struct Api {
    data: TempDir,
    store: Arc<FilesystemStore>,
    router: Router,
}

impl Drop for Api {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let captured = logs();
            assert!(
                !captured.contains(MARKER),
                "a log line contains the synthetic marker:\n{captured}"
            );
        }
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json<T: DeserializeOwned>(&self, status: StatusCode) -> T {
        assert_eq!(self.status, status, "body: {}", self.text());
        assert_eq!(self.headers[header::CONTENT_TYPE], "application/json");
        serde_json::from_slice(&self.body).unwrap()
    }

    fn problem(&self, code: ProblemCode) -> Problem {
        assert_eq!(self.status, code.status(), "body: {}", self.text());
        assert_eq!(
            self.headers[header::CONTENT_TYPE],
            "application/problem+json"
        );
        assert!(
            !self.text().contains(MARKER),
            "problem response leaked marker: {}",
            self.text()
        );
        let problem: Problem = serde_json::from_slice(&self.body).unwrap();
        assert_eq!(problem.code, code);
        problem
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Api {
    async fn open() -> Self {
        capture_logs();
        let data = tempfile::tempdir().unwrap();
        let store = Arc::new(FilesystemStore::open(data.path()).await.unwrap());
        let snapshots = Arc::new(SnapshotCoordinator::new());
        let router = writer_api::router_with_agent_and_snapshots(
            store.clone(),
            store.clone(),
            AgentServices::from_coordinator(Arc::new(AgentCoordinator::unconfigured(
                store.clone(),
                store.clone(),
            ))),
            snapshots,
        );
        Self {
            data,
            store,
            router,
        }
    }

    fn workspace_dir(&self) -> PathBuf {
        self.data.path().join("workspace")
    }

    async fn get(&self, uri: &str) -> Reply {
        let request = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        Reply {
            status,
            headers,
            body: body.to_vec(),
        }
    }
}

#[tokio::test]
async fn progress_reports_exact_counts_across_days_folders_renames_moves_deletions_and_recompute() {
    let api = Api::open().await;

    let folder_a = item_id(1);
    let folder_b = item_id(2);
    let doc_1 = item_id(3);
    let doc_2 = item_id(4);

    // Every title, content, and commit message carries MARKER to verify zero privacy leaks.
    let d1_v1 = format!("Lantern {MARKER} harbor.\n"); // 3 words
    let d1_v2 = format!("Lantern {MARKER} quiet stone quay.\n"); // +3 (quiet, stone, quay), -1 (harbor) => 5 words
    let d1_v3 = format!("Lantern {MARKER} quiet stone quay dawn tide.\n"); // +2 (dawn, tide) => 7 words
    let d2_v1 = format!("Foghorn {MARKER}.\n"); // 2 words

    let b1_v1 = blob_hash_of(d1_v1.as_bytes());
    let b1_v2 = blob_hash_of(d1_v2.as_bytes());
    let b1_v3 = blob_hash_of(d1_v3.as_bytes());
    let b2_v1 = blob_hash_of(d2_v1.as_bytes());

    let mut blobs_map = BTreeMap::new();
    blobs_map.insert(b1_v1.clone(), d1_v1.clone());
    blobs_map.insert(b1_v2.clone(), d1_v2.clone());
    blobs_map.insert(b1_v3.clone(), d1_v3.clone());
    blobs_map.insert(b2_v1.clone(), d2_v1.clone());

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
    let fa_1 = put_tree(vec![
        HistoryTreeEntry::Document {
            id: doc_1.clone(),
            title: title(&format!("Draft {MARKER}")),
            language: Language::En,
            blob: b1_v1,
        },
        HistoryTreeEntry::Document {
            id: doc_2.clone(),
            title: title(&format!("Notes {MARKER}")),
            language: Language::En,
            blob: b2_v1.clone(),
        },
    ]);
    let root_1 = put_tree(vec![
        HistoryTreeEntry::Folder {
            id: folder_a.clone(),
            title: title(&format!("Act One {MARKER}")),
            tree: fa_1,
        },
        HistoryTreeEntry::Folder {
            id: folder_b.clone(),
            title: title(&format!("Act Two {MARKER}")),
            tree: empty_t.clone(),
        },
    ]);

    let fa_2 = put_tree(vec![
        HistoryTreeEntry::Document {
            id: doc_1.clone(),
            title: title(&format!("Draft {MARKER}")),
            language: Language::En,
            blob: b1_v2.clone(),
        },
        HistoryTreeEntry::Document {
            id: doc_2.clone(),
            title: title(&format!("Notes {MARKER}")),
            language: Language::En,
            blob: b2_v1.clone(),
        },
    ]);
    let root_2 = put_tree(vec![
        HistoryTreeEntry::Folder {
            id: folder_a.clone(),
            title: title(&format!("Act One {MARKER}")),
            tree: fa_2,
        },
        HistoryTreeEntry::Folder {
            id: folder_b.clone(),
            title: title(&format!("Act Two {MARKER}")),
            tree: empty_t.clone(),
        },
    ]);

    // C3: rename doc_1 and move it from folder_a to folder_b (zero words added/removed).
    let fa_3 = put_tree(vec![HistoryTreeEntry::Document {
        id: doc_2.clone(),
        title: title(&format!("Notes {MARKER}")),
        language: Language::En,
        blob: b2_v1,
    }]);
    let fb_3 = put_tree(vec![HistoryTreeEntry::Document {
        id: doc_1.clone(),
        title: title(&format!("Renamed Harbor {MARKER}")),
        language: Language::En,
        blob: b1_v2,
    }]);
    let root_3 = put_tree(vec![
        HistoryTreeEntry::Folder {
            id: folder_a.clone(),
            title: title(&format!("Act One {MARKER}")),
            tree: fa_3,
        },
        HistoryTreeEntry::Folder {
            id: folder_b.clone(),
            title: title(&format!("Act Two {MARKER}")),
            tree: fb_3,
        },
    ]);

    // C4: expand doc_1 inside folder_b and delete doc_2 from folder_a.
    let fb_4 = put_tree(vec![HistoryTreeEntry::Document {
        id: doc_1.clone(),
        title: title(&format!("Renamed Harbor {MARKER}")),
        language: Language::En,
        blob: b1_v3,
    }]);
    let root_4 = put_tree(vec![
        HistoryTreeEntry::Folder {
            id: folder_a.clone(),
            title: title(&format!("Act One {MARKER}")),
            tree: empty_t,
        },
        HistoryTreeEntry::Folder {
            id: folder_b.clone(),
            title: title(&format!("Act Two {MARKER}")),
            tree: fb_4,
        },
    ]);

    let specs = [
        (
            "2026-11-01T10:00:00.000Z",
            CommitKind::Commit,
            Some(format!("Start {MARKER}")),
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
            Some(format!("Move {MARKER}")),
            root_3,
        ),
        (
            "2026-11-04T15:00:00.000Z",
            CommitKind::Commit,
            Some(format!("Revise {MARKER}")),
            root_4,
        ),
    ];

    let mut commits = Vec::new();
    let mut prev_id: Option<CommitId> = None;
    let mut prev_tree: Option<TreeHash> = None;
    let mut prev_total = ProseCounts::default();
    let mut latest_counts: BTreeMap<ItemId, ProseCounts> = BTreeMap::new();

    for (idx, (created_at, kind, msg, root_hash)) in specs.into_iter().enumerate() {
        let message = msg.map(|m| CommitMessage::parse(m).unwrap());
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
            |id| Ok(latest_counts.get(id).copied()),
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

    let c4_id = prev_id.clone().unwrap();

    // Populate working tree matching C4.
    api.store
        .create(NewItem::folder(
            folder_a.clone(),
            title(&format!("Act One {MARKER}")),
            Placement::default(),
        ))
        .await
        .unwrap();
    api.store
        .create(NewItem::folder(
            folder_b.clone(),
            title(&format!("Act Two {MARKER}")),
            Placement::default(),
        ))
        .await
        .unwrap();
    api.store
        .create(NewItem::document(
            doc_1.clone(),
            title(&format!("Renamed Harbor {MARKER}")),
            Placement {
                parent_id: Some(folder_b.clone()),
                before_id: None,
            },
            markdown(&d1_v3),
            Language::En,
        ))
        .await
        .unwrap();

    api.store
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

    // Delete C4's stats file on disk to exercise on-demand recomputation through HTTP.
    let (p4, r4) = c4_id.shard();
    fs::remove_file(
        api.workspace_dir()
            .join(format!(".writer/history/stats/{p4}/{r4}.json")),
    )
    .unwrap();

    // 1. Workspace daily progress in UTC.
    let ws: ProgressReport = api
        .get("/api/v1/progress?from=2026-11-01&to=2026-11-04&groupBy=day&tzOffsetMin=0")
        .await
        .json(StatusCode::OK);
    assert_eq!(ws.group_by, ProgressGroupBy::Day);
    assert_eq!(ws.totals.words_added, 10);
    assert_eq!(ws.totals.words_removed, 3);
    assert_eq!(ws.totals.net_words, 7);
    assert_eq!(ws.totals.total_words, 7);
    assert_eq!(ws.totals.commit_count, 4);
    assert_eq!(ws.buckets.len(), 4);
    assert_eq!(ws.buckets[0].date, "2026-11-01");
    assert_eq!(ws.buckets[0].words_added, 8);
    assert_eq!(ws.buckets[0].words_removed, 1);
    assert_eq!(ws.buckets[3].date, "2026-11-04");
    assert_eq!(ws.buckets[3].words_added, 2);
    assert_eq!(ws.buckets[3].words_removed, 2);

    // 2. Document progress continues seamlessly across rename and move.
    let doc_report: ProgressReport = api
        .get(&format!(
            "/api/v1/progress?from=2026-11-01T00:00:00Z&to=2026-11-04T23:59:59.999Z&itemId={doc_1}&groupBy=commit"
        ))
        .await
        .json(StatusCode::OK);
    assert_eq!(doc_report.group_by, ProgressGroupBy::Commit);
    assert_eq!(doc_report.totals.words_added, 8);
    assert_eq!(doc_report.totals.words_removed, 1);
    assert_eq!(doc_report.totals.total_words, 7);
    assert_eq!(doc_report.buckets.len(), 4);
    assert_eq!(doc_report.by_item.len(), 1);
    assert_eq!(doc_report.by_item[0].kind, ItemKind::Document);
    assert!(!doc_report.by_item[0].deleted);

    // 3. Folder rollup for Act One includes Doc 2's deletion and excludes Doc 1's later edit in Act Two.
    let fa_report: ProgressReport = api
        .get(&format!(
            "/api/v1/progress?from=2026-11-01&to=2026-11-04&itemId={folder_a}"
        ))
        .await
        .json(StatusCode::OK);
    assert_eq!(fa_report.totals.words_added, 8);
    assert_eq!(fa_report.totals.words_removed, 3);
    assert_eq!(fa_report.totals.total_words, 0);

    // 4. Deleted document remains queryable and carries deleted = true in workspace byItem.
    let del_report: ProgressReport = api
        .get(&format!(
            "/api/v1/progress?from=2026-11-01&to=2026-11-04&itemId={doc_2}"
        ))
        .await
        .json(StatusCode::OK);
    assert_eq!(del_report.totals.words_added, 2);
    assert_eq!(del_report.totals.words_removed, 2);
    assert_eq!(del_report.totals.total_words, 0);
    assert!(del_report.by_item[0].deleted);

    // 5. Default query with no parameters returns 200 with 30 daily buckets.
    let default_report: ProgressReport = api.get("/api/v1/progress").await.json(StatusCode::OK);
    assert_eq!(default_report.group_by, ProgressGroupBy::Day);
    assert_eq!(default_report.buckets.len(), 30);
}

#[tokio::test]
async fn progress_validates_parameters_and_never_leaks_marker() {
    let api = Api::open().await;

    // Invalid from / to / reversed / range > 366 days / tzOffsetMin / itemId / groupBy -> 400
    for uri in [
        format!("/api/v1/progress?from={MARKER}"),
        format!("/api/v1/progress?to={MARKER}"),
        "/api/v1/progress?from=2026-11-10&to=2026-11-01".to_owned(),
        "/api/v1/progress?from=2025-01-01&to=2026-01-02&groupBy=day".to_owned(),
        "/api/v1/progress?from=2026-11-01&to=2026-11-02&tzOffsetMin=900".to_owned(),
        "/api/v1/progress?from=2026-11-01&to=2026-11-02&tzOffsetMin=-900".to_owned(),
        format!("/api/v1/progress?itemId={MARKER}"),
        format!("/api/v1/progress?groupBy={MARKER}"),
    ] {
        api.get(&uri).await.problem(ProblemCode::MalformedRequest);
    }

    // Unknown valid UUID -> 404
    let unknown = item_id(999);
    api.get(&format!("/api/v1/progress?itemId={unknown}"))
        .await
        .problem(ProblemCode::NotFound);
}
