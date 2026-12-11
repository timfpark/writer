//! Environment variable parsing, validation, and platform data-directory
//! resolution for the Writer service.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use writer_agent_contract::{ADR_0017_CLOUD_MODELS, RawPowerReading};
use writer_kit::{
    DEFAULT_OLLAMA_HOST, normalize_ollama_host, normalize_proxy_url, ollama_host_is_loopback,
};

/// Overrides the loopback port the service listens on.
pub const PORT_VAR: &str = "WRITER_PORT";
pub const DEFAULT_PORT: u16 = 8888;
/// Overrides the folder holding Writer's data.
pub const DATA_DIR_VAR: &str = "WRITER_DATA_DIR";
/// Selects the storage backend (`filesystem` by default, or `sqlite`).
pub const STORAGE_VAR: &str = "WRITER_STORAGE";
/// Idle duration in seconds before taking an automatic snapshot (`0` disables idle timer).
pub const SNAPSHOT_IDLE_SECONDS_VAR: &str = "WRITER_SNAPSHOT_IDLE_SECONDS";
pub const DEFAULT_SNAPSHOT_IDLE_SECONDS: u64 = 300;
/// Maximum interval in seconds between automatic snapshots during continuous work (`0` disables max timer).
pub const SNAPSHOT_MAX_SECONDS_VAR: &str = "WRITER_SNAPSHOT_MAX_SECONDS";
pub const DEFAULT_SNAPSHOT_MAX_SECONDS: u64 = 1_800;
/// Selects the pair-writer provider (`ollama` by default, `scripted`, or `none`).
pub const PAIR_WRITER_VAR: &str = "WRITER_PAIR_WRITER";
/// Ollama server address, matching Ollama's own convention and ADR 0010.
pub const OLLAMA_HOST_VAR: &str = "OLLAMA_HOST";
/// Optional host physical memory in GiB for Ollama memory warnings (useful when
/// `OLLAMA_HOST` points to another host, such as `host.docker.internal` in a
/// development container).
pub const HOST_MEMORY_GB_VAR: &str = "WRITER_HOST_MEMORY_GB";
/// Conversation model name for the Ollama provider.
pub const CONVERSATION_MODEL_VAR: &str = "WRITER_CONVERSATION_MODEL";
pub const DEFAULT_CONVERSATION_MODEL: &str = "gemma4:31b-mlx";
/// Short-pause background-review model name for the Ollama provider (ADR 0013).
pub const PAUSE_REVIEW_MODEL_VAR: &str = "WRITER_PAUSE_REVIEW_MODEL";
pub const DEFAULT_PAUSE_REVIEW_MODEL: &str = "gemma4:31b-mlx";
/// Chapter-settled background-review model name for the Ollama provider (ADR 0013).
pub const REVIEW_MODEL_VAR: &str = "WRITER_REVIEW_MODEL";
pub const DEFAULT_REVIEW_MODEL: &str = "muse-glimmer:30b-mlx";
/// Optional loopback HTTP base URL of ADR 0016's local cloud model proxy.
pub const PROXY_URL_VAR: &str = "WRITER_PROXY_URL";
/// Optional host-local bearer key matching `LITELLM_MASTER_KEY` for the local cloud proxy.
pub const PROXY_API_KEY_VAR: &str = "WRITER_PROXY_API_KEY";
/// Optional directory overriding embedded product prompts at startup (ADR 0013).
pub const PROMPTS_DIR_VAR: &str = "WRITER_PROMPTS_DIR";
/// Configures the scripted provider's behavior (`ready`, `missing-model`, or `fail-mid-stream`).
pub const SCRIPTED_MODE_VAR: &str = "WRITER_SCRIPTED_MODE";
/// Configures simulated cloud proxy behavior when `WRITER_PAIR_WRITER=scripted`:
/// `off` (default), `ready`, `unreachable`, `auth-failed`, or `budget-exceeded`.
pub const SCRIPTED_CLOUD_MODE_VAR: &str = "WRITER_SCRIPTED_CLOUD_MODE";
/// Comma-separated cloud alias list advertised when `WRITER_PAIR_WRITER=scripted`
/// and `WRITER_SCRIPTED_CLOUD_MODE` is enabled.
pub const SCRIPTED_CLOUD_MODELS_VAR: &str = "WRITER_SCRIPTED_CLOUD_MODELS";
/// Configures simulated OS power state when `WRITER_PAIR_WRITER=scripted`.
pub const SCRIPTED_POWER_VAR: &str = "WRITER_SCRIPTED_POWER";
/// Comma-separated model list advertised when `WRITER_PAIR_WRITER=scripted`.
pub const SCRIPTED_MODELS_VAR: &str = "WRITER_SCRIPTED_MODELS";
/// Optional simulated host memory in GiB when `WRITER_PAIR_WRITER=scripted`.
pub const SCRIPTED_MEMORY_GB_VAR: &str = "WRITER_SCRIPTED_MEMORY_GB";
pub const SCRIPTED_FIRST_TOKEN_MS_VAR: &str = "WRITER_SCRIPTED_FIRST_TOKEN_MS";
pub const SCRIPTED_MS_PER_1000_WORDS_VAR: &str = "WRITER_SCRIPTED_MS_PER_1000_WORDS";
pub const SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS_VAR: &str = "WRITER_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS";
pub const SCRIPTED_TOKENS_PER_SEC_VAR: &str = "WRITER_SCRIPTED_TOKENS_PER_SEC";
pub const SCRIPTED_REVIEW_MS_VAR: &str = "WRITER_SCRIPTED_REVIEW_MS";
pub const SCRIPTED_PAUSE_WINDOW_MS_VAR: &str = "WRITER_SCRIPTED_PAUSE_WINDOW_MS";

/// Default model name reported in `What it read` by the scripted provider.
pub const DEFAULT_SCRIPTED_MODEL: &str = "scripted-pair-writer";
pub const DEFAULT_SCRIPTED_FIRST_TOKEN_MS: u64 = 2_000;
pub const DEFAULT_SCRIPTED_MS_PER_1000_WORDS: u64 = 3_000;
pub const DEFAULT_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS: u64 = 450;
pub const DEFAULT_SCRIPTED_TOKENS_PER_SEC: u32 = 30;
pub const DEFAULT_SCRIPTED_REVIEW_MS: u64 = 1_200;

fn default_scripted_models() -> Vec<String> {
    vec![
        DEFAULT_SCRIPTED_MODEL.to_owned(),
        "gemma4:31b-mlx".to_owned(),
        "qwen3.8:27b-mlx".to_owned(),
        "muse-glimmer:30b-mlx".to_owned(),
    ]
}

/// Default scripted cloud alias list aligned with `proxy/config.yaml` and ADR 0017.
pub fn default_scripted_cloud_models() -> Vec<String> {
    ADR_0017_CLOUD_MODELS
        .iter()
        .map(|entry| entry.alias.to_owned())
        .collect()
}

/// Selected storage backend implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageBackendKind {
    Filesystem,
    Sqlite,
}

impl StorageBackendKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "filesystem" => Some(Self::Filesystem),
            "sqlite" => Some(Self::Sqlite),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Filesystem => "filesystem",
            Self::Sqlite => "sqlite",
        }
    }
}

/// Timer intervals for automatic background workspace snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotTimingConfig {
    pub idle: Duration,
    pub max_interval: Duration,
}

impl Default for SnapshotTimingConfig {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(DEFAULT_SNAPSHOT_IDLE_SECONDS),
            max_interval: Duration::from_secs(DEFAULT_SNAPSHOT_MAX_SECONDS),
        }
    }
}

/// Mirror of `writer-provider-scripted`'s mode enum for configuration parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptedModeSetting {
    #[default]
    Ready,
    MissingModel,
    FailMidStream,
}

/// Mirror of `writer-provider-scripted`'s simulated cloud proxy mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptedCloudModeSetting {
    #[default]
    Disabled,
    Ready,
    Unreachable,
    AuthFailed,
    BudgetExceeded,
}

/// Validated local cloud proxy settings parsed from `WRITER_PROXY_URL` and
/// `WRITER_PROXY_API_KEY`. Redacts `api_key` in [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq)]
pub struct ProxySettings {
    pub url: String,
    pub api_key: String,
}

impl fmt::Debug for ProxySettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxySettings")
            .field("url", &self.url)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

/// How the server should construct its host memory monitor for Ollama.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryMonitorPolicy {
    /// Report a fixed memory reading (explicit override, or `None` for non-loopback hosts).
    Fixed(Option<u32>),
    /// Query the local operating system for host physical memory.
    DetectHostOs,
}

/// Mirror of `writer-provider-ollama` settings parsed from environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaSettings {
    pub host: String,
    pub host_memory_gb: Option<u32>,
    pub conversation_model: String,
    pub pause_review_model: String,
    pub review_model: String,
}

impl Default for OllamaSettings {
    fn default() -> Self {
        Self {
            host: DEFAULT_OLLAMA_HOST.to_owned(),
            host_memory_gb: None,
            conversation_model: DEFAULT_CONVERSATION_MODEL.to_owned(),
            pause_review_model: DEFAULT_PAUSE_REVIEW_MODEL.to_owned(),
            review_model: DEFAULT_REVIEW_MODEL.to_owned(),
        }
    }
}

impl OllamaSettings {
    /// Returns `true` when `host` targets the local machine's loopback interface.
    pub fn host_is_loopback(&self) -> bool {
        ollama_host_is_loopback(&self.host)
    }

    /// Resolves whether host OS memory detection should be enabled for this
    /// Ollama endpoint.
    pub fn memory_monitor_policy(&self) -> MemoryMonitorPolicy {
        if let Some(gb) = self.host_memory_gb {
            return MemoryMonitorPolicy::Fixed(Some(gb));
        }
        if self.host_is_loopback() {
            MemoryMonitorPolicy::DetectHostOs
        } else {
            MemoryMonitorPolicy::Fixed(None)
        }
    }
}

/// Mirror of `writer-provider-scripted` settings plus scripted monitor overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedSettings {
    pub first_token_delay: Duration,
    pub per_1000_words_delay: Duration,
    pub followup_first_token_delay: Duration,
    pub tokens_per_second: u32,
    pub review_delay: Duration,
    pub mode: ScriptedModeSetting,
    pub model: String,
    pub available_models: Vec<String>,
    pub cloud_mode: ScriptedCloudModeSetting,
    pub cloud_models: Vec<String>,
    pub power_reading: RawPowerReading,
    pub pause_window_ms: Option<u32>,
    pub memory_gb: Option<u32>,
}

impl Default for ScriptedSettings {
    fn default() -> Self {
        Self {
            first_token_delay: Duration::from_millis(DEFAULT_SCRIPTED_FIRST_TOKEN_MS),
            per_1000_words_delay: Duration::from_millis(DEFAULT_SCRIPTED_MS_PER_1000_WORDS),
            followup_first_token_delay: Duration::from_millis(
                DEFAULT_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS,
            ),
            tokens_per_second: DEFAULT_SCRIPTED_TOKENS_PER_SEC,
            review_delay: Duration::from_millis(DEFAULT_SCRIPTED_REVIEW_MS),
            mode: ScriptedModeSetting::Ready,
            model: DEFAULT_SCRIPTED_MODEL.to_owned(),
            available_models: default_scripted_models(),
            cloud_mode: ScriptedCloudModeSetting::Disabled,
            cloud_models: default_scripted_cloud_models(),
            power_reading: RawPowerReading::default(),
            pause_window_ms: None,
            memory_gb: None,
        }
    }
}

/// Selected pair-writer provider configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairWriterConfig {
    None,
    Ollama(OllamaSettings),
    Scripted(ScriptedSettings),
}

/// Complete validated runtime configuration for `writer-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub port: u16,
    pub data_dir: PathBuf,
    pub storage: StorageBackendKind,
    pub snapshots: SnapshotTimingConfig,
    pub prompts_dir: Option<PathBuf>,
    pub pair_writer: PairWriterConfig,
    pub proxy: Option<ProxySettings>,
    /// Non-fatal startup configuration warnings (e.g. partially set proxy env vars).
    pub warnings: Vec<String>,
}

enum LookupValue {
    NotPresent,
    Valid(String),
    NotUnicode,
}

fn lookup_var(var: &impl Fn(&str) -> Option<OsString>, name: &str) -> LookupValue {
    match var(name) {
        None => LookupValue::NotPresent,
        Some(value) => match value.into_string() {
            Ok(text) => LookupValue::Valid(text),
            Err(_) => LookupValue::NotUnicode,
        },
    }
}

impl ServerConfig {
    /// Parses and validates `ServerConfig` from the process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::from_env_with(|name| std::env::var_os(name))
    }

    /// Parses and validates `ServerConfig` using the supplied environment
    /// variable lookup closure.
    pub fn from_env_with(var: impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        let port = port_from_env(&var)?;
        let data_dir = data_dir_from_env(&var)?;
        let storage = storage_from_env(&var)?;
        let snapshots = SnapshotTimingConfig {
            idle: Duration::from_secs(optional_u64_env(
                &var,
                SNAPSHOT_IDLE_SECONDS_VAR,
                DEFAULT_SNAPSHOT_IDLE_SECONDS,
            )?),
            max_interval: Duration::from_secs(optional_u64_env(
                &var,
                SNAPSHOT_MAX_SECONDS_VAR,
                DEFAULT_SNAPSHOT_MAX_SECONDS,
            )?),
        };
        let prompts_dir = prompts_dir_from_env(&var)?;
        let pair_writer = pair_writer_from_env(&var)?;
        let mut warnings = Vec::new();
        let proxy = proxy_from_env(&var, &mut warnings)?;

        Ok(Self {
            port,
            data_dir,
            storage,
            snapshots,
            prompts_dir,
            pair_writer,
            proxy,
            warnings,
        })
    }
}

fn port_from_env(var: &impl Fn(&str) -> Option<OsString>) -> Result<u16, String> {
    let invalid = || format!("{PORT_VAR} must be a port number from 1 to 65535");
    match lookup_var(var, PORT_VAR) {
        LookupValue::NotPresent => Ok(DEFAULT_PORT),
        LookupValue::Valid(value) => match value.parse::<u16>() {
            Ok(port) if port != 0 => Ok(port),
            _ => Err(invalid()),
        },
        LookupValue::NotUnicode => Err(invalid()),
    }
}

/// The data folder from `WRITER_DATA_DIR`, resolved against the working
/// directory, or the build's default.
fn data_dir_from_env(var: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let invalid = || format!("{DATA_DIR_VAR} must be a non-empty path in valid Unicode");
    let path = match lookup_var(var, DATA_DIR_VAR) {
        LookupValue::NotPresent => default_data_dir(var)?,
        LookupValue::Valid(value) if !value.is_empty() => PathBuf::from(value),
        _ => return Err(invalid()),
    };
    std::path::absolute(path).map_err(|_| invalid())
}

/// Debug builds, which `cargo run` produces, keep data in the repository's
/// ignored `.local/data/`; release builds use the per-user data folder.
fn default_data_dir(var: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    if cfg!(debug_assertions) {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap_or(Path::new("."));
        return Ok(repository.join(".local").join("data"));
    }
    platform_data_dir(var)
        .ok_or_else(|| format!("cannot find the per-user data folder; set {DATA_DIR_VAR}"))
}

#[derive(Clone, Copy)]
enum Platform {
    Macos,
    Windows,
    Xdg,
}

fn platform_data_dir_for(
    platform: Platform,
    var: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let var = |name: &str| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    match platform {
        Platform::Macos => var("HOME").map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("Writer")
        }),
        Platform::Windows => var("LOCALAPPDATA").map(|local| local.join("Writer")),
        Platform::Xdg => var("XDG_DATA_HOME")
            .filter(|data| data.is_absolute())
            .map(|data| data.join("writer"))
            .or_else(|| var("HOME").map(|home| home.join(".local").join("share").join("writer"))),
    }
}

/// The platform's per-user data folder, from the standard environment
/// variables that `var` reads.
pub fn platform_data_dir(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let platform = if cfg!(target_os = "macos") {
        Platform::Macos
    } else if cfg!(windows) {
        Platform::Windows
    } else {
        Platform::Xdg
    };
    platform_data_dir_for(platform, var)
}

fn storage_from_env(var: &impl Fn(&str) -> Option<OsString>) -> Result<StorageBackendKind, String> {
    let invalid = || format!("{STORAGE_VAR} must be 'filesystem', 'sqlite', or unset");
    match lookup_var(var, STORAGE_VAR) {
        LookupValue::NotPresent => Ok(StorageBackendKind::Filesystem),
        LookupValue::Valid(value) if value.is_empty() => Ok(StorageBackendKind::Filesystem),
        LookupValue::Valid(value) => StorageBackendKind::parse(&value).ok_or_else(invalid),
        LookupValue::NotUnicode => Err(invalid()),
    }
}

fn optional_u64_env(
    var: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    default: u64,
) -> Result<u64, String> {
    let invalid = || format!("{name} must be a non-negative integer");
    match lookup_var(var, name) {
        LookupValue::NotPresent => Ok(default),
        LookupValue::Valid(value) if value.is_empty() => Ok(default),
        LookupValue::Valid(value) => value.parse::<u64>().map_err(|_| invalid()),
        LookupValue::NotUnicode => Err(invalid()),
    }
}

fn optional_u32_env(
    var: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    default: u32,
) -> Result<u32, String> {
    let invalid = || format!("{name} must be a non-negative integer");
    match lookup_var(var, name) {
        LookupValue::NotPresent => Ok(default),
        LookupValue::Valid(value) if value.is_empty() => Ok(default),
        LookupValue::Valid(value) => value.parse::<u32>().map_err(|_| invalid()),
        LookupValue::NotUnicode => Err(invalid()),
    }
}

fn optional_positive_u32_env(
    var: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    unit: &str,
) -> Result<Option<u32>, String> {
    let invalid = || format!("{name} must be a positive integer in {unit}");
    match lookup_var(var, name) {
        LookupValue::NotPresent => Ok(None),
        LookupValue::Valid(value) if value.trim().is_empty() => Ok(None),
        LookupValue::Valid(value) => match value.trim().parse::<u32>() {
            Ok(val) if val > 0 => Ok(Some(val)),
            _ => Err(invalid()),
        },
        LookupValue::NotUnicode => Err(invalid()),
    }
}

fn prompts_dir_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<PathBuf>, String> {
    match lookup_var(var, PROMPTS_DIR_VAR) {
        LookupValue::NotPresent => Ok(None),
        LookupValue::Valid(value) if value.trim().is_empty() => Ok(None),
        LookupValue::Valid(value) => Ok(Some(PathBuf::from(value.trim()))),
        LookupValue::NotUnicode => Err(format!("{PROMPTS_DIR_VAR} must be a valid Unicode path")),
    }
}

fn ollama_host_from_env(var: &impl Fn(&str) -> Option<OsString>) -> Result<String, String> {
    match lookup_var(var, OLLAMA_HOST_VAR) {
        LookupValue::NotPresent => Ok(DEFAULT_OLLAMA_HOST.to_owned()),
        LookupValue::Valid(value) => normalize_ollama_host(&value),
        LookupValue::NotUnicode => Err(format!("{OLLAMA_HOST_VAR} must be valid Unicode")),
    }
}

fn model_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    default: &str,
) -> Result<String, String> {
    let invalid = || format!("{name} must be a non-empty model name");
    match lookup_var(var, name) {
        LookupValue::NotPresent => Ok(default.to_owned()),
        LookupValue::Valid(value) if value.is_empty() => Ok(default.to_owned()),
        LookupValue::Valid(value) if !value.trim().is_empty() => Ok(value.trim().to_owned()),
        _ => Err(invalid()),
    }
}

fn scripted_mode_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
) -> Result<ScriptedModeSetting, String> {
    let invalid = || {
        format!("{SCRIPTED_MODE_VAR} must be one of 'ready', 'missing-model', or 'fail-mid-stream'")
    };
    match lookup_var(var, SCRIPTED_MODE_VAR) {
        LookupValue::NotPresent => Ok(ScriptedModeSetting::Ready),
        LookupValue::Valid(value) if value.is_empty() || value == "ready" => {
            Ok(ScriptedModeSetting::Ready)
        }
        LookupValue::Valid(value) if value == "missing-model" => {
            Ok(ScriptedModeSetting::MissingModel)
        }
        LookupValue::Valid(value) if value == "fail-mid-stream" => {
            Ok(ScriptedModeSetting::FailMidStream)
        }
        _ => Err(invalid()),
    }
}

fn scripted_power_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
) -> Result<RawPowerReading, String> {
    match lookup_var(var, SCRIPTED_POWER_VAR) {
        LookupValue::NotPresent => Ok(RawPowerReading::default()),
        LookupValue::Valid(value) => RawPowerReading::parse_override(&value),
        LookupValue::NotUnicode => Err(format!(
            "{SCRIPTED_POWER_VAR} must be 'ac', 'battery', 'battery:<0-100>', 'low-battery', or 'low-power'"
        )),
    }
}

fn scripted_models_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
    default: Vec<String>,
) -> Result<Vec<String>, String> {
    match lookup_var(var, SCRIPTED_MODELS_VAR) {
        LookupValue::NotPresent => Ok(default),
        LookupValue::Valid(value) if value.trim().is_empty() => Ok(default),
        LookupValue::Valid(value) => {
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
        LookupValue::NotUnicode => Err(format!(
            "{SCRIPTED_MODELS_VAR} must be valid Unicode model names"
        )),
    }
}

fn proxy_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
    warnings: &mut Vec<String>,
) -> Result<Option<ProxySettings>, String> {
    let url = match lookup_var(var, PROXY_URL_VAR) {
        LookupValue::NotPresent => None,
        LookupValue::Valid(value) if value.trim().is_empty() => None,
        LookupValue::Valid(value) => Some(normalize_proxy_url(&value)?),
        LookupValue::NotUnicode => {
            return Err(format!("{PROXY_URL_VAR} must be a valid Unicode URL"));
        }
    };
    let api_key = match lookup_var(var, PROXY_API_KEY_VAR) {
        LookupValue::NotPresent => None,
        LookupValue::Valid(value) if value.trim().is_empty() => None,
        LookupValue::Valid(value) => Some(value.trim().to_owned()),
        LookupValue::NotUnicode => {
            return Err(format!("{PROXY_API_KEY_VAR} must be valid Unicode"));
        }
    };

    match (url, api_key) {
        (Some(url), Some(api_key)) => Ok(Some(ProxySettings { url, api_key })),
        (Some(_), None) => {
            warnings.push(format!(
                "{PROXY_URL_VAR} is set without {PROXY_API_KEY_VAR}; local cloud proxy is disabled until both are configured"
            ));
            Ok(None)
        }
        (None, Some(_)) => {
            warnings.push(format!(
                "{PROXY_API_KEY_VAR} is set without {PROXY_URL_VAR}; local cloud proxy is disabled until both are configured"
            ));
            Ok(None)
        }
        (None, None) => Ok(None),
    }
}

fn scripted_cloud_mode_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
) -> Result<ScriptedCloudModeSetting, String> {
    let invalid = || {
        format!(
            "{SCRIPTED_CLOUD_MODE_VAR} must be one of 'off', 'ready', 'unreachable', 'auth-failed', or 'budget-exceeded'"
        )
    };
    match lookup_var(var, SCRIPTED_CLOUD_MODE_VAR) {
        LookupValue::NotPresent => Ok(ScriptedCloudModeSetting::Disabled),
        LookupValue::Valid(value) if value.trim().is_empty() || value.trim() == "off" => {
            Ok(ScriptedCloudModeSetting::Disabled)
        }
        LookupValue::Valid(value) if value.trim() == "ready" => Ok(ScriptedCloudModeSetting::Ready),
        LookupValue::Valid(value) if value.trim() == "unreachable" => {
            Ok(ScriptedCloudModeSetting::Unreachable)
        }
        LookupValue::Valid(value) if value.trim() == "auth-failed" => {
            Ok(ScriptedCloudModeSetting::AuthFailed)
        }
        LookupValue::Valid(value) if value.trim() == "budget-exceeded" => {
            Ok(ScriptedCloudModeSetting::BudgetExceeded)
        }
        _ => Err(invalid()),
    }
}

fn scripted_cloud_models_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
    default: Vec<String>,
) -> Result<Vec<String>, String> {
    match lookup_var(var, SCRIPTED_CLOUD_MODELS_VAR) {
        LookupValue::NotPresent => Ok(default),
        LookupValue::Valid(value) if value.trim().is_empty() => Ok(default),
        LookupValue::Valid(value) => {
            let models: Vec<String> = value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if models.is_empty() {
                return Err(format!(
                    "{SCRIPTED_CLOUD_MODELS_VAR} must be a comma-separated list of cloud model aliases"
                ));
            }
            Ok(models)
        }
        LookupValue::NotUnicode => Err(format!(
            "{SCRIPTED_CLOUD_MODELS_VAR} must be valid Unicode model aliases"
        )),
    }
}

fn pair_writer_from_env(
    var: &impl Fn(&str) -> Option<OsString>,
) -> Result<PairWriterConfig, String> {
    let invalid = || format!("{PAIR_WRITER_VAR} must be 'ollama', 'scripted', 'none', or unset");
    let provider_kind = match lookup_var(var, PAIR_WRITER_VAR) {
        LookupValue::NotPresent => "ollama".to_owned(),
        LookupValue::Valid(value) if value.is_empty() => "ollama".to_owned(),
        LookupValue::Valid(value) => value,
        LookupValue::NotUnicode => return Err(invalid()),
    };

    match provider_kind.as_str() {
        "none" => Ok(PairWriterConfig::None),
        "ollama" => Ok(PairWriterConfig::Ollama(OllamaSettings {
            host: ollama_host_from_env(var)?,
            host_memory_gb: optional_positive_u32_env(var, HOST_MEMORY_GB_VAR, "GiB")?,
            conversation_model: model_from_env(
                var,
                CONVERSATION_MODEL_VAR,
                DEFAULT_CONVERSATION_MODEL,
            )?,
            pause_review_model: model_from_env(
                var,
                PAUSE_REVIEW_MODEL_VAR,
                DEFAULT_PAUSE_REVIEW_MODEL,
            )?,
            review_model: model_from_env(var, REVIEW_MODEL_VAR, DEFAULT_REVIEW_MODEL)?,
        })),
        "scripted" => {
            let defaults = ScriptedSettings::default();
            Ok(PairWriterConfig::Scripted(ScriptedSettings {
                first_token_delay: Duration::from_millis(optional_u64_env(
                    var,
                    SCRIPTED_FIRST_TOKEN_MS_VAR,
                    DEFAULT_SCRIPTED_FIRST_TOKEN_MS,
                )?),
                per_1000_words_delay: Duration::from_millis(optional_u64_env(
                    var,
                    SCRIPTED_MS_PER_1000_WORDS_VAR,
                    DEFAULT_SCRIPTED_MS_PER_1000_WORDS,
                )?),
                followup_first_token_delay: Duration::from_millis(optional_u64_env(
                    var,
                    SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS_VAR,
                    DEFAULT_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS,
                )?),
                tokens_per_second: optional_u32_env(
                    var,
                    SCRIPTED_TOKENS_PER_SEC_VAR,
                    defaults.tokens_per_second,
                )?,
                review_delay: Duration::from_millis(optional_u64_env(
                    var,
                    SCRIPTED_REVIEW_MS_VAR,
                    DEFAULT_SCRIPTED_REVIEW_MS,
                )?),
                mode: scripted_mode_from_env(var)?,
                model: defaults.model,
                available_models: scripted_models_from_env(var, defaults.available_models)?,
                cloud_mode: scripted_cloud_mode_from_env(var)?,
                cloud_models: scripted_cloud_models_from_env(var, defaults.cloud_models)?,
                power_reading: scripted_power_from_env(var)?,
                pause_window_ms: optional_positive_u32_env(
                    var,
                    SCRIPTED_PAUSE_WINDOW_MS_VAR,
                    "milliseconds",
                )?,
                memory_gb: optional_positive_u32_env(var, SCRIPTED_MEMORY_GB_VAR, "GiB")?,
            }))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::Duration;

    use writer_agent_contract::{PowerSource, RawPowerReading};

    use super::{
        DEFAULT_CONVERSATION_MODEL, DEFAULT_PAUSE_REVIEW_MODEL, DEFAULT_PORT, DEFAULT_REVIEW_MODEL,
        DEFAULT_SNAPSHOT_IDLE_SECONDS, DEFAULT_SNAPSHOT_MAX_SECONDS, MemoryMonitorPolicy,
        OllamaSettings, PairWriterConfig, Platform, ScriptedModeSetting, ScriptedSettings,
        ServerConfig, SnapshotTimingConfig, StorageBackendKind, platform_data_dir,
        platform_data_dir_for,
    };
    use crate::DEFAULT_OLLAMA_HOST;

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    /// Provides synthetic platform home directories so tests exercising
    /// unrelated defaults or validation errors pass under both debug and
    /// release profiles.
    fn lookup_with_home(
        pairs: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            if let Some((_, value)) = pairs.iter().find(|(key, _)| *key == name) {
                return Some(OsString::from(value));
            }
            match name {
                "HOME" => Some(OsString::from("/Users/synthetic")),
                "LOCALAPPDATA" => Some(OsString::from("C:\\Users\\synthetic\\AppData\\Local")),
                _ => None,
            }
        }
    }

    #[test]
    fn defaults_when_environment_is_empty() {
        let config = ServerConfig::from_env_with(lookup_with_home(&[])).unwrap();
        assert_eq!(config.port, DEFAULT_PORT);
        assert!(config.data_dir.is_absolute());
        assert_eq!(config.storage, StorageBackendKind::Filesystem);
        assert_eq!(
            config.snapshots,
            SnapshotTimingConfig {
                idle: Duration::from_secs(DEFAULT_SNAPSHOT_IDLE_SECONDS),
                max_interval: Duration::from_secs(DEFAULT_SNAPSHOT_MAX_SECONDS),
            }
        );
        assert_eq!(config.prompts_dir, None);
        assert_eq!(
            config.pair_writer,
            PairWriterConfig::Ollama(OllamaSettings {
                host: DEFAULT_OLLAMA_HOST.to_owned(),
                host_memory_gb: None,
                conversation_model: DEFAULT_CONVERSATION_MODEL.to_owned(),
                pause_review_model: DEFAULT_PAUSE_REVIEW_MODEL.to_owned(),
                review_model: DEFAULT_REVIEW_MODEL.to_owned(),
            })
        );

        #[cfg(debug_assertions)]
        {
            let debug_empty = ServerConfig::from_env_with(lookup(&[])).unwrap();
            assert!(debug_empty.data_dir.is_absolute());
        }
        #[cfg(not(debug_assertions))]
        {
            let err = ServerConfig::from_env_with(lookup(&[])).unwrap_err();
            assert!(err.contains("WRITER_DATA_DIR"), "unexpected error: {err}");
        }
    }

    #[test]
    fn parses_ollama_overrides_and_memory_monitor_policy() {
        let config = ServerConfig::from_env_with(lookup(&[
            ("WRITER_PORT", "8899"),
            ("WRITER_DATA_DIR", "/tmp/writer-data"),
            ("WRITER_STORAGE", "sqlite"),
            ("WRITER_SNAPSHOT_IDLE_SECONDS", "0"),
            ("WRITER_SNAPSHOT_MAX_SECONDS", "900"),
            ("WRITER_PROMPTS_DIR", " /tmp/prompts "),
            ("OLLAMA_HOST", "host.docker.internal"),
            ("WRITER_HOST_MEMORY_GB", "64"),
            ("WRITER_CONVERSATION_MODEL", " custom-chat "),
            ("WRITER_PAUSE_REVIEW_MODEL", "custom-pause"),
            ("WRITER_REVIEW_MODEL", "custom-review"),
            // Scripted overrides are ignored when using Ollama.
            ("WRITER_SCRIPTED_PAUSE_WINDOW_MS", "not-a-number"),
        ]))
        .unwrap();

        assert_eq!(config.port, 8899);
        assert_eq!(config.data_dir, PathBuf::from("/tmp/writer-data"));
        assert_eq!(config.storage, StorageBackendKind::Sqlite);
        assert_eq!(config.snapshots.idle, Duration::ZERO);
        assert_eq!(config.snapshots.max_interval, Duration::from_secs(900));
        assert_eq!(config.prompts_dir, Some(PathBuf::from("/tmp/prompts")));

        let PairWriterConfig::Ollama(ollama) = config.pair_writer else {
            panic!("expected Ollama config");
        };
        assert_eq!(ollama.host, "http://host.docker.internal:11434");
        assert!(!ollama.host_is_loopback());
        assert_eq!(
            ollama.memory_monitor_policy(),
            MemoryMonitorPolicy::Fixed(Some(64))
        );
        assert_eq!(ollama.conversation_model, "custom-chat");
        assert_eq!(ollama.pause_review_model, "custom-pause");
        assert_eq!(ollama.review_model, "custom-review");

        let remote_no_override = OllamaSettings {
            host: "http://host.docker.internal:11434".to_owned(),
            host_memory_gb: None,
            ..OllamaSettings::default()
        };
        assert_eq!(
            remote_no_override.memory_monitor_policy(),
            MemoryMonitorPolicy::Fixed(None)
        );

        let local_default = OllamaSettings::default();
        assert_eq!(
            local_default.memory_monitor_policy(),
            MemoryMonitorPolicy::DetectHostOs
        );

        let local_override = OllamaSettings {
            host_memory_gb: Some(32),
            ..OllamaSettings::default()
        };
        assert_eq!(
            local_override.memory_monitor_policy(),
            MemoryMonitorPolicy::Fixed(Some(32))
        );

        let shorthand_cfg =
            ServerConfig::from_env_with(lookup_with_home(&[("OLLAMA_HOST", "127.1")])).unwrap();
        let PairWriterConfig::Ollama(shorthand_ollama) = shorthand_cfg.pair_writer else {
            panic!("expected Ollama config");
        };
        assert_eq!(shorthand_ollama.host, "http://127.0.0.1:11434");
        assert!(shorthand_ollama.host_is_loopback());
        assert_eq!(
            shorthand_ollama.memory_monitor_policy(),
            MemoryMonitorPolicy::DetectHostOs
        );
    }

    #[test]
    fn parses_scripted_and_none_pair_writer_modes() {
        let none_cfg =
            ServerConfig::from_env_with(lookup_with_home(&[("WRITER_PAIR_WRITER", "none")]))
                .unwrap();
        assert_eq!(none_cfg.pair_writer, PairWriterConfig::None);

        let scripted_cfg = ServerConfig::from_env_with(lookup_with_home(&[
            ("WRITER_PAIR_WRITER", "scripted"),
            ("WRITER_SCRIPTED_MODE", "fail-mid-stream"),
            ("WRITER_SCRIPTED_POWER", "battery:42"),
            ("WRITER_SCRIPTED_MODELS", " alpha , beta "),
            ("WRITER_SCRIPTED_MEMORY_GB", "16"),
            ("WRITER_SCRIPTED_FIRST_TOKEN_MS", "5"),
            ("WRITER_SCRIPTED_MS_PER_1000_WORDS", "10"),
            ("WRITER_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS", "2"),
            ("WRITER_SCRIPTED_TOKENS_PER_SEC", "0"),
            ("WRITER_SCRIPTED_REVIEW_MS", "15"),
            ("WRITER_SCRIPTED_PAUSE_WINDOW_MS", "350"),
        ]))
        .unwrap();

        assert_eq!(
            scripted_cfg.pair_writer,
            PairWriterConfig::Scripted(ScriptedSettings {
                first_token_delay: Duration::from_millis(5),
                per_1000_words_delay: Duration::from_millis(10),
                followup_first_token_delay: Duration::from_millis(2),
                tokens_per_second: 0,
                review_delay: Duration::from_millis(15),
                mode: ScriptedModeSetting::FailMidStream,
                model: "scripted-pair-writer".to_owned(),
                available_models: vec!["alpha".to_owned(), "beta".to_owned()],
                cloud_mode: super::ScriptedCloudModeSetting::Disabled,
                cloud_models: super::default_scripted_cloud_models(),
                power_reading: RawPowerReading {
                    source: PowerSource::Battery,
                    battery_percent: Some(42),
                    low_power_mode: false,
                },
                pause_window_ms: Some(350),
                memory_gb: Some(16),
            })
        );

        let proxy_cfg = ServerConfig::from_env_with(lookup_with_home(&[
            ("WRITER_PAIR_WRITER", "none"),
            ("WRITER_PROXY_URL", "host.docker.internal"),
            ("WRITER_PROXY_API_KEY", " sk-local-test-key "),
        ]))
        .unwrap();
        let proxy = proxy_cfg.proxy.expect("proxy configured");
        assert_eq!(proxy.url, "http://host.docker.internal:4100");
        assert_eq!(proxy.api_key, "sk-local-test-key");
        assert!(!format!("{proxy:?}").contains("sk-local-test-key"));

        // Partial proxy configuration leaves proxy None without crashing startup
        // and records a warning naming the missing variable (never the key value).
        let partial_url = ServerConfig::from_env_with(lookup_with_home(&[(
            "WRITER_PROXY_URL",
            "http://127.0.0.1:4100",
        )]))
        .unwrap();
        assert_eq!(partial_url.proxy, None);
        assert_eq!(partial_url.warnings.len(), 1);
        assert!(partial_url.warnings[0].contains("WRITER_PROXY_URL"));
        assert!(partial_url.warnings[0].contains("WRITER_PROXY_API_KEY"));

        let partial_key = ServerConfig::from_env_with(lookup_with_home(&[(
            "WRITER_PROXY_API_KEY",
            "sk-secret-do-not-log",
        )]))
        .unwrap();
        assert_eq!(partial_key.proxy, None);
        assert_eq!(partial_key.warnings.len(), 1);
        assert!(partial_key.warnings[0].contains("WRITER_PROXY_API_KEY"));
        assert!(partial_key.warnings[0].contains("WRITER_PROXY_URL"));
        assert!(!partial_key.warnings[0].contains("sk-secret-do-not-log"));

        // Scripted cloud mode overrides parse cleanly.
        let scripted_cloud = ServerConfig::from_env_with(lookup_with_home(&[
            ("WRITER_PAIR_WRITER", "scripted"),
            ("WRITER_SCRIPTED_CLOUD_MODE", "budget-exceeded"),
            ("WRITER_SCRIPTED_CLOUD_MODELS", "foundry-gpt-6-luna"),
        ]))
        .unwrap();
        let PairWriterConfig::Scripted(sc) = scripted_cloud.pair_writer else {
            panic!("expected scripted");
        };
        assert_eq!(
            sc.cloud_mode,
            super::ScriptedCloudModeSetting::BudgetExceeded
        );
        assert_eq!(sc.cloud_models, vec!["foundry-gpt-6-luna".to_owned()]);
    }

    #[test]
    fn rejects_malformed_environment_values() {
        let cases: &[(&[(&str, &str)], &str)] = &[
            (&[("WRITER_PORT", "0")], "WRITER_PORT"),
            (&[("WRITER_PORT", "not-a-port")], "WRITER_PORT"),
            (&[("WRITER_PORT", "")], "WRITER_PORT"),
            (&[("WRITER_DATA_DIR", "")], "WRITER_DATA_DIR"),
            (&[("WRITER_STORAGE", "postgres")], "WRITER_STORAGE"),
            (
                &[("WRITER_SNAPSHOT_IDLE_SECONDS", "-5")],
                "WRITER_SNAPSHOT_IDLE_SECONDS",
            ),
            (
                &[("WRITER_SNAPSHOT_MAX_SECONDS", "abc")],
                "WRITER_SNAPSHOT_MAX_SECONDS",
            ),
            (&[("WRITER_PAIR_WRITER", "bogus")], "WRITER_PAIR_WRITER"),
            (
                &[("OLLAMA_HOST", "https://remote.example:11434")],
                "OLLAMA_HOST",
            ),
            (
                &[("WRITER_PROXY_URL", "https://api.openai.com")],
                "WRITER_PROXY_URL",
            ),
            (
                &[("WRITER_PROXY_URL", "http://192.168.1.10:4100")],
                "WRITER_PROXY_URL",
            ),
            (
                &[
                    ("WRITER_PAIR_WRITER", "scripted"),
                    ("WRITER_SCRIPTED_CLOUD_MODE", "invalid"),
                ],
                "WRITER_SCRIPTED_CLOUD_MODE",
            ),
            (&[("WRITER_HOST_MEMORY_GB", "0")], "WRITER_HOST_MEMORY_GB"),
            (
                &[("WRITER_CONVERSATION_MODEL", "   ")],
                "WRITER_CONVERSATION_MODEL",
            ),
            (
                &[
                    ("WRITER_PAIR_WRITER", "scripted"),
                    ("WRITER_SCRIPTED_MODE", "broken"),
                ],
                "WRITER_SCRIPTED_MODE",
            ),
            (
                &[
                    ("WRITER_PAIR_WRITER", "scripted"),
                    ("WRITER_SCRIPTED_POWER", "solar"),
                ],
                "WRITER_SCRIPTED_POWER",
            ),
            (
                &[
                    ("WRITER_PAIR_WRITER", "scripted"),
                    ("WRITER_SCRIPTED_MODELS", ", ,"),
                ],
                "WRITER_SCRIPTED_MODELS",
            ),
            (
                &[
                    ("WRITER_PAIR_WRITER", "scripted"),
                    ("WRITER_SCRIPTED_PAUSE_WINDOW_MS", "0"),
                ],
                "WRITER_SCRIPTED_PAUSE_WINDOW_MS",
            ),
            (
                &[
                    ("WRITER_PAIR_WRITER", "scripted"),
                    ("WRITER_SCRIPTED_MEMORY_GB", "0"),
                ],
                "WRITER_SCRIPTED_MEMORY_GB",
            ),
            (
                &[
                    ("WRITER_PAIR_WRITER", "scripted"),
                    ("WRITER_SCRIPTED_TOKENS_PER_SEC", "fast"),
                ],
                "WRITER_SCRIPTED_TOKENS_PER_SEC",
            ),
        ];

        for (env_pairs, expected_var) in cases {
            let err = ServerConfig::from_env_with(lookup_with_home(env_pairs)).unwrap_err();
            assert!(
                err.contains(expected_var),
                "expected error for {expected_var}, got: {err}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_unicode_environment_values() {
        use std::os::unix::ffi::OsStringExt;

        let bad_value = || OsString::from_vec(vec![0xff, 0xfe]);
        for var_name in [
            "WRITER_PORT",
            "WRITER_DATA_DIR",
            "WRITER_STORAGE",
            "WRITER_PROMPTS_DIR",
            "WRITER_PAIR_WRITER",
            "OLLAMA_HOST",
            "WRITER_HOST_MEMORY_GB",
        ] {
            let err = ServerConfig::from_env_with(|name| {
                if name == var_name {
                    Some(bad_value())
                } else if name == "HOME" {
                    Some(OsString::from("/Users/synthetic"))
                } else {
                    None
                }
            })
            .unwrap_err();
            assert!(
                err.contains(var_name),
                "expected error naming {var_name}, got: {err}"
            );
        }
    }

    #[test]
    fn resolves_platform_data_dir_for_every_os_rule() {
        assert_eq!(
            platform_data_dir_for(Platform::Macos, lookup(&[("HOME", "/Users/synthetic")])),
            Some(PathBuf::from(
                "/Users/synthetic/Library/Application Support/Writer"
            ))
        );
        assert_eq!(
            platform_data_dir_for(Platform::Macos, lookup(&[("HOME", "")])),
            None
        );

        assert_eq!(
            platform_data_dir_for(
                Platform::Windows,
                lookup(&[("LOCALAPPDATA", "C:\\Users\\synthetic\\AppData\\Local")])
            ),
            Some(PathBuf::from("C:\\Users\\synthetic\\AppData\\Local").join("Writer"))
        );
        assert_eq!(platform_data_dir_for(Platform::Windows, lookup(&[])), None);

        assert_eq!(
            platform_data_dir_for(
                Platform::Xdg,
                lookup(&[
                    ("XDG_DATA_HOME", "/data/synthetic"),
                    ("HOME", "/home/synthetic")
                ])
            ),
            Some(PathBuf::from("/data/synthetic/writer"))
        );
        // The XDG specification ignores relative paths.
        assert_eq!(
            platform_data_dir_for(
                Platform::Xdg,
                lookup(&[("XDG_DATA_HOME", "relative"), ("HOME", "/home/synthetic")])
            ),
            Some(PathBuf::from("/home/synthetic/.local/share/writer"))
        );
        assert_eq!(
            platform_data_dir_for(Platform::Xdg, lookup(&[("HOME", "/home/synthetic")])),
            Some(PathBuf::from("/home/synthetic/.local/share/writer"))
        );
        assert_eq!(platform_data_dir_for(Platform::Xdg, lookup(&[])), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn host_platform_data_dir_uses_application_support_on_macos() {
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
    fn host_platform_data_dir_uses_xdg_on_unix() {
        assert_eq!(
            platform_data_dir(lookup(&[
                ("XDG_DATA_HOME", "/data/synthetic"),
                ("HOME", "/home/synthetic")
            ])),
            Some(PathBuf::from("/data/synthetic/writer"))
        );
        assert_eq!(
            platform_data_dir(lookup(&[("HOME", "/home/synthetic")])),
            Some(PathBuf::from("/home/synthetic/.local/share/writer"))
        );
        assert_eq!(platform_data_dir(lookup(&[])), None);
    }
}
