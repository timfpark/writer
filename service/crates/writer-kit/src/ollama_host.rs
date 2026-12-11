//! Normalization and loopback classification for `OLLAMA_HOST` values.

use std::net::IpAddr;

/// Default Ollama base URL on the writer's machine, per ADR 0010.
pub const DEFAULT_OLLAMA_HOST: &str = "http://127.0.0.1:11434";

const DEFAULT_OLLAMA_PORT: u16 = 11434;

/// Normalizes an `OLLAMA_HOST` value following Ollama's own convention:
/// scheme defaults to `http://`, port defaults to `11434`, and `0.0.0.0`
/// resolves to `127.0.0.1`. Only `http://` URLs without credentials, paths,
/// query strings, or fragments are accepted.
pub fn normalize_ollama_host(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_OLLAMA_HOST.to_owned());
    }

    let with_scheme = if let Some((scheme, _)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(
                "OLLAMA_HOST must use http:// for a local Ollama instance (for example http://127.0.0.1:11434)"
                    .to_owned(),
            );
        }
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };

    let authority = with_scheme
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or_default())
        .unwrap_or_default();
    let has_explicit_port = if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket
            .split_once(']')
            .is_some_and(|(_, tail)| tail.starts_with(':'))
    } else {
        authority.contains(':')
    };

    let mut url = url::Url::parse(&with_scheme).map_err(|_| {
        "OLLAMA_HOST must be a valid local HTTP host or URL (for example http://127.0.0.1:11434)"
            .to_owned()
    })?;

    if !url.username().is_empty() || url.password().is_some() {
        return Err("OLLAMA_HOST must not contain credentials".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("OLLAMA_HOST must not contain a query string or fragment".to_owned());
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err("OLLAMA_HOST must not contain a path".to_owned());
    }

    let Some(host) = url.host_str() else {
        return Err("OLLAMA_HOST must include a host name or address".to_owned());
    };
    if host == "0.0.0.0" {
        url.set_host(Some("127.0.0.1"))
            .map_err(|_| "OLLAMA_HOST could not normalize 0.0.0.0".to_owned())?;
    }
    if !has_explicit_port {
        url.set_port(Some(DEFAULT_OLLAMA_PORT))
            .map_err(|_| "OLLAMA_HOST could not set the default port 11434".to_owned())?;
    }

    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Returns `true` when an `OLLAMA_HOST` URL targets the local machine's
/// loopback interface (`127.0.0.0/8`, `::1`, or `localhost`).
///
/// Used so host OS memory detection only runs when Ollama shares the same
/// machine as `writer-server` (for example, not when `OLLAMA_HOST` points to
/// `host.docker.internal` from a development container).
pub fn ollama_host_is_loopback(host: &str) -> bool {
    let Ok(url) = url::Url::parse(host) else {
        return false;
    };
    let Some(host_str) = url.host_str() else {
        return false;
    };
    if host_str.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let unbracketed = host_str
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host_str);
    unbracketed
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::{normalize_ollama_host, ollama_host_is_loopback};

    #[test]
    fn normalizes_ollama_host_variants() {
        assert_eq!(normalize_ollama_host("").unwrap(), "http://127.0.0.1:11434");
        assert_eq!(
            normalize_ollama_host("   ").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_host("  http://127.0.0.1:11434/  ").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_host("HTTP://LOCALHOST:11434").unwrap(),
            "http://localhost:11434"
        );
        assert_eq!(
            normalize_ollama_host("http://host.docker.internal:11434").unwrap(),
            "http://host.docker.internal:11434"
        );
        assert_eq!(
            normalize_ollama_host("host.docker.internal").unwrap(),
            "http://host.docker.internal:11434"
        );
        assert_eq!(
            normalize_ollama_host("0.0.0.0:11434").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_host("0.0.0.0").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_host("http://127.0.0.1:80").unwrap(),
            "http://127.0.0.1"
        );
        assert_eq!(
            normalize_ollama_host("[::1]:11434").unwrap(),
            "http://[::1]:11434"
        );
        assert_eq!(
            normalize_ollama_host("[::1]").unwrap(),
            "http://[::1]:11434"
        );
    }

    #[test]
    fn normalizes_whatwg_host_and_ipv4_shorthand_variants() {
        assert_eq!(
            normalize_ollama_host("my_ollama").unwrap(),
            "http://my_ollama:11434"
        );
        assert_eq!(
            normalize_ollama_host("ollama_server:11434").unwrap(),
            "http://ollama_server:11434"
        );
        assert_eq!(normalize_ollama_host("host:").unwrap(), "http://host");
        assert_eq!(
            normalize_ollama_host("http://host:").unwrap(),
            "http://host"
        );
        assert_eq!(
            normalize_ollama_host("exämple.local").unwrap(),
            "http://xn--exmple-cua.local:11434"
        );
        assert_eq!(
            normalize_ollama_host("h\tost").unwrap(),
            "http://host:11434"
        );
        assert_eq!(
            normalize_ollama_host("127.1").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_host("2130706433").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_host("0x7f.0.0.1").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_host("[::ffff:127.0.0.1]").unwrap(),
            "http://[::ffff:7f00:1]:11434"
        );
    }

    #[test]
    fn rejects_invalid_ollama_hosts() {
        assert!(normalize_ollama_host("https://example.com:11434").is_err());
        assert!(normalize_ollama_host("http://127.0.0.1:11434/api").is_err());
        assert!(normalize_ollama_host("http://user:pass@127.0.0.1:11434").is_err());
        assert!(normalize_ollama_host("http://127.0.0.1:11434?x=1").is_err());
        assert!(normalize_ollama_host("http://127.0.0.1:11434#frag").is_err());
        assert!(normalize_ollama_host("http://:11434").is_err());
        assert!(normalize_ollama_host("http://127.0.0.1:99999").is_err());
        assert!(normalize_ollama_host("http://[::1").is_err());
        assert!(normalize_ollama_host("http://bad host:11434").is_err());
    }

    #[test]
    fn detects_loopback_ollama_hosts() {
        assert!(ollama_host_is_loopback("http://127.0.0.1:11434"));
        assert!(ollama_host_is_loopback("http://127.0.0.2:11434"));
        assert!(ollama_host_is_loopback("http://127.1:11434"));
        assert!(ollama_host_is_loopback("http://2130706433:11434"));
        assert!(ollama_host_is_loopback("http://localhost:11434"));
        assert!(ollama_host_is_loopback("http://LOCALHOST:11434"));
        assert!(ollama_host_is_loopback("http://[::1]:11434"));
        assert!(!ollama_host_is_loopback(
            "http://host.docker.internal:11434"
        ));
        assert!(!ollama_host_is_loopback("http://192.168.1.50:11434"));
        assert!(!ollama_host_is_loopback("not-a-url"));
    }
}
