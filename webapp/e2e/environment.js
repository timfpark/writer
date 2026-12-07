// Whether the run is in continuous integration, whose shared runners stand
// in for no particular hardware. GitHub Actions sets CI.
import { availableParallelism } from "node:os";
import process from "node:process";

const validE2eTargets = [
  "chromium",
  "webkit",
  "ipad-portrait",
  "ipad-landscape",
  "persistence",
  "responsiveness",
];
const validE2eTargetSet = new Set(validE2eTargets);

function parseE2eTargets(raw) {
  if (!raw || raw.trim() === "" || raw.trim() === "all") {
    return [...validE2eTargets];
  }
  const parsed = raw
    .split(",")
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
  if (parsed.length === 0) {
    throw new Error(
      `WRITER_E2E_TARGETS must name at least one target (${validE2eTargets.join(", ")})`,
    );
  }
  const seen = new Set();
  for (const target of parsed) {
    if (!validE2eTargetSet.has(target)) {
      throw new Error(
        `Unknown WRITER_E2E_TARGETS value "${target}"; expected one of: ${validE2eTargets.join(", ")}`,
      );
    }
    seen.add(target);
  }
  return validE2eTargets.filter((target) => seen.has(target));
}

export const inCI = Boolean(process.env.CI);
export const throttle = Number(process.env.THROTTLE ?? (inCI ? 1 : 4));
// Browser tests share one write-locked writer-server and one Vite dev server;
// capping parallelism avoids lock contention on high-core hosts while matching
// Playwright's half-CPU default on smaller CI runners.
export const workers = Math.min(
  4,
  Math.max(1, Math.floor(availableParallelism() / 2)),
);
export const e2eTargets = parseE2eTargets(process.env.WRITER_E2E_TARGETS);
