//! Low-level [`ModelProvider`] transport trait, narrow
//! [`ConversationRepository`] persistence port, and [`AgentCoordinator`]
//! orchestration engine (ADR 0013 and ADR 0014).

use std::fmt::Write as _;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch};
use writer_domain::{
    AuditErrorCode, ItemId, Markdown, NewTurn, Page, PageQuery, ReadSource as DomainReadSource,
    ReadSourceKind as DomainReadSourceKind, ReadingScope as DomainReadingScope,
    ReplyMetrics as DomainReplyMetrics, SnapshotId, TextSnapshot, Thread, ThreadId, Title,
    TriggerKind, Turn, TurnAddedDocument, TurnCompletion, TurnId, TurnInitiator, TurnSelection,
    TurnStatus, WhatItRead,
};

use crate::diff::compute_revival_diff;
use crate::prompt::{PromptMessage, PromptRegistry};
use crate::reading::{AssembledReading, assemble_reading, count_words};
use crate::review::{ReviewRequest, ReviewResponse};
use crate::{
    AgentFuture, ChatTurnRequest, ContextDocument, DocumentInput, FindingContext, HistoryMessage,
    HistoryRole, PairWriterStatus, ReadSource, ReadSourceKind, ReadingScope, ReplyDone, ReplyError,
    ReplyErrorKind, ReplyEvent, ReplyMetrics, ReplyStream, UnconfiguredProvider,
};

/// Context passed alongside rendered prompt messages so [`crate::ScriptedProvider`]
/// can synthesize deterministic replies without parsing XML prompt blocks.
#[derive(Debug, Clone)]
pub struct ScriptedChatHint {
    pub message: String,
    pub reading: AssembledReading,
}

/// Low-level chat completion request sent by [`AgentCoordinator`] to a
/// [`ModelProvider`].
#[derive(Debug, Clone)]
pub struct ModelChatRequest {
    pub messages: Vec<PromptMessage>,
    pub num_ctx: u32,
    pub scripted_hint: Option<ScriptedChatHint>,
}

/// Events emitted by a [`ModelProvider::stream_chat`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelStreamEvent {
    Delta(String),
    Done {
        model: String,
        metrics: Option<ReplyMetrics>,
    },
    Error(ReplyError),
}

/// Stream of [`ModelStreamEvent`] items that cancels upstream generation on drop.
pub struct ModelReplyStream {
    rx: mpsc::Receiver<ModelStreamEvent>,
}

impl ModelReplyStream {
    pub fn from_receiver(rx: mpsc::Receiver<ModelStreamEvent>) -> Self {
        Self { rx }
    }

    pub async fn recv(&mut self) -> Option<ModelStreamEvent> {
        self.rx.recv().await
    }
}

/// Low-level model runtime transport (ADR 0013), decoupled from prompt loading,
/// reading assembly, GPU scheduling, and conversation storage.
pub trait ModelProvider: Send + Sync {
    /// Checks whether the provider can answer turns right now.
    fn status(&self) -> AgentFuture<'_, PairWriterStatus>;

    /// Lists models available on this runtime (for readiness and settings).
    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>>;

    /// Starts streaming a chat completion. Errors detected before the stream
    /// starts return `Err`. Dropping the returned [`ModelReplyStream`] cancels
    /// generation immediately.
    fn stream_chat(
        &self,
        request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>>;

    /// Runs a provisional pause-triggered background review.
    fn review(&self, request: ReviewRequest)
    -> AgentFuture<'_, Result<ReviewResponse, ReplyError>>;

    /// Whether this provider renders the product prompt template (true for
    /// Ollama and real LLM providers, false for scripted/unconfigured).
    fn uses_prompt_template(&self) -> bool {
        true
    }
}

/// Narrow storage error returned by [`ConversationRepository`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryError {
    NotFound,
    StreamActive,
    Internal,
}

/// Narrow async persistence port for persisted conversations (ADR 0013 / ADR 0014),
/// keeping `writer-agent` independent of `writer-storage`.
pub trait ConversationRepository: Send + Sync {
    fn put_snapshot(
        &self,
        content: Markdown,
    ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>>;
    fn get_snapshot(
        &self,
        id: &SnapshotId,
    ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>>;
    fn get_thread(&self, id: ThreadId) -> AgentFuture<'_, Result<Thread, RepositoryError>>;
    fn list_turns(
        &self,
        id: ThreadId,
        page: PageQuery,
    ) -> AgentFuture<'_, Result<Page<Turn>, RepositoryError>>;
    fn begin_turn(&self, turn: NewTurn) -> AgentFuture<'_, Result<Turn, RepositoryError>>;
    fn finish_turn(&self, update: TurnCompletion)
    -> AgentFuture<'_, Result<Turn, RepositoryError>>;
}

/// Input to start a persisted turn in an existing thread.
#[derive(Debug, Clone)]
pub struct StartThreadTurnRequest {
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub initiator: TurnInitiator,
    pub message: String,
    pub document_title: Title,
    pub document_content: Markdown,
    pub document_scope: Option<ReadingScope>,
    pub cursor_offset: Option<usize>,
    pub selection: Option<String>,
    pub context_documents: Vec<StartTurnContextDocument>,
}

/// One `+ Context` document submitted with a persisted turn.
#[derive(Debug, Clone)]
pub struct StartTurnContextDocument {
    pub document_id: ItemId,
    pub title: Title,
    pub content: Markdown,
}

/// Pre-stream errors returned by [`AgentCoordinator::start_thread_turn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinatorError {
    NotFound,
    StreamActive,
    Reply(ReplyError),
    Internal,
}

/// Initial SSE `started` payload for a persisted turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadTurnStarted {
    pub turn_id: TurnId,
    pub sequence: u32,
    pub continued_against_current_draft: bool,
    pub sources: Vec<DomainReadSource>,
}

/// Events streamed for a persisted thread turn (`started` -> `delta`* -> `done`/`error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadTurnEvent {
    Started(ThreadTurnStarted),
    Delta(String),
    Done { turn: Box<Turn>, unread: bool },
    Error(ReplyError),
}

/// SSE subscriber stream for a persisted thread turn. Dropping this stream
/// does NOT cancel the turn (ADR 0012 / ADR 0014): only explicit `Stop` or
/// deleting the thread ends it early.
pub struct ThreadTurnStream {
    rx: mpsc::Receiver<ThreadTurnEvent>,
}

impl ThreadTurnStream {
    pub async fn recv(&mut self) -> Option<ThreadTurnEvent> {
        self.rx.recv().await
    }

    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<ThreadTurnEvent>> {
        self.rx.poll_recv(cx)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CancelMode {
    Running,
    Stop,
    Delete,
}

struct ActiveTurn {
    thread_id: ThreadId,
    cancel_tx: watch::Sender<CancelMode>,
    done: Arc<Notify>,
}

struct ActiveTurnGuard {
    slot: Arc<Mutex<Option<ActiveTurn>>>,
    done: Arc<Notify>,
    _permit: Option<OwnedSemaphorePermit>,
}

impl ActiveTurnGuard {
    async fn release(mut self) {
        let mut guard = self.slot.lock().await;
        *guard = None;
        drop(guard);
        self._permit.take();
        self.done.notify_waiters();
    }
}

/// Application-level pair-writing engine (ADR 0013): owns prompt registry,
/// reading assembly, single GPU permit, and active turn lifecycle.
pub struct AgentCoordinator {
    provider: Arc<dyn ModelProvider>,
    prompts: Arc<PromptRegistry>,
    gpu_permit: Arc<Semaphore>,
    active_turn: Arc<Mutex<Option<ActiveTurn>>>,
}

impl AgentCoordinator {
    pub fn new(provider: Arc<dyn ModelProvider>, prompts: PromptRegistry) -> Self {
        Self {
            provider,
            prompts: Arc::new(prompts),
            gpu_permit: Arc::new(Semaphore::new(1)),
            active_turn: Arc::new(Mutex::new(None)),
        }
    }

    pub fn unconfigured() -> Self {
        Self::new(Arc::new(UnconfiguredProvider), PromptRegistry::embedded())
    }

    pub fn prompts(&self) -> &PromptRegistry {
        &self.prompts
    }

    pub fn provider(&self) -> &Arc<dyn ModelProvider> {
        &self.provider
    }

    pub async fn status(&self) -> PairWriterStatus {
        self.provider.status().await
    }

    pub async fn list_models(&self) -> Result<Vec<String>, ReplyError> {
        self.provider.list_models().await
    }

    /// Runs the provisional stateless streaming reply (backlog 60/61), kept
    /// working until backlog 34 removes `POST /api/v1/pair-writer/replies`.
    pub async fn provisional_reply(
        &self,
        request: ChatTurnRequest,
    ) -> Result<ReplyStream, ReplyError> {
        let reading = assemble_reading(&request);
        let prompt = self.prompts.conversation();
        let messages = prompt.render_messages(&reading, &request.message);
        let extra_words =
            count_words(&request.message) + reading.selection.as_deref().map_or(0, count_words);
        let num_ctx = context_for_words(reading.total_words.saturating_add(extra_words), 2_000);

        let uses_prompt = self.provider.uses_prompt_template();
        let prompt_version = uses_prompt.then(|| prompt.version());
        let sources = reading.sources.clone();
        let total_words = u32::try_from(reading.total_words).unwrap_or(u32::MAX);
        let dropped_history_turns =
            u32::try_from(reading.dropped_history_turns).unwrap_or(u32::MAX);

        let permit = self
            .gpu_permit
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "The pair writer is shutting down.".to_owned(),
            })?;

        let mut model_stream = self
            .provider
            .stream_chat(ModelChatRequest {
                messages,
                num_ctx,
                scripted_hint: Some(ScriptedChatHint {
                    message: request.message,
                    reading,
                }),
            })
            .await?;

        let (tx, rx) = mpsc::channel(32);
        tokio::spawn(async move {
            let _permit = permit;
            loop {
                let next = tokio::select! {
                    biased;
                    () = tx.closed() => {
                        // Provisional stateless endpoint cancels on SSE disconnect.
                        drop(model_stream);
                        return;
                    }
                    ev = model_stream.recv() => ev,
                };
                match next {
                    Some(ModelStreamEvent::Delta(text)) => {
                        if tx.send(ReplyEvent::Delta(text)).await.is_err() {
                            return;
                        }
                    }
                    Some(ModelStreamEvent::Done { model, metrics }) => {
                        let _ = tx
                            .send(ReplyEvent::Done(ReplyDone {
                                model,
                                prompt_version,
                                sources,
                                total_words,
                                dropped_history_turns,
                                metrics,
                            }))
                            .await;
                        return;
                    }
                    Some(ModelStreamEvent::Error(err)) => {
                        let _ = tx.send(ReplyEvent::Error(err)).await;
                        return;
                    }
                    None => {
                        return;
                    }
                }
            }
        });

        Ok(ReplyStream::from_receiver(rx))
    }

    /// Runs the provisional pause-triggered review (backlog 62).
    pub async fn provisional_review(
        &self,
        request: ReviewRequest,
    ) -> Result<ReviewResponse, ReplyError> {
        self.provider.review(request).await
    }

    /// Starts a persisted conversation turn in `request.thread_id` (ADR 0014).
    pub async fn start_thread_turn(
        &self,
        repo: Arc<dyn ConversationRepository>,
        request: StartThreadTurnRequest,
    ) -> Result<ThreadTurnStream, CoordinatorError> {
        let (cancel_tx, mut cancel_rx) = watch::channel(CancelMode::Running);
        let done = Arc::new(Notify::new());

        // Enforce one active streaming turn across the workspace at a time.
        {
            let mut slot = self.active_turn.lock().await;
            if slot.is_some() {
                return Err(CoordinatorError::StreamActive);
            }
            *slot = Some(ActiveTurn {
                thread_id: request.thread_id.clone(),
                cancel_tx,
                done: Arc::clone(&done),
            });
        }

        let result = self
            .prepare_and_spawn_turn(repo, request, &mut cancel_rx, Arc::clone(&done))
            .await;

        if result.is_err() {
            let mut slot = self.active_turn.lock().await;
            *slot = None;
            drop(slot);
            done.notify_waiters();
        }
        result
    }

    async fn prepare_and_spawn_turn(
        &self,
        repo: Arc<dyn ConversationRepository>,
        request: StartThreadTurnRequest,
        cancel_rx: &mut watch::Receiver<CancelMode>,
        done: Arc<Notify>,
    ) -> Result<ThreadTurnStream, CoordinatorError> {
        let thread = repo
            .get_thread(request.thread_id.clone())
            .await
            .map_err(map_repo_err)?;
        if thread.streaming {
            return Err(CoordinatorError::StreamActive);
        }

        let prior_turns = load_all_turns(repo.as_ref(), &request.thread_id).await?;
        let history = build_history(&prior_turns);

        let draft_snapshot_id = sha256_snapshot_id(request.document_content.as_str().as_bytes());
        let (continued_against_current_draft, revival_diff) =
            match thread.last_turn_draft_snapshot_id.as_ref() {
                Some(prev_draft_id) if prev_draft_id != &draft_snapshot_id => {
                    let diff = match repo.get_snapshot(prev_draft_id).await {
                        Ok(prev_snap) => compute_revival_diff(
                            prev_snap.content.as_str(),
                            request.document_content.as_str(),
                        ),
                        Err(_) => None,
                    };
                    (true, diff)
                }
                _ => (false, None),
            };

        let finding = thread.pinned_finding.as_ref().map(|pf| FindingContext {
            agent: pf.agent.clone(),
            quote: pf.quote.clone(),
            note: pf.note.clone(),
        });

        let turn_req = ChatTurnRequest {
            message: request.message.clone(),
            document: DocumentInput {
                document_id: thread.document_id.as_str().to_owned(),
                title: request.document_title.as_str().to_owned(),
                content: request.document_content.as_str().to_owned(),
                scope: request.document_scope,
                cursor_offset: request.cursor_offset,
            },
            selection: request.selection.clone(),
            finding,
            artifacts: Vec::new(),
            context_documents: request
                .context_documents
                .iter()
                .map(|doc| ContextDocument {
                    document_id: doc.document_id.as_str().to_owned(),
                    title: doc.title.as_str().to_owned(),
                    content: doc.content.as_str().to_owned(),
                })
                .collect(),
            history,
            revival_diff,
        };

        let reading = assemble_reading(&turn_req);
        let prompt = self.prompts.conversation();
        let messages = prompt.render_messages(&reading, &request.message);
        let extra_words =
            count_words(&request.message) + reading.selection.as_deref().map_or(0, count_words);
        let num_ctx = context_for_words(reading.total_words.saturating_add(extra_words), 2_000);

        let permit = self
            .gpu_permit
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| CoordinatorError::Internal)?;

        let mut model_stream = self
            .provider
            .stream_chat(ModelChatRequest {
                messages,
                num_ctx,
                scripted_hint: Some(ScriptedChatHint {
                    message: request.message.clone(),
                    reading: reading.clone(),
                }),
            })
            .await
            .map_err(CoordinatorError::Reply)?;

        // Persist immutable content-addressed snapshots: whole draft, windowed
        // excerpt (deduplicated to the exact same ID on whole-document reads),
        // and any added context documents.
        let draft_snap = repo
            .put_snapshot(request.document_content.clone())
            .await
            .map_err(map_repo_err)?;
        let doc_snap = if reading.document_text == request.document_content.as_str() {
            draft_snap.clone()
        } else {
            let excerpt_md = Markdown::parse(reading.document_text.clone())
                .map_err(|_| CoordinatorError::Internal)?;
            repo.put_snapshot(excerpt_md).await.map_err(map_repo_err)?
        };

        let mut added_docs = Vec::with_capacity(reading.context_documents.len());
        let mut ctx_snapshot_map = std::collections::HashMap::new();
        for ctx_doc in &request.context_documents {
            if reading
                .context_documents
                .iter()
                .any(|included| included.document_id == ctx_doc.document_id.as_str())
            {
                let snap = repo
                    .put_snapshot(ctx_doc.content.clone())
                    .await
                    .map_err(map_repo_err)?;
                ctx_snapshot_map.insert(
                    ctx_doc.document_id.as_str().to_owned(),
                    snap.snapshot_id.clone(),
                );
                added_docs.push(TurnAddedDocument {
                    document_id: ctx_doc.document_id.clone(),
                    title: ctx_doc.title.clone(),
                    snapshot_id: snap.snapshot_id,
                    word_count: snap.word_count,
                });
            }
        }

        let uses_prompt = self.provider.uses_prompt_template();
        let prompt_version = uses_prompt.then(|| prompt.version());
        let prompt_digest = uses_prompt.then(|| prompt.full_digest.clone());
        let initial_model = self
            .provider
            .status()
            .await
            .model
            .unwrap_or_else(|| "unknown".to_owned());

        let (trigger, reason) = match request.initiator {
            TurnInitiator::Writer => (
                TriggerKind::WriterMessage,
                if continued_against_current_draft {
                    "Writer follow-up message after draft edits".to_owned()
                } else {
                    "Writer message in chat thread".to_owned()
                },
            ),
            TurnInitiator::FindingHandoff => (
                TriggerKind::FindingHandoff,
                "Discussion opened from a background finding".to_owned(),
            ),
        };

        let domain_sources = build_domain_sources(
            &reading.sources,
            &thread.document_id,
            &doc_snap.snapshot_id,
            &ctx_snapshot_map,
        );

        let what_it_read = WhatItRead {
            sources: domain_sources.clone(),
            reason,
            trigger,
            model: initial_model,
            prompt_version: prompt_version.clone(),
            total_words: u32::try_from(reading.total_words).unwrap_or(u32::MAX),
            dropped_history_turns: u32::try_from(reading.dropped_history_turns).unwrap_or(u32::MAX),
        };

        let selection = reading
            .selection
            .as_ref()
            .map(|text| TurnSelection { text: text.clone() });

        let began = repo
            .begin_turn(NewTurn {
                id: request.turn_id.clone(),
                thread_id: request.thread_id.clone(),
                initiator: request.initiator,
                user_message: request.message,
                document_title: Some(request.document_title),
                document_snapshot_id: doc_snap.snapshot_id.clone(),
                draft_snapshot_id: draft_snap.snapshot_id.clone(),
                continued_against_current_draft,
                selection,
                added_documents: added_docs,
                what_it_read: what_it_read.clone(),
                prompt_digest: prompt_digest.clone(),
            })
            .await
            .map_err(map_repo_err)?;

        let (sse_tx, sse_rx) = mpsc::channel(64);
        let started_event = ThreadTurnEvent::Started(ThreadTurnStarted {
            turn_id: began.id.clone(),
            sequence: began.sequence,
            continued_against_current_draft,
            sources: domain_sources,
        });
        let _ = sse_tx.send(started_event).await;

        let active_guard = ActiveTurnGuard {
            slot: Arc::clone(&self.active_turn),
            done,
            _permit: Some(permit),
        };
        let mut cancel_rx = cancel_rx.clone();
        let thread_id = request.thread_id;
        let turn_id = began.id;
        let doc_snapshot_id = doc_snap.snapshot_id;
        let draft_snapshot_id = draft_snap.snapshot_id;

        tokio::spawn(async move {
            let mut reply = String::new();
            let mut final_what_it_read = what_it_read;

            loop {
                tokio::select! {
                    biased;
                    changed = cancel_rx.changed() => {
                        let mode = if changed.is_ok() {
                            *cancel_rx.borrow()
                        } else {
                            CancelMode::Delete
                        };
                        drop(model_stream);
                        if mode == CancelMode::Stop
                            && let Ok(finished) = repo
                                .finish_turn(TurnCompletion {
                                    thread_id: thread_id.clone(),
                                    turn_id: turn_id.clone(),
                                    assistant_reply: reply,
                                    status: TurnStatus::Stopped,
                                    error_code: None,
                                    what_it_read: final_what_it_read,
                                    prompt_digest,
                                    metrics: None,
                                    document_snapshot_id: doc_snapshot_id,
                                    draft_snapshot_id,
                                })
                                .await
                        {
                            let _ = sse_tx
                                .send(ThreadTurnEvent::Done {
                                    turn: Box::new(finished),
                                    unread: false,
                                })
                                .await;
                        }
                        break;
                    }
                    event = model_stream.recv() => match event {
                        Some(ModelStreamEvent::Delta(chunk)) => {
                            reply.push_str(&chunk);
                            // Ignore send errors: disconnecting SSE does NOT stop generation.
                            let _ = sse_tx.send(ThreadTurnEvent::Delta(chunk)).await;
                        }
                        Some(ModelStreamEvent::Done { model, metrics }) => {
                            final_what_it_read.model = model;
                            let domain_metrics = metrics.map(to_domain_metrics);
                            match repo
                                .finish_turn(TurnCompletion {
                                    thread_id: thread_id.clone(),
                                    turn_id: turn_id.clone(),
                                    assistant_reply: reply,
                                    status: TurnStatus::Completed,
                                    error_code: None,
                                    what_it_read: final_what_it_read,
                                    prompt_digest,
                                    metrics: domain_metrics,
                                    document_snapshot_id: doc_snapshot_id,
                                    draft_snapshot_id,
                                })
                                .await
                            {
                                Ok(finished) => {
                                    let _ = sse_tx
                                        .send(ThreadTurnEvent::Done {
                                            turn: Box::new(finished),
                                            unread: true,
                                        })
                                        .await;
                                }
                                Err(_) => {
                                    let _ = sse_tx
                                        .send(ThreadTurnEvent::Error(ReplyError {
                                            kind: ReplyErrorKind::UpstreamFailed,
                                            detail: "The reply finished but could not be saved."
                                                .to_owned(),
                                        }))
                                        .await;
                                }
                            }
                            break;
                        }
                        Some(ModelStreamEvent::Error(err)) => {
                            let code = map_reply_error_code(err.kind);
                            let _ = repo
                                .finish_turn(TurnCompletion {
                                    thread_id: thread_id.clone(),
                                    turn_id: turn_id.clone(),
                                    assistant_reply: reply,
                                    status: TurnStatus::Failed,
                                    error_code: Some(code),
                                    what_it_read: final_what_it_read,
                                    prompt_digest,
                                    metrics: None,
                                    document_snapshot_id: doc_snapshot_id,
                                    draft_snapshot_id,
                                })
                                .await;
                            let _ = sse_tx.send(ThreadTurnEvent::Error(err)).await;
                            break;
                        }
                        None => {
                            let err = ReplyError {
                                kind: ReplyErrorKind::UpstreamFailed,
                                detail: "The pair writer ended the stream before finishing."
                                    .to_owned(),
                            };
                            let _ = repo
                                .finish_turn(TurnCompletion {
                                    thread_id: thread_id.clone(),
                                    turn_id: turn_id.clone(),
                                    assistant_reply: reply,
                                    status: TurnStatus::Failed,
                                    error_code: Some(AuditErrorCode::UpstreamFailed),
                                    what_it_read: final_what_it_read,
                                    prompt_digest,
                                    metrics: None,
                                    document_snapshot_id: doc_snapshot_id,
                                    draft_snapshot_id,
                                })
                                .await;
                            let _ = sse_tx.send(ThreadTurnEvent::Error(err)).await;
                            break;
                        }
                    }
                }
            }

            active_guard.release().await;
        });

        Ok(ThreadTurnStream { rx: sse_rx })
    }

    /// Explicit writer `Stop` (`DELETE /api/v1/threads/{threadId}/stream`):
    /// cancels the active turn in `thread_id`, persists partial text as
    /// `status: "stopped"`, and releases the GPU permit before returning.
    pub async fn stop_thread_stream(&self, thread_id: &ThreadId) {
        self.cancel_active_turn(thread_id, CancelMode::Stop).await;
    }

    /// Cancels an active turn in `thread_id` before permanently deleting the
    /// thread (`DELETE /api/v1/threads/{threadId}`), without writing back to
    /// the deleted thread.
    pub async fn cancel_for_delete(&self, thread_id: &ThreadId) {
        self.cancel_active_turn(thread_id, CancelMode::Delete).await;
    }

    async fn cancel_active_turn(&self, thread_id: &ThreadId, mode: CancelMode) {
        let notified = {
            let slot = self.active_turn.lock().await;
            let Some(active) = slot.as_ref() else {
                return;
            };
            if &active.thread_id != thread_id {
                return;
            }
            let _ = active.cancel_tx.send(mode);
            Arc::clone(&active.done).notified_owned()
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), notified).await;
    }
}

fn map_repo_err(err: RepositoryError) -> CoordinatorError {
    match err {
        RepositoryError::NotFound => CoordinatorError::NotFound,
        RepositoryError::StreamActive => CoordinatorError::StreamActive,
        RepositoryError::Internal => CoordinatorError::Internal,
    }
}

fn map_reply_error_code(kind: ReplyErrorKind) -> AuditErrorCode {
    match kind {
        ReplyErrorKind::Unavailable => AuditErrorCode::Unavailable,
        ReplyErrorKind::UpstreamFailed => AuditErrorCode::UpstreamFailed,
        ReplyErrorKind::UpstreamTimeout => AuditErrorCode::UpstreamTimeout,
    }
}

fn to_domain_metrics(m: ReplyMetrics) -> DomainReplyMetrics {
    DomainReplyMetrics {
        first_token_ms: m.first_token_ms,
        total_ms: m.total_ms,
        load_ms: m.load_ms,
        prompt_eval_ms: m.prompt_eval_ms,
        eval_ms: m.eval_ms,
        prompt_tokens: m.prompt_tokens,
        output_tokens: m.output_tokens,
    }
}

async fn load_all_turns(
    repo: &dyn ConversationRepository,
    thread_id: &ThreadId,
) -> Result<Vec<Turn>, CoordinatorError> {
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let page = repo
            .list_turns(
                thread_id.clone(),
                PageQuery {
                    cursor,
                    limit: Some(100),
                },
            )
            .await
            .map_err(map_repo_err)?;
        all.extend(page.items);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(all)
}

fn build_history(turns: &[Turn]) -> Vec<HistoryMessage> {
    let mut history = Vec::with_capacity(turns.len() * 2);
    for turn in turns {
        if !turn.user_message.trim().is_empty() {
            history.push(HistoryMessage {
                role: HistoryRole::Writer,
                text: turn.user_message.clone(),
            });
        }
        if !turn.assistant_reply.trim().is_empty() {
            history.push(HistoryMessage {
                role: HistoryRole::Assistant,
                text: turn.assistant_reply.clone(),
            });
        }
    }
    history
}

fn build_domain_sources(
    sources: &[ReadSource],
    primary_doc_id: &ItemId,
    primary_doc_snapshot_id: &SnapshotId,
    ctx_snapshots: &std::collections::HashMap<String, SnapshotId>,
) -> Vec<DomainReadSource> {
    sources
        .iter()
        .map(|src| {
            let kind = match src.kind {
                ReadSourceKind::Document => DomainReadSourceKind::Document,
                ReadSourceKind::Selection => DomainReadSourceKind::Selection,
                ReadSourceKind::Finding => DomainReadSourceKind::Finding,
                ReadSourceKind::ContextDocument => DomainReadSourceKind::ContextDocument,
                ReadSourceKind::LivingArtifact => DomainReadSourceKind::LivingArtifact,
                ReadSourceKind::History => DomainReadSourceKind::History,
                ReadSourceKind::Diff => DomainReadSourceKind::Diff,
            };
            let document_id = src
                .document_id
                .as_deref()
                .and_then(|raw| ItemId::parse(raw).ok());
            let scope = src.scope.map(|s| match s {
                ReadingScope::Whole => DomainReadingScope::Whole,
                ReadingScope::AroundSelection => DomainReadingScope::AroundSelection,
                ReadingScope::AroundCursor => DomainReadingScope::AroundCursor,
            });
            let snapshot_id = match src.kind {
                ReadSourceKind::Document => Some(primary_doc_snapshot_id.clone()),
                ReadSourceKind::ContextDocument => src
                    .document_id
                    .as_deref()
                    .and_then(|id| ctx_snapshots.get(id).cloned()),
                _ => None,
            };
            let document_id = if src.kind == ReadSourceKind::Document && document_id.is_none() {
                Some(primary_doc_id.clone())
            } else {
                document_id
            };
            DomainReadSource {
                kind,
                document_id,
                title: src.title.clone(),
                scope,
                snapshot_id,
                artifact_kind: src.artifact_kind.clone(),
                word_count: src.word_count,
                label: src.label.clone(),
            }
        })
        .collect()
}

fn sha256_snapshot_id(bytes: &[u8]) -> SnapshotId {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    SnapshotId::parse(&hex).expect("SHA-256 hex digest is 64 lowercase hex characters")
}

/// Picks a context window matching ADR 0010's quantized tiers (`8192`,
/// `16384`, `32768`) so small turn-to-turn history growth avoids KV-cache
/// reallocation.
pub(crate) fn context_for_words(words: usize, num_predict: u32) -> u32 {
    const CONTEXT_SIZES: [u32; 3] = [8_192, 16_384, 32_768];
    const PROMPT_OVERHEAD_TOKENS: usize = 1_500;
    let estimated_words_tokens = words.saturating_mul(3) / 2;
    let needed = estimated_words_tokens
        .saturating_add(PROMPT_OVERHEAD_TOKENS)
        .saturating_add(num_predict as usize);
    for size in CONTEXT_SIZES {
        if (size as usize) >= needed {
            return size;
        }
    }
    *CONTEXT_SIZES.last().expect("non-empty CONTEXT_SIZES")
}
