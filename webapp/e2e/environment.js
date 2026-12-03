// Whether the run is in continuous integration, whose shared runners stand
// in for no particular hardware. GitHub Actions sets CI.
import { availableParallelism } from "node:os";
import process from "node:process";

export const inCI = Boolean(process.env.CI);
export const throttle = Number(process.env.THROTTLE ?? (inCI ? 1 : 4));
// Browser tests share one write-locked writer-server and one Vite dev server;
// capping parallelism avoids lock contention on high-core hosts while matching
// Playwright's half-CPU default on smaller CI runners.
export const workers = Math.min(
  4,
  Math.max(1, Math.floor(availableParallelism() / 2)),
);
