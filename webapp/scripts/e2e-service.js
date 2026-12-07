// Runs the service for one browser test run, which playwright.config.ts starts
// with WRITER_PORT set. Each run gets a new, empty data folder, removed when
// the service stops, so runs never share or keep a workspace. The folder is
// named after the port, so e2e/outside.js can edit a document's file the way
// another program would or send SIGHUP to restart writer-server in place on
// the same data folder.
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

const serviceDir = fileURLToPath(new URL("../../service/", import.meta.url));
const dataDir = join(tmpdir(), `writer-e2e-${process.env.WRITER_PORT}`);
const stateFile = join(dataDir, ".e2e-service.json");
const restartEnvFile = join(dataDir, ".e2e-restart-env.json");
rmSync(dataDir, { recursive: true, force: true });
mkdirSync(dataDir, { recursive: true });

function removeDataDir() {
  rmSync(dataDir, { recursive: true, force: true });
}

const targetDir = process.env.CARGO_TARGET_DIR || join(serviceDir, "target");
const binaryName =
  process.platform === "win32" ? "writer-server.exe" : "writer-server";
const configuredBinary = process.env.WRITER_E2E_SERVER_BIN?.trim();
const skipBuild = process.env.WRITER_E2E_SKIP_BUILD === "1";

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
  const canReuseBuiltBinary = skipBuild && existsSync(binaryPath);
  if (!canReuseBuiltBinary) {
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
}

const serviceEnv = {
  ...process.env,
  WRITER_DATA_DIR: dataDir,
  WRITER_SNAPSHOT_IDLE_SECONDS: process.env.WRITER_SNAPSHOT_IDLE_SECONDS ?? "0",
  WRITER_SNAPSHOT_MAX_SECONDS: process.env.WRITER_SNAPSHOT_MAX_SECONDS ?? "0",
  WRITER_PAIR_WRITER: process.env.WRITER_PAIR_WRITER ?? "scripted",
  WRITER_SCRIPTED_FIRST_TOKEN_MS:
    process.env.WRITER_SCRIPTED_FIRST_TOKEN_MS ?? "120",
  WRITER_SCRIPTED_MS_PER_1000_WORDS:
    process.env.WRITER_SCRIPTED_MS_PER_1000_WORDS ?? "0",
  WRITER_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS:
    process.env.WRITER_SCRIPTED_FOLLOWUP_FIRST_TOKEN_MS ?? "40",
  WRITER_SCRIPTED_TOKENS_PER_SEC:
    process.env.WRITER_SCRIPTED_TOKENS_PER_SEC ?? "60",
  WRITER_SCRIPTED_REVIEW_MS: process.env.WRITER_SCRIPTED_REVIEW_MS ?? "120",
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
    process.exit(code ?? 1);
  });
}

process.on("SIGHUP", () => {
  if (shuttingDown || restarting || !child) return;
  restarting = true;
  child.kill("SIGTERM");
});

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => {
    shuttingDown = true;
    if (child) child.kill(signal);
    else {
      removeDataDir();
      process.exit(0);
    }
  });
}

startChild();
