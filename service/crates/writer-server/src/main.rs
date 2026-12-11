//! Starts the Writer service on loopback and stops it gracefully on SIGINT or
//! SIGTERM. Configuration and CLI parsing live in `writer-config`, routes and
//! rules in `writer-api`, storage contracts in `writer-storage`, and storage
//! backends in `writer-storage-fs` and `writer-storage-sql`.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use writer_agent::{AgentCoordinator, PromptRegistry};
use writer_agent_contract::{
    AgentServices, FixedMemoryMonitor, FixedPowerMonitor, HostMemoryMonitor, ModelProvider,
    PowerMonitor, UnconfiguredProvider,
};
use writer_config::{
    CliCommand, CopyCommandConfig, MemoryMonitorPolicy, PairWriterConfig, ScriptedCloudModeSetting,
    ScriptedModeSetting, ServerConfig, StorageBackendKind, copy_usage_text,
    parse_cli_args_from_env, usage_text,
};
use writer_host_monitor::{OsMemoryMonitor, OsPowerMonitor};
use writer_provider_ollama::{OllamaConfig, OllamaProvider};
use writer_provider_proxy::{ProxyConfig, ProxyProvider};
use writer_provider_scripted::{
    ScriptedCloudConfig, ScriptedCloudMode, ScriptedCloudProvider, ScriptedConfig, ScriptedMode,
    ScriptedProvider,
};
use writer_snapshots::SnapshotCoordinator;
use writer_storage::{AgentStore, CopyError, CopyOptions, WorkspaceStore, copy_workspace};
use writer_storage_fs::FilesystemStore;
use writer_storage_sql::SqliteStore;

/// How long in-flight requests may run after a shutdown signal.
const DRAIN_DEADLINE: Duration = Duration::from_secs(10);

struct AgentComponents {
    provider: Arc<dyn ModelProvider>,
    cloud_provider: Option<Arc<dyn ModelProvider>>,
    prompts: PromptRegistry,
    power: Arc<dyn PowerMonitor>,
    memory: Arc<dyn HostMemoryMonitor>,
}

fn build_proxy_provider(config: &ServerConfig) -> Result<Option<Arc<dyn ModelProvider>>, String> {
    let Some(proxy) = &config.proxy else {
        return Ok(None);
    };
    let provider = ProxyProvider::new(ProxyConfig::new(proxy.url.clone(), proxy.api_key.clone()))?;
    Ok(Some(Arc::new(provider)))
}

fn build_agent_components(config: &ServerConfig) -> Result<AgentComponents, String> {
    let prompts = match config.prompts_dir.as_deref() {
        Some(dir) => PromptRegistry::from_dir(dir)?,
        None => PromptRegistry::embedded(),
    };

    let components = match &config.pair_writer {
        PairWriterConfig::None => AgentComponents {
            provider: Arc::new(UnconfiguredProvider),
            cloud_provider: build_proxy_provider(config)?,
            prompts,
            power: Arc::new(FixedPowerMonitor::ac()),
            memory: Arc::new(FixedMemoryMonitor::new(None)),
        },
        PairWriterConfig::Ollama(settings) => {
            let ollama_config = OllamaConfig {
                host: settings.host.clone(),
                model: settings.conversation_model.clone(),
                pause_review_model: Some(settings.pause_review_model.clone()),
                review_model: Some(settings.review_model.clone()),
                ..OllamaConfig::default()
            };
            let provider = OllamaProvider::new(ollama_config)?;
            let memory: Arc<dyn HostMemoryMonitor> = match settings.memory_monitor_policy() {
                MemoryMonitorPolicy::Fixed(gb) => Arc::new(FixedMemoryMonitor::new(gb)),
                MemoryMonitorPolicy::DetectHostOs => Arc::new(OsMemoryMonitor::new()),
            };
            AgentComponents {
                provider: Arc::new(provider),
                cloud_provider: build_proxy_provider(config)?,
                prompts,
                power: Arc::new(OsPowerMonitor::new()),
                memory,
            }
        }
        PairWriterConfig::Scripted(settings) => {
            let mode = match settings.mode {
                ScriptedModeSetting::Ready => ScriptedMode::Ready,
                ScriptedModeSetting::MissingModel => ScriptedMode::MissingModel,
                ScriptedModeSetting::FailMidStream => ScriptedMode::FailMidStream,
            };
            let scripted_config = ScriptedConfig {
                first_token_delay: settings.first_token_delay,
                per_1000_words_delay: settings.per_1000_words_delay,
                followup_first_token_delay: settings.followup_first_token_delay,
                tokens_per_second: settings.tokens_per_second,
                review_delay: settings.review_delay,
                mode,
                model: settings.model.clone(),
                available_models: settings.available_models.clone(),
            };
            let cloud_provider: Option<Arc<dyn ModelProvider>> = match settings.cloud_mode {
                ScriptedCloudModeSetting::Disabled => build_proxy_provider(config)?,
                ScriptedCloudModeSetting::Ready
                | ScriptedCloudModeSetting::Unreachable
                | ScriptedCloudModeSetting::AuthFailed
                | ScriptedCloudModeSetting::BudgetExceeded => {
                    let cloud_mode = match settings.cloud_mode {
                        ScriptedCloudModeSetting::Ready => ScriptedCloudMode::Ready,
                        ScriptedCloudModeSetting::Unreachable => ScriptedCloudMode::Unreachable,
                        ScriptedCloudModeSetting::AuthFailed => ScriptedCloudMode::AuthFailed,
                        ScriptedCloudModeSetting::BudgetExceeded => {
                            ScriptedCloudMode::BudgetExceeded
                        }
                        ScriptedCloudModeSetting::Disabled => unreachable!(),
                    };
                    Some(Arc::new(ScriptedCloudProvider::new(ScriptedCloudConfig {
                        mode: cloud_mode,
                        available_models: settings.cloud_models.clone(),
                        first_token_delay: settings.first_token_delay,
                        tokens_per_second: settings.tokens_per_second,
                        review_delay: settings.review_delay,
                    })))
                }
            };
            AgentComponents {
                provider: Arc::new(ScriptedProvider::new(scripted_config)),
                cloud_provider,
                prompts,
                power: Arc::new(
                    FixedPowerMonitor::new(settings.power_reading)
                        .with_pause_window_override_ms(settings.pause_window_ms),
                ),
                memory: Arc::new(FixedMemoryMonitor::new(settings.memory_gb)),
            }
        }
    };

    Ok(components)
}

fn format_pair_writer_log(config: &ServerConfig, agent: &AgentCoordinator) -> String {
    let active = agent.model_settings();
    let proxy_suffix = match &config.proxy {
        Some(proxy) => format!(", cloud proxy {}", proxy.url),
        None => match &config.pair_writer {
            PairWriterConfig::Scripted(s) if s.cloud_mode != ScriptedCloudModeSetting::Disabled => {
                ", cloud scripted".to_owned()
            }
            _ => String::new(),
        },
    };
    match &config.pair_writer {
        PairWriterConfig::None => format!("none{proxy_suffix}"),
        PairWriterConfig::Ollama(settings) => format!(
            "ollama ({}, chat {}, pause {}, review {}){proxy_suffix}",
            settings.host,
            active.conversation.as_deref().unwrap_or("none"),
            active.pause_review.as_deref().unwrap_or("none"),
            active.review.as_deref().unwrap_or("none"),
        ),
        PairWriterConfig::Scripted(_) => format!(
            "scripted (chat {}, pause {}, review {}){proxy_suffix}",
            active.conversation.as_deref().unwrap_or("none"),
            active.pause_review.as_deref().unwrap_or("none"),
            active.review.as_deref().unwrap_or("none"),
        ),
    }
}

enum OpenStore {
    Filesystem(Arc<FilesystemStore>),
    Sqlite(Arc<SqliteStore>),
}

impl OpenStore {
    fn workspace(&self) -> Arc<dyn WorkspaceStore> {
        match self {
            Self::Filesystem(store) => store.clone(),
            Self::Sqlite(store) => store.clone(),
        }
    }

    fn agent(&self) -> Arc<dyn AgentStore> {
        match self {
            Self::Filesystem(store) => store.clone(),
            Self::Sqlite(store) => store.clone(),
        }
    }

    async fn close(self) {
        if let Self::Sqlite(store) = self {
            store.close().await;
        }
    }
}

async fn open_store(backend: StorageBackendKind, data_dir: &Path) -> Result<OpenStore, String> {
    match backend {
        StorageBackendKind::Filesystem => FilesystemStore::open(data_dir)
            .await
            .map(|store| OpenStore::Filesystem(Arc::new(store)))
            .map_err(|error| error.to_string()),
        StorageBackendKind::Sqlite => SqliteStore::open(SqliteStore::database_path(data_dir))
            .await
            .map(|store| OpenStore::Sqlite(Arc::new(store)))
            .map_err(|error| error.to_string()),
    }
}

async fn open_source_store(
    backend: StorageBackendKind,
    data_dir: &Path,
) -> Result<OpenStore, String> {
    match backend {
        StorageBackendKind::Filesystem => FilesystemStore::open_read_only(data_dir)
            .await
            .map(|store| OpenStore::Filesystem(Arc::new(store)))
            .map_err(|error| error.to_string()),
        StorageBackendKind::Sqlite => {
            SqliteStore::open_read_only(SqliteStore::database_path(data_dir))
                .await
                .map(|store| OpenStore::Sqlite(Arc::new(store)))
                .map_err(|error| error.to_string())
        }
    }
}

async fn run_copy_command(copy: CopyCommandConfig) -> ExitCode {
    // Verify the source exists before opening it so a mistyped --from-dir
    // never creates an empty workspace or database at the source path.
    match copy.from_backend {
        StorageBackendKind::Filesystem if !FilesystemStore::source_exists(&copy.from_dir) => {
            tracing::error!(
                "source filesystem workspace does not exist: {}",
                FilesystemStore::workspace_path(&copy.from_dir).display()
            );
            return ExitCode::FAILURE;
        }
        StorageBackendKind::Sqlite if !SqliteStore::source_exists(&copy.from_dir) => {
            tracing::error!(
                "source SQLite database does not exist: {}",
                SqliteStore::database_path(&copy.from_dir).display()
            );
            return ExitCode::FAILURE;
        }
        _ => {}
    }

    let source = match open_source_store(copy.from_backend, &copy.from_dir).await {
        Ok(store) => store,
        Err(error) => {
            tracing::error!("{error}");
            return ExitCode::FAILURE;
        }
    };

    let dest_dir_existed = copy.to_dir.exists();
    let dest_target_existed = match copy.to_backend {
        StorageBackendKind::Filesystem => FilesystemStore::destination_exists(&copy.to_dir),
        StorageBackendKind::Sqlite => SqliteStore::destination_exists(&copy.to_dir),
    };

    let dest = match open_store(copy.to_backend, &copy.to_dir).await {
        Ok(store) => store,
        Err(error) => {
            tracing::error!("{error}");
            source.close().await;
            return ExitCode::FAILURE;
        }
    };

    let src_ws = source.workspace();
    let src_agent = source.agent();
    let dst_ws = dest.workspace();
    let dst_agent = dest.agent();

    let result = copy_workspace(
        &*src_ws,
        &*src_agent,
        &*dst_ws,
        &*dst_agent,
        CopyOptions {
            workspace_only: copy.workspace_only,
        },
    )
    .await;

    drop(src_ws);
    drop(src_agent);
    drop(dst_ws);
    drop(dst_agent);
    dest.close().await;
    source.close().await;

    match result {
        Ok(report) => {
            if copy.workspace_only {
                tracing::info!(
                    from = copy.from_backend.as_str(),
                    to = copy.to_backend.as_str(),
                    items = report.items,
                    folders = report.folders,
                    documents = report.documents,
                    commits = report.commits,
                    history_trees = report.history_trees,
                    history_blobs = report.history_blobs,
                    "copied and verified workspace and history (workspace-only)"
                );
            } else {
                tracing::info!(
                    from = copy.from_backend.as_str(),
                    to = copy.to_backend.as_str(),
                    items = report.items,
                    folders = report.folders,
                    documents = report.documents,
                    commits = report.commits,
                    history_trees = report.history_trees,
                    history_blobs = report.history_blobs,
                    snapshots = report.snapshots,
                    threads = report.threads,
                    turns = report.turns,
                    findings = report.findings,
                    dismissals = report.dismissals,
                    reviewed_hashes = report.reviewed_hashes,
                    artifact_books = report.artifact_books,
                    artifact_slices = report.artifact_slices,
                    "copied and verified workspace, history, and agent state"
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            tracing::error!("{error}");
            if !matches!(error, CopyError::NonEmptyDestination) {
                if !dest_target_existed {
                    let cleanup = match copy.to_backend {
                        StorageBackendKind::Filesystem => {
                            FilesystemStore::cleanup_partial_destination(
                                &copy.to_dir,
                                dest_dir_existed,
                            )
                        }
                        StorageBackendKind::Sqlite => {
                            SqliteStore::cleanup_partial_destination(&copy.to_dir, dest_dir_existed)
                        }
                    };
                    match cleanup {
                        Ok(()) => {
                            tracing::info!(
                                "removed partial destination created during failed copy"
                            );
                        }
                        Err(cleanup_err) => {
                            tracing::warn!(
                                kind = ?cleanup_err.kind(),
                                "could not remove partial destination; delete it before retrying"
                            );
                        }
                    }
                } else {
                    tracing::warn!(
                        "partial copy may remain in destination; delete the destination folder or database before retrying"
                    );
                }
            }
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();

    match parse_cli_args_from_env() {
        Ok(CliCommand::Serve) => {}
        Ok(CliCommand::Help) => {
            println!("{}", usage_text());
            return ExitCode::SUCCESS;
        }
        Ok(CliCommand::CopyHelp) => {
            println!("{}", copy_usage_text());
            return ExitCode::SUCCESS;
        }
        Ok(CliCommand::Copy(copy)) => return run_copy_command(copy).await,
        Err(message) => {
            tracing::error!("{message}");
            return ExitCode::from(2);
        }
    }

    let (config, agent_components) = match ServerConfig::from_env()
        .and_then(|config| Ok((build_agent_components(&config)?, config)))
    {
        Ok((agent_components, config)) => (config, agent_components),
        Err(message) => {
            tracing::error!("{message}");
            return ExitCode::from(2);
        }
    };
    for warning in &config.warnings {
        tracing::warn!("{warning}");
    }

    // Register signal handlers before accepting connections, so a signal that
    // arrives during startup still shuts down gracefully.
    let shutdown = match shutdown_signal() {
        Ok(shutdown) => shutdown,
        Err(error) => {
            tracing::error!("cannot install signal handlers: {error}");
            return ExitCode::FAILURE;
        }
    };

    // Open storage before listening, so the service never answers without
    // its data folder or database. The store stays open, and the lock held,
    // until the service stops.
    let store = match open_store(config.storage, &config.data_dir).await {
        Ok(store) => store,
        Err(error) => {
            tracing::error!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let workspace_store = store.workspace();
    let agent_store = store.agent();
    let agent = Arc::new(AgentCoordinator::new_with_cloud(
        Arc::clone(&workspace_store),
        Arc::clone(&agent_store),
        agent_components.provider,
        agent_components.cloud_provider,
        agent_components.prompts,
        agent_components.power,
        agent_components.memory,
    ));
    match agent_store.get_settings().await {
        Ok(settings) => agent.initialize_settings(&settings),
        Err(error) => tracing::warn!(%error, "could not load persisted agent settings"),
    }
    agent.start_chapter_worker();
    let agent_label = format_pair_writer_log(&config, &agent);
    tracing::info!("storage: {}", config.storage.as_str());
    match config.storage {
        StorageBackendKind::Filesystem => {
            tracing::info!("data folder: {}", config.data_dir.display())
        }
        StorageBackendKind::Sqlite => tracing::info!(
            "database: {}",
            SqliteStore::database_path(&config.data_dir).display()
        ),
    }
    tracing::info!("pair writer: {agent_label}");

    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, config.port));
    let listener = match TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!("cannot listen on {address}: {error}");
            drop(workspace_store);
            drop(agent_store);
            store.close().await;
            return ExitCode::FAILURE;
        }
    };
    tracing::info!("listening on http://{address}");

    let (signalled_tx, signalled_rx) = oneshot::channel();
    let (snapshot_stop_tx, snapshot_stop_rx) = watch::channel(false);
    let snapshots = Arc::new(SnapshotCoordinator::new());
    let snapshot_task = tokio::spawn(Arc::clone(&snapshots).run_background_loop(
        Arc::clone(&workspace_store),
        config.snapshots.idle,
        config.snapshots.max_interval,
        snapshot_stop_rx,
    ));

    let agent_shutdown = Arc::clone(&agent);
    let router = writer_api::router_with_agent_and_snapshots(
        Arc::clone(&workspace_store),
        agent_store,
        AgentServices::from_coordinator(agent),
        snapshots.clone(),
    );
    let server = axum::serve(listener, router).with_graceful_shutdown(async move {
        shutdown.await;
        tracing::info!("shutting down");
        agent_shutdown.shutdown();
        let _ = signalled_tx.send(());
    });
    let deadline = async move {
        if signalled_rx.await.is_ok() {
            tokio::time::sleep(DRAIN_DEADLINE).await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    let status = tokio::select! {
        result = server => match result {
            Ok(()) => {
                let _ = snapshot_stop_tx.send(true);
                let _ = snapshot_task.await;
                snapshots.run_shutdown_snapshot(&workspace_store).await;
                tracing::info!("stopped");
                ExitCode::SUCCESS
            }
            Err(error) => {
                let _ = snapshot_stop_tx.send(true);
                let _ = snapshot_task.await;
                tracing::error!("server failed: {error}");
                ExitCode::FAILURE
            }
        },
        () = deadline => {
            let _ = snapshot_stop_tx.send(true);
            snapshot_task.abort();
            tracing::warn!("in-flight requests did not finish within {DRAIN_DEADLINE:?}");
            ExitCode::FAILURE
        }
    };
    drop(workspace_store);
    store.close().await;
    status
}

#[cfg(unix)]
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}
