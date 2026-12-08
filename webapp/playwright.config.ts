import {
  defineConfig,
  devices,
  type PlaywrightTestConfig,
} from "@playwright/test";
import {
  e2eTargets,
  inCI,
  workers,
  type E2eTarget,
} from "./e2e/environment.js";
import { previewPort } from "./e2e/ports";

const previewURL = `http://127.0.0.1:${previewPort}`;

// Tests that measure ADR 0008's responsiveness targets.
const timed = /responsiveness\.spec\.ts$/;
// Tests that restart their own worker's writer-server process in place to
// verify durable disk persistence and runtime env overrides.
const restart = /assistant-restart\.spec\.ts$/;

// ADR 0007's iPad range runs from 744 px wide in portrait, where both panes
// open over the writing region, to landscape, where the navigator docks.
const iPadPortrait = {
  ...devices["iPad Pro 11"],
  viewport: { width: 744, height: 1133 },
};

const browserDevices = [
  { name: "chromium", use: { ...devices["Desktop Chrome"] } },
  { name: "webkit", use: { ...devices["Desktop Safari"] } },
  { name: "ipad-portrait", use: iPadPortrait },
  { name: "ipad-landscape", use: { ...devices["iPad Pro 11 landscape"] } },
] as const;

type ProjectConfig = NonNullable<PlaywrightTestConfig["projects"]>[number];

function buildProjects(targets: readonly E2eTarget[]): ProjectConfig[] {
  const selected = new Set<E2eTarget>(targets);
  const activeDevices = browserDevices.filter((device) =>
    selected.has(device.name),
  );
  const includePersistence = selected.has("persistence");
  const includeResponsiveness = selected.has("responsiveness");
  const projects: ProjectConfig[] = [];

  // Every Playwright worker starts its own isolated writer-server and loopback
  // proxy in e2e/fixtures.ts, so assistant, findings, reference, navigator,
  // history, progress, activity, writing, and shell specs all run in parallel
  // across workers without shared-service collisions or serial chains.
  for (const device of activeDevices) {
    projects.push({
      ...device,
      testIgnore: [timed, restart],
    });
  }

  // Runs in its own project so its in-place service restarts stay isolated in
  // its dedicated worker without racing against sibling restart tests.
  if (includePersistence) {
    projects.push({
      name: "persistence",
      use: { ...devices["Desktop Chrome"] },
      testMatch: restart,
      fullyParallel: false,
    });
  }

  // Timing targets hold only on an otherwise idle machine, so these tests
  // run alone, after every other selected project has finished.
  if (includeResponsiveness) {
    const responsivenessDeps = [
      ...activeDevices.map((device) => device.name),
      ...(includePersistence ? ["persistence"] : []),
    ];
    projects.push({
      name: "responsiveness",
      use: { ...devices["Desktop Chrome"] },
      testMatch: timed,
      fullyParallel: false,
      ...(responsivenessDeps.length > 0
        ? { dependencies: responsivenessDeps }
        : {}),
    });
  }

  return projects;
}

export default defineConfig({
  testDir: "e2e",
  outputDir: "test-results",
  globalSetup: "./e2e/global-setup.js",
  // Shared CI runners vary in speed from run to run, and the longest iPad
  // tests already take most of Playwright's 30 s default there.
  timeout: inCI ? 60_000 : 30_000,
  workers,
  forbidOnly: true,
  fullyParallel: true,
  retries: 0,
  reporter: "list",
  use: {
    // Each worker's baseURL comes from e2e/fixtures.ts so tests that bypass
    // the fixture fail loudly instead of silently hitting the preview origin.
    // Token transitions would otherwise let the accessibility check measure
    // colors partway through a theme change.
    reducedMotion: "reduce",
    trace: "retain-on-failure",
  },
  projects: buildProjects(e2eTargets),
  webServer: {
    command: "node scripts/e2e-webapp.js",
    url: previewURL,
    env: {
      WRITER_WEBAPP_PORT: String(previewPort),
      // Point the preview server's unused /api/ proxy at an unlistening
      // privileged port so any request bypassing a worker proxy fails loudly
      // instead of reaching worker 0 (8898) or a dev server (8888).
      WRITER_SERVICE_PORT: "1",
    },
    timeout: 120_000,
    reuseExistingServer: false,
    gracefulShutdown: { signal: "SIGTERM", timeout: 5_000 },
  },
});
