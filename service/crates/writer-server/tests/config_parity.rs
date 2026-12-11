//! Cross-implementation parity tests verifying `writer-config` mirror defaults
//! and `OLLAMA_HOST` handling stay aligned with the concrete provider crates.

use writer_config::{
    DEFAULT_CONVERSATION_MODEL, DEFAULT_OLLAMA_HOST, DEFAULT_PAUSE_REVIEW_MODEL, DEFAULT_PROXY_URL,
    DEFAULT_REVIEW_MODEL, DEFAULT_SCRIPTED_MODEL, MemoryMonitorPolicy, OllamaSettings,
    ScriptedModeSetting, ScriptedSettings, default_scripted_cloud_models, normalize_ollama_host,
    normalize_proxy_url, ollama_host_is_loopback,
};
use writer_provider_ollama::{OllamaConfig, OllamaProvider};
use writer_provider_proxy::{ProxyConfig, ProxyProvider};
use writer_provider_scripted::{ScriptedCloudConfig, ScriptedConfig, ScriptedMode};

#[test]
fn ollama_defaults_match_provider_crate() {
    assert_eq!(
        DEFAULT_OLLAMA_HOST,
        writer_provider_ollama::DEFAULT_OLLAMA_HOST
    );
    assert_eq!(
        DEFAULT_CONVERSATION_MODEL,
        writer_provider_ollama::DEFAULT_CONVERSATION_MODEL
    );
    assert_eq!(
        DEFAULT_PAUSE_REVIEW_MODEL,
        writer_provider_ollama::DEFAULT_PAUSE_REVIEW_MODEL
    );
    assert_eq!(
        DEFAULT_REVIEW_MODEL,
        writer_provider_ollama::DEFAULT_REVIEW_MODEL
    );

    let config_defaults = OllamaSettings::default();
    let provider_defaults = OllamaConfig::default();
    assert_eq!(config_defaults.host, provider_defaults.host);
    assert_eq!(config_defaults.conversation_model, provider_defaults.model);
    assert_eq!(
        config_defaults.pause_review_model,
        writer_provider_ollama::DEFAULT_PAUSE_REVIEW_MODEL
    );
    assert_eq!(
        config_defaults.review_model,
        writer_provider_ollama::DEFAULT_REVIEW_MODEL
    );
}

#[test]
fn scripted_defaults_match_provider_crate() {
    assert_eq!(
        DEFAULT_SCRIPTED_MODEL,
        writer_provider_scripted::DEFAULT_SCRIPTED_MODEL
    );

    let config_defaults = ScriptedSettings::default();
    let provider_defaults = ScriptedConfig::default();

    assert_eq!(
        config_defaults.first_token_delay,
        provider_defaults.first_token_delay
    );
    assert_eq!(
        config_defaults.per_1000_words_delay,
        provider_defaults.per_1000_words_delay
    );
    assert_eq!(
        config_defaults.followup_first_token_delay,
        provider_defaults.followup_first_token_delay
    );
    assert_eq!(
        config_defaults.tokens_per_second,
        provider_defaults.tokens_per_second
    );
    assert_eq!(config_defaults.review_delay, provider_defaults.review_delay);
    assert_eq!(config_defaults.mode, ScriptedModeSetting::Ready);
    assert_eq!(provider_defaults.mode, ScriptedMode::Ready);
    assert_eq!(config_defaults.model, provider_defaults.model);
    assert_eq!(
        config_defaults.available_models,
        provider_defaults.available_models
    );
}

#[test]
fn ollama_host_normalization_and_loopback_match_provider_crate() {
    let inputs = [
        "",
        "   ",
        "http://127.0.0.1:11434/",
        "HTTP://LOCALHOST:11434",
        "http://127.0.0.1:80",
        "host.docker.internal",
        "my_ollama",
        "ollama_server:11434",
        "host:",
        "http://host:",
        "exämple.local",
        "h\tost",
        "0.0.0.0",
        "127.1",
        "2130706433",
        "0x7f.0.0.1",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "https://example.com:11434",
        "http://127.0.0.1:11434/api",
        "http://user:pass@127.0.0.1:11434",
    ];

    for input in inputs {
        let from_config = normalize_ollama_host(input);
        let from_provider = writer_provider_ollama::normalize_ollama_host(input);
        assert_eq!(from_config, from_provider, "mismatch for input {input:?}");

        if let Ok(normalized) = from_config {
            assert_eq!(
                ollama_host_is_loopback(&normalized),
                writer_provider_ollama::ollama_host_is_loopback(&normalized),
                "loopback mismatch for {normalized:?}"
            );
            let provider = OllamaProvider::new(OllamaConfig {
                host: normalized.clone(),
                ..OllamaConfig::default()
            })
            .expect("provider accepts host normalized by writer-config");
            assert_eq!(
                provider.config().host,
                writer_provider_ollama::normalize_ollama_host(&normalized).unwrap(),
                "provider host must match normalized config host for {input:?}"
            );
        }
    }

    for shorthand in ["127.1", "2130706433", "0x7f.0.0.1"] {
        let normalized = normalize_ollama_host(shorthand).unwrap();
        let provider = OllamaProvider::new(OllamaConfig {
            host: normalized.clone(),
            ..OllamaConfig::default()
        })
        .unwrap();
        assert_eq!(normalized, "http://127.0.0.1:11434");
        assert_eq!(provider.config().host, normalized);

        let settings = OllamaSettings {
            host: normalized,
            ..OllamaSettings::default()
        };
        assert_eq!(
            settings.memory_monitor_policy(),
            MemoryMonitorPolicy::DetectHostOs,
            "loopback shorthand {shorthand:?} should enable host OS memory detection"
        );
    }
}

#[test]
fn proxy_url_normalization_and_scripted_cloud_defaults_match_provider_crates() {
    assert_eq!(DEFAULT_PROXY_URL, writer_provider_proxy::DEFAULT_PROXY_URL);
    assert_eq!(
        default_scripted_cloud_models(),
        ScriptedCloudConfig::default().available_models
    );

    for input in [
        "http://127.0.0.1:4100",
        "127.0.0.1",
        "host.docker.internal",
        "http://host.docker.internal:4100/",
        "[::1]",
        "https://api.openai.com",
        "http://192.168.1.50:4100",
        "http://user:pass@127.0.0.1:4100",
    ] {
        let from_config = normalize_proxy_url(input);
        let from_provider = writer_provider_proxy::normalize_proxy_url(input);
        assert_eq!(from_config, from_provider, "mismatch for {input:?}");
        if let Ok(normalized) = from_config {
            let provider =
                ProxyProvider::new(ProxyConfig::new(normalized.clone(), "sk-test-parity")).unwrap();
            assert_eq!(provider.url(), normalized);
        }
    }
}
