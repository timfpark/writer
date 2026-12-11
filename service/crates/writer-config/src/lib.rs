//! CLI argument parsing, environment variable validation, and platform
//! data-directory resolution for the Writer service.
//!
//! This crate defines its own mirror settings types using only `contract`
//! crates, `kit` helpers, and the Rust standard library so `writer-server` can
//! remain pure composition and lifecycle wiring without depending on provider
//! or storage implementations inside configuration parsing.

mod cli;
mod env;

pub use cli::{
    CliCommand, CopyCommandConfig, copy_usage_text, parse_cli_args, parse_cli_args_from_env,
    usage_text,
};
pub use env::{
    CONVERSATION_MODEL_VAR, DATA_DIR_VAR, DEFAULT_CONVERSATION_MODEL, DEFAULT_PAUSE_REVIEW_MODEL,
    DEFAULT_PORT, DEFAULT_REVIEW_MODEL, DEFAULT_SCRIPTED_FIRST_TOKEN_MS,
    DEFAULT_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS, DEFAULT_SCRIPTED_MODEL,
    DEFAULT_SCRIPTED_MS_PER_1000_WORDS, DEFAULT_SCRIPTED_REVIEW_MS,
    DEFAULT_SCRIPTED_TOKENS_PER_SEC, DEFAULT_SNAPSHOT_IDLE_SECONDS, DEFAULT_SNAPSHOT_MAX_SECONDS,
    HOST_MEMORY_GB_VAR, MemoryMonitorPolicy, OLLAMA_HOST_VAR, OllamaSettings, PAIR_WRITER_VAR,
    PAUSE_REVIEW_MODEL_VAR, PORT_VAR, PROMPTS_DIR_VAR, PROXY_API_KEY_VAR, PROXY_URL_VAR,
    PairWriterConfig, ProxySettings, REVIEW_MODEL_VAR, SCRIPTED_CLOUD_MODE_VAR,
    SCRIPTED_CLOUD_MODELS_VAR, SCRIPTED_FIRST_TOKEN_MS_VAR, SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS_VAR,
    SCRIPTED_MEMORY_GB_VAR, SCRIPTED_MODE_VAR, SCRIPTED_MODELS_VAR, SCRIPTED_MS_PER_1000_WORDS_VAR,
    SCRIPTED_PAUSE_WINDOW_MS_VAR, SCRIPTED_POWER_VAR, SCRIPTED_REVIEW_MS_VAR,
    SCRIPTED_TOKENS_PER_SEC_VAR, SNAPSHOT_IDLE_SECONDS_VAR, SNAPSHOT_MAX_SECONDS_VAR, STORAGE_VAR,
    ScriptedCloudModeSetting, ScriptedModeSetting, ScriptedSettings, ServerConfig,
    SnapshotTimingConfig, StorageBackendKind, default_scripted_cloud_models, platform_data_dir,
};
pub use writer_kit::{
    DEFAULT_OLLAMA_HOST, DEFAULT_PROXY_URL, normalize_ollama_host, normalize_proxy_url,
    ollama_host_is_loopback, proxy_host_is_allowed,
};
