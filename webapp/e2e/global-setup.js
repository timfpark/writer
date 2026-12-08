// Builds writer-server once before Playwright spawns workers (unless
// WRITER_E2E_SERVER_BIN already supplies an executable binary) and records a
// unique WRITER_E2E_RUN_ID so global teardown can sweep any leftover worker
// processes or temporary data folders if a worker terminates abnormally.
import { randomUUID } from "node:crypto";
import { readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import { resolveOrBuildServerBinary } from "../scripts/e2e-server-utils.js";

function tryKill(pid, signal) {
  if (typeof pid !== "number" || !Number.isInteger(pid) || pid <= 0) return;
  try {
    process.kill(pid, signal);
  } catch {
    // Process already exited.
  }
}

function sweepRunArtifacts(runId) {
  const root = tmpdir();
  let entries;
  try {
    entries = readdirSync(root, { withFileTypes: true });
  } catch {
    return;
  }
  for (const entry of entries) {
    if (!entry.isDirectory() || !entry.name.startsWith("writer-e2e-")) {
      continue;
    }
    const dirPath = join(root, entry.name);
    const statePath = join(dirPath, ".e2e-service.json");
    let state;
    try {
      state = JSON.parse(readFileSync(statePath, "utf8"));
    } catch {
      continue;
    }
    if (state?.runId !== runId) {
      continue;
    }
    tryKill(state.servicePid, "SIGKILL");
    tryKill(state.supervisorPid, "SIGKILL");
    rmSync(dirPath, { recursive: true, force: true });
  }
}

export default async function globalSetup() {
  const runId = randomUUID();
  process.env.WRITER_E2E_RUN_ID = runId;
  process.env.WRITER_E2E_SERVER_BIN = resolveOrBuildServerBinary();

  return async () => {
    sweepRunArtifacts(runId);
  };
}
