---
title: Writer service
description: How to build, run, configure, back up, and check the Writer service, a Rust Cargo workspace serving the HTTP API and storing the workspace
author: Tim Park
ms.date: 2026-11-27
ms.topic: overview
keywords:
  - service
  - rust
  - axum
  - openapi
  - storage
---

## Overview

The service stores text, applies business rules, serves the HTTP API, and will
run the pair-writing agent. Today it keeps the workspace of folders and
documents in a data folder on your machine and serves it through the
workspace API, behind a verified OpenAPI contract. Coding agents start with
[AGENTS.md](./AGENTS.md); the architecture is recorded in
[ADR 0002](../docs/adrs/0002-service-architecture.md), the API conventions in
[ADR 0004](../docs/adrs/0004-api-conventions.md), the workspace model in
[ADR 0005](../docs/adrs/0005-workspace-model.md), and storage in
[ADR 0006](../docs/adrs/0006-storage-architecture.md).

The folder is a Cargo workspace whose members live under [crates/](./crates/):

| Crate                                              | Kind       | Responsibility                                                                                                                                                     |
|----------------------------------------------------|------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| [writer-server](./crates/writer-server/)           | Executable | Wires `writer-config` to storage, agent, snapshots, and `writer-api`, binds loopback, runs `copy`, and stops gracefully                                            |
| [writer-config](./crates/writer-config/)           | Library    | CLI argument parsing, environment variable validation, mirror provider settings, and platform data-dir resolution                                                  |
| [writer-api](./crates/writer-api/)                 | Library    | Routes, handlers, transport types, problem details errors, SSE streams, and OpenAPI document                                                                       |
| [writer-agent](./crates/writer-agent/)             | Library    | `ModelProvider`, `AgentCoordinator`, 19,000-word reading assembly with 2,000-word reserve, 500-word revival diff, `PromptRegistry`, and Ollama/scripted providers  |
| [writer-storage-fs](./crates/writer-storage-fs/)   | Library    | Filesystem backend (`FilesystemStore`) persisting plain Markdown under `workspace/` and metadata under `.writer/`                                                  |
| [writer-storage-sql](./crates/writer-storage-sql/) | Library    | SQLite backend (`SqliteStore`), forward-only `migrations/sqlite/`, and committed schema snapshot (`migrations/sqlite-schema.sql`)                                  |
| [writer-storage](./crates/writer-storage/)         | Library    | `WorkspaceStore`, `AgentStore`, `copy_workspace`, shared digest/history codecs, conformance suites, and feature-gated `test-support` fakes                         |
| [writer-domain](./crates/writer-domain/)           | Library    | Workspace and conversation domain types, opaque cursors, limits, and tree checks                                                                                   |
| [writer-kit](./crates/writer-kit/)                 | Library    | Pure shared SHA-256 digest helpers with zero internal workspace dependencies                                                                                       |

[openapi.json](./openapi.json) is the API contract of record. It is generated
from `writer-api`, so never edit it by hand.

## Setup

Install [rustup](https://rustup.rs/). The first Cargo command in this folder
installs the toolchain that [rust-toolchain.toml](./rust-toolchain.toml)
pins, with `clippy` and `rustfmt`. The
[development container](../.devcontainer/devcontainer.json) already carries
the same version. Cargo downloads crates from crates.io directly; unlike npm
and PyPI, no organizational registry proxy is required.

## Run the service

From this folder:

```bash
cargo run -p writer-server
```

The service listens on `127.0.0.1:8888` and logs to standard error. From
another terminal, check that it answers:

```bash
curl http://127.0.0.1:8888/api/v1/health
```

The response is `{"status":"ok"}`. In VS Code's development container, port
8888 is forwarded, so the same request also works from the host. With the Dev
Container CLI, which does not forward ports, run `curl` through
`devcontainer exec` instead.

Before it listens, the service opens its data folder, creating it on first use,
and logs where it is. Stop the service with Ctrl+C or `SIGTERM`. It stops accepting connections and
lets in-flight requests finish for up to 10 seconds.

| Exit status | Meaning                                                                                                                                  |
|-------------|------------------------------------------------------------------------------------------------------------------------------------------|
| 0           | Stopped after a shutdown signal with every request finished                                                                              |
| 1           | The data folder could not be created, locked, or recovered, the port could not be bound, the server failed, or the drain deadline passed |
| 2           | A configuration setting is invalid; the log names it                                                                                     |

## Configuration

The service reads settings from its process environment and does not load
`.env` files. [.env.example](./.env.example) lists every setting.

| Variable                                  | Default                          | Effect                                                                                                                     |
|-------------------------------------------|----------------------------------|----------------------------------------------------------------------------------------------------------------------------|
| `WRITER_PORT`                             | `8888`                           | Port from 1 to 65535 to listen on. The address is always `127.0.0.1`.                                                      |
| `WRITER_DATA_DIR`                         | Per build, as [Data](#data) says | Folder holding Writer's data (`workspace/` for filesystem, `writer.db` for SQLite). Relative paths resolve at startup.     |
| `WRITER_STORAGE`                          | `filesystem`                     | Storage backend: `filesystem` (default, plain Markdown files) or `sqlite` (single SQLite database in WAL mode).            |
| `WRITER_SNAPSHOT_IDLE_SECONDS`            | `300`                            | Idle seconds after the last workspace mutation before an automatic snapshot (`0` disables the idle timer).                 |
| `WRITER_SNAPSHOT_MAX_SECONDS`             | `1800`                           | Maximum seconds after the first uncommitted mutation before an automatic snapshot (`0` disables the interval cap).         |
| `WRITER_PAIR_WRITER`                      | `ollama`                         | Pair-writer provider: `ollama`, `scripted` (deterministic replies), or `none` (disabled).                                  |
| `OLLAMA_HOST`                             | `http://127.0.0.1:11434`         | Local Ollama server URL when using `ollama`. Use `http://host.docker.internal:11434` from the dev container.               |
| `WRITER_HOST_MEMORY_GB`                   | Loopback OS RAM, else unset      | Optional Ollama host RAM in GiB for ADR 0010 memory warnings; auto-detected only when `OLLAMA_HOST` is loopback.           |
| `WRITER_CONVERSATION_MODEL`               | `gemma4:31b-mlx`                 | Conversation model requested from Ollama, defaulting to [ADR 0010](../docs/adrs/0010-pair-writing-models.md)'s choice.     |
| `WRITER_PAUSE_REVIEW_MODEL`               | `gemma4:31b-mlx`                 | Tier 1 short-pause background-review model requested from Ollama (ADR 0010 / ADR 0013).                                    |
| `WRITER_REVIEW_MODEL`                     | `muse-glimmer:30b-mlx`           | Tier 2/3 chapter-settled background-review model requested from Ollama (ADR 0010 / ADR 0013).                              |
| `WRITER_PROMPTS_DIR`                      | Unset (embedded)                 | Optional directory overriding compile-time embedded prompts in [prompts/](./prompts/); validated eagerly on startup.       |
| `WRITER_SCRIPTED_MODE`                    | `ready`                          | Scripted provider mode: `ready`, `missing-model` (reports not ready and returns 503), or `fail-mid-stream`.                |
| `WRITER_SCRIPTED_POWER`                   | `ac`                             | Simulated OS power state in scripted mode: `ac`, `battery`, `battery:<0-100>`, `low-battery`, or `low-power`.              |
| `WRITER_SCRIPTED_MODELS`                  | Default scripted + ADR 0010 list | Comma-separated model tags advertised as pulled in scripted mode.                                                          |
| `WRITER_SCRIPTED_MEMORY_GB`               | Unset                            | Optional simulated host RAM in GiB for exercising ADR 0010 memory warnings in scripted mode.                               |
| `WRITER_SCRIPTED_FIRST_TOKEN_MS`          | `2000`                           | Base delay in milliseconds before the first token on a first read.                                                         |
| `WRITER_SCRIPTED_MS_PER_1000_WORDS`       | `3000`                           | Additional first-read delay in milliseconds per further 1,000 words beyond the first 1,000.                                |
| `WRITER_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS` | `450`                            | Delay in milliseconds before the first token on a follow-up turn.                                                          |
| `WRITER_SCRIPTED_TOKENS_PER_SEC`          | `30`                             | Streaming rate in tokens per second (`0` streams without delay).                                                           |
| `WRITER_SCRIPTED_REVIEW_MS`               | `1200`                           | Delay in milliseconds before a scripted background review returns findings.                                                |
| `WRITER_SCRIPTED_PAUSE_WINDOW_MS`         | Unset                            | Optional positive pause-window override in ms for scripted mode only (unset keeps 2,600 ms AC and 12,000 ms battery).      |

To run on another port, for example when another process already uses 8888:

```bash
WRITER_PORT=8889 cargo run -p writer-server
```

### Run with the local Ollama model

By default (`WRITER_PAIR_WRITER=ollama`), the service streams chat replies from
a local Ollama instance using [ADR 0010](../docs/adrs/0010-pair-writing-models.md)'s
`gemma4:31b-mlx` model and the
[conversation-grounded](./prompts/conversation-grounded.txt) prompt. If Ollama
is stopped or the model is not installed, the service still starts cleanly so
writing and saving keep working, and `GET /api/v1/pair-writer` reports what is
missing.

1. Install [Ollama](https://ollama.com/) on the host machine and make sure it
   is running on loopback (`http://127.0.0.1:11434`):

   ```bash
   ollama --version
   ollama serve
   ```

   If the Ollama desktop application is already running, `ollama serve` is not
   needed.

2. Pull ADR 0010's default conversation model (or another tier model from ADR
   0010 if your machine has less memory, passing its name in
   `WRITER_CONVERSATION_MODEL`):

   ```bash
   ollama pull gemma4:31b-mlx
   ```

3. Start the Writer service from `service/`. On the host:

   ```bash
   cargo run -p writer-server
   ```

   Inside the development container, point `OLLAMA_HOST` at the host's Ollama
   server through Docker Desktop:

   ```bash
   OLLAMA_HOST=http://host.docker.internal:11434 cargo run -p writer-server
   ```

4. Check readiness from a second terminal:

   ```bash
   curl http://127.0.0.1:8888/api/v1/pair-writer
   ```

   Expect `"ready":true`, `"provider":"ollama"`, and `"model":"gemma4:31b-mlx"`.

5. Ask each of the Chat tab's three starter prompts against a synthetic passage
   (or start the webapp with `npm run dev` in `webapp/` and click each starter
   button in the Chat tab):

   ```bash
   thread_id="b7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a"
   curl -sS -X POST http://127.0.0.1:8888/api/v1/threads \
     -H 'Content-Type: application/json' \
     -d "{\"threadId\":\"$thread_id\",\"documentId\":\"c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a\",\"documentTitle\":\"Harbor Scene\"}"
   passage='The keeper climbed the stairs twice before lighting the lamp. Cold rain rattled against the window pane while the harbor bells counted nine.'
   for prompt in \
     "Give me some ideas about how I can improve this text" \
     "How can I further develop this text?" \
     "What other ideas should I explore?"; do
     echo "=== $prompt ==="
     curl -sS -N -X POST "http://127.0.0.1:8888/api/v1/threads/$thread_id/turns" \
       -H 'Content-Type: application/json' \
       -d "$(python3 -c 'import json, sys, uuid; print(json.dumps({
         "turnId": str(uuid.uuid4()),
         "message": sys.argv[1],
         "document": {
           "title": "Harbor Scene",
           "content": sys.argv[2]
         }
       }))' "$prompt" "$passage")"
     echo
   done
   ```

   Each response streams `started` and `delta` events containing advice-only
   notes quoting the synthetic passage verbatim, followed by a `done` event
   carrying the persisted turn with `"model":"gemma4:31b-mlx"`,
   `"promptVersion":"conversation-grounded@a7e68ac5e373"`, and the sources
   read; timing and token `metrics` are recorded in
   `GET /api/v1/threads/{threadId}/audit`.

   For each criticism, look for a short example in italics or a specific cut
   or move. Double quotes should contain only the writer's original words.

6. Run a pause-triggered background review over a synthetic document (at least
   150 words so it clears ADR 0011's short-fragment quietness floor) written
   with two short scenes containing an issue for each of the five shipped
   pause agents (`Weak prose`, `Clarity`, `Repetition`, `Open questions`, and
   `Point of view and tense`), then inspect the persisted findings and verify
   every anchor resolves verbatim inside the document. The default
   [pause prompt](./prompts/pause-combined-focused.txt) asks for a concrete
   edit in the finding text, not in the anchor. Open questions stay questions.
   Because ADR 0011 caps
   each pause-review pass at 3 findings per scene (6 per chapter), a single
   unsteered request across all five paragraphs caps at 3 findings; the
   walkthrough submits two scene batches with explicit `agents` subsets so one
   run demonstrates all five agents together:

   ```bash
   doc_id="d7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a"
   python3 - "$doc_id" <<'PY'
   import hashlib, json, sys, urllib.request

   doc_id = sys.argv[1]
   scene_one = [
       "Mara climbed the damp slate stairs of the watchtower as her blood ran cold and an icy chill gripped her trembling spine while pure terror washed over her whole body in the dim stairwell.",
       "Outside on the rain-slick timber pier, Martin handed Devon his oilskin notebook before he climbed down the iron ladder to check his harness while he waited by the mooring post.",
       "She lifted the brass key from the hook. She tested the iron bolt twice. She pushed the wooden shutter wide. She stepped onto the narrow stone sill above the harbor swell.",
   ]
   scene_two = [
       "Behind a loose oak floorboard near the chart table, Mara spotted an unsigned ferry pass stamped for Calder Point—the abandoned quarry landing closed since her brother vanished—and hid it quickly inside her coat before Jonah stepped back into the watchtower and asked whether she was finally going to tell him what happened in Oporto.",
       "Across the room by the stove, Jonah silently regretted lying to his sister last winter about the ferry ledger while Mara trimmed the brass wick and watched the gray harbor fog roll across the channel.",
   ]
   document = "\n\n".join(scene_one + scene_two) + "\n"

   def review_batch(passages, offset, agents):
       body = {
           "title": "Harbor Watch",
           "content": document,
           "passages": [
               {
                   "passageId": f"p-{offset + i}",
                   "index": offset + i,
                   "blockKind": "paragraph",
                   "text": text,
                   "contentHash": hashlib.sha256(text.encode("utf-8")).hexdigest(),
               }
               for i, text in enumerate(passages)
           ],
           "agents": agents,
       }
       req = urllib.request.Request(
           f"http://127.0.0.1:8888/api/v1/documents/{doc_id}/reviews",
           data=json.dumps(body).encode("utf-8"),
           headers={"Content-Type": "application/json", "Accept": "text/event-stream"},
           method="POST",
       )
       with urllib.request.urlopen(req) as resp:
           print(resp.read().decode("utf-8").strip())

   review_batch(scene_one, 0, ["weakProse", "clarity", "repetition"])
   review_batch(scene_two, 3, ["openQuestions", "povAndTense"])
   PY
   curl -sS "http://127.0.0.1:8888/api/v1/documents/$doc_id/findings"
   ```

   Expect streamed `finding` events covering all five agents followed by
   `done` with `"status":"completed"`, every anchor's `quote` matching a
   verbatim span of the document at its UTF-16 `startOffset` and `endOffset`,
   and persisted findings readable from
   `GET /api/v1/documents/{documentId}/findings` with full timing and token
   audit metadata at `GET /api/v1/findings/{findingId}/audit`. Reviewing the
   same unchanged passages again completes with zero model calls.

### Run with the scripted pair writer

To try ADR 0012's Chat tab without Ollama or a local model, select the
deterministic scripted pair writer (or pass `WRITER_PAIR_WRITER=none` to start
with no pair writer configured):

```bash
WRITER_PAIR_WRITER=scripted cargo run -p writer-server
```

Check readiness from another terminal:

```bash
curl http://127.0.0.1:8888/api/v1/pair-writer
```

The scripted provider paces replies like ADR 0010's local model by default
(about 2 seconds plus 3 seconds per further 1,000 words on a first read, under
a second on a follow-up, and 30 tokens a second). To exercise the setup notice
or mid-stream failure states, set `WRITER_SCRIPTED_MODE=missing-model` or
`WRITER_SCRIPTED_MODE=fail-mid-stream`.

### Persisted conversation and snapshot resources

Conversations, what each turn read, immutable content-addressed SHA-256 text
snapshots, and execution audit records persist under `.writer/agent/` through
[ADR 0014](../docs/adrs/0014-agent-conversations.md)'s endpoints:

* `GET /api/v1/threads` (opaque keyset cursor pagination with `documentId`,
  `cursor`, and `limit`) and `POST /api/v1/threads` (idempotent by `threadId`
  and `findingId`)
* `GET /api/v1/threads/{threadId}`, `PUT /api/v1/threads/{threadId}/read`,
  `GET /api/v1/threads/{threadId}/audit`,
  `GET /api/v1/threads/{threadId}/export` (`format=markdown|json`,
  `includeSnapshots=true`), and `DELETE /api/v1/threads/{threadId}` (with
  reference-counted snapshot garbage collection)
* `GET /api/v1/threads/{threadId}/turns` (cursor-paginated),
  `POST /api/v1/threads/{threadId}/turns` (SSE `started` -> `delta` ->
  `done`/`error`, continuing to completion with `unread = true` if the client
  disconnects), and `DELETE /api/v1/threads/{threadId}/stream` (explicit
  `Stop` persisting partial text as `status: "stopped"`)
* `GET /api/v1/snapshots/{snapshotId}` (verbatim text, surviving edits,
  renames, moves, and document deletion)

## Data

The service keeps your workspace in `workspace/` inside its data folder, as
ordinary directories and Markdown files that any editor, file manager, or
backup tool can read:

```text
<data>/workspace/
  .writer/                      Writer's own files; leave them in place
    workspace.json              identifiers, exact titles, order, and names on disk
    history/                    content-addressed workspace commit history (ADR 0015)
      blobs/<2-hex>/<62-hex>    raw UTF-8 Markdown blobs, keyed by SHA-256
      trees/<2-hex>/<62-hex>    canonical RFC 8785 tree JSON, keyed by SHA-256
      commits/<2-hex>/<62-hex>  canonical RFC 8785 commit JSON, keyed by SHA-256
      stats/<2-hex>/<62-hex>.json sparse per-commit word/character deltas
      head                      64-hex commit identifier of HEAD
    agent/                      persisted conversations, findings, snapshots, and audit records
      format.json               agent storage format version
      settings.json             persisted global Pause and model choices
      snapshots/
        <2-hex>/<64-hex>.md     immutable content-addressed SHA-256 text snapshots
        refs.json               rebuildable snapshot reference index
      threads/
        index.json              rebuildable thread summaries for cursor listing
        <threadId>.json         thread metadata, turns, and audit records
      findings/
        <documentId>.json       active findings, dismissals, and reviewed passage hashes
  The lighthouse/               a folder
    Chapter one.md              a document, holding exactly its Markdown
  Notes.md
```

Each folder is a directory and each document a `.md` file named after its
title. Characters that some systems reject become `_`, and a name that
another entry already uses, in any case, gets a numbered suffix such as
`Notes (2).md`; the exact title stays in `.writer/workspace.json`. Every
write goes through a temporary file and a rename, so a crash or power loss
leaves each document's old or new version, never a mix.

| Build                        | Default data folder                                                    |
|------------------------------|------------------------------------------------------------------------|
| Debug, such as `cargo run`   | `.local/data/` at the repository root, which Git ignores               |
| Release on macOS             | `~/Library/Application Support/Writer`                                 |
| Release on Linux             | `$XDG_DATA_HOME/writer`, or `~/.local/share/writer` when that is unset |
| Release on Windows, untested | `%LOCALAPPDATA%\Writer`                                                |

To keep the workspace somewhere visible, or in a folder a sync client backs
up, set `WRITER_DATA_DIR`:

```bash
WRITER_DATA_DIR="$HOME/Documents/Writer" cargo run -p writer-server
```

Only one service can use a data folder at a time; a second one exits with
status 1 naming the folder. Keep the folder on a local disk, since the lock
is unreliable on network file systems.

You can edit, add, or delete Markdown files with other tools while the
service runs. Writer reads the change the next time a client loads the tree
or the document, and a save never overwrites text it has not seen. Rename and
move items inside Writer, though: a file renamed or moved outside it returns
as a new item, losing its place in the order. Deleting `.writer/` loses
identifiers, exact titles, order, and commit history (`.writer/history/`),
but no working text. Deleting only `.writer/workspace.json` rebuilds the
index while preserving `.writer/history/`.

### Back up the data folder

1. Stop the service with Ctrl+C or `SIGTERM`, so nothing writes during the
   copy.
2. Copy the whole data folder, including the hidden `.writer/` directory,
   for example `cp -R .local/data ~/writer-backup-2026-11-20`.
3. To restore, stop the service, replace the data folder with the copy, and
   start the service again.

### SQLite backend

Set `WRITER_STORAGE=sqlite` to keep the entire workspace and persisted agent
state in a single SQLite database (`writer.db` inside `WRITER_DATA_DIR`):

```bash
WRITER_STORAGE=sqlite cargo run -p writer-server
```

The backend runs SQLite in WAL mode with `synchronous = FULL`, foreign keys
enabled, `BEGIN IMMEDIATE` write transactions, and an exclusive advisory lock
file (`writer.db.lock`) so only one process owns a database at a time.
Forward-only migrations are embedded in `writer-server` and run automatically
on startup before the HTTP listener binds.

### Back up and upgrade a SQLite database

For a routine dated backup without stopping `writer-server`, run
[tools/backup-db](../tools/backup-db), which uses SQLite's online backup API
to write a verified, self-contained `writer-backup-YYYY-MM-DD-HHMMSS.db` file
to `<data-dir>/backups/` (or another folder via `--output-dir` or
`WRITER_BACKUP_DIR`):

```bash
../tools/backup-db
```

Before upgrading Writer, or to take a cold file copy:

1. Stop the service with Ctrl+C or `SIGTERM` so the SQLite connection pool
   closes cleanly and no writer holds the database lock.
2. Copy `writer.db` (and any `writer.db-wal` or `writer.db-shm` files if
   present beside it) to your backup location before upgrading Writer, for
   example `cp .local/data/writer.db ~/writer-backup-2026-12-05.db`.
3. Start the new version of `writer-server`. Pending forward-only migrations
   apply automatically before the service listens.
4. Migrations are forward-only with no down scripts, and SQLx verifies each
   applied migration's checksum on startup. If an applied migration was
   edited or the database was migrated by a newer Writer release,
   `writer-server` refuses to start with exit status 1 rather than guessing.
   To roll back an upgrade, stop the service, restore the pre-upgrade backup
   file, and start the earlier Writer version.

### Copy between backends

Use the one-shot `copy` subcommand while the service is stopped to move a
workspace between `filesystem` and `sqlite` (or into another filesystem folder
as an export):

```bash
cargo run -p writer-server -- copy \
  --from filesystem --from-dir ../.local/data \
  --to sqlite --to-dir ../.local/data-sqlite
```

Pass `--workspace-only` to copy only folders and Markdown documents without
agent conversations, snapshots, findings, living artifacts, settings, or
statistics:

```bash
cargo run -p writer-server -- copy \
  --from sqlite --from-dir ../.local/data-sqlite \
  --to filesystem --to-dir ../.local/manuscript-export \
  --workspace-only
```

The command opens the source read-only while holding each backend's ownership
lock, refuses to overwrite a non-empty destination, create a missing source,
or copy a source with pending migrations or unfinished structural recovery,
never modifies the source, copies commit history alongside the workspace (even
with `--workspace-only`), and verifies the destination's tree, document
revisions, content bytes, commit/tree/blob SHA-256 digests, `HEAD`, snapshot
SHA-256 digests, and agent counts against the source before exiting `0` (`1`
on I/O, lock, non-empty destination, or verification failure; `2` on usage
errors). If a copy fails mid-way, the command removes a newly created
destination workspace or database; if you supplied a pre-existing empty
destination, delete its `workspace/` folder or `writer.db` before retrying.

## Walk through the workspace API

The workspace API lists, creates, reads, saves, renames, moves, and deletes
folders and documents, as [ADR 0005](../docs/adrs/0005-workspace-model.md#operations)
defines. This walkthrough drives it with `curl` against a scratch data folder,
so your own workspace stays untouched. Every title and sentence is synthetic.

1. Start the service from this folder with a scratch data folder:

   ```bash
   WRITER_DATA_DIR=../.local/walkthrough cargo run -p writer-server
   ```

2. In a second terminal, also in this folder, name the API and the scratch
   workspace. Each request below prints the response body followed by its
   status code.

   ```bash
   api=http://127.0.0.1:8888/api/v1
   data=../.local/walkthrough/workspace
   ```

3. Create the `The lighthouse` folder at the top level. The client chooses
   each new item's identifier, a lowercase UUID.

   ```bash
   curl -sS -w ' %{http_code}\n' -X POST "$api/folders" \
     -H 'Content-Type: application/json' \
     -d '{"folderId":"3f2c8a10-6b1e-4d4a-9c55-0e7b2d9a41f3","parentId":null,"beforeId":null,"title":"The lighthouse"}'
   ls "$data"
   ```

   The response is the folder with status `201`, and `ls` lists
   `The lighthouse`. Sending the same request again returns `200` and
   changes nothing.

4. Create the empty `Chapter one` document inside it:

   ```bash
   curl -sS -w ' %{http_code}\n' -X POST "$api/documents" \
     -H 'Content-Type: application/json' \
     -d '{"documentId":"c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a","parentId":"3f2c8a10-6b1e-4d4a-9c55-0e7b2d9a41f3","beforeId":null,"title":"Chapter one"}'
   ls "$data/The lighthouse"
   ```

   The response carries `"revision":"e3b0c44298fc1c149afbf4c8996fb924"`, the
   revision of empty content, and `ls` lists `Chapter one.md`.

5. Save content, naming the revision your edits started from:

   ```bash
   curl -sS -w ' %{http_code}\n' -X PUT "$api/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a/content" \
     -H 'Content-Type: application/json' \
     -d '{"markdown":"The keeper climbed the stairs twice before lighting the lamp.\n","baseRevision":"e3b0c44298fc1c149afbf4c8996fb924"}'
   cat "$data/The lighthouse/Chapter one.md"
   ```

   The response is `200` with the new revision
   `50a52a64cb33d03e10dc09540168aec7`, and the file holds exactly the
   sentence.

6. Save different text from the same, now stale, revision, as a second tab
   would:

   ```bash
   curl -sS -w ' %{http_code}\n' -X PUT "$api/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a/content" \
     -H 'Content-Type: application/json' \
     -d '{"markdown":"The keeper waited for the tide.\n","baseRevision":"e3b0c44298fc1c149afbf4c8996fb924"}'
   cat "$data/The lighthouse/Chapter one.md"
   ```

   The response is a `409` problem with code `conflict`, and the file still
   holds the sentence from step 5.

7. Rename the document:

   ```bash
   curl -sS -w ' %{http_code}\n' -X PUT "$api/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a/title" \
     -H 'Content-Type: application/json' \
     -d '{"title":"Chapter 1"}'
   ls "$data/The lighthouse"
   ```

   The response is `200` with the same identifier and revision, and `ls`
   lists `Chapter 1.md`.

8. Move it to the end of the top level:

   ```bash
   curl -sS -w ' %{http_code}\n' -X PUT "$api/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a/position" \
     -H 'Content-Type: application/json' \
     -d '{"parentId":null,"beforeId":null}'
   ls "$data" "$data/The lighthouse"
   curl -sS -w ' %{http_code}\n' "$api/workspace"
   ```

   The response is `200` with `"parentId":null`. `ls` lists `Chapter 1.md`
   beside `The lighthouse`, which is now empty, and the workspace lists the
   folder, then the document.

9. Record an explicit commit of the workspace, edit the document, and then
   restore its earlier text from the commit:

   ```bash
   commit_id=$(curl -sS -X POST "$api/commits" \
     -H 'Content-Type: application/json' \
     -d '{"message":"Checkpoint Chapter 1"}' | python3 -c 'import json, sys; print(json.load(sys.stdin)["id"])')
   echo "commit_id=$commit_id"
   curl -sS -w ' %{http_code}\n' -X PUT "$api/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a/content" \
     -H 'Content-Type: application/json' \
     -d '{"markdown":"The keeper watched the harbor lights go dark.\n","baseRevision":"50a52a64cb33d03e10dc09540168aec7"}'
   new_rev=$(curl -sS "$api/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a" | python3 -c 'import json, sys; print(json.load(sys.stdin)["revision"])')
   curl -sS -w ' %{http_code}\n' "$api/commits/$commit_id/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a"
   curl -sS -w ' %{http_code}\n' -X POST "$api/commits/$commit_id/restores" \
     -H 'Content-Type: application/json' \
     -d '{"itemId":"c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a"}'
   cat "$data/Chapter 1.md"
   curl -sS -w ' %{http_code}\n' -X PUT "$api/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a/content" \
     -H 'Content-Type: application/json' \
     -d "{\"markdown\":\"Stale edit after restore.\\n\",\"baseRevision\":\"$new_rev\"}"
   ```

   The commit returns `201`, the historical document read returns `200` with
   the text from step 5 and no `revision` field, the restore returns `200`
   with a `safetySnapshotId` capturing the edited version and restores
   `Chapter 1.md` to step 5's sentence, and the final save based on the
   pre-restore revision returns `409` (`conflict`) without overwriting the
   restored text.

10. Delete the document and the folder:

    ```bash
    curl -sS -w ' %{http_code}\n' -X DELETE "$api/documents/c7e5b3a1-9d2f-4e8c-a6b4-1f3e5d7c9b2a"
    curl -sS -w ' %{http_code}\n' -X DELETE "$api/folders/3f2c8a10-6b1e-4d4a-9c55-0e7b2d9a41f3"
    ls -A "$data"
    ```

    Each deletion prints `204`, and `ls -A` lists only Writer's own
    `.writer` directory. Deleting either again returns a `404` problem.

11. Stop the service with Ctrl+C, then remove the scratch folder with
    `rm -rf ../.local/walkthrough`.

In the development container the same commands work in its terminal. From
the host, VS Code forwards port 8888, so the `curl` commands work there too,
while the data folder stays inside the container.

## Checks

The `service` phase of [tools/check](../tools/check), run from the repository
root, checks formatting, lints with warnings denied, builds, and runs every
test in the workspace with `--locked`. The tests include:

* Router tests for each documented response, run without binding a socket
  against the filesystem backend in a temporary directory, which also
  assert that a synthetic marker sent in titles, content, chat messages,
  and context documents appears in no problem response and no log line
* `writer-agent` tests of 19,000-word reading assembly, prompt loading and
  prefix-cached message layout, the Ollama provider against a local fake
  Ollama API (streaming, metrics, readiness, failures, timeouts, and TCP
  cancellation on disconnect), and the scripted provider's pacing, fault
  modes, and cancellation
* `writer-domain` tests of every workspace rule and limit, without storage
* The storage conformance suites (`conformance_tests!` and
  `agent_conformance_tests!`), run against both `FilesystemStore` and
  `SqliteStore` in temporary directories, plus backend-specific tests:
  filesystem names, outside edits, interruption recovery, and child-process
  kills; SQLite WAL/synchronous/foreign-key pragmas, edited-migration and
  newer-schema open refusals, ownership locks, orphaned streaming-turn
  recovery, transactional move/delete hooks, and cross-backend copy round
  trips
* A committed SQLite schema snapshot test comparing
  [migrations/sqlite-schema.sql](./crates/writer-storage-sql/migrations/sqlite-schema.sql)
  against `migrations/sqlite/`
* Shared error mapping tests that send a synthetic marker and assert no
  response echoes it
* Smoke tests that start `writer-server` on an unused port with temporary data
  folders on both `filesystem` and `sqlite`, verify lock contention, exercise
  the `copy` subcommand end to end, send `SIGTERM`, and require exit status 0
* An [ADR 0004](../docs/adrs/0004-api-conventions.md#enforcement) conventions
  test of the generated document
* A contract freshness test that fails when [openapi.json](./openapi.json)
  differs from the routes

After changing a route or transport type, regenerate the contract from this
folder and commit it with the change:

```bash
UPDATE_OPENAPI=1 cargo test -p writer-api --test openapi
```

After adding a SQLite migration in `writer-storage-sql`, regenerate the
committed schema snapshot from this folder and commit it with the migration:

```bash
UPDATE_SQL_SCHEMA=1 cargo test -p writer-storage-sql --test schema
```
