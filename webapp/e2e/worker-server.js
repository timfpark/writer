// Starts an isolated writer-server supervisor and a lightweight loopback HTTP
// proxy for a single Playwright worker. Static webapp assets are proxied from
// the shared vite preview server (previewPort) while /api/ requests are routed
// to this worker's dedicated writer-server (servicePort), keeping all browser
// traffic on the worker's single origin (http://127.0.0.1:${webappPort}).
import { spawn } from "node:child_process";
import { readFileSync, rmSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";
import { assertPortAvailable } from "../scripts/e2e-server-utils.js";

const serviceScript = fileURLToPath(
  new URL("../scripts/e2e-service.js", import.meta.url),
);

const activeServices = new Set();
let exitHookRegistered = false;

function tryKill(pid, signal) {
  if (typeof pid !== "number" || !Number.isInteger(pid) || pid <= 0) return;
  try {
    process.kill(pid, signal);
  } catch {
    // Process already exited.
  }
}

function isProcessAlive(pid) {
  if (typeof pid !== "number" || !Number.isInteger(pid) || pid <= 0) {
    return false;
  }
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (
      error &&
      typeof error === "object" &&
      "code" in error &&
      error.code === "EPERM"
    );
  }
}

function readRecordedState(dataDir) {
  try {
    const parsed = JSON.parse(
      readFileSync(join(dataDir, ".e2e-service.json"), "utf8"),
    );
    return {
      supervisorPid: parsed?.supervisorPid,
      servicePid: parsed?.servicePid,
      runId: parsed?.runId ?? null,
    };
  } catch {
    return { supervisorPid: undefined, servicePid: undefined, runId: null };
  }
}

function ensureExitHook() {
  if (exitHookRegistered) return;
  exitHookRegistered = true;
  process.on("exit", () => {
    for (const entry of activeServices) {
      tryKill(entry.child.pid, "SIGTERM");
    }
  });
}

function formatBuffer(outputBuffer) {
  return outputBuffer.map((chunk) => chunk.text).join("");
}

async function waitForHealth(
  servicePort,
  dataDir,
  child,
  expectedRunId,
  outputBuffer,
  timeoutMs,
) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (child.exitCode !== null || child.signalCode !== null) {
      throw new Error(
        `worker writer-server on port ${servicePort} exited early (code=${child.exitCode}, signal=${child.signalCode})\n${formatBuffer(outputBuffer)}`,
      );
    }
    const state = readRecordedState(dataDir);
    const ownsState =
      state.supervisorPid === child.pid &&
      typeof state.servicePid === "number" &&
      Number.isInteger(state.servicePid) &&
      state.servicePid > 0 &&
      (expectedRunId === null || state.runId === expectedRunId) &&
      isProcessAlive(state.servicePid);
    if (ownsState) {
      try {
        const res = await fetch(
          `http://127.0.0.1:${servicePort}/api/v1/health`,
        );
        if (res.ok) {
          const body = await res.json().catch(() => null);
          if (body && typeof body === "object" && body.status === "ok") {
            // Re-verify after a short tick so a supervisor exiting right as
            // another process answered cannot pass startup.
            await new Promise((resolve) => setTimeout(resolve, 25));
            const confirmed = readRecordedState(dataDir);
            if (
              child.exitCode === null &&
              child.signalCode === null &&
              confirmed.supervisorPid === child.pid &&
              confirmed.servicePid === state.servicePid &&
              isProcessAlive(confirmed.servicePid)
            ) {
              return;
            }
          }
        }
      } catch {
        // Wait for writer-server to bind the loopback port.
      }
    }
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(
    `worker writer-server on port ${servicePort} did not pass /api/v1/health within ${timeoutMs} ms\n${formatBuffer(outputBuffer)}`,
  );
}

async function stopSupervisor(child, dataDir) {
  if (child.exitCode === null && child.signalCode === null) {
    const exited = new Promise((resolve) => {
      child.once("exit", () => resolve());
    });
    child.kill("SIGTERM");
    let timer;
    const timedOut = await Promise.race([
      exited.then(() => false),
      new Promise((resolve) => {
        timer = setTimeout(() => resolve(true), 5_000);
      }),
    ]);
    if (timer) clearTimeout(timer);
    if (timedOut) {
      const { servicePid } = readRecordedState(dataDir);
      tryKill(servicePid, "SIGKILL");
      tryKill(child.pid, "SIGKILL");
      await Promise.race([
        exited,
        new Promise((resolve) => setTimeout(resolve, 1_000)),
      ]);
    }
  }
  rmSync(dataDir, { recursive: true, force: true });
}

function createWorkerProxy(webappPort, servicePort, previewPort) {
  const previewAgent = new http.Agent({ keepAlive: true });
  const server = http.createServer((req, res) => {
    const reqUrl = req.url ?? "/";
    const isApi = reqUrl === "/api" || reqUrl.startsWith("/api/");
    const targetPort = isApi ? servicePort : previewPort;
    const headers = { ...req.headers, host: `127.0.0.1:${targetPort}` };
    if (isApi) {
      // Avoid idle keep-alive sockets to writer-server so in-place restarts
      // and worker teardown shut down immediately without draining idle peers.
      headers.connection = "close";
    }
    const proxyReq = http.request(
      {
        hostname: "127.0.0.1",
        port: targetPort,
        method: req.method,
        path: reqUrl,
        headers,
        agent: isApi ? false : previewAgent,
      },
      (proxyRes) => {
        res.writeHead(proxyRes.statusCode ?? 502, proxyRes.headers);
        res.flushHeaders();
        proxyRes.pipe(res);
      },
    );
    proxyReq.setTimeout(0);
    proxyReq.on("error", () => {
      if (!res.headersSent) {
        res.writeHead(502, { "content-type": "text/plain" });
        res.end("Bad Gateway");
      } else if (!res.writableEnded) {
        res.end();
      }
    });
    res.on("close", () => {
      if (!res.writableEnded) {
        proxyReq.destroy();
      }
    });
    req.on("error", () => {
      proxyReq.destroy();
    });
    req.pipe(proxyReq);
  });
  // Long-lived SSE streams (/api/v1/pair-writer/events) must not time out.
  server.requestTimeout = 0;

  return new Promise((resolve, reject) => {
    server.once("error", (error) => {
      previewAgent.destroy();
      reject(
        new Error(
          `worker proxy could not listen on 127.0.0.1:${webappPort} (${error.message})`,
        ),
      );
    });
    server.listen(webappPort, "127.0.0.1", () => {
      resolve({
        close: () =>
          new Promise((done) => {
            previewAgent.destroy();
            server.closeAllConnections();
            server.close(() => done());
          }),
      });
    });
  });
}

export async function startWorkerServer({
  servicePort,
  webappPort,
  previewPort,
}) {
  // Refuse occupied ports before spawning scripts/e2e-service.js so an
  // existing server is never reused and its writer-e2e-<port> state is never
  // removed.
  await assertPortAvailable(servicePort, "worker writer-server");
  await assertPortAvailable(webappPort, "worker proxy");

  const dataDir = join(tmpdir(), `writer-e2e-${servicePort}`);
  const expectedRunId = process.env.WRITER_E2E_RUN_ID?.trim() || null;
  const outputBuffer = [];
  let nextSeq = 0;
  const appendOutput = (chunk) => {
    outputBuffer.push({ seq: nextSeq, text: chunk.toString("utf8") });
    nextSeq += 1;
    if (outputBuffer.length > 200) outputBuffer.shift();
  };

  const child = spawn(process.execPath, [serviceScript], {
    stdio: ["ignore", "pipe", "pipe"],
    env: {
      ...process.env,
      WRITER_PORT: String(servicePort),
    },
  });
  child.stdout?.on("data", appendOutput);
  child.stderr?.on("data", appendOutput);

  let stopping = false;
  let started = false;
  child.on("exit", (code, signal) => {
    if (started && !stopping) {
      process.stderr.write(
        `\n[worker writer-server:${servicePort}] exited unexpectedly (code=${code}, signal=${signal})\n${formatBuffer(outputBuffer)}\n`,
      );
    }
  });

  const entry = { child, dataDir };
  ensureExitHook();
  activeServices.add(entry);

  let proxy = null;
  try {
    await waitForHealth(
      servicePort,
      dataDir,
      child,
      expectedRunId,
      outputBuffer,
      30_000,
    );
    proxy = await createWorkerProxy(webappPort, servicePort, previewPort);
    started = true;
  } catch (error) {
    stopping = true;
    if (proxy) await proxy.close();
    await stopSupervisor(child, dataDir);
    activeServices.delete(entry);
    throw error;
  }

  let stopped = false;
  return {
    servicePort,
    webappPort,
    baseURL: `http://127.0.0.1:${webappPort}`,
    outputCursor() {
      return nextSeq;
    },
    outputSince(cursor) {
      return outputBuffer
        .filter((chunk) => chunk.seq >= cursor)
        .map((chunk) => chunk.text)
        .join("");
    },
    async stop() {
      if (stopped) return;
      stopped = true;
      stopping = true;
      try {
        await proxy.close();
      } finally {
        await stopSupervisor(child, dataDir);
        activeServices.delete(entry);
      }
    },
  };
}
