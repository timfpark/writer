// Serves the built production webapp bundle (webapp/dist/) via `vite preview`
// for a browser test run, building dist/ automatically first if it is missing
// or older than webapp build inputs. Proxies /api/ to WRITER_SERVICE_PORT via
// preview.proxy in webapp/vite.config.ts.
import { spawn, spawnSync } from "node:child_process";
import { existsSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const webappDir = fileURLToPath(new URL("../", import.meta.url));
const viteBin = join(webappDir, "node_modules", "vite", "bin", "vite.js");
const distIndex = join(webappDir, "dist", "index.html");
const distManifest = join(webappDir, "dist", ".vite", "manifest.json");

const rawPort = process.env.WRITER_WEBAPP_PORT ?? "5198";
const port = Number(rawPort);
if (!/^\d+$/.test(rawPort) || port < 1 || port > 65535) {
  console.error(
    `e2e-webapp: WRITER_WEBAPP_PORT must be a port from 1 to 65535, got '${rawPort}'`,
  );
  process.exit(2);
}

if (!existsSync(viteBin)) {
  console.error(
    `e2e-webapp: prerequisite missing: ${viteBin}; run npm ci in webapp/`,
  );
  process.exit(2);
}

const topLevelInputs = [
  "index.html",
  "vite.config.ts",
  "tsconfig.json",
  "package.json",
  "package-lock.json",
];

function isIgnoredSourceFile(name) {
  return (
    name.endsWith(".module.css.d.ts") ||
    name.endsWith(".test.ts") ||
    name.endsWith(".test.tsx")
  );
}

function hasNewerInputInDir(dirPath, cutoffMs) {
  let dirStat;
  try {
    dirStat = statSync(dirPath);
  } catch {
    return false;
  }
  if (dirStat.mtimeMs > cutoffMs) {
    return true;
  }
  for (const entry of readdirSync(dirPath, { withFileTypes: true })) {
    const fullPath = join(dirPath, entry.name);
    if (entry.isDirectory()) {
      if (hasNewerInputInDir(fullPath, cutoffMs)) return true;
    } else if (!isIgnoredSourceFile(entry.name)) {
      if (statSync(fullPath).mtimeMs > cutoffMs) return true;
    }
  }
  return false;
}

function distIsFresh() {
  if (!existsSync(distIndex) || !existsSync(distManifest)) {
    return false;
  }
  const builtAt = statSync(distManifest).mtimeMs;
  for (const relPath of topLevelInputs) {
    const fullPath = join(webappDir, relPath);
    if (existsSync(fullPath) && statSync(fullPath).mtimeMs > builtAt) {
      return false;
    }
  }
  if (hasNewerInputInDir(join(webappDir, "src"), builtAt)) {
    return false;
  }
  if (hasNewerInputInDir(join(webappDir, "public"), builtAt)) {
    return false;
  }
  return true;
}

if (!distIsFresh()) {
  const build = spawnSync(process.execPath, [viteBin, "build"], {
    cwd: webappDir,
    stdio: "inherit",
    env: process.env,
  });
  if (build.error || build.status !== 0) {
    console.error(
      `e2e-webapp: failed to build webapp/dist/ (${build.error?.message ?? `exit ${build.status}`})`,
    );
    process.exit(1);
  }
}

let shuttingDown = false;
const child = spawn(
  process.execPath,
  [
    viteBin,
    "preview",
    "--host",
    "127.0.0.1",
    "--port",
    String(port),
    "--strictPort",
  ],
  {
    cwd: webappDir,
    stdio: "inherit",
    env: process.env,
  },
);

child.on("error", (error) => {
  console.error(
    `e2e-webapp: could not start vite preview in ${webappDir} (${error.message})`,
  );
  process.exit(2);
});

child.on("exit", (code, signal) => {
  if (shuttingDown && signal) {
    process.exit(0);
  }
  process.exit(code ?? 1);
});

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => {
    shuttingDown = true;
    child.kill(signal);
  });
}
