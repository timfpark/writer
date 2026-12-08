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
// Tests that drag and delete live tree rows; they run one device family at a
// time after the per-test-cleanup specs finish so no sibling worker removes a
// row mid-drag or mid-focus, with workspace cleanup after each family before
// the next navigator family or serialized history tests start.
const navigatorTests = /navigator\.spec\.ts$/;
// Tests that commit and restore the workspace; run serially so no sibling
// worker mutates or gets overwritten by a workspace restore.
const historyTests = /history\.spec\.ts$/;
// Tests that commit synthetic histories and inspect writing progress; run
// serially in their own project chain so no sibling worker shares commits.
const progressTests = /progress\.spec\.ts$/;
// Tests that assert workspace-wide daily writing activity deltas; run serially
// so no sibling worker writes words or active time during assertions.
const activityTests = /activity\.spec\.ts$/;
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

type ProjectConfig = NonNullable<PlaywrightTestConfig["projects"]>[number];

function buildProjects(targets: readonly E2eTarget[]): ProjectConfig[] {
  const selected = new Set<E2eTarget>(targets);
  const activeDevices = browserDevices.filter((device) =>
    selected.has(device.name),
  );
  const includePersistence = selected.has("persistence");
  const includeResponsiveness = selected.has("responsiveness");
  const projects: ProjectConfig[] = [];

  // Listed first so one worker immediately drives the serial assistant and
  // findings chain while the remaining workers run the parallel workspace
  // specs alongside it.
  let lastAssistantChain: string | undefined;
  for (const device of activeDevices) {
    const assistantName = `assistant-${device.name}`;
    projects.push({
      name: assistantName,
      use: device.use,
      testMatch: assistantTests,
      fullyParallel: false,
      ...(lastAssistantChain ? { dependencies: [lastAssistantChain] } : {}),
    });
    const findingsName = `findings-${device.name}`;
    projects.push({
      name: findingsName,
      use: device.use,
      testMatch: findingsTests,
      fullyParallel: false,
      dependencies: [assistantName],
    });
    lastAssistantChain = findingsName;
  }

  let lastReference: string | undefined;
  for (const device of activeDevices) {
    const referenceName = `reference-${device.name}`;
    const dependency = lastReference ?? lastAssistantChain;
    projects.push({
      name: referenceName,
      use: device.use,
      testMatch: referenceTests,
      fullyParallel: false,
      ...(dependency ? { dependencies: [dependency] } : {}),
    });
    lastReference = referenceName;
  }

  for (const device of activeDevices) {
    projects.push({
      ...device,
      testIgnore: [
        timed,
        assistantTests,
        findingsTests,
        referenceTests,
        navigatorTests,
        historyTests,
        progressTests,
        activityTests,
        workspaceCleanup,
        restart,
      ],
    });
  }

  const navigatorDeps = [
    ...activeDevices.map((device) => device.name),
    ...(lastReference ? [lastReference] : []),
  ];
  let lastNavigatorCleanup: string | undefined;
  for (const device of activeDevices) {
    const navigatorName = `navigator-${device.name}`;
    const cleanupName = `cleanup-${navigatorName}`;
    projects.push({
      name: navigatorName,
      use: device.use,
      testMatch: navigatorTests,
      dependencies: lastNavigatorCleanup
        ? [lastNavigatorCleanup]
        : navigatorDeps,
    });
    // Clean up navigator items after each device family so later navigator,
    // history, and progress projects start from a lean workspace.
    projects.push({
      name: cleanupName,
      testMatch: workspaceCleanup,
      dependencies: [navigatorName],
    });
    lastNavigatorCleanup = cleanupName;
  }

  let lastHistory: string | undefined;
  for (const device of activeDevices) {
    const historyName = `history-${device.name}`;
    const dependency = lastHistory ?? lastNavigatorCleanup;
    projects.push({
      name: historyName,
      use: device.use,
      testMatch: historyTests,
      fullyParallel: false,
      ...(dependency ? { dependencies: [dependency] } : {}),
    });
    lastHistory = historyName;
  }

  let lastProgress: string | undefined;
  for (const device of activeDevices) {
    const progressName = `progress-${device.name}`;
    const dependency = lastProgress ?? lastHistory;
    projects.push({
      name: progressName,
      use: device.use,
      testMatch: progressTests,
      fullyParallel: false,
      ...(dependency ? { dependencies: [dependency] } : {}),
    });
    lastProgress = progressName;
  }

  let lastActivity: string | undefined;
  for (const device of activeDevices) {
    const activityName = `activity-${device.name}`;
    const dependency = lastActivity ?? lastProgress;
    projects.push({
      name: activityName,
      use: device.use,
      testMatch: activityTests,
      fullyParallel: false,
      ...(dependency ? { dependencies: [dependency] } : {}),
    });
    lastActivity = activityName;
  }

  let lastBeforeTail: string | undefined;
  if (lastActivity && (includePersistence || includeResponsiveness)) {
    projects.push({
      name: "cleanup",
      testMatch: workspaceCleanup,
      dependencies: [lastActivity],
    });
    lastBeforeTail = "cleanup";
  }

  // Restarts the shared service process to verify durable disk persistence.
  if (includePersistence) {
    projects.push({
      name: "persistence",
      use: { ...devices["Desktop Chrome"] },
      testMatch: restart,
      fullyParallel: false,
      ...(lastBeforeTail ? { dependencies: [lastBeforeTail] } : {}),
    });
    lastBeforeTail = "persistence";
  }

  // Timing targets hold only on an otherwise idle machine, so these tests
  // run alone, after every other project has finished.
  if (includeResponsiveness) {
    projects.push({
      name: "responsiveness",
      use: { ...devices["Desktop Chrome"] },
      testMatch: timed,
      fullyParallel: false,
      ...(lastBeforeTail ? { dependencies: [lastBeforeTail] } : {}),
    });
  }

  return projects;
}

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
  projects: buildProjects(e2eTargets),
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
      command: "node scripts/e2e-webapp.js",
      url: baseURL,
      env: {
        WRITER_WEBAPP_PORT: String(webappPort),
        WRITER_SERVICE_PORT: String(servicePort),
      },
      timeout: 120_000,
      reuseExistingServer: false,
      gracefulShutdown: { signal: "SIGTERM", timeout: 5_000 },
    },
  ],
});
