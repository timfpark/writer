// Reads and edits files in an isolated Playwright worker's data folder, as
// another program would, for tests of where Writer keeps items and of edits
// made outside Writer. Each worker's folder is the one scripts/e2e-service.js
// creates for that worker's servicePort, laid out as ADR 0006 describes.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";

function dataDir(servicePort) {
  return join(tmpdir(), `writer-e2e-${servicePort}`);
}

function workspaceDir(servicePort) {
  return join(dataDir(servicePort), "workspace");
}

function findPath(items, itemId) {
  for (const item of items) {
    if (item.id === itemId) return [item.name];
    if (item.items) {
      const inside = findPath(item.items, itemId);
      if (inside) return [item.name, ...inside];
    }
  }
  return undefined;
}

function pathOf(workspace, itemId) {
  const index = JSON.parse(
    readFileSync(join(workspace, ".writer", "workspace.json"), "utf8"),
  );
  const path = findPath(index.items, itemId);
  if (!path) {
    throw new Error(`no item ${itemId} in ${workspace}`);
  }
  return path;
}

// The names of the directories and file that hold an item, from the
// workspace folder down, or undefined while the item is not there on disk,
// as during a move.
export function itemLocation(servicePort, itemId) {
  const workspace = workspaceDir(servicePort);
  const path = pathOf(workspace, itemId);
  return existsSync(join(workspace, ...path)) ? path : undefined;
}

export function readTextFile(filePath) {
  return readFileSync(filePath, "utf8");
}

export function writeDocumentFile(servicePort, documentId, markdown) {
  const workspace = workspaceDir(servicePort);
  writeFileSync(join(workspace, ...pathOf(workspace, documentId)), markdown);
}

// Restarts the writer-server process managed by scripts/e2e-service.js on the
// same data folder, optionally applying environment overrides (for example
// `{ WRITER_SCRIPTED_POWER: "low-battery" }`), waiting until a new process PID
// is serving /api/v1/health.
export async function restartService(servicePort, envOverrides = {}) {
  const dir = dataDir(servicePort);
  const statePath = join(dir, ".e2e-service.json");
  const envPath = join(dir, ".e2e-restart-env.json");
  const before = JSON.parse(readFileSync(statePath, "utf8"));
  writeFileSync(envPath, JSON.stringify(envOverrides));
  process.kill(before.supervisorPid, "SIGHUP");

  const deadline = Date.now() + 15_000;
  let after = before;
  while (Date.now() < deadline) {
    try {
      const current = JSON.parse(readFileSync(statePath, "utf8"));
      if (
        current.generation > before.generation &&
        current.servicePid !== before.servicePid
      ) {
        after = current;
        break;
      }
    } catch {
      // Wait while the supervisor rewrites the state file.
    }
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  if (after.generation <= before.generation) {
    throw new Error(
      `writer-server on port ${servicePort} did not restart within 15 s`,
    );
  }

  while (Date.now() < deadline) {
    try {
      const res = await fetch(`http://127.0.0.1:${servicePort}/api/v1/health`);
      if (res.ok) {
        return { previousPid: before.servicePid, pid: after.servicePid };
      }
    } catch {
      // Wait for the restarted service to bind the port.
    }
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  throw new Error(
    `restarted writer-server on port ${servicePort} did not pass /api/v1/health within 15 s`,
  );
}
