//! Integration tests for ADR 0011, ADR 0013, and ADR 0014 book-scoped living
//! artifacts (`Story notes` and `Timeline`), chapter-settled triggers, writer
//! overrides (`Edited by you`), `Revert to extracted`, passage-anchored
//! suppressions, continuity checking with both passages, Chat `What it read`
//! living-artifact sources, technical nonfiction quietness gates, book-root
//! move re-scoping, and zero-prose privacy.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;
use writer_agent::{AgentCoordinator, PromptRegistry};
use writer_agent_contract::AgentServices;
use writer_api::{
    ArtifactEntry, ArtifactKind, ArtifactList, ArtifactProvenance, BackgroundAgent, Document,
    DocumentFindings, DocumentSettlement, Problem, ReadSourceKind, Thread, TurnDoneEvent,
};
use writer_provider_scripted::{ScriptedConfig, ScriptedProvider};
use writer_storage_fs::FilesystemStore;

fn router_with_agent(
    store: Arc<FilesystemStore>,
    agent_store: Arc<FilesystemStore>,
    agent: Arc<AgentCoordinator>,
) -> axum::Router {
    writer_api::router_with_agent(store, agent_store, AgentServices::from_coordinator(agent))
}

const SYNTHETIC_MARKER: &str = "SYNTHETIC-ARTIFACT-MARKER-K8P3";

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

struct BufferWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for BufferWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = BufferWriter;

    fn make_writer(&'a self) -> Self::Writer {
        BufferWriter(Arc::clone(&self.0))
    }
}

fn pad_fiction_chapter(core_paragraphs: &[&str]) -> String {
    let filler = "Salt wind pressed against the cedar shutters above the harbor slips while the tide crept up the stone pilings below the timber wharf. \"Keep the ledger dry until the ferry clears the outer bar,\" Mara called from the doorway, tightening the wool scarf around her collar as gulls wheeled low over the breakwater.";
    let mut parts: Vec<String> = core_paragraphs.iter().map(|s| (*s).to_owned()).collect();
    while parts
        .iter()
        .map(|p| p.split_whitespace().count())
        .sum::<usize>()
        < 430
    {
        parts.push(filler.to_owned());
    }
    format!("{}\n", parts.join("\n\n"))
}

fn synthetic_tech_doc_over_400_words() -> String {
    let mut doc = String::from(
        "# Write-Ahead Log Storage\n\n## Commit Protocol\n\nEvery write appends a framed record before renaming.\n\n| Step | File | Barrier |\n|------|------|---------|\n| 1 | `.store/tmp/id` | `sync_all` |\n\n```json\n{\"version\": 1}\n```\n\n## Recovery Guarantees\n\n",
    );
    let para = "During startup recovery the storage engine replays every verified segment sequentially from the last compacted checkpoint and discards incomplete trailing bytes whose checksum fails verification without altering previously committed immutable snapshots.";
    while doc.split_whitespace().count() < 430 {
        doc.push_str(para);
        doc.push_str("\n\n");
    }
    doc
}

fn parse_sse_events(body: &str) -> Vec<(String, Value)> {
    let mut events = Vec::new();
    let mut current_event = String::new();
    let mut data_lines = Vec::new();
    for line in body.lines() {
        if line.is_empty() {
            if !data_lines.is_empty() {
                let data = data_lines.join("\n");
                if let Ok(val) = serde_json::from_str::<Value>(&data) {
                    events.push((current_event.clone(), val));
                }
                current_event.clear();
                data_lines.clear();
            }
            continue;
        }
        if let Some(ev) = line.strip_prefix("event:") {
            current_event = ev.trim().to_owned();
        } else if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.trim().to_owned());
        }
    }
    events
}

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req_body = match body {
        Some(val) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(val.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn wait_for<F, Fut>(mut predicate: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..80 {
        if predicate().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for background chapter-settled condition");
}

#[tokio::test]
async fn story_notes_timeline_continuity_overrides_suppression_chat_and_privacy() {
    let logs = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let scripted = ScriptedProvider::new(ScriptedConfig {
        first_token_delay: Duration::ZERO,
        per_1000_words_delay: Duration::ZERO,
        followup_first_token_delay: Duration::ZERO,
        tokens_per_second: 500,
        review_delay: Duration::ZERO,
        ..ScriptedConfig::default()
    });
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        Arc::new(scripted),
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store.clone(), Arc::clone(&agent));

    let book_id = "10000000-0000-4000-8000-000000000001";
    let ch1_id = "10000000-0000-4000-8000-000000000011";
    let ch2_id = "10000000-0000-4000-8000-000000000012";
    let tech_id = "10000000-0000-4000-8000-000000000099";

    // Create book folder + Chapter 1 + Chapter 2 (with planted contradiction on Brass Lantern and Maren's hair)
    // + a technical nonfiction document.
    let (status, _) = send_json(
        &app,
        "POST",
        "/api/v1/folders",
        Some(json!({
            "folderId": book_id,
            "parentId": null,
            "beforeId": null,
            "title": "The Salt Lantern"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let ch1_md = pad_fiction_chapter(&[
        &format!(
            "Monday morning broke grey over the harbor pier as Maren Lind carried the {SYNTHETIC_MARKER} satchel."
        ),
        "Maren Lind had bright red hair braided down her back.",
        "The brass lantern threw a pale green light through its green glass chimney.",
    ]);
    let (status, ch1_body) = send_json(
        &app,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": ch1_id,
            "parentId": book_id,
            "beforeId": null,
            "title": "Chapter 1",
            "markdown": ch1_md
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let ch1_doc: Document = serde_json::from_str(&ch1_body).unwrap();

    let ch2_md = pad_fiction_chapter(&[
        "Tuesday afternoon arrived with salt spray sweeping the outer quay.",
        "Maren tucked her jet-black hair behind her ear beside the steps.",
        "The brass lantern threw a cold blue light through its blue glass chimney.",
    ]);
    let (status, _) = send_json(
        &app,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": ch2_id,
            "parentId": book_id,
            "beforeId": null,
            "title": "Chapter 2",
            "markdown": ch2_md
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = send_json(
        &app,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": tech_id,
            "parentId": null,
            "beforeId": null,
            "title": "Storage Engine Spec",
            "markdown": synthetic_tech_doc_over_400_words()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // 1. Trigger chapter settlement for Chapter 1, Chapter 2, and the technical nonfiction doc.
    for doc_id in [ch1_id, ch2_id, tech_id] {
        let (st, body) = send_json(
            &app,
            "POST",
            &format!("/api/v1/documents/{doc_id}/settlements"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let res: DocumentSettlement = serde_json::from_str(&body).unwrap();
        assert!(res.queued);
    }

    // Wait for both chapters' Story notes, Timeline, and Chapter 2's continuity findings to land.
    wait_for(|| async {
        let (_, body) = send_json(
            &app,
            "GET",
            &format!("/api/v1/artifacts?bookRootId={book_id}"),
            None,
        )
        .await;
        let list: ArtifactList = serde_json::from_str(&body).unwrap();
        let has_lantern = list.items.iter().any(|e| {
            e.artifact_kind == ArtifactKind::StoryNotes
                && e.title == "Brass Lantern"
                && e.citations.len() == 2
        });
        let has_timeline = list
            .items
            .iter()
            .filter(|e| e.artifact_kind == ArtifactKind::Timeline)
            .count()
            >= 2;
        if !has_lantern || !has_timeline {
            return false;
        }
        let (_, f_body) = send_json(
            &app,
            "GET",
            &format!("/api/v1/documents/{ch2_id}/findings"),
            None,
        )
        .await;
        let findings: DocumentFindings = serde_json::from_str(&f_body).unwrap();
        findings
            .items
            .iter()
            .any(|f| f.agent == BackgroundAgent::Continuity && f.passages.len() >= 2)
    })
    .await;

    // Verify technical nonfiction document remained completely silent (0 artifacts, 0 findings).
    let (_, tech_artifacts_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/artifacts?bookRootId={tech_id}"),
        None,
    )
    .await;
    let tech_artifacts: ArtifactList = serde_json::from_str(&tech_artifacts_body).unwrap();
    assert!(tech_artifacts.items.is_empty());

    // Verify Story notes & Timeline entries and Conflict provenance on Brass Lantern & Maren Lind.
    let (_, list_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/artifacts?bookRootId={book_id}"),
        None,
    )
    .await;
    let list: ArtifactList = serde_json::from_str(&list_body).unwrap();
    let lantern = list
        .items
        .iter()
        .find(|e| e.artifact_kind == ArtifactKind::StoryNotes && e.title == "Brass Lantern")
        .expect("Brass Lantern entry");
    assert_eq!(lantern.provenance, ArtifactProvenance::Conflict);
    assert_eq!(lantern.citations.len(), 2);
    assert!(!lantern.stale);

    let maren = list
        .items
        .iter()
        .find(|e| e.artifact_kind == ArtifactKind::StoryNotes && e.title == "Maren Lind")
        .expect("Maren Lind canonicalized entry");
    assert_eq!(maren.provenance, ArtifactProvenance::Conflict);
    assert_eq!(maren.citations.len(), 2);

    // Verify Chapter 2's continuity findings cite BOTH chapters' passages!
    let (_, ch2_f_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/documents/{ch2_id}/findings"),
        None,
    )
    .await;
    let ch2_findings: DocumentFindings = serde_json::from_str(&ch2_f_body).unwrap();
    let lantern_finding = ch2_findings
        .items
        .iter()
        .find(|f| f.agent == BackgroundAgent::Continuity && f.note.contains("Brass Lantern"))
        .expect("Brass Lantern continuity finding in Chapter 2");
    assert_eq!(lantern_finding.passages.len(), 2);
    assert_eq!(lantern_finding.passages[0].document_id, ch2_id);
    assert_eq!(lantern_finding.passages[1].document_id, ch1_id);

    // 2. Writer edits Brass Lantern inline (`Save` -> `Edited by you`, blue glass):
    //    Immediately clears Chapter 2's Brass Lantern flag and flags Chapter 1 instead!
    let (st, ov_body) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/artifacts/{}/override", lantern.entry_id),
        Some(json!({
            "title": "Brass Lantern",
            "fields": { "fact": format!("blue glass lantern ({SYNTHETIC_MARKER})") }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let updated_lantern: ArtifactEntry = serde_json::from_str(&ov_body).unwrap();
    assert_eq!(updated_lantern.provenance, ArtifactProvenance::EditedByYou);

    wait_for(|| async {
        let (_, f1_body) = send_json(
            &app,
            "GET",
            &format!("/api/v1/documents/{ch1_id}/findings"),
            None,
        )
        .await;
        let (_, f2_body) = send_json(
            &app,
            "GET",
            &format!("/api/v1/documents/{ch2_id}/findings"),
            None,
        )
        .await;
        let f1: DocumentFindings = serde_json::from_str(&f1_body).unwrap();
        let f2: DocumentFindings = serde_json::from_str(&f2_body).unwrap();
        let ch1_flagged = f1
            .items
            .iter()
            .any(|f| f.agent == BackgroundAgent::Continuity && f.note.contains("Brass Lantern"));
        let ch2_cleared = !f2
            .items
            .iter()
            .any(|f| f.agent == BackgroundAgent::Continuity && f.note.contains("Brass Lantern"));
        ch1_flagged && ch2_cleared
    })
    .await;

    // 3. Re-extracting Chapter 1 after an unrelated edit preserves the writer's `Edited by you` override!
    let ch1_edited = format!("{ch1_md}\nA gull settled quietly onto the stone mooring post.\n");
    let (st, _) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/documents/{ch1_id}/content"),
        Some(json!({
            "markdown": ch1_edited,
            "baseRevision": ch1_doc.revision
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_json(
        &app,
        "POST",
        &format!("/api/v1/documents/{ch1_id}/settlements"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let (_, after_reextract_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/artifacts?bookRootId={book_id}&kind=storyNotes"),
        None,
    )
    .await;
    let after_reextract: ArtifactList = serde_json::from_str(&after_reextract_body).unwrap();
    let lantern_after = after_reextract
        .items
        .iter()
        .find(|e| e.entry_id == lantern.entry_id)
        .unwrap();
    assert_eq!(lantern_after.provenance, ArtifactProvenance::EditedByYou);
    assert!(
        lantern_after
            .fields
            .get("fact")
            .unwrap()
            .contains("blue glass lantern")
    );

    // 4. Chat turn about Chapter 1 carries the active book's Story notes and Timeline,
    //    and `What it read` lists both living artifacts!
    let thread_id = "20000000-0000-4000-8000-000000000001";
    let turn_id = "20000000-0000-4000-8000-000000000002";
    let (st, t_body) = send_json(
        &app,
        "POST",
        "/api/v1/threads",
        Some(json!({
            "threadId": thread_id,
            "documentId": ch1_id,
            "documentTitle": "Chapter 1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let _thread: Thread = serde_json::from_str(&t_body).unwrap();

    let (st, sse_body) = send_json(
        &app,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": turn_id,
            "message": "Does this chapter match the rest of my book?",
            "document": {
                "title": "Chapter 1",
                "content": ch1_edited
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let events = parse_sse_events(&sse_body);
    let (_, done_val) = events
        .iter()
        .find(|(ev, _)| ev == "done")
        .expect("done event");
    let done: TurnDoneEvent = serde_json::from_value(done_val.clone()).unwrap();
    let artifact_sources: Vec<_> = done
        .turn
        .what_it_read
        .sources
        .iter()
        .filter(|s| s.kind == ReadSourceKind::LivingArtifact)
        .collect();
    assert!(
        artifact_sources
            .iter()
            .any(|s| s.artifact_kind.as_deref() == Some("storyNotes")),
        "What it read must include storyNotes: {artifact_sources:?}"
    );
    assert!(
        artifact_sources
            .iter()
            .any(|s| s.artifact_kind.as_deref() == Some("timeline")),
        "What it read must include timeline: {artifact_sources:?}"
    );

    // 5. Revert to extracted (`DELETE /override` -> 204) restores Conflict provenance.
    let (st, _) = send_json(
        &app,
        "DELETE",
        &format!("/api/v1/artifacts/{}/override", lantern.entry_id),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, reverted_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/artifacts?bookRootId={book_id}&kind=storyNotes"),
        None,
    )
    .await;
    let reverted: ArtifactList = serde_json::from_str(&reverted_body).unwrap();
    let lantern_rev = reverted
        .items
        .iter()
        .find(|e| e.entry_id == lantern.entry_id)
        .unwrap();
    assert_eq!(lantern_rev.provenance, ArtifactProvenance::Conflict);

    // 6. Delete entry (`DELETE /artifacts/{entryId}` -> 204) suppresses it cleanly.
    let (st, _) = send_json(
        &app,
        "DELETE",
        &format!("/api/v1/artifacts/{}", maren.entry_id),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, after_del_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/artifacts?bookRootId={book_id}&kind=storyNotes"),
        None,
    )
    .await;
    let after_del: ArtifactList = serde_json::from_str(&after_del_body).unwrap();
    assert!(!after_del.items.iter().any(|e| e.entry_id == maren.entry_id));

    // 7. Validation error response with synthetic marker never leaks marker.
    let (st, err_body) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/artifacts/{}/override", lantern.entry_id),
        Some(json!({
            "title": format!("   \n{SYNTHETIC_MARKER}   "),
            "fields": {}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let problem: Problem = serde_json::from_str(&err_body).unwrap();
    assert!(!err_body.contains(SYNTHETIC_MARKER));
    assert!(!problem.detail.contains(SYNTHETIC_MARKER));

    // 8. Zero-prose privacy check: synthetic marker NEVER appears in logs!
    let log_text = logs.text();
    assert!(
        !log_text.contains(SYNTHETIC_MARKER),
        "synthetic marker leaked into logs: {log_text}"
    );
}

#[tokio::test]
async fn sibling_recheck_deduplicates_continuity_finding_to_single_owner() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let scripted = ScriptedProvider::new(ScriptedConfig {
        first_token_delay: Duration::ZERO,
        per_1000_words_delay: Duration::ZERO,
        followup_first_token_delay: Duration::ZERO,
        tokens_per_second: 500,
        review_delay: Duration::ZERO,
        ..ScriptedConfig::default()
    });
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        Arc::new(scripted),
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store.clone(), Arc::clone(&agent));

    let book_id = "11000000-0000-4000-8000-000000000001";
    let ch1_id = "11000000-0000-4000-8000-000000000011";
    let ch2_id = "11000000-0000-4000-8000-000000000012";

    assert_eq!(
        send_json(
            &app,
            "POST",
            "/api/v1/folders",
            Some(json!({
                "folderId": book_id,
                "parentId": null,
                "beforeId": null,
                "title": "Dedup Book"
            })),
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        send_json(
            &app,
            "POST",
            "/api/v1/documents",
            Some(json!({
                "documentId": ch1_id,
                "parentId": book_id,
                "beforeId": null,
                "title": "Chapter 1",
                "markdown": pad_fiction_chapter(&[
                    "The brass lantern threw a pale green light through its green glass chimney."
                ])
            })),
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        send_json(
            &app,
            "POST",
            "/api/v1/documents",
            Some(json!({
                "documentId": ch2_id,
                "parentId": book_id,
                "beforeId": null,
                "title": "Chapter 2",
                "markdown": pad_fiction_chapter(&[
                    "The brass lantern threw a cold blue light through its blue glass chimney."
                ])
            })),
        )
        .await
        .0,
        StatusCode::CREATED
    );

    // Settle Chapter 1, then settle Chapter 2 (which triggers a sibling recheck on Chapter 1).
    let ch1_item = writer_domain::ItemId::parse(ch1_id).unwrap();
    let ch2_item = writer_domain::ItemId::parse(ch2_id).unwrap();
    assert!(agent.settle_document_now(ch1_item.clone(), true).await);
    assert!(agent.settle_document_now(ch2_item.clone(), true).await);
    // Allow the queued sibling recheck on Chapter 1 to run to completion too.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let (_, f1_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/documents/{ch1_id}/findings"),
        None,
    )
    .await;
    let (_, f2_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/documents/{ch2_id}/findings"),
        None,
    )
    .await;
    let f1: DocumentFindings = serde_json::from_str(&f1_body).unwrap();
    let f2: DocumentFindings = serde_json::from_str(&f2_body).unwrap();

    // Exactly ONE canonical finding across both chapters (owned by later Chapter 2),
    // carrying both passages in `passages[]`.
    assert_eq!(f2.items.len(), 1);
    assert!(
        f1.items.is_empty(),
        "sibling recheck must not store a duplicate copy under Chapter 1: {:?}",
        f1.items
    );
    let fid = &f2.items[0].id;
    assert_eq!(f2.items[0].passages.len(), 2);

    // Audit lookup and single DELETE reach the sole copy cleanly without leaving orphans.
    let (audit_status, _) =
        send_json(&app, "GET", &format!("/api/v1/findings/{fid}/audit"), None).await;
    assert_eq!(audit_status, StatusCode::OK);
    let (del_status, _) = send_json(&app, "DELETE", &format!("/api/v1/findings/{fid}"), None).await;
    assert_eq!(del_status, StatusCode::NO_CONTENT);
    let (del_again, _) = send_json(&app, "DELETE", &format!("/api/v1/findings/{fid}"), None).await;
    assert_eq!(del_again, StatusCode::NOT_FOUND);

    let (_, f1_after) = send_json(
        &app,
        "GET",
        &format!("/api/v1/documents/{ch1_id}/findings"),
        None,
    )
    .await;
    let (_, f2_after) = send_json(
        &app,
        "GET",
        &format!("/api/v1/documents/{ch2_id}/findings"),
        None,
    )
    .await;
    assert!(
        serde_json::from_str::<DocumentFindings>(&f1_after)
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        serde_json::from_str::<DocumentFindings>(&f2_after)
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn unparseable_model_output_preserves_existing_slices_and_allows_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use writer_agent::{
        AgentFuture, ModelChatRequest, ModelProvider, ModelReplyStream, ModelStructuredRequest,
        ReplyError, ReplyErrorKind, StructuredCompletion,
    };

    struct ScriptedJsonProvider {
        responses: Mutex<std::collections::VecDeque<String>>,
        calls: AtomicUsize,
    }

    impl ModelProvider for ScriptedJsonProvider {
        fn status(&self) -> AgentFuture<'_, writer_agent::PairWriterStatus> {
            Box::pin(async {
                ScriptedProvider::new(ScriptedConfig::default())
                    .status()
                    .await
            })
        }
        fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
            Box::pin(async { Ok(vec!["test-model".to_owned()]) })
        }
        fn stream_chat(
            &self,
            _request: ModelChatRequest,
        ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
            Box::pin(async {
                Err(ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "unused".to_owned(),
                })
            })
        }
        fn complete_structured(
            &self,
            _request: ModelStructuredRequest,
        ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let content = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| "{\"findings\": []}".to_owned());
            Box::pin(async move {
                Ok(StructuredCompletion {
                    content,
                    model: "test-model".to_owned(),
                    metrics: None,
                })
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let book_id = "12000000-0000-4000-8000-000000000001";
    let ch1_id = "12000000-0000-4000-8000-000000000011";

    let valid_notes_v1 = json!({
        "entries": [{
            "category": "object",
            "entity": "Brass Lantern",
            "fact": "green glass chimney",
            "quote": "The brass lantern threw a pale green light through its green glass chimney."
        }]
    })
    .to_string();
    let valid_timeline_v1 = json!({
        "entries": [{
            "when": "Monday morning",
            "event": "Maren reached the lockhouse.",
            "quote": "Monday morning broke grey over the harbor pier as Maren Lind reached the lockhouse."
        }]
    })
    .to_string();
    let valid_notes_v2 = json!({
        "entries": [{
            "category": "object",
            "entity": "Brass Lantern",
            "fact": "amber glass chimney",
            "quote": "The brass lantern threw a warm amber light through its amber glass chimney."
        }]
    })
    .to_string();
    let valid_timeline_v2 = valid_timeline_v1.clone();

    let provider = Arc::new(ScriptedJsonProvider {
        responses: Mutex::new(std::collections::VecDeque::from([
            // Settle 1: valid notes, valid timeline, valid continuity
            valid_notes_v1,
            valid_timeline_v1,
            "{\"findings\": []}".to_owned(),
            // Settle 2 (after edit): truncated invalid JSON on story notes -> must NOT wipe slice!
            "{\"entries\": [{\"category\": \"object\", \"name\": \"Br".to_owned(),
            // Settle 3 (retry on same revision): valid notes, truncated timeline -> notes saved, old timeline kept!
            valid_notes_v2,
            "{\"entries\": [{\"when\": \"Mon".to_owned(),
            // Settle 4 (retry): story notes already at current rev (skipped!), timeline succeeds, continuity succeeds.
            valid_timeline_v2,
            "{\"findings\": []}".to_owned(),
        ])),
        calls: AtomicUsize::new(0),
    });
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        provider.clone(),
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store.clone(), Arc::clone(&agent));

    assert_eq!(
        send_json(
            &app,
            "POST",
            "/api/v1/folders",
            Some(json!({
                "folderId": book_id,
                "parentId": null,
                "beforeId": null,
                "title": "Parse Safety Book"
            })),
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let ch1_v1 = pad_fiction_chapter(&[
        "Monday morning broke grey over the harbor pier as Maren Lind reached the lockhouse.",
        "The brass lantern threw a pale green light through its green glass chimney.",
    ]);
    let (st, ch1_body) = send_json(
        &app,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": ch1_id,
            "parentId": book_id,
            "beforeId": null,
            "title": "Chapter 1",
            "markdown": ch1_v1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let ch1_doc: Document = serde_json::from_str(&ch1_body).unwrap();
    let ch1_item = writer_domain::ItemId::parse(ch1_id).unwrap();

    // Settle 1 populates Story notes + Timeline.
    assert!(agent.settle_document_now(ch1_item.clone(), true).await);
    let (_, list_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/artifacts?bookRootId={book_id}"),
        None,
    )
    .await;
    let list: ArtifactList = serde_json::from_str(&list_body).unwrap();
    assert_eq!(list.items.len(), 2);

    // Edit chapter so revision changes, then settle with truncated JSON response.
    let ch1_v2 = pad_fiction_chapter(&[
        "Monday morning broke grey over the harbor pier as Maren Lind reached the lockhouse.",
        "The brass lantern threw a warm amber light through its amber glass chimney.",
    ]);
    assert_eq!(
        send_json(
            &app,
            "PUT",
            &format!("/api/v1/documents/{ch1_id}/content"),
            Some(json!({
                "markdown": ch1_v2,
                "baseRevision": ch1_doc.revision
            })),
        )
        .await
        .0,
        StatusCode::OK
    );

    // Settle 2 fails to parse -> returns false, preserves BOTH previous slices untouched!
    assert!(!agent.settle_document_now(ch1_item.clone(), true).await);
    let (_, after_bad_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/artifacts?bookRootId={book_id}"),
        None,
    )
    .await;
    let after_bad: ArtifactList = serde_json::from_str(&after_bad_body).unwrap();
    assert_eq!(after_bad.items.len(), 2);
    assert!(after_bad.items.iter().any(|e| {
        e.artifact_kind == ArtifactKind::StoryNotes
            && e.fields.get("fact").map(String::as_str) == Some("green glass chimney")
    }));

    // Settle 3 retries on the SAME revision: story notes updates, timeline parse fails -> old timeline preserved!
    assert!(!agent.settle_document_now(ch1_item.clone(), true).await);
    let (_, after_partial_body) = send_json(
        &app,
        "GET",
        &format!("/api/v1/artifacts?bookRootId={book_id}"),
        None,
    )
    .await;
    let after_partial: ArtifactList = serde_json::from_str(&after_partial_body).unwrap();
    assert_eq!(after_partial.items.len(), 2);
    assert!(after_partial.items.iter().any(|e| {
        e.artifact_kind == ArtifactKind::StoryNotes
            && e.fields.get("fact").map(String::as_str) == Some("amber glass chimney")
    }));
    assert!(
        after_partial
            .items
            .iter()
            .any(|e| e.artifact_kind == ArtifactKind::Timeline)
    );

    // Settle 4 retries on the SAME revision: story notes is already current, timeline finishes!
    assert!(agent.settle_document_now(ch1_item, true).await);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 8);
}

#[tokio::test]
async fn move_during_extraction_writes_slice_only_under_new_book() {
    use writer_storage::{AgentStore, WorkspaceStore};

    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let scripted = ScriptedProvider::new(ScriptedConfig {
        first_token_delay: Duration::ZERO,
        per_1000_words_delay: Duration::ZERO,
        followup_first_token_delay: Duration::ZERO,
        tokens_per_second: 500,
        review_delay: Duration::from_millis(120),
        ..ScriptedConfig::default()
    });
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        Arc::new(scripted),
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store.clone(), Arc::clone(&agent));

    let book_a = "13000000-0000-4000-8000-000000000001";
    let book_b = "13000000-0000-4000-8000-000000000002";
    let ch1 = "13000000-0000-4000-8000-000000000011";

    for (fid, title) in [(book_a, "Book A"), (book_b, "Book B")] {
        assert_eq!(
            send_json(
                &app,
                "POST",
                "/api/v1/folders",
                Some(json!({
                    "folderId": fid,
                    "parentId": null,
                    "beforeId": null,
                    "title": title
                })),
            )
            .await
            .0,
            StatusCode::CREATED
        );
    }
    assert_eq!(
        send_json(
            &app,
            "POST",
            "/api/v1/documents",
            Some(json!({
                "documentId": ch1,
                "parentId": book_a,
                "beforeId": null,
                "title": "Chapter 1",
                "markdown": pad_fiction_chapter(&[
                    "Monday morning broke grey over the harbor pier as Maren Lind reached the lockhouse.",
                    "The brass lantern threw a pale green light through its green glass chimney."
                ])
            })),
        )
        .await
        .0,
        StatusCode::CREATED
    );

    let ch1_id = writer_domain::ItemId::parse(ch1).unwrap();
    let book_a_id = writer_domain::ItemId::parse(book_a).unwrap();
    let book_b_id = writer_domain::ItemId::parse(book_b).unwrap();

    // Start extraction while in Book A, then move Chapter 1 to Book B mid-extraction.
    let agent_task = Arc::clone(&agent);
    let ch1_for_task = ch1_id.clone();
    let settle_handle =
        tokio::spawn(async move { agent_task.settle_document_now(ch1_for_task, true).await });

    tokio::time::sleep(Duration::from_millis(50)).await;
    store
        .place(
            ch1_id.clone(),
            writer_domain::ItemKind::Document,
            writer_domain::Placement {
                parent_id: Some(book_b_id.clone()),
                before_id: None,
            },
        )
        .await
        .unwrap();

    assert!(settle_handle.await.unwrap());

    assert!(
        store
            .list_artifact_slices(book_a_id, None)
            .await
            .unwrap()
            .is_empty(),
        "stale Book A must not receive slices after mid-extraction move"
    );
    let book_b_slices = store.list_artifact_slices(book_b_id, None).await.unwrap();
    assert_eq!(book_b_slices.len(), 2);
}

#[tokio::test]
async fn chapter_settle_debounce_cancel_battery_chat_preemption_and_restart_recovery() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use writer_agent::{AgentFuture, PowerMonitor, PowerSource, RawPowerReading};
    use writer_storage::AgentStore;

    struct SwitchablePowerMonitor {
        on_battery: AtomicBool,
    }

    impl PowerMonitor for SwitchablePowerMonitor {
        fn read(&self) -> AgentFuture<'_, RawPowerReading> {
            let on_battery = self.on_battery.load(Ordering::SeqCst);
            Box::pin(async move {
                RawPowerReading {
                    source: if on_battery {
                        PowerSource::Battery
                    } else {
                        PowerSource::Ac
                    },
                    battery_percent: Some(if on_battery { 75 } else { 100 }),
                    low_power_mode: false,
                }
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let power = Arc::new(SwitchablePowerMonitor {
        on_battery: AtomicBool::new(false),
    });
    let scripted = ScriptedProvider::new(ScriptedConfig {
        first_token_delay: Duration::ZERO,
        per_1000_words_delay: Duration::ZERO,
        followup_first_token_delay: Duration::ZERO,
        tokens_per_second: 500,
        review_delay: Duration::from_millis(90),
        ..ScriptedConfig::default()
    });
    let agent = Arc::new(AgentCoordinator::new_with_power(
        store.clone(),
        store.clone(),
        Arc::new(scripted),
        PromptRegistry::embedded(),
        power.clone(),
    ));
    agent.set_chapter_settle_delay(Duration::from_millis(80));
    let app = router_with_agent(store.clone(), store.clone(), Arc::clone(&agent));

    let book_id = "14000000-0000-4000-8000-000000000001";
    let ch1_id = "14000000-0000-4000-8000-000000000011";
    let ch2_id = "14000000-0000-4000-8000-000000000012";

    assert_eq!(
        send_json(
            &app,
            "POST",
            "/api/v1/folders",
            Some(json!({
                "folderId": book_id,
                "parentId": null,
                "beforeId": null,
                "title": "Scheduling Book"
            })),
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let (st, ch1_body) = send_json(
        &app,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": ch1_id,
            "parentId": book_id,
            "beforeId": null,
            "title": "Chapter 1",
            "markdown": "Short draft.\n"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let doc1: Document = serde_json::from_str(&ch1_body).unwrap();

    // 1. Debounce + cancel on newer edit: first save schedules debounce, second save cancels it
    //    and settles only the newer revision's content ("amber glass").
    let md_v1 = pad_fiction_chapter(&[
        "The brass lantern threw a pale green light through its green glass chimney.",
    ]);
    let (st, v1_body) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/documents/{ch1_id}/content"),
        Some(json!({
            "markdown": md_v1,
            "baseRevision": doc1.revision
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let doc1_v1: Document = serde_json::from_str(&v1_body).unwrap();

    tokio::time::sleep(Duration::from_millis(30)).await;
    let md_v2 = pad_fiction_chapter(&[
        "The brass lantern threw a warm amber light through its amber glass chimney.",
    ]);
    assert_eq!(
        send_json(
            &app,
            "PUT",
            &format!("/api/v1/documents/{ch1_id}/content"),
            Some(json!({
                "markdown": md_v2,
                "baseRevision": doc1_v1.revision
            })),
        )
        .await
        .0,
        StatusCode::OK
    );

    wait_for(|| async {
        let (_, body) = send_json(
            &app,
            "GET",
            &format!("/api/v1/artifacts?bookRootId={book_id}"),
            None,
        )
        .await;
        let list: ArtifactList = serde_json::from_str(&body).unwrap();
        list.items.iter().any(|e| {
            e.title == "Brass Lantern"
                && e.fields
                    .get("fact")
                    .is_some_and(|f| f.contains("amber glass"))
        })
    })
    .await;

    // 2. Battery deferral: switch to battery, settle Chapter 2 -> stays deferred until AC returns.
    power.on_battery.store(true, Ordering::SeqCst);
    assert_eq!(
        send_json(
            &app,
            "POST",
            "/api/v1/documents",
            Some(json!({
                "documentId": ch2_id,
                "parentId": book_id,
                "beforeId": null,
                "title": "Chapter 2",
                "markdown": pad_fiction_chapter(&[
                    "Tuesday afternoon arrived with salt spray sweeping the outer quay.",
                    "Maren tucked her jet-black hair behind her ear beside the steps."
                ])
            })),
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        send_json(
            &app,
            "POST",
            &format!("/api/v1/documents/{ch2_id}/settlements"),
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    tokio::time::sleep(Duration::from_millis(160)).await;
    let ch2_item = writer_domain::ItemId::parse(ch2_id).unwrap();
    let book_item = writer_domain::ItemId::parse(book_id).unwrap();
    assert!(
        !store
            .list_artifact_slices(book_item.clone(), None)
            .await
            .unwrap()
            .iter()
            .any(|s| s.document_id == ch2_item),
        "chapter settle must defer while on battery"
    );

    // 3. Switch back to AC + wake worker, then immediately start a Chat turn so Chat preempts
    //    the in-flight chapter extraction and the chapter job re-enqueues and finishes afterward!
    power.on_battery.store(false, Ordering::SeqCst);
    agent.wake_chapter_worker();
    tokio::time::sleep(Duration::from_millis(20)).await;

    let thread_id = "24000000-0000-4000-8000-000000000001";
    let turn_id = "24000000-0000-4000-8000-000000000002";
    assert_eq!(
        send_json(
            &app,
            "POST",
            "/api/v1/threads",
            Some(json!({
                "threadId": thread_id,
                "documentId": ch1_id,
                "documentTitle": "Chapter 1"
            })),
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let (chat_st, _) = send_json(
        &app,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": turn_id,
            "message": "Check the tone.",
            "document": {
                "title": "Chapter 1",
                "content": md_v2
            }
        })),
    )
    .await;
    assert_eq!(chat_st, StatusCode::OK);

    // Chapter 2 re-enqueues automatically after Chat releases the GPU permit and completes!
    wait_for(|| async {
        store
            .list_artifact_slices(book_item.clone(), None)
            .await
            .unwrap()
            .iter()
            .any(|s| s.document_id == ch2_item)
    })
    .await;

    // 4. Restart recovery: create Chapter 3 directly in WorkspaceStore without settling,
    //    then attach a fresh AgentCoordinator -> startup recovery extracts Chapter 3 automatically!
    let ch3_id = "14000000-0000-4000-8000-000000000013";
    let ch3_item = writer_domain::ItemId::parse(ch3_id).unwrap();
    {
        use writer_storage::WorkspaceStore;
        store
            .create(writer_domain::NewItem::document(
                ch3_item.clone(),
                writer_domain::Title::parse("Chapter 3").unwrap(),
                writer_domain::Placement {
                    parent_id: Some(book_item.clone()),
                    before_id: None,
                },
                writer_domain::Markdown::parse(pad_fiction_chapter(&[
                    "Wednesday evening brought fog over the harbor lighthouse.",
                ]))
                .unwrap(),
                writer_domain::Language::En,
            ))
            .await
            .unwrap();
    }
    agent.shutdown();

    let restarted_agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        Arc::new(ScriptedProvider::new(ScriptedConfig {
            review_delay: Duration::ZERO,
            ..ScriptedConfig::default()
        })),
        PromptRegistry::embedded(),
    ));
    restarted_agent.start_chapter_worker();
    let _restarted_app =
        router_with_agent(store.clone(), store.clone(), Arc::clone(&restarted_agent));
    wait_for(|| async {
        store
            .list_artifact_slices(book_item.clone(), None)
            .await
            .unwrap()
            .iter()
            .any(|s| s.document_id == ch3_item)
    })
    .await;
    restarted_agent.shutdown();
}
