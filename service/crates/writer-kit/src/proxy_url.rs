//! Normalization and loopback/Docker-host validation for `WRITER_PROXY_URL`
//! values (ADR 0016 / ADR 0017).

use std::net::IpAddr;

/// Default local cloud proxy URL on the writer's host, per ADR 0016.
pub const DEFAULT_PROXY_URL: &str = "http://127.0.0.1:4100";

const DEFAULT_PROXY_PORT: u16 = 4100;

/// Returns `true` when `host` is a loopback interface (`127.0.0.0/8`, `::1`,
/// or `localhost`) or Docker Desktop's host bridge (`host.docker.internal`).
pub fn proxy_host_is_allowed(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost")
        || trimmed.eq_ignore_ascii_case("host.docker.internal")
    {
        return true;
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Normalizes and validates a `WRITER_PROXY_URL` value per ADR 0016 and ADR
/// 0017: scheme must be `http://` (defaulting to `http://` when omitted), port
/// defaults to `4100`, `0.0.0.0` resolves to `127.0.0.1`, credentials, paths,
/// query strings, and fragments are rejected, and only loopback or
/// `host.docker.internal` hosts are accepted so manuscript prose never bypasses
/// the local proxy.
pub fn normalize_proxy_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "WRITER_PROXY_URL must be a non-empty local HTTP URL (for example http://127.0.0.1:4100)"
                .to_owned(),
        );
    }

    let with_scheme = if let Some((scheme, _)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(
                "WRITER_PROXY_URL must use http:// targeting the local proxy (for example http://127.0.0.1:4100)"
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
        "WRITER_PROXY_URL must be a valid local HTTP URL (for example http://127.0.0.1:4100)"
            .to_owned()
    })?;

    if !url.username().is_empty() || url.password().is_some() {
        return Err("WRITER_PROXY_URL must not contain credentials".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("WRITER_PROXY_URL must not contain a query string or fragment".to_owned());
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err("WRITER_PROXY_URL must not contain a path".to_owned());
    }

    let Some(host) = url.host_str().map(str::to_owned) else {
        return Err("WRITER_PROXY_URL must include a host name or address".to_owned());
    };
    if host == "0.0.0.0" {
        url.set_host(Some("127.0.0.1"))
            .map_err(|_| "WRITER_PROXY_URL could not normalize 0.0.0.0".to_owned())?;
    } else if !proxy_host_is_allowed(&host) {
        return Err(
            "WRITER_PROXY_URL must target loopback (127.0.0.1, localhost, [::1]) or host.docker.internal"
                .to_owned(),
        );
    }

    if !has_explicit_port {
        url.set_port(Some(DEFAULT_PROXY_PORT))
            .map_err(|_| "WRITER_PROXY_URL could not set the default port 4100".to_owned())?;
    }

    Ok(url.as_str().trim_end_matches('/').to_owned())
}

#[cfg(test)]
mod tests {
    use super::{normalize_proxy_url, proxy_host_is_allowed};

    #[test]
    fn normalizes_allowed_proxy_urls() {
        assert_eq!(
            normalize_proxy_url("http://127.0.0.1:4100").unwrap(),
            "http://127.0.0.1:4100"
        );
        assert_eq!(
            normalize_proxy_url("  http://127.0.0.1:4100/  ").unwrap(),
            "http://127.0.0.1:4100"
        );
        assert_eq!(
            normalize_proxy_url("127.0.0.1").unwrap(),
            "http://127.0.0.1:4100"
        );
        assert_eq!(
            normalize_proxy_url("HTTP://LOCALHOST:4100").unwrap(),
            "http://localhost:4100"
        );
        assert_eq!(
            normalize_proxy_url("http://host.docker.internal:4100").unwrap(),
            "http://host.docker.internal:4100"
        );
        assert_eq!(
            normalize_proxy_url("host.docker.internal").unwrap(),
            "http://host.docker.internal:4100"
        );
        assert_eq!(
            normalize_proxy_url("0.0.0.0:4100").unwrap(),
            "http://127.0.0.1:4100"
        );
        assert_eq!(normalize_proxy_url("[::1]").unwrap(), "http://[::1]:4100");
        assert_eq!(
            normalize_proxy_url("http://127.0.0.1:4199").unwrap(),
            "http://127.0.0.1:4199"
        );
    }

    #[test]
    fn rejects_disallowed_or_malformed_proxy_urls() {
        assert!(normalize_proxy_url("").is_err());
        assert!(normalize_proxy_url("   ").is_err());
        assert!(normalize_proxy_url("https://127.0.0.1:4100").is_err());
        assert!(normalize_proxy_url("https://example.com").is_err());
        assert!(normalize_proxy_url("http://api.openai.com:4100").is_err());
        assert!(normalize_proxy_url("http://192.168.1.50:4100").is_err());
        assert!(normalize_proxy_url("http://user:pass@127.0.0.1:4100").is_err());
        assert!(normalize_proxy_url("http://127.0.0.1:4100/v1").is_err());
        assert!(normalize_proxy_url("http://127.0.0.1:4100?a=1").is_err());
        assert!(normalize_proxy_url("http://127.0.0.1:4100#frag").is_err());
        assert!(!proxy_host_is_allowed("example.com"));
        assert!(proxy_host_is_allowed("host.docker.internal"));
        assert!(proxy_host_is_allowed("127.0.0.1"));
    }
}
