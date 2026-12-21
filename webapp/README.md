---
title: Writer webapp
description: How to set up, run, configure, and check the Writer webapp, a React single-page writing workspace that calls the service through a generated API client
author: Tim Park
ms.date: 2026-11-22
ms.topic: overview
keywords:
  - webapp
  - react
  - vite
  - openapi
  - css modules
  - react aria
---

## Overview

The webapp is Writer's client, a React single-page application built with
Vite. It shows the writing workspace: a header bar above a navigator on the
left, the writing region in the center, and an assistant on the right. Both
side panes collapse, so the writing region can take the whole width. The
navigator shows the workspace's folders and documents as a tree, the writing
region edits the open document as formatted text that saves itself, and the
assistant holds ADR 0011's `Findings` tab and ADR 0012 and ADR 0014's persisted
`Chat` threads with `What it read` snapshots and on-demand thread export.
Coding agents start with [AGENTS.md](./AGENTS.md); the architecture is
recorded in [ADR 0003](../docs/adrs/0003-webapp-architecture.md), the API
conventions in [ADR 0004](../docs/adrs/0004-api-conventions.md), the
interface foundation in [ADR 0007](../docs/adrs/0007-webapp-interface.md), the
editor and its Markdown in [ADR 0008](../docs/adrs/0008-editor.md), and the
browser tests in [ADR 0009](../docs/adrs/0009-browser-tests.md).

| Path                                                         | Responsibility                                                              |
|--------------------------------------------------------------|-----------------------------------------------------------------------------|
| [src/main.tsx](./src/main.tsx)                               | Startup: global styles, the query client, and the router                    |
| [src/router.tsx](./src/router.tsx)                           | The typed route tree for `/`, `/documents/$documentId`, and not-found paths |
| [src/shell/](./src/shell/)                                   | The header, the side panes, keyboard shortcuts, focus, and pane preferences |
| [src/workspace/](./src/workspace/)                           | What the writing region and the side panes show                             |
| [src/editor/](./src/editor/)                                 | The editor, its schema, and the link dialog, loaded as their own chunk      |
| [src/editor/markdown/](./src/editor/markdown/)               | The Markdown bridge, its round-trip corpus, and its tests                   |
| [src/saving/](./src/saving/)                                 | Autosave, retries, conflict recovery, and unsaved text in IndexedDB         |
| [src/styles/](./src/styles/)                                 | Design tokens for both themes, global styles, and the token contrast test   |
| [src/api/client.ts](./src/api/client.ts)                     | The only module that calls the service, through openapi-fetch               |
| [src/api/sse.ts](./src/api/sse.ts)                           | ADR 0004 server-sent event parser over `openapi-fetch` streams              |
| [src/api/languages.ts](./src/api/languages.ts)               | Supported document languages (`en`, `es`) and their own names               |
| [src/api/queries.ts](./src/api/queries.ts)                   | The query client, retry policy, and query options components read through   |
| [src/api/historyQueries.ts](./src/api/historyQueries.ts)     | Lazy-loaded ADR 0015 commit history queries and restore mutations           |
| [src/api/progressQueries.ts](./src/api/progressQueries.ts)   | Lazy-loaded ADR 0015 writing progress query options                         |
| [src/api/workspaceChanges.ts](./src/api/workspaceChanges.ts) | Tree changes queued in order, and the tree with pending changes applied     |
| [src/api/workspaceTree.ts](./src/api/workspaceTree.ts)       | Pure functions that apply tree changes and nest the pre-order item list     |
| [src/api/generated/](./src/api/generated/)                   | Types generated from [service/openapi.json](../service/openapi.json)        |
| [scripts/api-check.js](./scripts/api-check.js)               | Fails when the generated types differ from the contract                     |
| [scripts/bundle-budget.js](./scripts/bundle-budget.js)       | Fails when the built JavaScript exceeds ADR 0008's bundle budget            |
| [vite.config.ts](./vite.config.ts)                           | Development server, `/api/` proxy, CSS Modules, font licenses, and Vitest   |
| [e2e/](./e2e/)                                               | Playwright browser and accessibility tests against a running service        |
| [playwright.config.ts](./playwright.config.ts)               | Browser test projects, ports, global setup, and `vite preview` server       |
| [scripts/e2e-service.js](./scripts/e2e-service.js)           | Supervises one isolated worker `writer-server` on a fresh data folder       |
| [scripts/e2e-server-utils.js](./scripts/e2e-server-utils.js) | Shared binary build/validation and loopback port checks for E2E servers     |
| [scripts/e2e-webapp.js](./scripts/e2e-webapp.js)             | Builds `dist/` if missing or stale and serves it via `vite preview`         |
| [e2e/global-setup.js](./e2e/global-setup.js)                 | Builds `writer-server` once before workers spawn and sweeps run leftovers   |
| [e2e/worker-server.js](./e2e/worker-server.js)               | Starts and tears down each worker's service and loopback HTTP proxy         |
| [e2e/outside.js](./e2e/outside.js)                           | Finds, edits, or restarts a worker's files and service outside Writer       |
| [e2e/environment.js](./e2e/environment.js)                   | CI flag, throttling, worker count, and `WRITER_E2E_TARGETS` selection       |
| [scripts/e2e-browsers.js](./scripts/e2e-browsers.js)         | Exits 2 unless every browser the tests use launches                         |

The generated types are committed. Never edit them by hand; regenerate them
as [Checks](#checks) describes. Each `Component.module.css` gets a
`Component.module.css.d.ts` declaration beside it, which the development
server, build, tests, and `npm run typecheck` write and Git ignores.

### The workspace

| Control                              | Effect                                                                              |
|--------------------------------------|-------------------------------------------------------------------------------------|
| Navigator button or `Mod+\`          | Shows or hides the navigator                                                        |
| Assistant button or `Mod+Shift+\`    | Shows or hides the assistant                                                        |
| Writing progress button              | Shows or hides writing progress over time for the workspace, folders, and documents |
| History button or `Mod+Shift+H`      | Shows or hides commit history, diffs, and restore over the page                     |
| `F6` and `Shift+F6`                  | Moves focus to the next or previous pane                                            |
| Keyboard shortcuts button or `Mod+/` | Lists every keyboard shortcut in the workspace                                      |
| Profile button                       | Opens the local writer menu with Model settings (no sign-in needed)                 |

`F6` moves focus among the panes shown beside the writing page, wrapping
around: to the tree's current row, the open document (or the writing region
when none is open), and the message box. In a pane opened over the writing
region, it moves focus to that pane's tree or message box. Closing a pane
never loses focus: hiding a docked pane that holds focus moves focus to the
document, a pane over the writing region returns focus to where it was, and
a document opened from that pane takes focus.

The navigator lists folders and documents in the service's order, indented
one level per folder with guide lines:

| Control                                    | Effect                                                             |
|--------------------------------------------|--------------------------------------------------------------------|
| New document or New folder in its toolbar  | Creates an item at the top level, starting in inline rename        |
| A folder row's hover buttons or menu       | Creates a document or folder inside it                             |
| A row's More actions button or right click | Renames, moves, deletes, or expands or collapses everything inside |
| `Shift+F10` or the `Menu` key on a row     | Opens the same menu, focused on its first command                  |
| Dragging a row or its drag handle          | Moves the item before or after a row, or into a folder             |
| Move up or Move down in a row's menu       | Swaps the item with its previous or next sibling                   |
| Move to… in a row's menu                   | Moves the item last into a folder or the top level that you choose |
| Collapse all folders                       | Collapses every folder                                             |
| Selecting a document                       | Opens it in the writing region and highlights its row              |

In the tree, the arrow keys move between rows and expand or collapse
folders, `Home` and `End` jump to the first and last row, typing finds a
title, and `Enter` opens a document or toggles a folder. On a document or an
expanded folder, `ArrowRight` and `ArrowLeft` step through the row's buttons.
`F2` renames the focused item, `Delete` deletes it, and `Alt+ArrowUp` and
`Alt+ArrowDown` move it up or down among its siblings; on Apple keyboards
without a `Delete` key, `Mod+Backspace` deletes, as in the Finder. The row
menu shows each command's key. Focus stays on a moved item, and after a
deletion it moves to the row beside the deleted one. In inline rename,
`Enter` keeps the title and `Escape` discards it. Deleting asks first and
says how many items a folder deletion removes. While dragging, a line shows
where the item will land and an outlined folder shows it will go inside;
holding over a collapsed folder expands it, the pane scrolls near its edges,
and a folder cannot be dropped inside itself. The menu's move commands reach
every place a drag can, without dragging, and the drag handle also starts a
drag from the keyboard. Changes appear at once; when
the service refuses one, the tree returns to the service's version and a
notice above it says why. Expanded folders are kept in `localStorage` under
`writer.navigator.expanded`, and opening a document by URL expands the
folders around it.

`Mod` is Command on macOS and iPadOS and Control elsewhere. In a window 75 rem
(1,200 px at the default text size) or wider, both panes dock beside the
writing region, each growing into the room the page leaves, up to 24 rem for
the navigator and 32 rem for the assistant. From 60 to 75 rem the assistant
opens over the writing region,
and below 60 rem both do, so the region keeps its width on an iPad in either
orientation. A pane over the writing region closes on `Escape`, a tap outside
it, its toggle in the header, or a change of route. Whether each docked pane is
collapsed is kept in `localStorage` under `writer.navigator.collapsed` and
`writer.assistant.collapsed`, so it survives a reload.

The [Writer quill](./public/writer.svg) appears to the left of the Navigator
button and doubles as the browser tab icon. The header's title slot shows the
open document's title, or Writer's name at
`/`, starting where the writing page's text starts whichever panes are open.
When the service cannot be reached, the writing region says so and
offers to try again.

The assistant implements [ADR 0011](../docs/adrs/0011-background-agents-ux.md)'s,
[ADR 0012](../docs/adrs/0012-pair-writing-experience.md)'s,
[ADR 0013](../docs/adrs/0013-pair-writing-agent-architecture.md)'s, and
[ADR 0014](../docs/adrs/0014-agent-conversations.md)'s `Findings` and
`Chat` tabs beneath a status bar with a global `Pause` / `Resume` control
(`Mod+Shift+P`, persisted on the service via `PUT /api/v1/pair-writer/pause`)
and OS power-state battery policy (`Auto-paused on low battery` with a
per-session `Resume anyway` override). After a typing pause (2.6 s on AC
power or 12 s on battery), changed passages carrying `documentId` and
`blockKind` are streamed through `POST /api/v1/documents/{documentId}/reviews`
and active findings appear as subtle hairline underlines on the writing
surface (solid neutral for prose agents, dotted accent for open questions)
within ADR 0011's density caps (at most 3 per scene and 6 per document), never
while typing. Reopening a document restores active findings from
`GET /api/v1/documents/{documentId}/findings` without a model call,
reattaching each strictly where its exact verbatim quote still appears
(preferring the matching `contentHash` when a quote repeats), dropping and
deleting findings whose quotes changed outside Writer, and keeping persisted
dismissals (`POST /api/v1/documents/{documentId}/dismissals`) off unchanged
text across reloads. Typing in another paragraph lets an in-flight review
finish and holds its underlines until the next pause; typing inside the
reviewed paragraph cancels it, and sending a chat message stops background
review until the reply ends. Editing inside an underlined passage drops its
underline and marks its card `Passage changed` with only `Dismiss` until the
next pause review replaces it; deleting the passage removes the finding
quietly (`DELETE /api/v1/findings/{findingId}`) with a polite announcement.
Workspace-wide `findingsUpdated`, `pauseChanged`, `powerChanged`,
`threadActivity`, and `modelsChanged` events arrive over
`GET /api/v1/pair-writer/events` with REST resync on load and reconnect.

| Control                      | Effect                                                                        |
|------------------------------|-------------------------------------------------------------------------------|
| `Mod+Shift+P` or Pause       | Pauses or resumes background review while keeping `Chat` available            |
| Model settings button        | Opens the model settings dialog to choose pulled local models per mode        |
| `F8` and `Shift+F8`          | Moves the caret to the next or previous finding and announces its note        |
| Clicking a passage underline | Opens the assistant to `Findings` and highlights that finding's card          |
| `Discuss in Chat` / `Answer` | Opens or resumes that finding's pinned thread in `Chat` focused on the box    |
| `Dismiss`                    | Removes the finding and keeps that agent off the same exact text until edited |

The `Findings` tab lists findings in reading order with category filters
(`All`, `Prose`, `Continuity`, `Questions`, `Chapter`, `Rules`) and a collapsed
`What it read` disclosure whose document source reopens read-only in the
writing region. While the assistant is collapsed, its header toggle shows the
active findings count badge and pulses its single dot while a review runs or a
reply streams, staying lit while a finished reply is unread.

In the `Chat` tab, threads belong to the document open when they started,
persist in the service across reloads and restarts, and reopen when you return
to their document. From a thread, the `Chats` back button steps up to a
cursor-paginated full-pane `Chats` list ordered by last activity under `This
document` and `All chats`, with `New chat` at the top, on-demand thread
`Export` (Markdown or JSON with snapshots) in the thread header, and
inline-confirmed permanent deletion in both the thread header and the list.
Deleting a document keeps its threads marked under `All chats` with `View text
then` until you delete them.
Above the message box, the composer shows what the next turn reads (the open
document whole up to 19,000 words, or around the selection or cursor past
that), a selection chip mirroring the editor's selection (kept highlighted
while `Chat` has focus, with `×` to ignore it for the next message), and
`+ Context` to add other documents up to the limit. `Enter` or the Send button
sends, `Shift+Enter` starts a new line, and `Stop` appears immediately while a
reply streams. Exact quotes of the current text link to their passage in the
editor, and `What it read` reopens each document source read-only in the
writing region (`Back to current draft` or `Escape` returns). When the open
document changes since a thread's last turn, `Document edited since this chat`
offers `View text then`, and sending adds `Continuing against the current
draft`. When the service has no pair writer configured, the pane names what is
missing, hides `Pause`, points to `service/README.md`, keeps any typed message,
and clears the notice without a reload once the service reports ready.

### Writing

The writing region edits the open document in Newsreader on a centered page,
hiding the Markdown it is stored as. Typing Markdown, such as `##` and a space or
`**bold**`, formats as it goes, and `Backspace` straight after undoes the
formatting. While the caret is in or beside formatted text, the Markdown
markers around that text, such as `*`, `**`, or a link's `[` and
`](address)`, show in a muted color and hide again when the caret leaves. Each
marker has a caret stop on either side, and text typed on its inner side is
formatted while text on its outer side is not. Formatting never continues
onto a new line.
Markdown outside the
[supported subset](../docs/adrs/0008-editor.md#supported-markdown), such as a
table or front matter, shows as source in a dashed frame and is saved exactly
as it was.

| Control                           | Effect                                                                    |
|-----------------------------------|---------------------------------------------------------------------------|
| The title in the header           | Edits it in place; `Enter` or leaving the field renames                   |
| The language picker in the header | Sets the document's language (`en` or `es`) on the surface and in storage |
| `Enter`                           | Starts a new line in a paragraph; twice, starts a new paragraph           |
| `Shift+Enter`                     | Starts a new line anywhere but a heading, including in a list item        |
| `ArrowLeft` and `ArrowRight`      | Step across a shown marker, one side at a time                            |
| `Backspace` or `Delete`           | Into a shown marker, removes that formatting and keeps the text           |
| `Mod+S`                           | Saves at once instead of opening the browser's save dialog                |
| `Mod+K`                           | Adds, changes, or removes the link at the caret or selection              |
| `Mod+B`, `Mod+I`, and `Mod+E`     | Strong emphasis, emphasis, and code                                       |
| `Mod+Z`, `Mod+Shift+Z`, `Mod+Y`   | Undo and redo, kept per open document until it closes                     |
| `Tab` and `Shift+Tab`             | Nest and unnest a list item; elsewhere, move focus out                    |

Every change saves itself a second after typing pauses, and at least every
five seconds while it continues, and again on leaving the document, leaving
the writing surface, hiding the tab, or closing it. Beside the title, the
header shows a green Saved badge with a check, or says Saving, Retrying while
the service is unreachable,
Conflict, or Not saved when the service refuses the text, such as a document
over 1 MiB. Until the service acknowledges text, it is also kept in the
browser's IndexedDB database `writer`, so a reload or a closed tab loses
nothing; the next page saves it. When a document changed elsewhere, such as
its file in another editor, Writer keeps that version as a copy titled with
`(saved elsewhere)` beside it, saves the writer's text to the original, and
says so in a notice above the page.

### History

Opening History from the header button or with `Mod+Shift+H` shows ADR 0015's
commit history over the writing region while keeping the live document editor
mounted underneath (`Back to document` or `Escape` returns without losing
unsaved edits or undo history). The header button carries an indicator dot
whenever the working state differs from the latest explicit commit or when an
automatic snapshot failed.

Inside History, writers can record an explicit commit with an optional message
(flushing pending autosaves first), filter commits to the whole workspace or
the currently open document, page backward through history with `Load older
commits`, expand collapsed automatic snapshot groups (or show all snapshots
inline), inspect any commit's folder and document tree and read its documents
read-only, compare a document between two commits or between a commit and the
working state with inline word highlights, and restore one document, a deleted
folder, or the whole workspace after confirmation. Before every restore, the
webapp flushes pending edits so the service's pre-restore safety snapshot
captures them, and any open tab holding unacknowledged edits recovers through
ADR 0005's revision-checked conflict flow without discarding text.

### Dependencies and typefaces

| Package                                                                                                                                             | Purpose                                               |
|-----------------------------------------------------------------------------------------------------------------------------------------------------|-------------------------------------------------------|
| `react-aria-components`                                                                                                                             | Buttons, menus, popovers, overlays, and tooltips      |
| `@tanstack/react-router`                                                                                                                            | Routes and typed links                                |
| `@tanstack/react-query`                                                                                                                             | Server-state cache and retries                        |
| `idb`                                                                                                                                               | IndexedDB access for unsaved text                     |
| `@tiptap/core`, `@tiptap/pm`, `@tiptap/react`, `@tiptap/starter-kit`, and the `@tiptap/extension-*` bold, italic, code, and heading marks and nodes | The editor, on ProseMirror                            |
| `mdast-util-from-markdown` and the `micromark-extension-*` and `mdast-util-*` GFM and front matter extensions                                       | Reading Markdown with source positions for the bridge |
| `@types/mdast` (development)                                                                                                                        | Syntax tree types                                     |
| `lucide-react`                                                                                                                                      | Icons                                                 |
| `@fontsource-variable/newsreader` and `@fontsource-variable/inter`                                                                                  | The self-hosted writing and interface typefaces       |
| `vite-css-modules` (development)                                                                                                                    | Typed CSS Module declarations                         |
| `@playwright/test` and `@axe-core/playwright` (development)                                                                                         | Browser tests and their accessibility checks          |

Writing is set in Newsreader, by Production Type, and the interface in Inter,
by Rasmus Andersson, both under the SIL Open Font License 1.1. The build
copies their font files into `dist/assets/` and emits each license beside
them as `inter-LICENSE.txt` and `newsreader-LICENSE.txt`, so the webapp
requests nothing from another origin. Colors follow the operating system's
light or dark preference.

## Setup

Install Node.js 26.13.1, the version [package.json](./package.json) pins in
`engines`, for example with `nvm install 26.13.1`. The
[development container](../.devcontainer/devcontainer.json) already carries
it. Then install dependencies from this folder:

```bash
npm ci
```

[.npmrc](./.npmrc) sends every install through the
`https://packagefeedproxy.microsoft.io/npm/` registry proxy, refuses other
Node.js versions, and runs no package install scripts. To confirm the proxy,
run `npm config get registry` here.

## Run the webapp

The page needs the service. To try ADR 0012's Chat tab against the
deterministic scripted pair writer, start the service with
`WRITER_PAIR_WRITER=scripted` in one terminal, as the
[service guide](../service/README.md#run-with-the-scripted-pair-writer)
describes:

```bash
cd service
WRITER_PAIR_WRITER=scripted cargo run -p writer-server
```

Leaving `WRITER_PAIR_WRITER` unset starts the service without a pair writer so
you can verify the setup notice while writing and saving work normally.

Then start the development server from this folder in another terminal:

```bash
npm run dev
```

Open `http://localhost:5180`. The workspace opens with no document; if the
service does not answer, the writing region reads `Writer can't reach the
service`. Start the service and choose Try again. The development server listens only on
`127.0.0.1:5180` and exits if the port is taken rather than choosing another;
stop the other program, or for a one-off run on the host pass another port,
such as `npm run dev -- --port 5181`. The server forwards every request under
`/api/` to the service at `http://127.0.0.1:8888` without changing the path,
so the browser talks to one origin and the service needs no cross-origin
configuration.

In VS Code's development container, port 5180 is forwarded, so the same
address works in a browser on the host. The Dev Container CLI does not forward
ports; check the page's request inside the container instead:

```bash
devcontainer exec --workspace-folder . curl http://127.0.0.1:5180/api/v1/health
```

## Configuration

The development server reads settings from its environment or from a
`webapp/.env` file, which Git ignores. [.env.example](./.env.example) lists
every setting. None of them reaches the browser bundle.

| Variable               | Default | Effect                                                                   |
|------------------------|---------|--------------------------------------------------------------------------|
| `WRITER_SERVICE_PORT`  | `8888`  | Loopback port, from 1 to 65535, that `/api/` is proxied to               |
| `WRITER_ALLOWED_HOSTS` | (empty) | Comma-separated hostnames added to Vite's `server.allowedHosts` check    |

When the service runs on another port, point the proxy at it:

```bash
WRITER_SERVICE_PORT=8889 npm run dev
```

## Checks

The `webapp` phase of [tools/check](../tools/check), run from the repository
root after the `service` phase, runs these commands in this folder:

| Command                | Checks                                                                                       |
|------------------------|----------------------------------------------------------------------------------------------|
| `npm ci`               | Installs locked dependencies when `CI` is set or the platform and lockfile stamp changed     |
| `npm run api:check`    | The generated client matches `service/openapi.json`                                          |
| `npm run format:check` | Prettier formatting, except Markdown and generated files                                     |
| `npm run lint`         | Oxlint with type-aware rules and warnings denied                                             |
| `npm run typecheck`    | Regenerates CSS Module declarations, then runs `tsc` over everything                         |
| `npm run test`         | Vitest component and token contrast tests in jsdom, with no network access                   |
| `npm run build`        | A production build in `dist/`, with the fonts and their licenses                             |
| `npm run budget`       | The built editor chunk and an open document's JavaScript within ADR 0008's budget            |

After the service's contract changes, regenerate the client from this folder
and commit it with the contract:

```bash
npm run api:generate
```

Until you do, `npm run api:check` and `tools/check` fail with a message naming
`webapp/src/api/generated/schema.d.ts`. Fix formatting with `npm run format`.

### Browser tests

The `browser` phase of `tools/check`, after the `webapp` phase, runs
Playwright tests from [e2e/](./e2e/) in real browsers, as
[ADR 0009](../docs/adrs/0009-browser-tests.md) decides:

| Command                | Checks                                                                 |
|------------------------|------------------------------------------------------------------------|
| `npm run e2e:browsers` | Chromium and WebKit launch; exits 2, naming the fix, if one cannot     |
| `npm run e2e`          | Every browser test, with WCAG 2.2 AA checks by axe-core in both themes |

Each run builds `writer-server` once upfront in
[e2e/global-setup.js](./e2e/global-setup.js) (unless `WRITER_E2E_SERVER_BIN`
supplies a pre-built executable binary) and serves the built `dist/` bundle
once on `127.0.0.1:5198` via `vite preview` through
[scripts/e2e-webapp.js](./scripts/e2e-webapp.js) (rebuilding `dist/`
automatically when missing or stale). Each Playwright worker `N` starts its
own isolated `writer-server` with `WRITER_PAIR_WRITER=scripted` (with fast
scripted pacing and `WRITER_SCRIPTED_PAUSE_WINDOW_MS=500`) on loopback port
`8898 + N`, with its own empty temporary data folder `writer-e2e-<port>` that
it removes on worker teardown, plus a worker-local loopback HTTP proxy on
`5199 + N` that serves static assets from `5198` and proxies `/api/` to that
worker's service. It needs neither `npm run dev` nor a running service, and
leaves those on `8888` and `5180` alone; it fails if any assigned test port is
taken. A test fails if the page requests any origin other than its worker
proxy's origin, so runs need no network. Override the worker count (default
`Math.min(8, Math.max(1, Math.floor(availableParallelism() / 2)))`) with
`WRITER_E2E_WORKERS`.

Every test runs in four device families: Chromium and WebKit at a desktop
size, and WebKit with touch on an iPad in portrait and landscape. Firefox is
not a supported browser, so no project runs it. `persistence` restarts the
service in place to verify durable disk state, and `responsiveness` types into
a synthetic 1 MiB document with the CPU throttled 4× in desktop Chromium after
the other projects finish, because its timings need an otherwise idle machine
and throttling needs the Chrome DevTools Protocol. In CI, where `CI` is set
and runners are no particular hardware, it runs unthrottled against the same
targets and ADR 0008's unthrottled 33 ms for keystrokes. Each test may take
30 seconds, or 60 in CI, whose runners vary in speed from run to run. To run
one browser family or target group without pulling in sibling families through
project dependencies, set `WRITER_E2E_TARGETS` (comma-separated values from
`chromium`, `webkit`, `ipad-portrait`, `ipad-landscape`, `persistence`,
`responsiveness`, or `all`). To run one project, one file, or tests by title,
pass Playwright's options after `--`:

```bash
WRITER_E2E_TARGETS=ipad-portrait npm run e2e
npm run e2e -- --project=ipad-portrait
npm run e2e -- e2e/shell.spec.ts -g "collapses"
```

A failed test keeps a trace in `test-results/`, which Git ignores; open it
with `npx playwright show-trace <path to trace.zip>`.

Browser tests drive the navigator, the panes, and the shortcut reference
from the keyboard alone, and check each state they reach with axe-core.

The development container carries the browsers. On a host, install the
browsers for the locked Playwright release once, and again after it changes:

```bash
npx playwright install chromium webkit
```

On Linux, add `--with-deps` to install the system libraries they need, which
uses `sudo`.

The build prints Vite's advisory warning that the JavaScript chunk exceeds
500 KB minified; it fails nothing, and
[ADR 0008](../docs/adrs/0008-editor.md#bundle-budget) sets the budget the
webapp is held to.

### Screen reader check

Automated rules cannot hear what a screen reader announces, so check the
workspace by hand with VoiceOver and Safari on macOS before merging a change
to the shell, the navigator, the editor, or a dialog. With NVDA and Chrome on
Windows at hand, repeat it there. Use a workspace of synthetic folders and
documents, never a real manuscript.

1. Open a document and turn on VoiceOver with `Cmd+F5`. In the rotor
   (`VO+U`), the landmarks list the banner, the Navigator navigation, the
   main region, and the Assistant complementary region.
2. Press `F6` repeatedly. VoiceOver reads the open document's row in the
   tree with its level, position, and selected state, then the document as an
   edit text named by its title, then the Message the assistant box.
3. In the tree, the arrow keys read each row's title, level, and whether a
   folder is expanded or collapsed; typing part of a title moves to that row.
4. `F2` reads the Title field holding the old title, and after `Enter` the
   renamed row is read again.
5. `Shift+F10` reads the row's actions menu, and each command is read with
   its key as its description, such as Move up with Option Up Arrow.
6. `Delete` reads the alert dialog's question and what the deletion removes;
   `Escape` returns to the row and reads it.
7. `Alt+ArrowDown` moves the row, which stays focused and is read in its new
   position.
8. `Mod+/` reads the Keyboard shortcuts dialog, whose groups the rotor lists
   as headings.
9. Typing in the document reads what you type, and `Tab` outside a list
   leaves the document for the next control.

Note in the pull request which screen reader and browser you used and
anything read wrongly, and fix it or record it in the
[backlog](../docs/backlog/README.md).
