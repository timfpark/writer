use writer_domain::{
    ArtifactEntryId, ArtifactKind, ItemId, Revision, SnapshotId, artifact_entry_id_preimage,
};
use writer_kit::sha256_hex;

/// The full 64-character lowercase hexadecimal SHA-256 digest of `bytes`,
/// identifying an immutable text snapshot in [`crate::AgentStore`].
pub fn snapshot_id_of(bytes: &[u8]) -> SnapshotId {
    SnapshotId::parse(&sha256_hex(bytes))
        .expect("SHA-256 hex digest is 64 lowercase hex characters")
}

/// The full 64-character lowercase hexadecimal SHA-256 digest of a quoted
/// passage, used by dismissals and artifact citation suppressions across all
/// storage backends and callers.
pub fn quote_sha256_of(quote: &str) -> String {
    sha256_hex(quote.as_bytes())
}

/// The opaque 64-character lowercase hexadecimal SHA-256 identifier of a
/// book-scoped living-artifact entry (ADR 0014).
pub fn artifact_entry_id_of(
    book_root_id: &ItemId,
    artifact_kind: ArtifactKind,
    entry_key: &str,
) -> ArtifactEntryId {
    let preimage = artifact_entry_id_preimage(book_root_id, artifact_kind, entry_key);
    ArtifactEntryId::parse(&sha256_hex(&preimage))
        .expect("SHA-256 hex digest is 64 lowercase hex characters")
}

/// The revision of content: the lowercase hexadecimal form of the first 16
/// bytes of the SHA-256 digest of its UTF-8 bytes, identical in every
/// backend.
pub fn revision_of(bytes: &[u8]) -> Revision {
    let full = snapshot_id_of(bytes);
    Revision::new(&full.as_str()[..32])
}

#[cfg(test)]
mod tests {
    use super::{quote_sha256_of, revision_of, snapshot_id_of};

    #[test]
    fn matches_the_known_values() {
        assert_eq!(
            revision_of(b"").as_str(),
            "e3b0c44298fc1c149afbf4c8996fb924"
        );
        assert_eq!(
            snapshot_id_of(b"").as_str(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            quote_sha256_of(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(
            snapshot_id_of(b"The keeper climbed the stairs twice before lighting the lamp.\n")
                .as_str()
                .starts_with(
                    revision_of(b"The keeper climbed the stairs twice before lighting the lamp.\n")
                        .as_str()
                )
        );
        assert_eq!(
            quote_sha256_of("The keeper climbed the stairs twice before lighting the lamp.\n"),
            snapshot_id_of(b"The keeper climbed the stairs twice before lighting the lamp.\n")
                .as_str()
        );
        assert_eq!(
            revision_of(b"The keeper climbed the stairs twice before lighting the lamp.\n")
                .as_str(),
            "50a52a64cb33d03e10dc09540168aec7"
        );
    }
}
