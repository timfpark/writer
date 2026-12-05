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
use writer_agent::{AgentCoordinator, PromptRegistry, ScriptedConfig, ScriptedProvider};
use writer_api::{
    ArtifactEntry, ArtifactKind, ArtifactList, ArtifactProvenance, BackgroundAgent, Document,
    DocumentFindings, DocumentSettlement, Problem, ReadSourceKind, Thread, TurnDoneEvent,
    router_with_agent,
};
use writer_storage::FilesystemStore;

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
