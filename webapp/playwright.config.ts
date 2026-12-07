import { defineConfig, devices } from "@playwright/test";
import { inCI, workers } from "./e2e/environment.js";
import { servicePort, webappPort } from "./e2e/ports";

const baseURL = `http://127.0.0.1:${webappPort}`;

// Tests that measure ADR 0008's responsiveness targets.
const timed = /responsiveness\.spec\.ts$/;
// Tests that drive persisted chat threads / single-stream AgentCoordinator or
// assert the workspace-wide Assistant toggle signal, so only one assistant or
// findings test runs at a time while shell and writing specs run alongside
// them on the remaining workers.
const assistantTests = /assistant\.spec\.ts$/;
const findingsTests = /findings\.spec\.ts$/;
const referenceTests = /reference\.spec\.ts$/;
// Tests that drag and delete live tree rows; they run together after the
// per-test-cleanup specs finish so no sibling worker removes a row mid-drag
// or mid-focus, followed by serialized history tests and workspace cleanup.
const navigatorTests = /navigator\.spec\.ts$/;
// Tests that commit and restore the workspace; run serially so no sibling
// worker mutates or gets overwritten by a workspace restore.
const historyTests = /history\.spec\.ts$/;
// Tests that commit synthetic histories and inspect writing progress; run
// serially in their own project chain so no sibling worker shares commits.
const progressTests = /progress\.spec\.ts$/;
const workspaceCleanup = /cleanup\.setup\.ts$/;
// Tests that restart the shared writer-server process in place, so they run
// alone after the browser projects finish.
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

export default defineConfig({
  testDir: "e2e",
  outputDir: "test-results",
  // Shared CI runners vary in speed from run to run, and the longest iPad
  // tests already take most of Playwright's 30 s default there.
  timeout: inCI ? 60_000 : 30_000,
  workers,
  forbidOnly: true,
  fullyParallel: true,
  retries: 0,
  reporter: "list",
  use: {
    baseURL,
    // Token transitions would otherwise let the accessibility check measure
    // colors partway through a theme change.
    reducedMotion: "reduce",
    trace: "retain-on-failure",
  },
  projects: [
    // Listed first so one worker immediately drives the serial assistant and
    // findings chain while the remaining workers run the parallel workspace
    // specs alongside it.
    {
      name: "assistant-chromium",
      use: { ...devices["Desktop Chrome"] },
      testMatch: assistantTests,
      fullyParallel: false,
    },
    {
      name: "findings-chromium",
      use: { ...devices["Desktop Chrome"] },
      testMatch: findingsTests,
      fullyParallel: false,
      dependencies: ["assistant-chromium"],
    },
    {
      name: "assistant-webkit",
      use: { ...devices["Desktop Safari"] },
      testMatch: assistantTests,
      fullyParallel: false,
      dependencies: ["findings-chromium"],
    },
    {
      name: "findings-webkit",
      use: { ...devices["Desktop Safari"] },
      testMatch: findingsTests,
      fullyParallel: false,
      dependencies: ["assistant-webkit"],
    },
    {
      name: "assistant-ipad-portrait",
      use: iPadPortrait,
      testMatch: assistantTests,
      fullyParallel: false,
      dependencies: ["findings-webkit"],
    },
    {
      name: "findings-ipad-portrait",
      use: iPadPortrait,
      testMatch: findingsTests,
      fullyParallel: false,
      dependencies: ["assistant-ipad-portrait"],
    },
    {
      name: "assistant-ipad-landscape",
      use: { ...devices["iPad Pro 11 landscape"] },
      testMatch: assistantTests,
      fullyParallel: false,
      dependencies: ["findings-ipad-portrait"],
    },
    {
      name: "findings-ipad-landscape",
      use: { ...devices["iPad Pro 11 landscape"] },
      testMatch: findingsTests,
      fullyParallel: false,
      dependencies: ["assistant-ipad-landscape"],
    },
    {
      name: "reference-chromium",
      use: { ...devices["Desktop Chrome"] },
      testMatch: referenceTests,
      fullyParallel: false,
      dependencies: ["findings-ipad-landscape"],
    },
    {
      name: "reference-webkit",
      use: { ...devices["Desktop Safari"] },
      testMatch: referenceTests,
      fullyParallel: false,
      dependencies: ["reference-chromium"],
    },
    {
      name: "reference-ipad-portrait",
      use: iPadPortrait,
      testMatch: referenceTests,
      fullyParallel: false,
      dependencies: ["reference-webkit"],
    },
    {
      name: "reference-ipad-landscape",
      use: { ...devices["iPad Pro 11 landscape"] },
      testMatch: referenceTests,
      fullyParallel: false,
      dependencies: ["reference-ipad-portrait"],
    },
    ...browserDevices.map((project) => ({
      ...project,
      testIgnore: [
        timed,
        assistantTests,
        findingsTests,
        referenceTests,
        navigatorTests,
        historyTests,
        progressTests,
        workspaceCleanup,
        restart,
      ],
    })),
    ...browserDevices.map((project) => ({
      name: `navigator-${project.name}`,
      use: project.use,
      testMatch: navigatorTests,
      dependencies: [
        "chromium",
        "webkit",
        "ipad-portrait",
        "ipad-landscape",
        "reference-ipad-landscape",
      ],
    })),
    {
      name: "history-chromium",
      use: { ...devices["Desktop Chrome"] },
      testMatch: historyTests,
      fullyParallel: false,
      dependencies: browserDevices.map(
        (project) => `navigator-${project.name}`,
      ),
    },
    {
      name: "history-webkit",
      use: { ...devices["Desktop Safari"] },
      testMatch: historyTests,
      fullyParallel: false,
      dependencies: ["history-chromium"],
    },
    {
      name: "history-ipad-portrait",
      use: iPadPortrait,
      testMatch: historyTests,
      fullyParallel: false,
      dependencies: ["history-webkit"],
    },
    {
      name: "history-ipad-landscape",
      use: { ...devices["iPad Pro 11 landscape"] },
      testMatch: historyTests,
      fullyParallel: false,
      dependencies: ["history-ipad-portrait"],
    },
    {
      name: "progress-chromium",
      use: { ...devices["Desktop Chrome"] },
      testMatch: progressTests,
      fullyParallel: false,
      dependencies: ["history-ipad-landscape"],
    },
    {
      name: "progress-webkit",
      use: { ...devices["Desktop Safari"] },
      testMatch: progressTests,
      fullyParallel: false,
      dependencies: ["progress-chromium"],
    },
    {
      name: "progress-ipad-portrait",
      use: iPadPortrait,
      testMatch: progressTests,
      fullyParallel: false,
      dependencies: ["progress-webkit"],
    },
    {
      name: "progress-ipad-landscape",
      use: { ...devices["iPad Pro 11 landscape"] },
      testMatch: progressTests,
      fullyParallel: false,
      dependencies: ["progress-ipad-portrait"],
    },
    {
      name: "cleanup",
      testMatch: workspaceCleanup,
      dependencies: ["progress-ipad-landscape"],
    },
    // Restarts the shared service process to verify durable disk persistence.
    {
      name: "persistence",
      use: { ...devices["Desktop Chrome"] },
      testMatch: restart,
      fullyParallel: false,
      dependencies: ["cleanup"],
    },
    // Timing targets hold only on an otherwise idle machine, so these tests
    // run alone, after every other project has finished.
    {
      name: "responsiveness",
      use: { ...devices["Desktop Chrome"] },
      testMatch: timed,
      fullyParallel: false,
      dependencies: ["persistence"],
    },
  ],
  webServer: [
    {
      // The first run compiles the service, which can take minutes.
      command: "node scripts/e2e-service.js",
      url: `http://127.0.0.1:${servicePort}/api/v1/health`,
      env: { WRITER_PORT: String(servicePort) },
      timeout: 300_000,
      reuseExistingServer: false,
      gracefulShutdown: { signal: "SIGTERM", timeout: 15_000 },
    },
    {
      command: `npm run dev -- --port ${webappPort} --mode e2e`,
      url: baseURL,
      env: { WRITER_SERVICE_PORT: String(servicePort) },
      reuseExistingServer: false,
      gracefulShutdown: { signal: "SIGTERM", timeout: 5_000 },
    },
  ],
});
