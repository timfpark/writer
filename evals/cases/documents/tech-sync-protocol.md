# Cursor-Based Delta Synchronization Protocol

When offline desktop clients reconnect to a peer or relay server, transmitting
full document trees wastes bandwidth and complicates conflict detection. A
cursor-based delta synchronization protocol transfers only revisions created
after the client's last acknowledged checkpoint while keeping pagination
deterministic across reconnects.

## Request and response contract

Clients request changes by supplying an opaque cursor token returned by the
previous synchronization checkpoint, along with a bounded page limit. The
server sorts revisions strictly by monotonic `(checkpointSeq, revisionId)`
order so concurrent inserts cannot shift earlier page boundaries.

| Field           | Type    | Required | Semantics                                                        |
|-----------------|---------|----------|------------------------------------------------------------------|
| `cursor`        | string  | No       | Opaque base64url token encoding the last acknowledged keyset     |
| `limit`         | integer | No       | Maximum revisions returned per page (default 100, maximum 500)   |
| `items`         | array   | Yes      | Ordered revision summaries containing digest and parent revision |
| `nextCursor`    | string  | Yes      | Opaque cursor for the following page, or `null` when caught up   |
| `serverClockMs` | integer | Yes      | Advisory server timestamp in UTC milliseconds for diagnostics    |

## Example delta exchange

A client resuming after an offline interval fetches one page of revision
headers and downloads missing content blobs by digest only when its local
store lacks them:

```http
GET /api/v1/sync/deltas?cursor=eyJzZXEiOjkwMjF9&limit=50 HTTP/1.1
Host: 127.0.0.1:8888
Accept: application/json
```

```json
{
  "items": [
    {
      "documentId": "doc_01J9N4V8Q2",
      "revisionDigest": "4b12f90e7a31",
      "parentDigest": "9a04c18d2e11",
      "deleted": false
    }
  ],
  "nextCursor": null,
  "serverClockMs": 1796227200000
}
```

## Handling divergent branches

If a client holds an unpushed local revision whose `parentDigest` differs from
the latest remote `revisionDigest` for the same `documentId`, the sync worker
never overwrites either branch silently. Instead, it persists the remote blob
under its content-addressed digest, records a conflict marker on the document
metadata row, and lets the user resolve the divergence explicitly.

Cursor tokens remain valid across compaction windows because the server
retains tombstones and checkpoint watermarks for thirty days. If a client
presents a cursor older than the retention horizon, the endpoint returns HTTP
410 Gone with a machine-readable `cursorExpired` error code, prompting the
client to run a full tree digest reconciliation before resuming incremental
delta sync.
