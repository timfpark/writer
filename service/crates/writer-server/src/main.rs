//! Starts the Writer service on loopback and stops it gracefully on SIGINT or
//! SIGTERM. Routes and rules live in `writer-api`, storage contracts in
//! `writer-storage`, and storage backends in `writer-storage-fs` and
//! `writer-storage-sql`.

use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use writer_agent::{AgentCoordinator, PromptRegistry};
use writer_agent_contract::{
    AgentServices, FixedMemoryMonitor, FixedPowerMonitor, HostMemoryMonitor, ModelProvider,
    PowerMonitor, RawPowerReading, UnconfiguredProvider,
};
use writer_host_monitor::{OsMemoryMonitor, OsPowerMonitor};
use writer_provider_ollama::{
    DEFAULT_CONVERSATION_MODEL, DEFAULT_OLLAMA_HOST, DEFAULT_PAUSE_REVIEW_MODEL,
    DEFAULT_REVIEW_MODEL, OllamaConfig, OllamaProvider, normalize_ollama_host,
    ollama_host_is_loopback,
};
use writer_provider_scripted::{ScriptedConfig, ScriptedMode, ScriptedProvider};
use writer_snapshots::SnapshotCoordinator;
use writer_storage::{AgentStore, CopyError, CopyOptions, WorkspaceStore, copy_workspace};
use writer_storage_fs::FilesystemStore;
use writer_storage_sql::{DATABASE_FILE as SQLITE_DATABASE_FILE, SqliteStore};

/// Overrides the loopback port the service listens on.
const PORT_VAR: &str = "WRITER_PORT";
const DEFAULT_PORT: u16 = 8888;
/// Overrides the folder holding Writer's data.
const DATA_DIR_VAR: &str = "WRITER_DATA_DIR";
/// Selects the storage backend (`filesystem` by default, or `sqlite`).
const STORAGE_VAR: &str = "WRITER_STORAGE";
/// Idle duration in seconds before taking an automatic snapshot (`0` disables idle timer).
const SNAPSHOT_IDLE_SECONDS_VAR: &str = "WRITER_SNAPSHOT_IDLE_SECONDS";
const DEFAULT_SNAPSHOT_IDLE_SECONDS: u64 = 300;
/// Maximum interval in seconds between automatic snapshots during continuous work (`0` disables max timer).
const SNAPSHOT_MAX_SECONDS_VAR: &str = "WRITER_SNAPSHOT_MAX_SECONDS";
const DEFAULT_SNAPSHOT_MAX_SECONDS: u64 = 1_800;
/// Selects the pair-writer provider (`ollama` by default, `scripted`, or `none`).
const PAIR_WRITER_VAR: &str = "WRITER_PAIR_WRITER";
/// Ollama server address, matching Ollama's own convention and ADR 0010.
const OLLAMA_HOST_VAR: &str = "OLLAMA_HOST";
/// Optional host physical memory in GiB for Ollama memory warnings (useful when
/// `OLLAMA_HOST` points to another host, such as `host.docker.internal` in a
/// development container).
const HOST_MEMORY_GB_VAR: &str = "WRITER_HOST_MEMORY_GB";
/// Conversation model name for the Ollama provider.
const CONVERSATION_MODEL_VAR: &str = "WRITER_CONVERSATION_MODEL";
/// Short-pause background-review model name for the Ollama provider (ADR 0013).
const PAUSE_REVIEW_MODEL_VAR: &str = "WRITER_PAUSE_REVIEW_MODEL";
/// Chapter-settled background-review model name for the Ollama provider (ADR 0013).
const REVIEW_MODEL_VAR: &str = "WRITER_REVIEW_MODEL";
/// Optional directory overriding embedded product prompts at startup (ADR 0013).
const PROMPTS_DIR_VAR: &str = "WRITER_PROMPTS_DIR";
/// Configures the scripted provider's behavior (`ready`, `missing-model`, or `fail-mid-stream`).
const SCRIPTED_MODE_VAR: &str = "WRITER_SCRIPTED_MODE";
/// Configures simulated OS power state when `WRITER_PAIR_WRITER=scripted`.
const SCRIPTED_POWER_VAR: &str = "WRITER_SCRIPTED_POWER";
/// Comma-separated model list advertised when `WRITER_PAIR_WRITER=scripted`.
const SCRIPTED_MODELS_VAR: &str = "WRITER_SCRIPTED_MODELS";
/// Optional simulated host memory in GiB when `WRITER_PAIR_WRITER=scripted`.
const SCRIPTED_MEMORY_GB_VAR: &str = "WRITER_SCRIPTED_MEMORY_GB";
const SCRIPTED_FIRST_TOKEN_MS_VAR: &str = "WRITER_SCRIPTED_FIRST_TOKEN_MS";
const SCRIPTED_MS_PER_1000_WORDS_VAR: &str = "WRITER_SCRIPTED_MS_PER_1000_WORDS";
const SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS_VAR: &str = "WRITER_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS";
const SCRIPTED_TOKENS_PER_SEC_VAR: &str = "WRITER_SCRIPTED_TOKENS_PER_SEC";
const SCRIPTED_REVIEW_MS_VAR: &str = "WRITER_SCRIPTED_REVIEW_MS";
const SCRIPTED_PAUSE_WINDOW_MS_VAR: &str = "WRITER_SCRIPTED_PAUSE_WINDOW_MS";
/// How long in-flight requests may run after a shutdown signal.
const DRAIN_DEADLINE: Duration = Duration::from_secs(10);

fn port_from_env() -> Result<u16, String> {
    let invalid = || format!("{PORT_VAR} must be a port number from 1 to 65535");
    match std::env::var(PORT_VAR) {
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_PORT),
        Ok(value) => match value.parse::<u16>() {
            Ok(port) if port != 0 => Ok(port),
            _ => Err(invalid()),
        },
        Err(std::env::VarError::NotUnicode(_)) => Err(invalid()),
    }
}

/// The data folder from `WRITER_DATA_DIR`, resolved against the working
/// directory, or the build's default.
fn data_dir_from_env() -> Result<PathBuf, String> {
    let invalid = || format!("{DATA_DIR_VAR} must be a non-empty path in valid Unicode");
    let path = match std::env::var(DATA_DIR_VAR) {
        Err(std::env::VarError::NotPresent) => default_data_dir()?,
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => return Err(invalid()),
    };
    std::path::absolute(path).map_err(|_| invalid())
}

/// Debug builds, which `cargo run` produces, keep data in the repository's
/// ignored `.local/data/`; release builds use the per-user data folder.
fn default_data_dir() -> Result<PathBuf, String> {
    if cfg!(debug_assertions) {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap_or(Path::new("."));
        return Ok(repository.join(".local").join("data"));
    }
    platform_data_dir(|name| std::env::var_os(name))
        .ok_or_else(|| format!("cannot find the per-user data folder; set {DATA_DIR_VAR}"))
}

/// The platform's per-user data folder, from the standard environment
/// variables that `var` reads.
fn platform_data_dir(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |name: &str| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(target_os = "macos") {
        var("HOME").map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("Writer")
        })
    } else if cfg!(windows) {
        var("LOCALAPPDATA").map(|local| local.join("Writer"))
    } else {
        var("XDG_DATA_HOME")
            .filter(|data| data.is_absolute())
            .map(|data| data.join("writer"))
            .or_else(|| var("HOME").map(|home| home.join(".local").join("share").join("writer")))
    }
}

fn optional_u64_env(var: &str, default: u64) -> Result<u64, String> {
    let invalid = || format!("{var} must be a non-negative integer");
    match std::env::var(var) {
        Err(std::env::VarError::NotPresent) => Ok(default),
        Ok(value) if value.is_empty() => Ok(default),
        Ok(value) => value.parse::<u64>().map_err(|_| invalid()),
        Err(std::env::VarError::NotUnicode(_)) => Err(invalid()),
    }
}

fn optional_u32_env(var: &str, default: u32) -> Result<u32, String> {
    let invalid = || format!("{var} must be a non-negative integer");
    match std::env::var(var) {
        Err(std::env::VarError::NotPresent) => Ok(default),
        Ok(value) if value.is_empty() => Ok(default),
        Ok(value) => value.parse::<u32>().map_err(|_| invalid()),
        Err(std::env::VarError::NotUnicode(_)) => Err(invalid()),
    }
}

fn scripted_mode_from_env() -> Result<ScriptedMode, String> {
    let invalid = || {
        format!("{SCRIPTED_MODE_VAR} must be one of 'ready', 'missing-model', or 'fail-mid-stream'")
    };
    match std::env::var(SCRIPTED_MODE_VAR) {
        Err(std::env::VarError::NotPresent) => Ok(ScriptedMode::Ready),
        Ok(value) if value.is_empty() || value == "ready" => Ok(ScriptedMode::Ready),
        Ok(value) if value == "missing-model" => Ok(ScriptedMode::MissingModel),
        Ok(value) if value == "fail-mid-stream" => Ok(ScriptedMode::FailMidStream),
        _ => Err(invalid()),
    }
}

fn ollama_host_from_env() -> Result<String, String> {
    match std::env::var(OLLAMA_HOST_VAR) {
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_OLLAMA_HOST.to_owned()),
        Ok(value) => normalize_ollama_host(&value),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("{OLLAMA_HOST_VAR} must be valid Unicode"))
        }
    }
}

fn model_from_env(var: &str, default: &str) -> Result<String, String> {
    let invalid = || format!("{var} must be a non-empty model name");
    match std::env::var(var) {
        Err(std::env::VarError::NotPresent) => Ok(default.to_owned()),
        Ok(value) if value.is_empty() => Ok(default.to_owned()),
        Ok(value) if !value.trim().is_empty() => Ok(value.trim().to_owned()),
        _ => Err(invalid()),
    }
}

fn scripted_power_from_env() -> Result<RawPowerReading, String> {
    match std::env::var(SCRIPTED_POWER_VAR) {
        Err(std::env::VarError::NotPresent) => Ok(RawPowerReading::default()),
        Ok(value) => RawPowerReading::parse_override(&value),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!(
            "{SCRIPTED_POWER_VAR} must be 'ac', 'battery', 'battery:<0-100>', 'low-battery', or 'low-power'"
        )),
    }
}

fn scripted_models_from_env(default: Vec<String>) -> Result<Vec<String>, String> {
    match std::env::var(SCRIPTED_MODELS_VAR) {
        Err(std::env::VarError::NotPresent) => Ok(default),
        Ok(value) if value.trim().is_empty() => Ok(default),
        Ok(value) => {
            let models: Vec<String> = value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if models.is_empty() {
                return Err(format!(
                    "{SCRIPTED_MODELS_VAR} must be a comma-separated list of model names"
                ));
            }
            Ok(models)
        }
        Err(std::env::VarError::NotUnicode(_)) => Err(format!(
            "{SCRIPTED_MODELS_VAR} must be valid Unicode model names"
        )),
    }
}

fn optional_positive_u32_env(var: &str, unit: &str) -> Result<Option<u32>, String> {
    let invalid = || format!("{var} must be a positive integer in {unit}");
    match std::env::var(var) {
        Err(std::env::VarError::NotPresent) => Ok(None),
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => match value.trim().parse::<u32>() {
            Ok(val) if val > 0 => Ok(Some(val)),
            _ => Err(invalid()),
        },
        Err(std::env::VarError::NotUnicode(_)) => Err(invalid()),
    }
}

fn ollama_memory_monitor(host: &str, override_gb: Option<u32>) -> Arc<dyn HostMemoryMonitor> {
    if let Some(gb) = override_gb {
        return Arc::new(FixedMemoryMonitor::new(Some(gb)));
    }
    if ollama_host_is_loopback(host) {
        Arc::new(OsMemoryMonitor::new())
    } else {
        Arc::new(FixedMemoryMonitor::new(None))
    }
}

fn prompts_from_env() -> Result<PromptRegistry, String> {
    match std::env::var(PROMPTS_DIR_VAR) {
        Err(std::env::VarError::NotPresent) => Ok(PromptRegistry::embedded()),
        Ok(value) if value.trim().is_empty() => Ok(PromptRegistry::embedded()),
        Ok(value) => PromptRegistry::from_dir(Path::new(value.trim())),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("{PROMPTS_DIR_VAR} must be a valid Unicode path"))
        }
    }
}

enum AgentLogKind {
    None,
    Ollama { host: String },
    Scripted,
}

impl AgentLogKind {
    fn format_effective(&self, agent: &AgentCoordinator) -> String {
        let active = agent.model_settings();
        match self {
            Self::None => "none".to_owned(),
            Self::Ollama { host } => format!(
                "ollama ({host}, chat {}, pause {}, review {})",
                active.conversation.as_deref().unwrap_or("none"),
                active.pause_review.as_deref().unwrap_or("none"),
                active.review.as_deref().unwrap_or("none"),
            ),
            Self::Scripted => format!(
                "scripted (chat {}, pause {}, review {})",
                active.conversation.as_deref().unwrap_or("none"),
                active.pause_review.as_deref().unwrap_or("none"),
                active.review.as_deref().unwrap_or("none"),
            ),
        }
    }
}

struct AgentComponents {
    provider: Arc<dyn ModelProvider>,
    prompts: PromptRegistry,
    power: Arc<dyn PowerMonitor>,
    memory: Arc<dyn HostMemoryMonitor>,
    log_kind: AgentLogKind,
}

fn agent_from_env() -> Result<AgentComponents, String> {
    let prompts = prompts_from_env()?;
    let invalid = || format!("{PAIR_WRITER_VAR} must be 'ollama', 'scripted', 'none', or unset");
    let provider_kind = match std::env::var(PAIR_WRITER_VAR) {
        Err(std::env::VarError::NotPresent) => "ollama".to_owned(),
        Ok(value) if value.is_empty() => "ollama".to_owned(),
        Ok(value) => value,
        Err(std::env::VarError::NotUnicode(_)) => return Err(invalid()),
    };

    let components = match provider_kind.as_str() {
        "none" => AgentComponents {
            provider: Arc::new(UnconfiguredProvider),
            prompts,
            power: Arc::new(FixedPowerMonitor::ac()),
            memory: Arc::new(FixedMemoryMonitor::new(None)),
            log_kind: AgentLogKind::None,
        },
        "ollama" => {
            let host = ollama_host_from_env()?;
            let host_memory_gb = optional_positive_u32_env(HOST_MEMORY_GB_VAR, "GiB")?;
            let model = model_from_env(CONVERSATION_MODEL_VAR, DEFAULT_CONVERSATION_MODEL)?;
            let pause_model = model_from_env(PAUSE_REVIEW_MODEL_VAR, DEFAULT_PAUSE_REVIEW_MODEL)?;
            let review_model = model_from_env(REVIEW_MODEL_VAR, DEFAULT_REVIEW_MODEL)?;
            let config = OllamaConfig {
                host: host.clone(),
                model,
                pause_review_model: Some(pause_model),
                review_model: Some(review_model),
                ..OllamaConfig::default()
            };
            let provider = OllamaProvider::new(config)?;
            let memory = ollama_memory_monitor(&host, host_memory_gb);
            AgentComponents {
                provider: Arc::new(provider),
                prompts,
                power: Arc::new(OsPowerMonitor::new()),
                memory,
                log_kind: AgentLogKind::Ollama { host },
            }
        }
        "scripted" => {
            let defaults = ScriptedConfig::default();
            let config = ScriptedConfig {
                first_token_delay: Duration::from_millis(optional_u64_env(
                    SCRIPTED_FIRST_TOKEN_MS_VAR,
                    u64::try_from(defaults.first_token_delay.as_millis()).unwrap_or(2_000),
                )?),
                per_1000_words_delay: Duration::from_millis(optional_u64_env(
                    SCRIPTED_MS_PER_1000_WORDS_VAR,
                    u64::try_from(defaults.per_1000_words_delay.as_millis()).unwrap_or(3_000),
                )?),
                followup_first_token_delay: Duration::from_millis(optional_u64_env(
                    SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS_VAR,
                    u64::try_from(defaults.followup_first_token_delay.as_millis()).unwrap_or(450),
                )?),
                tokens_per_second: optional_u32_env(
                    SCRIPTED_TOKENS_PER_SEC_VAR,
                    defaults.tokens_per_second,
                )?,
                review_delay: Duration::from_millis(optional_u64_env(
                    SCRIPTED_REVIEW_MS_VAR,
                    u64::try_from(defaults.review_delay.as_millis()).unwrap_or(1_200),
                )?),
                mode: scripted_mode_from_env()?,
                model: defaults.model,
                available_models: scripted_models_from_env(defaults.available_models)?,
            };
            let power_reading = scripted_power_from_env()?;
            let pause_window_ms =
                optional_positive_u32_env(SCRIPTED_PAUSE_WINDOW_MS_VAR, "milliseconds")?;
            let memory_gb = optional_positive_u32_env(SCRIPTED_MEMORY_GB_VAR, "GiB")?;

            AgentComponents {
                provider: Arc::new(ScriptedProvider::new(config)),
                prompts,
                power: Arc::new(
                    FixedPowerMonitor::new(power_reading)
                        .with_pause_window_override_ms(pause_window_ms),
                ),
                memory: Arc::new(FixedMemoryMonitor::new(memory_gb)),
                log_kind: AgentLogKind::Scripted,
            }
        }
        _ => return Err(invalid()),
    };

    Ok(components)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StorageBackend {
    Filesystem,
    Sqlite,
}

impl StorageBackend {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "filesystem" => Some(Self::Filesystem),
            "sqlite" => Some(Self::Sqlite),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Filesystem => "filesystem",
            Self::Sqlite => "sqlite",
        }
    }
}

fn storage_from_env() -> Result<StorageBackend, String> {
    let invalid = || format!("{STORAGE_VAR} must be 'filesystem', 'sqlite', or unset");
    match std::env::var(STORAGE_VAR) {
        Err(std::env::VarError::NotPresent) => Ok(StorageBackend::Filesystem),
        Ok(value) if value.is_empty() => Ok(StorageBackend::Filesystem),
        Ok(value) => StorageBackend::parse(&value).ok_or_else(invalid),
        Err(std::env::VarError::NotUnicode(_)) => Err(invalid()),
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

async fn open_store(backend: StorageBackend, data_dir: &Path) -> Result<OpenStore, String> {
    match backend {
        StorageBackend::Filesystem => FilesystemStore::open(data_dir)
            .await
            .map(|store| OpenStore::Filesystem(Arc::new(store)))
            .map_err(|error| error.to_string()),
        StorageBackend::Sqlite => SqliteStore::open(data_dir.join(SQLITE_DATABASE_FILE))
            .await
            .map(|store| OpenStore::Sqlite(Arc::new(store)))
            .map_err(|error| error.to_string()),
    }
}

async fn open_source_store(backend: StorageBackend, data_dir: &Path) -> Result<OpenStore, String> {
    match backend {
        StorageBackend::Filesystem => FilesystemStore::open_read_only(data_dir)
            .await
            .map(|store| OpenStore::Filesystem(Arc::new(store)))
            .map_err(|error| error.to_string()),
        StorageBackend::Sqlite => SqliteStore::open_read_only(data_dir.join(SQLITE_DATABASE_FILE))
            .await
            .map(|store| OpenStore::Sqlite(Arc::new(store)))
            .map_err(|error| error.to_string()),
    }
}

fn cleanup_created_destination(
    backend: StorageBackend,
    to_dir: &Path,
    dir_existed: bool,
) -> std::io::Result<()> {
    match backend {
        StorageBackend::Filesystem => {
            let workspace_dir = to_dir.join("workspace");
            if workspace_dir.exists() {
                std::fs::remove_dir_all(&workspace_dir)?;
            }
        }
        StorageBackend::Sqlite => {
            let db_path = to_dir.join(SQLITE_DATABASE_FILE);
            for suffix in ["", "-wal", "-shm", ".lock"] {
                let mut os = db_path.as_os_str().to_os_string();
                os.push(suffix);
                match std::fs::remove_file(PathBuf::from(os)) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }
    if !dir_existed {
        let _ = std::fs::remove_dir(to_dir);
    }
    Ok(())
}

fn print_usage() {
    println!(
        "Usage:
  writer-server
      Start the Writer HTTP service on 127.0.0.1:$WRITER_PORT (default 8888).
      Select the storage backend with WRITER_STORAGE=filesystem|sqlite.

  writer-server copy --from <filesystem|sqlite> --from-dir <dir> \\
                     --to <filesystem|sqlite> --to-dir <dir> [--workspace-only]
      Copy a stopped workspace (and agent state unless --workspace-only is set)
      from one backend to an empty destination and verify the copy."
    );
}

fn print_copy_usage() {
    println!(
        "Usage: writer-server copy --from <filesystem|sqlite> --from-dir <dir> \\
                          --to <filesystem|sqlite> --to-dir <dir> [--workspace-only]

Copies a workspace from one storage backend into an empty destination while
holding both backends' ownership locks, verifies the destination's tree,
document revisions, content, snapshot SHA-256 digests, and agent counts
against the source, and never modifies the source.

Options:
  --from <filesystem|sqlite>  Source storage backend
  --from-dir <dir>            Source data folder
  --to <filesystem|sqlite>    Destination storage backend
  --to-dir <dir>              Destination data folder (must be empty)
  --workspace-only            Copy only folders and Markdown documents, omitting agent state
  -h, --help                  Show this help message"
    );
}

struct CopyArgs {
    from_backend: StorageBackend,
    from_dir: PathBuf,
    to_backend: StorageBackend,
    to_dir: PathBuf,
    workspace_only: bool,
}

enum ParsedCopyCli {
    Help,
    Run(CopyArgs),
}

fn parse_copy_args(args: &[OsString]) -> Result<ParsedCopyCli, String> {
    let mut from_backend: Option<StorageBackend> = None;
    let mut from_dir: Option<PathBuf> = None;
    let mut to_backend: Option<StorageBackend> = None;
    let mut to_dir: Option<PathBuf> = None;
    let mut workspace_only = false;

    let mut i = 0;
    while i < args.len() {
        let Some(flag) = args[i].to_str() else {
            return Err("command arguments must be valid Unicode".to_owned());
        };
        match flag {
            "-h" | "--help" => return Ok(ParsedCopyCli::Help),
            "--workspace-only" => {
                workspace_only = true;
                i += 1;
            }
            "--from" | "--to" => {
                let value = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| format!("{flag} requires 'filesystem' or 'sqlite'"))?;
                let parsed = StorageBackend::parse(value)
                    .ok_or_else(|| format!("{flag} must be 'filesystem' or 'sqlite'"))?;
                let slot = if flag == "--from" {
                    &mut from_backend
                } else {
                    &mut to_backend
                };
                if slot.replace(parsed).is_some() {
                    return Err(format!("{flag} may only be specified once"));
                }
                i += 2;
            }
            "--from-dir" | "--to-dir" => {
                let value = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{flag} requires a non-empty path in valid Unicode"))?;
                let abs = std::path::absolute(Path::new(value))
                    .map_err(|_| format!("{flag} must be a valid path"))?;
                let slot = if flag == "--from-dir" {
                    &mut from_dir
                } else {
                    &mut to_dir
                };
                if slot.replace(abs).is_some() {
                    return Err(format!("{flag} may only be specified once"));
                }
                i += 2;
            }
            other => {
                return Err(format!("unknown option '{other}' for copy command"));
            }
        }
    }

    let from_backend = from_backend.ok_or_else(|| "missing required option --from".to_owned())?;
    let from_dir = from_dir.ok_or_else(|| "missing required option --from-dir".to_owned())?;
    let to_backend = to_backend.ok_or_else(|| "missing required option --to".to_owned())?;
    let to_dir = to_dir.ok_or_else(|| "missing required option --to-dir".to_owned())?;

    if from_backend == to_backend && from_dir == to_dir {
        return Err("source and destination must not be the same backend and directory".to_owned());
    }

    Ok(ParsedCopyCli::Run(CopyArgs {
        from_backend,
        from_dir,
        to_backend,
        to_dir,
        workspace_only,
    }))
}

async fn run_copy_command(args: &[OsString]) -> ExitCode {
    let parsed = match parse_copy_args(args) {
        Ok(ParsedCopyCli::Help) => {
            print_copy_usage();
            return ExitCode::SUCCESS;
        }
        Ok(ParsedCopyCli::Run(parsed)) => parsed,
        Err(message) => {
            tracing::error!("{message}");
            return ExitCode::from(2);
        }
    };

    // Verify the source exists before opening it so a mistyped --from-dir
    // never creates an empty workspace or database at the source path.
    match parsed.from_backend {
        StorageBackend::Filesystem => {
            let workspace_dir = parsed.from_dir.join("workspace");
            if !workspace_dir.is_dir() {
                tracing::error!(
                    "source filesystem workspace does not exist: {}",
                    workspace_dir.display()
                );
                return ExitCode::FAILURE;
            }
        }
        StorageBackend::Sqlite => {
            let db_path = parsed.from_dir.join(SQLITE_DATABASE_FILE);
            if !db_path.is_file() {
                tracing::error!(
                    "source SQLite database does not exist: {}",
                    db_path.display()
                );
                return ExitCode::FAILURE;
            }
        }
    }

    let source = match open_source_store(parsed.from_backend, &parsed.from_dir).await {
        Ok(store) => store,
        Err(error) => {
            tracing::error!("{error}");
            return ExitCode::FAILURE;
        }
    };

    let dest_dir_existed = parsed.to_dir.exists();
    let dest_target_existed = match parsed.to_backend {
        StorageBackend::Filesystem => parsed.to_dir.join("workspace").exists(),
        StorageBackend::Sqlite => parsed.to_dir.join(SQLITE_DATABASE_FILE).exists(),
    };

    let dest = match open_store(parsed.to_backend, &parsed.to_dir).await {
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
            workspace_only: parsed.workspace_only,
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
            if parsed.workspace_only {
                tracing::info!(
                    from = parsed.from_backend.as_str(),
                    to = parsed.to_backend.as_str(),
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
                    from = parsed.from_backend.as_str(),
                    to = parsed.to_backend.as_str(),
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
                    match cleanup_created_destination(
                        parsed.to_backend,
                        &parsed.to_dir,
                        dest_dir_existed,
                    ) {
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

    let cli_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(first) = cli_args.first() {
        match first.to_str() {
            Some("-h" | "--help") if cli_args.len() == 1 => {
                print_usage();
                return ExitCode::SUCCESS;
            }
            Some("copy") => return run_copy_command(&cli_args[1..]).await,
            _ => {
                tracing::error!("unknown command or arguments; run with --help for usage");
                return ExitCode::from(2);
            }
        }
    }

    let (port, data_dir, storage_backend, snapshot_idle_secs, snapshot_max_secs, agent_components) =
        match port_from_env()
            .and_then(|port| Ok((port, data_dir_from_env()?)))
            .and_then(|(port, data_dir)| Ok((port, data_dir, storage_from_env()?)))
            .and_then(|(port, data_dir, storage)| {
                let idle =
                    optional_u64_env(SNAPSHOT_IDLE_SECONDS_VAR, DEFAULT_SNAPSHOT_IDLE_SECONDS)?;
                let max = optional_u64_env(SNAPSHOT_MAX_SECONDS_VAR, DEFAULT_SNAPSHOT_MAX_SECONDS)?;
                Ok((port, data_dir, storage, idle, max))
            })
            .and_then(|(port, data_dir, storage, idle, max)| {
                Ok((port, data_dir, storage, idle, max, agent_from_env()?))
            }) {
            Ok(settings) => settings,
            Err(message) => {
                tracing::error!("{message}");
                return ExitCode::from(2);
            }
        };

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
    let store = match open_store(storage_backend, &data_dir).await {
        Ok(store) => store,
        Err(error) => {
            tracing::error!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let workspace_store = store.workspace();
    let agent_store = store.agent();
    let agent_log_kind = agent_components.log_kind;
    let agent = Arc::new(AgentCoordinator::new_with_monitors(
        Arc::clone(&workspace_store),
        Arc::clone(&agent_store),
        agent_components.provider,
        agent_components.prompts,
        agent_components.power,
        agent_components.memory,
    ));
    match agent_store.get_settings().await {
        Ok(settings) => agent.initialize_settings(&settings),
        Err(error) => tracing::warn!(%error, "could not load persisted agent settings"),
    }
    agent.start_chapter_worker();
    let agent_label = agent_log_kind.format_effective(&agent);
    tracing::info!("storage: {}", storage_backend.as_str());
    match storage_backend {
        StorageBackend::Filesystem => tracing::info!("data folder: {}", data_dir.display()),
        StorageBackend::Sqlite => tracing::info!(
            "database: {}",
            data_dir.join(SQLITE_DATABASE_FILE).display()
        ),
    }
    tracing::info!("pair writer: {agent_label}");

    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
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
        Duration::from_secs(snapshot_idle_secs),
        Duration::from_secs(snapshot_max_secs),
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

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::{ollama_memory_monitor, platform_data_dir};

    #[tokio::test]
    async fn ollama_memory_monitor_skips_os_detection_for_non_loopback_hosts() {
        let remote = ollama_memory_monitor("http://host.docker.internal:11434", None);
        assert_eq!(remote.total_memory_gb().await, None);

        let remote_override = ollama_memory_monitor("http://host.docker.internal:11434", Some(64));
        assert_eq!(remote_override.total_memory_gb().await, Some(64));

        let local_override = ollama_memory_monitor("http://127.0.0.1:11434", Some(32));
        assert_eq!(local_override.total_memory_gb().await, Some(32));
    }

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn defaults_to_application_support_on_macos() {
        assert_eq!(
            platform_data_dir(lookup(&[("HOME", "/Users/synthetic")])),
            Some(PathBuf::from(
                "/Users/synthetic/Library/Application Support/Writer"
            ))
        );
        assert_eq!(platform_data_dir(lookup(&[("HOME", "")])), None);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn defaults_to_the_xdg_data_folder_elsewhere() {
        assert_eq!(
            platform_data_dir(lookup(&[
                ("XDG_DATA_HOME", "/data/synthetic"),
                ("HOME", "/home/synthetic")
            ])),
            Some(PathBuf::from("/data/synthetic/writer"))
        );
        // The XDG specification ignores relative paths.
        assert_eq!(
            platform_data_dir(lookup(&[
                ("XDG_DATA_HOME", "relative"),
                ("HOME", "/home/synthetic")
            ])),
            Some(PathBuf::from("/home/synthetic/.local/share/writer"))
        );
        assert_eq!(
            platform_data_dir(lookup(&[("HOME", "/home/synthetic")])),
            Some(PathBuf::from("/home/synthetic/.local/share/writer"))
        );
        assert_eq!(platform_data_dir(lookup(&[])), None);
    }
}
