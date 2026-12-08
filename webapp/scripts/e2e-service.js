// Runs one isolated writer-server instance for a Playwright worker (or
// standalone run) with WRITER_PORT set. Each instance gets a new, empty data
// folder named after its port, removed when the service stops, so workers
// never share or keep a workspace. e2e/outside.js can edit a document's file
// in that folder as another program would or send SIGHUP to restart
// writer-server in place on the same data folder.
import { spawn, spawnSync } from "node:child_process";
import {
  accessSync,
  constants,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const rawPort = process.env.WRITER_PORT ?? "";
const port = Number(rawPort);
if (!/^\d+$/.test(rawPort) || port < 1 || port > 65535) {
  console.error(
    `e2e-service: WRITER_PORT must be a port from 1 to 65535, got '${rawPort}'`,
  );
  process.exit(2);
}

const serviceDir = fileURLToPath(new URL("../../service/", import.meta.url));
const dataDir = join(tmpdir(), `writer-e2e-${port}`);
const stateFile = join(dataDir, ".e2e-service.json");
const restartEnvFile = join(dataDir, ".e2e-restart-env.json");
const runId = process.env.WRITER_E2E_RUN_ID?.trim() || null;
rmSync(dataDir, { recursive: true, force: true });
mkdirSync(dataDir, { recursive: true });

function removeDataDir() {
  rmSync(dataDir, { recursive: true, force: true });
}

const targetDir = process.env.CARGO_TARGET_DIR || join(serviceDir, "target");
const binaryName =
  process.platform === "win32" ? "writer-server.exe" : "writer-server";
const configuredBinary = process.env.WRITER_E2E_SERVER_BIN?.trim();

let binaryPath;
if (configuredBinary) {
  binaryPath = resolve(configuredBinary);
  try {
    accessSync(binaryPath, constants.X_OK);
  } catch (error) {
    console.error(
      `e2e-service: WRITER_E2E_SERVER_BIN must point to an executable writer-server binary: ${binaryPath} (${error instanceof Error ? error.message : String(error)})`,
    );
    removeDataDir();
    process.exit(2);
  }
} else {
  binaryPath = join(targetDir, "debug", binaryName);
  // Build once upfront so in-place restarts spawn the binary directly in ~20 ms.
  const build = spawnSync(
    "cargo",
    ["build", "--locked", "--quiet", "-p", "writer-server"],
    { cwd: serviceDir, stdio: "inherit" },
  );
  if (build.error || build.status !== 0) {
    console.error(
      `e2e-service: could not build writer-server in ${serviceDir} (${build.error?.message ?? `exit ${build.status}`})`,
    );
    removeDataDir();
    process.exit(2);
  }
}

const serviceEnv = {
  ...process.env,
  WRITER_DATA_DIR: dataDir,
  WRITER_SNAPSHOT_IDLE_SECONDS: process.env.WRITER_SNAPSHOT_IDLE_SECONDS ?? "0",
  WRITER_SNAPSHOT_MAX_SECONDS: process.env.WRITER_SNAPSHOT_MAX_SECONDS ?? "0",
  WRITER_PAIR_WRITER: process.env.WRITER_PAIR_WRITER ?? "scripted",
  WRITER_SCRIPTED_FIRST_TOKEN_MS:
    process.env.WRITER_SCRIPTED_FIRST_TOKEN_MS ?? "5",
  WRITER_SCRIPTED_MS_PER_1000_WORDS:
    process.env.WRITER_SCRIPTED_MS_PER_1000_WORDS ?? "0",
  WRITER_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS:
    process.env.WRITER_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS ?? "5",
  WRITER_SCRIPTED_TOKENS_PER_SEC:
    process.env.WRITER_SCRIPTED_TOKENS_PER_SEC ?? "0",
  WRITER_SCRIPTED_REVIEW_MS: process.env.WRITER_SCRIPTED_REVIEW_MS ?? "5",
  WRITER_SCRIPTED_PAUSE_WINDOW_MS:
    process.env.WRITER_SCRIPTED_PAUSE_WINDOW_MS ?? "500",
};

let child = null;
let generation = 0;
let restarting = false;
let shuttingDown = false;

function readRestartEnvOverrides() {
  if (!existsSync(restartEnvFile)) return {};
  try {
    const parsed = JSON.parse(readFileSync(restartEnvFile, "utf8"));
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      return parsed;
    }
  } catch {
    // Ignore unreadable override file.
  }
  return {};
}

function startChild() {
  generation += 1;
  const childEnv = { ...serviceEnv, ...readRestartEnvOverrides() };
  const current = existsSync(binaryPath)
    ? spawn(binaryPath, [], {
        cwd: serviceDir,
        stdio: "inherit",
        env: childEnv,
      })
    : spawn("cargo", ["run", "--locked", "--quiet", "-p", "writer-server"], {
        cwd: serviceDir,
        stdio: "inherit",
        env: childEnv,
      });
  child = current;
  writeFileSync(
    stateFile,
    JSON.stringify({
      supervisorPid: process.pid,
      servicePid: current.pid,
      generation,
      runId,
    }),
  );

  current.on("error", (error) => {
    console.error(
      `e2e-service: could not run writer-server in ${serviceDir} (${error.message})`,
    );
    removeDataDir();
    process.exit(2);
  });

  current.on("exit", (code) => {
    if (restarting && !shuttingDown) {
      restarting = false;
      startChild();
      return;
    }
    removeDataDir();
    process.exit(shuttingDown ? 0 : (code ?? 1));
  });
}

process.on("SIGHUP", () => {
  if (shuttingDown || restarting || !child) return;
  restarting = true;
  child.kill("SIGTERM");
});

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => {
    if (shuttingDown) return;
    shuttingDown = true;
    if (child) {
      const target = child;
      target.kill(signal);
      setTimeout(() => {
        try {
          target.kill("SIGKILL");
        } catch {
          // Child already exited.
        }
        removeDataDir();
        process.exit(0);
      }, 5_000).unref();
    } else {
      removeDataDir();
      process.exit(0);
    }
  });
}

startChild();
