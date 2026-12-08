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

function parseWorkers(raw) {
  if (!raw || raw.trim() === "") {
    // Each worker runs its own isolated writer-server and loopback proxy, so
    // workers no longer contend on a single write-locked service. Cap at 8 to
    // stay comfortably inside the development container's 1 GiB /dev/shm and
    // CI runner memory limits.
    return Math.min(8, Math.max(1, Math.floor(availableParallelism() / 2)));
  }
  const value = Number(raw.trim());
  if (!/^\d+$/.test(raw.trim()) || value < 1) {
    throw new Error(
      `WRITER_E2E_WORKERS must be a positive integer, got '${raw}'`,
    );
  }
  return value;
}

export const inCI = Boolean(process.env.CI);
export const throttle = Number(process.env.THROTTLE ?? (inCI ? 1 : 4));
export const workers = parseWorkers(process.env.WRITER_E2E_WORKERS);
export const e2eTargets = parseE2eTargets(process.env.WRITER_E2E_TARGETS);
