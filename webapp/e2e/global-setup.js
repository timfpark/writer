// Builds writer-server once before Playwright spawns workers (unless
// WRITER_E2E_SERVER_BIN already supplies an executable binary) and records a
// unique WRITER_E2E_RUN_ID so global teardown can sweep any leftover worker
// processes or temporary data folders if a worker terminates abnormally.
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
  accessSync,
  constants,
  readdirSync,
  readFileSync,
  rmSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const serviceDir = fileURLToPath(new URL("../../service/", import.meta.url));

function resolveOrBuildBinary() {
  const configured = process.env.WRITER_E2E_SERVER_BIN?.trim();
  if (configured) {
    const binaryPath = resolve(configured);
    try {
      accessSync(binaryPath, constants.X_OK);
    } catch (error) {
      throw new Error(
        `WRITER_E2E_SERVER_BIN must point to an executable writer-server binary: ${binaryPath} (${error instanceof Error ? error.message : String(error)})`,
        { cause: error },
      );
    }
    return binaryPath;
  }

  const targetDir = process.env.CARGO_TARGET_DIR || join(serviceDir, "target");
  const binaryName =
    process.platform === "win32" ? "writer-server.exe" : "writer-server";
  const binaryPath = join(targetDir, "debug", binaryName);

  const build = spawnSync(
    "cargo",
    ["build", "--locked", "--quiet", "-p", "writer-server"],
    { cwd: serviceDir, stdio: "inherit" },
  );
  if (build.error || build.status !== 0) {
    throw new Error(
      `could not build writer-server in ${serviceDir} (${build.error?.message ?? `exit ${build.status}`})`,
    );
  }

  try {
    accessSync(binaryPath, constants.X_OK);
  } catch (error) {
    throw new Error(
      `built writer-server binary is not executable: ${binaryPath} (${error instanceof Error ? error.message : String(error)})`,
      { cause: error },
    );
  }
  return binaryPath;
}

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
  process.env.WRITER_E2E_SERVER_BIN = resolveOrBuildBinary();

  return async () => {
    sweepRunArtifacts(runId);
  };
}
