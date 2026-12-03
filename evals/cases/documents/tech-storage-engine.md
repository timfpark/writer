# Content-Addressed Write-Ahead Log Durability

Local-first storage engines must survive unexpected power loss and process
termination without corrupting committed user documents. A common design pairs
a content-addressed blob directory with an append-only write-ahead log (WAL)
and atomic directory renames.

## Commit sequence

Every write enters the engine through a staging directory inside the workspace
metadata folder. Before a document revision becomes visible to readers, the
storage layer executes four ordered steps:

1. Compute the SHA-256 digest of the normalized UTF-8 payload and write the
   payload bytes into a temporary staging file under `.store/tmp/`.
2. Call `sync_all` on the temporary file descriptor so payload blocks flush to
   non-volatile media before any directory metadata updates.
3. Append a length-prefixed commit record containing the document identifier,
   parent revision digest, and payload checksum to the active WAL segment, then
   flush the WAL descriptor.
4. Atomically rename the staged file into its canonical path and call `fsync`
   on the parent directory descriptor so the directory entry persists.

| Step | Artifact           | Sync barrier         | Failure recovery behavior                      |
|------|--------------------|----------------------|------------------------------------------------|
| 1    | `.store/tmp/<id>`  | None                 | Unreferenced staging file pruned on next boot  |
| 2    | Staged payload     | File `sync_all`      | Partial file discarded; old revision untouched |
| 3    | WAL commit record  | WAL `sync_data`      | Checksum mismatch truncates incomplete tail    |
| 4    | Canonical blob     | Parent dir `fsync`   | Replay completes pending rename from WAL entry |

## Wire format for commit records

Each WAL commit record uses a deterministic JSON frame followed by a trailing
CRC32C checksum line so recovery code detects torn writes unambiguously:

```json
{
  "schemaVersion": 1,
  "sequence": 4182,
  "documentId": "doc_01J9K7M2P4",
  "previousDigest": "7c91e4a0b312",
  "payloadDigest": "e84f20c91a65",
  "byteLength": 14820
}
```

## Crash recovery invariants

During startup, the recovery routine scans the active WAL segment sequentially
from the last compacted checkpoint offset. If a trailing record fails checksum
verification, the engine truncates the WAL to the end of the last valid commit
record rather than failing startup. In an earlier prototype build, a crash
between staging cleanup and directory sync left an orphaned temporary file in
`.store/tmp/`; modern recovery scans that directory on boot and removes any
temporary file whose digest is absent from the committed WAL tail.

Readers never observe partial writes because every canonical path resolves
either to the previous immutable blob or to the newly renamed immutable blob.
Compaction runs only when no writer holds the segment lock and writes a new
checkpoint snapshot through the same stage-sync-rename protocol before
retiring older WAL segments.
