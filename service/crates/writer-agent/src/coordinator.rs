//! Low-level [`ModelProvider`] transport trait, narrow
//! [`ConversationRepository`] persistence port, and [`AgentCoordinator`]
//! orchestration engine (ADR 0013 and ADR 0014).

use std::fmt::Write as _;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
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
    DuplicateTurn,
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
    DuplicateTurn,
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
    slot: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
    done: Arc<Notify>,
    permit: Option<OwnedSemaphorePermit>,
    released: bool,
}

impl ActiveTurnGuard {
    fn release_now(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = None;
        }
        self.permit.take();
        self.done.notify_waiters();
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

/// Application-level pair-writing engine (ADR 0013): owns prompt registry,
/// reading assembly, single GPU permit, and active turn lifecycle.
pub struct AgentCoordinator {
    provider: Arc<dyn ModelProvider>,
    prompts: Arc<PromptRegistry>,
    gpu_permit: Arc<Semaphore>,
    active_turn: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
}

impl AgentCoordinator {
    pub fn new(provider: Arc<dyn ModelProvider>, prompts: PromptRegistry) -> Self {
        Self {
            provider,
            prompts: Arc::new(prompts),
            gpu_permit: Arc::new(Semaphore::new(1)),
            active_turn: Arc::new(std::sync::Mutex::new(None)),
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
    ///
    /// Preparation and streaming run inside a spawned task owning the
    /// [`ActiveTurnGuard`], returning the SSE receiver over a oneshot so a
    /// dropped HTTP request mid-preparation can never leak the workspace-wide
    /// active-turn slot or leave an orphaned `streaming` turn behind.
    pub async fn start_thread_turn(
        &self,
        repo: Arc<dyn ConversationRepository>,
        request: StartThreadTurnRequest,
    ) -> Result<ThreadTurnStream, CoordinatorError> {
        let (cancel_tx, cancel_rx) = watch::channel(CancelMode::Running);
        let done = Arc::new(Notify::new());

        // Enforce one active streaming turn across the workspace at a time.
        {
            let mut slot = self
                .active_turn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.is_some() {
                return Err(CoordinatorError::StreamActive);
            }
            *slot = Some(ActiveTurn {
                thread_id: request.thread_id.clone(),
                cancel_tx,
                done: Arc::clone(&done),
            });
        }

        let active_guard = ActiveTurnGuard {
            slot: Arc::clone(&self.active_turn),
            done,
            permit: None,
            released: false,
        };
        let (ready_tx, ready_rx) = oneshot::channel();
        let provider = Arc::clone(&self.provider);
        let prompts = Arc::clone(&self.prompts);
        let gpu_permit = Arc::clone(&self.gpu_permit);

        tokio::spawn(async move {
            run_thread_turn_task(
                provider,
                prompts,
                gpu_permit,
                repo,
                request,
                cancel_rx,
                ready_tx,
                active_guard,
            )
            .await;
        });

        ready_rx.await.unwrap_or(Err(CoordinatorError::Internal))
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
        let done = {
            let slot = self
                .active_turn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(active) = slot.as_ref() else {
                return;
            };
            if &active.thread_id != thread_id {
                return;
            }
            Arc::clone(&active.done)
        };
        let notified = done.notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();
        {
            let slot = self
                .active_turn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match slot.as_ref() {
                Some(active) if &active.thread_id == thread_id => {
                    let _ = active.cancel_tx.send(mode);
                }
                _ => return,
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), notified).await;
    }
}

/// Awaits a pre-`begin_turn` step while aborting immediately if the HTTP caller
/// drops its oneshot receiver or an explicit `Stop`/`Delete` cancellation arrives.
async fn await_pre_begin<F, T>(
    fut: F,
    ready_tx: &mut oneshot::Sender<Result<ThreadTurnStream, CoordinatorError>>,
    cancel_rx: &mut watch::Receiver<CancelMode>,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    if ready_tx.is_closed() || *cancel_rx.borrow() != CancelMode::Running {
        return None;
    }
    tokio::select! {
        biased;
        () = ready_tx.closed() => None,
        _ = cancel_rx.changed() => None,
        value = fut => Some(value),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_thread_turn_task(
    provider: Arc<dyn ModelProvider>,
    prompts: Arc<PromptRegistry>,
    gpu_permit: Arc<Semaphore>,
    repo: Arc<dyn ConversationRepository>,
    request: StartThreadTurnRequest,
    mut cancel_rx: watch::Receiver<CancelMode>,
    mut ready_tx: oneshot::Sender<Result<ThreadTurnStream, CoordinatorError>>,
    mut active_guard: ActiveTurnGuard,
) {
    let Some(thread_res) = await_pre_begin(
        repo.get_thread(request.thread_id.clone()),
        &mut ready_tx,
        &mut cancel_rx,
    )
    .await
    else {
        return;
    };
    let thread = match thread_res.map_err(map_repo_err) {
        Ok(thread) => thread,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    if thread.streaming {
        let _ = ready_tx.send(Err(CoordinatorError::StreamActive));
        return;
    }

    let Some(prior_res) = await_pre_begin(
        load_all_turns(repo.as_ref(), &request.thread_id),
        &mut ready_tx,
        &mut cancel_rx,
    )
    .await
    else {
        return;
    };
    let prior_turns = match prior_res {
        Ok(turns) => turns,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    if prior_turns.iter().any(|t| t.id == request.turn_id) {
        let _ = ready_tx.send(Err(CoordinatorError::DuplicateTurn));
        return;
    }
    let history = build_history(&prior_turns);

    let draft_snapshot_id = sha256_snapshot_id(request.document_content.as_str().as_bytes());
    let (continued_against_current_draft, revival_diff) =
        match thread.last_turn_draft_snapshot_id.as_ref() {
            Some(prev_draft_id) if prev_draft_id != &draft_snapshot_id => {
                let Some(prev_res) = await_pre_begin(
                    repo.get_snapshot(prev_draft_id),
                    &mut ready_tx,
                    &mut cancel_rx,
                )
                .await
                else {
                    return;
                };
                let diff = match prev_res {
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
    let prompt = prompts.conversation();
    let messages = prompt.render_messages(&reading, &request.message);
    let extra_words =
        count_words(&request.message) + reading.selection.as_deref().map_or(0, count_words);
    let num_ctx = context_for_words(reading.total_words.saturating_add(extra_words), 2_000);

    let Some(permit_res) =
        await_pre_begin(gpu_permit.acquire_owned(), &mut ready_tx, &mut cancel_rx).await
    else {
        return;
    };
    let permit = match permit_res {
        Ok(permit) => permit,
        Err(_) => {
            let _ = ready_tx.send(Err(CoordinatorError::Internal));
            return;
        }
    };
    active_guard.permit = Some(permit);

    let Some(stream_res) = await_pre_begin(
        provider.stream_chat(ModelChatRequest {
            messages,
            num_ctx,
            scripted_hint: Some(ScriptedChatHint {
                message: request.message.clone(),
                reading: reading.clone(),
            }),
        }),
        &mut ready_tx,
        &mut cancel_rx,
    )
    .await
    else {
        return;
    };
    let mut model_stream = match stream_res.map_err(CoordinatorError::Reply) {
        Ok(stream) => stream,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let uses_prompt = provider.uses_prompt_template();
    let prompt_version = uses_prompt.then(|| prompt.version());
    let prompt_digest = uses_prompt.then(|| prompt.full_digest.clone());
    let Some(status) = await_pre_begin(provider.status(), &mut ready_tx, &mut cancel_rx).await
    else {
        return;
    };
    let initial_model = status.model.unwrap_or_else(|| "unknown".to_owned());

    // Prepare content-addressed snapshot IDs and pass their Markdown contents
    // into `begin_turn` so writing and ref-claiming happen atomically under
    // one storage lock, avoiding GC races and orphaned snapshots.
    let mut snapshots_to_persist = Vec::new();
    snapshots_to_persist.push(request.document_content.clone());
    let doc_snapshot_id = if reading.document_text == request.document_content.as_str() {
        draft_snapshot_id.clone()
    } else {
        let excerpt_md = match Markdown::parse(reading.document_text.clone()) {
            Ok(md) => md,
            Err(_) => {
                let _ = ready_tx.send(Err(CoordinatorError::Internal));
                return;
            }
        };
        let id = sha256_snapshot_id(excerpt_md.as_str().as_bytes());
        snapshots_to_persist.push(excerpt_md);
        id
    };

    let mut added_docs = Vec::with_capacity(reading.context_documents.len());
    let mut ctx_snapshot_map = std::collections::HashMap::new();
    for ctx_doc in &request.context_documents {
        if reading
            .context_documents
            .iter()
            .any(|included| included.document_id == ctx_doc.document_id.as_str())
        {
            let snap_id = sha256_snapshot_id(ctx_doc.content.as_str().as_bytes());
            let word_count =
                u32::try_from(count_words(ctx_doc.content.as_str())).unwrap_or(u32::MAX);
            snapshots_to_persist.push(ctx_doc.content.clone());
            ctx_snapshot_map.insert(ctx_doc.document_id.as_str().to_owned(), snap_id.clone());
            added_docs.push(TurnAddedDocument {
                document_id: ctx_doc.document_id.clone(),
                title: ctx_doc.title.clone(),
                snapshot_id: snap_id,
                word_count,
            });
        }
    }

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
        &doc_snapshot_id,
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

    // Final check before committing the turn to storage: if the caller dropped
    // or cancelled before `begin_turn`, exit cleanly without persisting.
    if ready_tx.is_closed() || *cancel_rx.borrow() != CancelMode::Running {
        return;
    }

    let began = match repo
        .begin_turn(NewTurn {
            id: request.turn_id.clone(),
            thread_id: request.thread_id.clone(),
            initiator: request.initiator,
            user_message: request.message,
            document_title: Some(request.document_title),
            document_snapshot_id: doc_snapshot_id.clone(),
            draft_snapshot_id: draft_snapshot_id.clone(),
            continued_against_current_draft,
            selection,
            added_documents: added_docs,
            what_it_read: what_it_read.clone(),
            prompt_digest: prompt_digest.clone(),
            snapshots: snapshots_to_persist,
        })
        .await
        .map_err(map_repo_err)
    {
        Ok(began) => began,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let (sse_tx, sse_rx) = mpsc::channel(64);
    let started_event = ThreadTurnEvent::Started(ThreadTurnStarted {
        turn_id: began.id.clone(),
        sequence: began.sequence,
        continued_against_current_draft,
        sources: domain_sources,
    });
    let _ = sse_tx.send(started_event).await;
    // Hand the SSE receiver back to the handler; if the client disconnected
    // while `begin_turn` ran, keep finishing the turn in the background.
    let _ = ready_tx.send(Ok(ThreadTurnStream { rx: sse_rx }));

    let thread_id = request.thread_id;
    let turn_id = began.id;
    let mut reply = String::new();
    let mut final_what_it_read = what_it_read;

    // Handle any cancellation that arrived while `begin_turn` was in flight.
    let initial_cancel = *cancel_rx.borrow_and_update();
    if initial_cancel != CancelMode::Running {
        drop(model_stream);
        if initial_cancel == CancelMode::Stop
            && let Ok(finished) = repo
                .finish_turn(TurnCompletion {
                    thread_id,
                    turn_id,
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
        active_guard.release_now();
        return;
    }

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

    active_guard.release_now();
}

fn map_repo_err(err: RepositoryError) -> CoordinatorError {
    match err {
        RepositoryError::NotFound => CoordinatorError::NotFound,
        RepositoryError::StreamActive => CoordinatorError::StreamActive,
        RepositoryError::DuplicateTurn => CoordinatorError::DuplicateTurn,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use writer_domain::Thread;

    /// Provider whose `stream_chat` blocks on a gate until notified, so tests
    /// can drop `start_thread_turn` mid-preparation.
    struct BlockingProvider {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        should_block: AtomicBool,
    }

    impl ModelProvider for BlockingProvider {
        fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
            Box::pin(async {
                PairWriterStatus {
                    ready: true,
                    provider: Some("blocking".to_owned()),
                    model: Some("blocking-test".to_owned()),
                    issue: None,
                    detail: None,
                }
            })
        }

        fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
            Box::pin(async { Ok(vec!["blocking-test".to_owned()]) })
        }

        fn stream_chat(
            &self,
            _request: ModelChatRequest,
        ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
            let entered = Arc::clone(&self.entered);
            let release = Arc::clone(&self.release);
            let block = self.should_block.swap(false, Ordering::SeqCst);
            Box::pin(async move {
                if block {
                    entered.notify_one();
                    release.notified().await;
                }
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let _ = tx.send(ModelStreamEvent::Delta("Ok.".to_owned())).await;
                    let _ = tx
                        .send(ModelStreamEvent::Done {
                            model: "blocking-test".to_owned(),
                            metrics: None,
                        })
                        .await;
                });
                Ok(ModelReplyStream::from_receiver(rx))
            })
        }

        fn review(
            &self,
            _request: ReviewRequest,
        ) -> AgentFuture<'_, Result<ReviewResponse, ReplyError>> {
            Box::pin(async {
                Err(ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "unused".to_owned(),
                })
            })
        }
    }

    struct MemoryRepo {
        thread: std::sync::Mutex<Thread>,
        turns: std::sync::Mutex<Vec<Turn>>,
    }

    impl MemoryRepo {
        fn new(thread_id: ThreadId, doc_id: ItemId) -> Self {
            Self {
                thread: std::sync::Mutex::new(Thread {
                    id: thread_id,
                    document_id: doc_id,
                    document_title: Title::parse("Lock").unwrap(),
                    document_deleted: false,
                    finding_id: None,
                    pinned_finding: None,
                    title: Title::parse("Lock chat").unwrap(),
                    unread: false,
                    streaming: false,
                    last_turn_document_snapshot_id: None,
                    last_turn_draft_snapshot_id: None,
                    turn_count: 0,
                    created_at: "2026-12-01T00:00:00Z".to_owned(),
                    last_activity_at: "2026-12-01T00:00:00Z".to_owned(),
                }),
                turns: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl ConversationRepository for MemoryRepo {
        fn put_snapshot(
            &self,
            _content: Markdown,
        ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>> {
            Box::pin(async { Err(RepositoryError::Internal) })
        }

        fn get_snapshot(
            &self,
            _id: &SnapshotId,
        ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>> {
            Box::pin(async { Err(RepositoryError::NotFound) })
        }

        fn get_thread(&self, _id: ThreadId) -> AgentFuture<'_, Result<Thread, RepositoryError>> {
            let thread = self.thread.lock().unwrap().clone();
            Box::pin(async move { Ok(thread) })
        }

        fn list_turns(
            &self,
            _id: ThreadId,
            _page: PageQuery,
        ) -> AgentFuture<'_, Result<Page<Turn>, RepositoryError>> {
            let items = self.turns.lock().unwrap().clone();
            Box::pin(async move {
                Ok(Page {
                    items,
                    next_cursor: None,
                })
            })
        }

        fn begin_turn(&self, input: NewTurn) -> AgentFuture<'_, Result<Turn, RepositoryError>> {
            let mut thread = self.thread.lock().unwrap();
            let mut turns = self.turns.lock().unwrap();
            if thread.streaming {
                return Box::pin(async { Err(RepositoryError::StreamActive) });
            }
            if turns.iter().any(|t| t.id == input.id) {
                return Box::pin(async { Err(RepositoryError::DuplicateTurn) });
            }
            assert!(
                !input.snapshots.is_empty(),
                "coordinator should pass inline snapshot contents into begin_turn"
            );
            thread.streaming = true;
            let seq = turns.len() as u32 + 1;
            thread.turn_count = seq;
            let turn = Turn {
                id: input.id,
                thread_id: input.thread_id,
                sequence: seq,
                initiator: input.initiator,
                user_message: input.user_message,
                assistant_reply: String::new(),
                status: TurnStatus::Streaming,
                error_code: None,
                draft_snapshot_id: input.draft_snapshot_id,
                continued_against_current_draft: input.continued_against_current_draft,
                selection: input.selection,
                added_documents: input.added_documents,
                what_it_read: input.what_it_read,
                created_at: "2026-12-01T00:00:01Z".to_owned(),
                completed_at: None,
            };
            turns.push(turn.clone());
            Box::pin(async move { Ok(turn) })
        }

        fn finish_turn(
            &self,
            update: TurnCompletion,
        ) -> AgentFuture<'_, Result<Turn, RepositoryError>> {
            let mut thread = self.thread.lock().unwrap();
            let mut turns = self.turns.lock().unwrap();
            let turn = turns
                .iter_mut()
                .find(|t| t.id == update.turn_id && t.status == TurnStatus::Streaming)
                .expect("streaming turn");
            turn.assistant_reply = update.assistant_reply;
            turn.status = update.status;
            turn.completed_at = Some("2026-12-01T00:00:02Z".to_owned());
            thread.streaming = false;
            let out = turn.clone();
            Box::pin(async move { Ok(out) })
        }
    }

    #[tokio::test]
    async fn dropping_start_thread_turn_mid_preparation_releases_active_slot() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let provider = Arc::new(BlockingProvider {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            should_block: AtomicBool::new(true),
        });
        let coordinator = Arc::new(AgentCoordinator::new(provider, PromptRegistry::embedded()));
        let thread_id = ThreadId::parse("b0000000-0000-4000-8000-000000000001").unwrap();
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000001").unwrap();
        let repo = Arc::new(MemoryRepo::new(thread_id.clone(), doc_id));

        let make_req = |turn_n: u32| StartThreadTurnRequest {
            thread_id: thread_id.clone(),
            turn_id: TurnId::parse(&format!("c0000000-0000-4000-8000-{turn_n:012x}")).unwrap(),
            initiator: TurnInitiator::Writer,
            message: "Tighten this paragraph.".to_owned(),
            document_title: Title::parse("Lock").unwrap(),
            document_content: Markdown::parse("The sluice gate groaned.\n").unwrap(),
            document_scope: None,
            cursor_offset: None,
            selection: None,
            context_documents: vec![],
        };

        // Start a turn that blocks inside `provider.stream_chat`, then drop its future.
        let coord_clone = Arc::clone(&coordinator);
        let repo_clone: Arc<dyn ConversationRepository> = repo.clone();
        let req1 = make_req(1);
        let handle =
            tokio::spawn(async move { coord_clone.start_thread_turn(repo_clone, req1).await });
        entered.notified().await;
        handle.abort();
        let _ = handle.await;

        // Wait briefly for the spawned task to observe `ready_tx.closed()` and drop its guard.
        let mut started = None;
        for _ in 0..50 {
            match coordinator
                .start_thread_turn(repo.clone(), make_req(2))
                .await
            {
                Ok(stream) => {
                    started = Some(stream);
                    break;
                }
                Err(CoordinatorError::StreamActive) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(other) => panic!("unexpected error after dropped preparation: {other:?}"),
            }
        }
        let mut stream = started.expect("second turn should succeed once dropped future cleans up");
        let mut saw_done = false;
        while let Some(ev) = stream.recv().await {
            if matches!(ev, ThreadTurnEvent::Done { .. }) {
                saw_done = true;
            }
        }
        assert!(saw_done);
        assert_eq!(repo.turns.lock().unwrap().len(), 1);
        assert!(!repo.thread.lock().unwrap().streaming);
    }
}
