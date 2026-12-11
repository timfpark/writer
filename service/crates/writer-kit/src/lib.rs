//! Pure shared utilities with no internal workspace dependencies.

mod ollama_host;
mod proxy_url;

use sha2::{Digest, Sha256};

pub use ollama_host::{DEFAULT_OLLAMA_HOST, normalize_ollama_host, ollama_host_is_loopback};
pub use proxy_url::{DEFAULT_PROXY_URL, normalize_proxy_url, proxy_host_is_allowed};

const HEX: &[u8; 16] = b"0123456789abcdef";

fn encode_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for &byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

/// Returns the 64-character lowercase hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex(&digest)
}

/// Returns the 64-character lowercase hexadecimal SHA-256 digest of
/// `prefix || payload`, for domain-separated object hashing.
pub fn sha256_hex_prefixed(prefix: &[u8], payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix);
    hasher.update(payload);
    let digest = hasher.finalize();
    encode_hex(&digest)
}

#[cfg(test)]
mod tests {
    use super::{sha256_hex, sha256_hex_prefixed};

    #[test]
    fn sha256_hex_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"The keeper climbed the stairs twice before lighting the lamp.\n"),
            "50a52a64cb33d03e10dc09540168aec73a593f86b8d7d0f17f69380b43364885"
        );
    }

    #[test]
    fn sha256_hex_prefixed_matches_concatenated_digest() {
        assert_eq!(sha256_hex_prefixed(b"", b"harbor"), sha256_hex(b"harbor"));
        assert_eq!(
            sha256_hex_prefixed(b"writer-tree-v1\n", b"{\"entries\":[]}"),
            sha256_hex(b"writer-tree-v1\n{\"entries\":[]}")
        );
        assert_ne!(
            sha256_hex_prefixed(b"writer-tree-v1\n", b"payload"),
            sha256_hex_prefixed(b"writer-commit-v1\n", b"payload")
        );
    }
}
