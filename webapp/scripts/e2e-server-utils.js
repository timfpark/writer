// Shared helpers for E2E writer-server setup, binary resolution, and loopback
// port availability checks across e2e/global-setup.js, e2e/worker-server.js,
// and scripts/e2e-service.js.
import { spawnSync } from "node:child_process";
import { accessSync, constants } from "node:fs";
import net from "node:net";
import { join, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

export const serviceDir = fileURLToPath(
  new URL("../../service/", import.meta.url),
);

function probeLoopbackConnect(port) {
  return new Promise((resolveProbe) => {
    const socket = net.createConnection({ host: "127.0.0.1", port });
    socket.unref();
    let settled = false;
    const finish = (accepting) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolveProbe(accepting);
    };
    socket.setTimeout(500);
    socket.once("connect", () => finish(true));
    socket.once("timeout", () => finish(false));
    socket.once("error", () => finish(false));
  });
}

function probeLoopbackBind(port, label) {
  return new Promise((resolveBind, rejectBind) => {
    const server = net.createServer();
    server.unref();
    server.once("error", (error) => {
      const code =
        error && typeof error === "object" && "code" in error
          ? error.code
          : undefined;
      if (code === "EADDRINUSE") {
        rejectBind(
          new Error(
            `${label} port ${port} is already in use on 127.0.0.1; stop the process using port ${port} and retry`,
          ),
        );
      } else {
        rejectBind(
          new Error(
            `${label} could not check port ${port} on 127.0.0.1 (${error instanceof Error ? error.message : String(error)})`,
          ),
        );
      }
    });
    server.listen({ host: "127.0.0.1", port, exclusive: true }, () => {
      server.close((closeError) => {
        if (closeError) rejectBind(closeError);
        else resolveBind();
      });
    });
  });
}

// Fails fast if another process is already accepting connections on or bound
// to 127.0.0.1:<port>, catching wildcard (0.0.0.0 / ::) listeners as well as
// explicit loopback binds.
export async function assertPortAvailable(port, label) {
  if (await probeLoopbackConnect(port)) {
    throw new Error(
      `${label} port ${port} is already in use on 127.0.0.1; stop the process using port ${port} and retry`,
    );
  }
  await probeLoopbackBind(port, label);
}

export function resolveOrBuildServerBinary() {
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
