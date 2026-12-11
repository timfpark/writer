//! Pure standard-library normalization and loopback classification for
//! `OLLAMA_HOST` values.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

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

    let rest = if let Some((scheme, after)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(
                "OLLAMA_HOST must use http:// for a local Ollama instance (for example http://127.0.0.1:11434)"
                    .to_owned(),
            );
        }
        after
    } else {
        trimmed
    };

    if rest.contains('?') || rest.contains('#') {
        return Err("OLLAMA_HOST must not contain a query string or fragment".to_owned());
    }

    let authority = if let Some((auth, path)) = rest.split_once('/') {
        if !path.is_empty() {
            return Err("OLLAMA_HOST must not contain a path".to_owned());
        }
        auth
    } else {
        rest
    };

    if authority.contains('@') {
        return Err("OLLAMA_HOST must not contain credentials".to_owned());
    }
    if authority.is_empty() {
        return Err("OLLAMA_HOST must include a host name or address".to_owned());
    }
    if authority
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(
            "OLLAMA_HOST must be a valid local HTTP host or URL (for example http://127.0.0.1:11434)"
                .to_owned(),
        );
    }

    let (host, explicit_port) = parse_authority(authority)?;
    let port = explicit_port.unwrap_or(DEFAULT_OLLAMA_PORT);
    if port == 80 {
        Ok(format!("http://{host}"))
    } else {
        Ok(format!("http://{host}:{port}"))
    }
}

fn parse_authority(authority: &str) -> Result<(String, Option<u16>), String> {
    let invalid = || {
        "OLLAMA_HOST must be a valid local HTTP host or URL (for example http://127.0.0.1:11434)"
            .to_owned()
    };

    if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((ipv6_raw, tail)) = after_bracket.split_once(']') else {
            return Err(invalid());
        };
        let ipv6: Ipv6Addr = ipv6_raw.parse().map_err(|_| invalid())?;
        let port = parse_optional_port(tail)?;
        return Ok((format!("[{ipv6}]"), port));
    }

    let (host_raw, port) = if let Some((h, port_raw)) = authority.split_once(':') {
        if port_raw.contains(':') {
            return Err(invalid());
        }
        let port = port_raw.parse::<u16>().map_err(|_| invalid())?;
        (h, Some(port))
    } else {
        (authority, None)
    };

    if host_raw.is_empty() {
        return Err("OLLAMA_HOST must include a host name or address".to_owned());
    }

    if host_raw == "0.0.0.0" {
        return Ok(("127.0.0.1".to_owned(), port));
    }
    if let Ok(ipv4) = host_raw.parse::<Ipv4Addr>() {
        return Ok((ipv4.to_string(), port));
    }

    if !is_valid_hostname(host_raw) {
        return Err(invalid());
    }
    Ok((host_raw.to_ascii_lowercase(), port))
}

fn parse_optional_port(tail: &str) -> Result<Option<u16>, String> {
    let invalid = || {
        "OLLAMA_HOST must be a valid local HTTP host or URL (for example http://127.0.0.1:11434)"
            .to_owned()
    };
    if tail.is_empty() {
        return Ok(None);
    }
    let Some(port_raw) = tail.strip_prefix(':') else {
        return Err(invalid());
    };
    let port = port_raw.parse::<u16>().map_err(|_| invalid())?;
    Ok(Some(port))
}

fn is_valid_hostname(host: &str) -> bool {
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    if trimmed.is_empty() || trimmed.len() > 253 {
        return false;
    }
    trimmed.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Returns `true` when an `OLLAMA_HOST` URL targets the local machine's
/// loopback interface (`127.0.0.0/8`, `::1`, or `localhost`).
///
/// Used so host OS memory detection only runs when Ollama shares the same
/// machine as `writer-server` (for example, not when `OLLAMA_HOST` points to
/// `host.docker.internal` from a development container).
pub fn ollama_host_is_loopback(host: &str) -> bool {
    let Some((scheme, rest)) = host.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host_part = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((ipv6_raw, _)) = after_bracket.split_once(']') else {
            return false;
        };
        ipv6_raw
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    if host_part.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host_part.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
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
