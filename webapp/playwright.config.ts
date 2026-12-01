import { defineConfig, devices } from "@playwright/test";
import { inCI } from "./e2e/environment.js";
import { servicePort, webappPort } from "./e2e/ports";

const baseURL = `http://127.0.0.1:${webappPort}`;

// Tests that measure ADR 0008's responsiveness targets.
const timed = /responsiveness\.spec\.ts$/;
// Tests that drive persisted chat threads / single-stream AgentCoordinator or
// assert the workspace-wide Assistant toggle signal, so each file runs one
// project at a time after the parallel workspace specs finish.
const assistantTests = /assistant\.spec\.ts$/;
const findingsTests = /findings\.spec\.ts$/;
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
    ...browserDevices.map((project) => ({
      ...project,
      testIgnore: [timed, assistantTests, findingsTests, restart],
    })),
    {
      name: "assistant-chromium",
      use: { ...devices["Desktop Chrome"] },
      testMatch: assistantTests,
      fullyParallel: false,
      dependencies: ["chromium", "webkit", "ipad-portrait", "ipad-landscape"],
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
    // Restarts the shared service process to verify durable disk persistence.
    {
      name: "persistence",
      use: { ...devices["Desktop Chrome"] },
      testMatch: restart,
      fullyParallel: false,
      dependencies: ["findings-ipad-landscape"],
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
