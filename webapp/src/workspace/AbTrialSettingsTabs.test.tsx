import { QueryClientProvider } from "@tanstack/react-query";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  AbStatsExport,
  PairWriterAbStatsResponse,
  PairWriterAbTrialResponse,
  PairWriterModelsResponse,
  PairWriterPromptsResponse,
} from "../api/client";
import { createQueryClient } from "../api/queries";
import { ModelSettingsDialog } from "./ModelSettingsDialog";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function problemResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/problem+json" },
  });
}

const SAMPLE_MODELS: PairWriterModelsResponse = {
  provider: "ollama",
  runtimeReachable: true,
  runtimeIssue: null,
  runtimeDetail: null,
  runtimes: {
    ollama: { status: "ready", ready: true, issue: null, detail: null },
    proxy: {
      status: "notConfigured",
      ready: false,
      issue: "notConfigured",
      detail: null,
    },
  },
  cloudConsent: {
    granted: false,
    active: false,
    disclosureVersion: 0,
    requiredDisclosureVersion: 1,
    grantedAt: null,
    revokedAt: null,
    disclosure: {
      disclosureVersion: 1,
      destinationProvider: "Azure AI Foundry via local proxy",
      destinationRegion: "eastus2",
      retentionPolicy: "",
      spendingCapNote: "",
    },
  },
  machineMemoryGb: 32,
  availableModelMemoryGb: 20.0,
  settings: {
    conversation: {
      model: "gemma4:31b-mlx",
      defaultModel: "gemma4:31b-mlx",
      locality: "local",
      provider: "ollama",
      sku: null,
      customized: false,
      ready: true,
      issue: null,
      detail: null,
      memoryWarning: null,
    },
    pauseReview: {
      model: "gemma4:31b-mlx",
      defaultModel: "gemma4:31b-mlx",
      locality: "local",
      provider: "ollama",
      sku: null,
      customized: false,
      ready: true,
      issue: null,
      detail: null,
      memoryWarning: null,
    },
    review: {
      model: "muse-glimmer:30b-mlx",
      defaultModel: "muse-glimmer:30b-mlx",
      locality: "local",
      provider: "ollama",
      sku: null,
      customized: false,
      ready: true,
      issue: null,
      detail: null,
      memoryWarning: null,
    },
  },
  combinedMemoryWarning: null,
  items: [
    {
      name: "gemma4:31b-mlx",
      locality: "local",
      provider: "ollama",
      tier: null,
      sku: null,
      dataBoundary: null,
      pricing: null,
      recommended: false,
      note: null,
      sizeBytes: null,
      family: "gemma4",
      parameterSize: "31B",
      quantization: "nvfp4",
      measured: {
        peakMemoryGb: 18.3,
        ttftSeconds: 2.0,
        tokensPerSecond: 38,
        recommendedMachineGb: 32,
      },
      estimatedMemoryGb: 18.3,
      exceedsMachineMemory: false,
    },
    {
      name: "muse-glimmer:30b-mlx",
      locality: "local",
      provider: "ollama",
      tier: null,
      sku: null,
      dataBoundary: null,
      pricing: null,
      recommended: false,
      note: null,
      sizeBytes: null,
      family: "muse",
      parameterSize: "30B",
      quantization: "nvfp4",
      measured: {
        peakMemoryGb: 17.3,
        ttftSeconds: 7.5,
        tokensPerSecond: 44,
        recommendedMachineGb: 32,
      },
      estimatedMemoryGb: 17.3,
      exceedsMachineMemory: false,
    },
  ],
};

const SAMPLE_PROMPTS: PairWriterPromptsResponse = {
  settings: {
    conversation: {
      prompt: "conversation-grounded",
      defaultPrompt: "conversation-grounded",
      digest: "c0a3c0b9f874",
      version: "conversation-grounded@c0a3c0b9f874",
      customized: false,
    },
    pauseReview: {
      prompt: "pause-combined-focused",
      defaultPrompt: "pause-combined-focused",
      digest: "111111111111",
      version: "pause-combined-focused@111111111111",
      customized: false,
    },
    review: {
      prompt: "continuity-focused",
      defaultPrompt: "continuity-focused",
      digest: "222222222222",
      version: "continuity-focused@222222222222",
      customized: false,
    },
  },
  items: [
    {
      name: "conversation-grounded",
      digest: "c0a3c0b9f874",
      version: "conversation-grounded@c0a3c0b9f874",
      mode: "conversation",
      source: "embedded",
      isDefault: true,
    },
    {
      name: "conversation-concise",
      digest: "aa11bb22cc33",
      version: "conversation-concise@aa11bb22cc33",
      mode: "conversation",
      source: "embedded",
      isDefault: false,
    },
    {
      name: "pause-combined-focused",
      digest: "111111111111",
      version: "pause-combined-focused@111111111111",
      mode: "pauseReview",
      source: "embedded",
      isDefault: true,
    },
    {
      name: "continuity-focused",
      digest: "222222222222",
      version: "continuity-focused@222222222222",
      mode: "review",
      source: "embedded",
      isDefault: true,
    },
  ],
};

const SAMPLE_STATS: PairWriterAbStatsResponse = {
  totalSamples: 4,
  variants: [
    {
      mode: "conversation",
      model: "gemma4:31b-mlx",
      promptName: "conversation-grounded",
      promptDigest: "c0a3c0b9f874",
      promptVersion: "conversation-grounded@c0a3c0b9f874",
      wins: 1,
      losses: 2,
      ties: 1,
      samples: 4,
      winRate: 0.25,
      meanFirstTokenMs: 1850,
      meanTotalMs: 5900,
    },
    {
      mode: "conversation",
      model: "gemma4:31b-mlx",
      promptName: "conversation-concise",
      promptDigest: "aa11bb22cc33",
      promptVersion: "conversation-concise@aa11bb22cc33",
      wins: 2,
      losses: 1,
      ties: 1,
      samples: 4,
      winRate: 0.5,
      meanFirstTokenMs: 1620,
      meanTotalMs: 4800,
    },
  ],
  matchups: [
    {
      mode: "conversation",
      varies: "prompt",
      baseline: {
        model: "gemma4:31b-mlx",
        promptName: "conversation-grounded",
        promptDigest: "c0a3c0b9f874",
        promptVersion: "conversation-grounded@c0a3c0b9f874",
      },
      challenger: {
        model: "gemma4:31b-mlx",
        promptName: "conversation-concise",
        promptDigest: "aa11bb22cc33",
        promptVersion: "conversation-concise@aa11bb22cc33",
      },
      baselineWins: 1,
      challengerWins: 2,
      ties: 1,
      samples: 4,
      baselineWinRate: 0.25,
      challengerWinRate: 0.5,
      baselineMeanFirstTokenMs: 1850,
      baselineMeanTotalMs: 5900,
      challengerMeanFirstTokenMs: 1620,
      challengerMeanTotalMs: 4800,
      firstRecordedAt: "2026-12-05T10:00:00.000000Z",
      lastRecordedAt: "2026-12-05T11:00:00.000000Z",
    },
  ],
  findingOutcomes: [],
  suggestionOutcomes: [],
};

function renderDialog(props?: {
  onModelsUpdated?: () => void;
  onAbTrialUpdated?: (active: boolean) => void;
}) {
  const queryClient = createQueryClient();
  return render(
    <QueryClientProvider client={queryClient}>
      <ModelSettingsDialog
        onClose={() => {}}
        {...(props?.onModelsUpdated
          ? { onModelsUpdated: props.onModelsUpdated }
          : {})}
        {...(props?.onAbTrialUpdated
          ? { onAbTrialUpdated: props.onAbTrialUpdated }
          : {})}
      />
    </QueryClientProvider>,
  );
}

describe("ModelSettingsDialog Prompts, A/B trials, and Statistics tabs", () => {
  it("lists prompt templates, configures a prompt-only trial, refuses two-model memory overflow, and adopts + exports stats", async () => {
    const promptPuts: unknown[] = [];
    const modelPuts: unknown[] = [];
    let activeTrial: PairWriterAbTrialResponse = {
      trial: null,
      machineMemoryGb: 32,
      availableModelMemoryGb: 20.0,
    };

    const exportedPayload: AbStatsExport = {
      kind: "abTrials",
      schemaVersion: 1,
      exportedAt: "2026-12-05T12:00:00.000000Z",
      totalSamples: SAMPLE_STATS.totalSamples,
      variants: SAMPLE_STATS.variants,
      matchups: SAMPLE_STATS.matchups,
      findingOutcomes: SAMPLE_STATS.findingOutcomes,
      suggestionOutcomes: SAMPLE_STATS.suggestionOutcomes,
    };

    vi.stubGlobal(
      "fetch",
      vi.fn<(request: Request) => Promise<Response>>(async (request) => {
        const path = new URL(request.url).pathname;
        if (path === "/api/v1/pair-writer/models" && request.method === "GET") {
          return jsonResponse(SAMPLE_MODELS);
        }
        if (path === "/api/v1/pair-writer/models" && request.method === "PUT") {
          modelPuts.push(await request.json());
          return jsonResponse(SAMPLE_MODELS);
        }
        if (
          path === "/api/v1/pair-writer/prompts" &&
          request.method === "GET"
        ) {
          return jsonResponse(SAMPLE_PROMPTS);
        }
        if (
          path === "/api/v1/pair-writer/prompts" &&
          request.method === "PUT"
        ) {
          const raw: unknown = await request.json();
          const conv =
            typeof raw === "object" &&
            raw !== null &&
            "conversation" in raw &&
            typeof raw.conversation === "string"
              ? raw.conversation
              : "conversation-grounded";
          promptPuts.push(raw);
          return jsonResponse({
            ...SAMPLE_PROMPTS,
            settings: {
              ...SAMPLE_PROMPTS.settings,
              conversation: {
                ...SAMPLE_PROMPTS.settings.conversation,
                prompt: conv,
                digest: "aa11bb22cc33",
                version: `${conv}@aa11bb22cc33`,
                customized: true,
              },
            },
          });
        }
        if (
          path === "/api/v1/pair-writer/ab-trial" &&
          request.method === "GET"
        ) {
          return jsonResponse(activeTrial);
        }
        if (
          path === "/api/v1/pair-writer/ab-trial" &&
          request.method === "PUT"
        ) {
          const raw: unknown = await request.json();
          const obj = typeof raw === "object" && raw !== null ? raw : {};
          const chalModel =
            "challengerModel" in obj && typeof obj.challengerModel === "string"
              ? obj.challengerModel
              : undefined;
          const chalPrompt =
            "challengerPrompt" in obj &&
            typeof obj.challengerPrompt === "string"
              ? obj.challengerPrompt
              : "conversation-concise";
          const samplingPercent =
            "samplingPercent" in obj && typeof obj.samplingPercent === "number"
              ? obj.samplingPercent
              : 100;
          const maxSamples =
            "maxSamples" in obj && typeof obj.maxSamples === "number"
              ? obj.maxSamples
              : null;
          if (chalModel === "muse-glimmer:30b-mlx") {
            return problemResponse(422, {
              type: "about:blank",
              title: "Unprocessable Content",
              status: 422,
              detail: "Two-model trial exceeds host memory.",
              code: "validationFailed",
              errors: [
                {
                  pointer: "/challengerModel",
                  detail:
                    "gemma4:31b-mlx and muse-glimmer:30b-mlx together need about 35.6 GB, exceeding this 32 GB machine's ~20.0 GB model budget.",
                },
              ],
            });
          }
          activeTrial = {
            machineMemoryGb: 32,
            availableModelMemoryGb: 20.0,
            trial: {
              trialId: "e0000000-0000-4000-8000-000000000001",
              mode: "conversation",
              baseline: {
                model: "gemma4:31b-mlx",
                promptName: "conversation-grounded",
                promptDigest: "c0a3c0b9f874",
                promptVersion: "conversation-grounded@c0a3c0b9f874",
              },
              challenger: {
                model: "gemma4:31b-mlx",
                promptName: chalPrompt,
                promptDigest: "aa11bb22cc33",
                promptVersion: `${chalPrompt}@aa11bb22cc33`,
              },
              varies: "prompt",
              samplingPercent,
              maxSamples,
              endsAt: null,
              completedSamples: 0,
              active: true,
              endedReason: null,
              startedAt: "2026-12-05T12:00:00.000000Z",
              endedAt: null,
              costEstimate: {
                requiresSecondModelMemory: false,
                combinedMemoryGb: 18.3,
                availableModelMemoryGb: 20.0,
                estimatedExtraSecondsPerSample: 7.3,
                onBattery: false,
                batteryNote:
                  "Prompt-only trial reuses the active model in memory; each sampled turn adds one sequential reply.",
              },
            },
          };
          return jsonResponse(activeTrial);
        }
        if (
          path === "/api/v1/pair-writer/ab-stats" &&
          request.method === "GET"
        ) {
          return jsonResponse(SAMPLE_STATS);
        }
        if (
          path === "/api/v1/pair-writer/ab-stats/export" &&
          request.method === "GET"
        ) {
          return jsonResponse(exportedPayload);
        }
        return new Response(null, { status: 404 });
      }),
    );

    const onAbTrialUpdated = vi.fn<(active: boolean) => void>();
    renderDialog({ onAbTrialUpdated });
    expect(await screen.findByText(/Machine memory: 32 GB/i)).toBeTruthy();

    // 1. Prompts tab lists versions and switches active prompt.
    fireEvent.click(screen.getByRole("tab", { name: "Prompts" }));
    expect(
      await screen.findByText(
        /Active version: conversation-grounded@c0a3c0b9f874/i,
      ),
    ).toBeTruthy();

    // 2. A/B trials tab refuses two-model pair exceeding memory, allows prompt-only trial.
    fireEvent.click(screen.getByRole("tab", { name: "A/B trials" }));
    expect(
      await screen.findByRole("button", { name: "Start A/B trial" }),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Challenger model/i }));
    fireEvent.click(
      await screen.findByRole("option", { name: "muse-glimmer:30b-mlx" }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Start A/B trial" }));
    expect((await screen.findByRole("alert")).textContent).toMatch(/35\.6 GB/i);

    // Reset challenger model to same-as-baseline and pick a challenger prompt -> succeeds!
    fireEvent.click(screen.getByRole("button", { name: /Challenger model/i }));
    fireEvent.click(
      await screen.findByRole("option", { name: /Same as baseline/i }),
    );
    fireEvent.click(screen.getByRole("button", { name: /Challenger prompt/i }));
    fireEvent.click(
      await screen.findByRole("option", {
        name: /conversation-concise@aa11bb22cc33/i,
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Start A/B trial" }));
    expect(
      await screen.findByText("Active Conversation A/B trial"),
    ).toBeTruthy();
    expect(
      screen.getByText(/Prompt-only trial reuses the active model/i),
    ).toBeTruthy();
    expect(onAbTrialUpdated).toHaveBeenCalledWith(true);

    // 3. Statistics tab shows counts, win rates, latencies, Adopt, and zero-prose Export JSON.
    fireEvent.click(screen.getByRole("tab", { name: "Statistics" }));
    expect(await screen.findByText("By model and prompt")).toBeTruthy();
    expect(screen.getByText("2 / 1 / 1")).toBeTruthy();
    expect(screen.getByText("50%")).toBeTruthy();
    expect(screen.getByText("1.62 s")).toBeTruthy();
    expect(screen.getByText("1.62 s / 4.80 s")).toBeTruthy();

    const adoptButtons = screen.getAllByRole("button", { name: "Adopt" });
    expect(adoptButtons).toHaveLength(2);
    fireEvent.click(adoptButtons[1]!);
    await waitFor(() => {
      expect(modelPuts).toContainEqual({ conversation: "gemma4:31b-mlx" });
      expect(promptPuts).toContainEqual({
        conversation: "conversation-concise",
      });
    });

    const createObjectURL = vi
      .spyOn(URL, "createObjectURL")
      .mockReturnValue("blob:ab-stats");
    const revokeObjectURL = vi
      .spyOn(URL, "revokeObjectURL")
      .mockImplementation(() => {});
    const clickSpy = vi
      .spyOn(HTMLAnchorElement.prototype, "click")
      .mockImplementation(() => {});
    try {
      fireEvent.click(screen.getByRole("button", { name: "Export JSON" }));
      const exportedNotices = await screen.findAllByText(
        /Exported zero-prose A\/B statistics JSON/i,
      );
      expect(exportedNotices.length).toBeGreaterThanOrEqual(1);
      expect(createObjectURL).toHaveBeenCalledTimes(1);
    } finally {
      clickSpy.mockRestore();
      createObjectURL.mockRestore();
      revokeObjectURL.mockRestore();
    }
  });

  it("rolls back the model switch when adopting a variant fails on the prompt PUT", async () => {
    const modelPuts: unknown[] = [];
    const statsWithDifferentModel = {
      ...SAMPLE_STATS,
      variants: [
        {
          ...SAMPLE_STATS.variants[1]!,
          model: "qwen3.8:27b-mlx",
        },
      ],
    };

    vi.stubGlobal(
      "fetch",
      vi.fn<(request: Request) => Promise<Response>>(async (request) => {
        const path = new URL(request.url).pathname;
        if (path === "/api/v1/pair-writer/models" && request.method === "GET") {
          return jsonResponse(SAMPLE_MODELS);
        }
        if (path === "/api/v1/pair-writer/models" && request.method === "PUT") {
          const raw: unknown = await request.json();
          modelPuts.push(raw);
          const conv =
            typeof raw === "object" &&
            raw !== null &&
            "conversation" in raw &&
            typeof raw.conversation === "string"
              ? raw.conversation
              : "gemma4:31b-mlx";
          return jsonResponse({
            ...SAMPLE_MODELS,
            settings: {
              ...SAMPLE_MODELS.settings,
              conversation: {
                ...SAMPLE_MODELS.settings.conversation,
                model: conv,
              },
            },
          });
        }
        if (
          path === "/api/v1/pair-writer/prompts" &&
          request.method === "PUT"
        ) {
          return problemResponse(422, {
            type: "about:blank",
            title: "Validation failed",
            status: 422,
            code: "validationFailed",
            detail: "The selected prompt is not in the prompt catalog.",
            errors: [
              {
                pointer: "/conversation",
                detail: "The selected prompt is not in the prompt catalog.",
              },
            ],
          });
        }
        if (
          path === "/api/v1/pair-writer/ab-stats" &&
          request.method === "GET"
        ) {
          return jsonResponse(statsWithDifferentModel);
        }
        throw new Error(`Unexpected fetch ${request.method} ${path}`);
      }),
    );

    renderDialog();
    await screen.findByRole("heading", { name: "Conversation" });
    fireEvent.click(screen.getByRole("tab", { name: "Statistics" }));
    const adoptButton = await screen.findByRole("button", { name: "Adopt" });
    fireEvent.click(adoptButton);

    expect(await screen.findByText(/not in the prompt catalog/i)).toBeTruthy();
    await waitFor(() => {
      expect(modelPuts).toEqual([
        { conversation: "qwen3.8:27b-mlx" },
        { conversation: "gemma4:31b-mlx" },
      ]);
    });
  });

  it("configures a background-review A/B trial, shows implicit finding and suggestion outcomes, and adopts a winning review variant", async () => {
    const trialPuts: unknown[] = [];
    const modelPuts: unknown[] = [];
    const promptPuts: unknown[] = [];
    const promptsWithReviewAlt: PairWriterPromptsResponse = {
      ...SAMPLE_PROMPTS,
      items: [
        ...SAMPLE_PROMPTS.items,
        {
          name: "pause-combined-strict",
          digest: "333333333333",
          version: "pause-combined-strict@333333333333",
          mode: "pauseReview",
          source: "embedded",
          isDefault: false,
        },
      ],
    };
    const statsWithReviewAndImplicit: PairWriterAbStatsResponse = {
      totalSamples: 2,
      variants: [
        {
          mode: "pauseReview",
          model: "gemma4:31b-mlx",
          promptName: "pause-combined-strict",
          promptDigest: "333333333333",
          promptVersion: "pause-combined-strict@333333333333",
          wins: 2,
          losses: 0,
          ties: 0,
          samples: 2,
          winRate: 1.0,
          meanFirstTokenMs: null,
          meanTotalMs: 1350,
        },
      ],
      matchups: [
        {
          mode: "pauseReview",
          varies: "prompt",
          baseline: {
            model: "gemma4:31b-mlx",
            promptName: "pause-combined-focused",
            promptDigest: "111111111111",
            promptVersion: "pause-combined-focused@111111111111",
          },
          challenger: {
            model: "gemma4:31b-mlx",
            promptName: "pause-combined-strict",
            promptDigest: "333333333333",
            promptVersion: "pause-combined-strict@333333333333",
          },
          baselineWins: 0,
          challengerWins: 2,
          ties: 0,
          samples: 2,
          baselineWinRate: 0,
          challengerWinRate: 1.0,
          baselineMeanFirstTokenMs: null,
          baselineMeanTotalMs: 1700,
          challengerMeanFirstTokenMs: null,
          challengerMeanTotalMs: 1350,
          firstRecordedAt: "2026-12-05T10:00:00.000000Z",
          lastRecordedAt: "2026-12-05T11:00:00.000000Z",
        },
      ],
      findingOutcomes: [
        {
          mode: "pauseReview",
          agent: "weakProse",
          agentLabel: "Weak prose",
          model: "gemma4:31b-mlx",
          promptName: "pause-combined-strict",
          promptDigest: "333333333333",
          promptVersion: "pause-combined-strict@333333333333",
          acted: 3,
          dismissed: 1,
          total: 4,
          actRate: 0.75,
          dismissRate: 0.25,
          firstRecordedAt: "2026-12-05T10:00:00.000000Z",
          lastRecordedAt: "2026-12-05T11:00:00.000000Z",
        },
      ],
      suggestionOutcomes: [
        {
          mode: "conversation",
          model: "gemma4:31b-mlx",
          promptName: "conversation-concise",
          promptDigest: "aa11bb22cc33",
          promptVersion: "conversation-concise@aa11bb22cc33",
          kept: 2,
          edited: 1,
          discarded: 1,
          total: 4,
          keptRate: 0.5,
          editedRate: 0.25,
          discardedRate: 0.25,
          firstRecordedAt: "2026-12-05T10:00:00.000000Z",
          lastRecordedAt: "2026-12-05T11:00:00.000000Z",
        },
      ],
    };

    vi.stubGlobal(
      "fetch",
      vi.fn<(request: Request) => Promise<Response>>(async (request) => {
        const path = new URL(request.url).pathname;
        if (path === "/api/v1/pair-writer/models" && request.method === "GET") {
          return jsonResponse(SAMPLE_MODELS);
        }
        if (path === "/api/v1/pair-writer/models" && request.method === "PUT") {
          modelPuts.push(await request.json());
          return jsonResponse(SAMPLE_MODELS);
        }
        if (
          path === "/api/v1/pair-writer/prompts" &&
          request.method === "GET"
        ) {
          return jsonResponse(promptsWithReviewAlt);
        }
        if (
          path === "/api/v1/pair-writer/prompts" &&
          request.method === "PUT"
        ) {
          promptPuts.push(await request.json());
          return jsonResponse(promptsWithReviewAlt);
        }
        if (
          path === "/api/v1/pair-writer/ab-trial" &&
          request.method === "GET"
        ) {
          return jsonResponse({
            trial: null,
            machineMemoryGb: 32,
            availableModelMemoryGb: 20.0,
          });
        }
        if (
          path === "/api/v1/pair-writer/ab-trial" &&
          request.method === "PUT"
        ) {
          trialPuts.push(await request.json());
          return jsonResponse({
            machineMemoryGb: 32,
            availableModelMemoryGb: 20.0,
            trial: {
              trialId: "e0000000-0000-4000-8000-000000000002",
              mode: "pauseReview",
              baseline: {
                model: "gemma4:31b-mlx",
                promptName: "pause-combined-focused",
                promptDigest: "111111111111",
                promptVersion: "pause-combined-focused@111111111111",
              },
              challenger: {
                model: "gemma4:31b-mlx",
                promptName: "pause-combined-strict",
                promptDigest: "333333333333",
                promptVersion: "pause-combined-strict@333333333333",
              },
              varies: "prompt",
              samplingPercent: 100,
              maxSamples: 10,
              endsAt: null,
              completedSamples: 0,
              active: true,
              endedReason: null,
              startedAt: "2026-12-05T12:00:00.000000Z",
              endedAt: null,
              costEstimate: {
                requiresSecondModelMemory: false,
                combinedMemoryGb: 18.3,
                availableModelMemoryGb: 20.0,
                estimatedExtraSecondsPerSample: 6.2,
                onBattery: false,
                batteryNote:
                  "Prompt-only trial reuses the active model in memory; each sampled short-pause review adds one sequential pass.",
              },
            },
          });
        }
        if (
          path === "/api/v1/pair-writer/ab-stats" &&
          request.method === "GET"
        ) {
          return jsonResponse(statsWithReviewAndImplicit);
        }
        return new Response(null, { status: 404 });
      }),
    );

    renderDialog();
    await screen.findByRole("heading", { name: "Conversation" });

    // Switch to A/B trials tab, pick Short-pause review mode and challenger prompt.
    fireEvent.click(screen.getByRole("tab", { name: "A/B trials" }));
    fireEvent.click(await screen.findByRole("button", { name: /Trial mode/i }));
    fireEvent.click(
      await screen.findByRole("option", { name: "Short-pause review" }),
    );
    fireEvent.click(screen.getByRole("button", { name: /Challenger prompt/i }));
    fireEvent.click(
      await screen.findByRole("option", {
        name: /pause-combined-strict@333333333333/i,
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Start A/B trial" }));

    expect(
      await screen.findByText("Active Short-pause review A/B trial"),
    ).toBeTruthy();
    expect(trialPuts[0]).toMatchObject({
      mode: "pauseReview",
      challengerPrompt: "pause-combined-strict",
    });

    // Switch to Statistics tab: verifies review A/B latency, implicit finding & suggestion tables, and Adopt for pauseReview.
    fireEvent.click(screen.getByRole("tab", { name: "Statistics" }));
    expect(
      await screen.findByText(
        "Background finding outcomes (acted vs dismissed)",
      ),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "Conversation suggestion outcomes (kept, edited, discarded)",
      ),
    ).toBeTruthy();
    expect(screen.getByText("3 / 1")).toBeTruthy();
    expect(screen.getByText("75%")).toBeTruthy();
    expect(screen.getByText("2 / 1 / 1")).toBeTruthy();

    const adoptButtons = screen.getAllByRole("button", { name: "Adopt" });
    fireEvent.click(adoptButtons[0]!);
    await waitFor(() => {
      expect(modelPuts).toContainEqual({ pauseReview: "gemma4:31b-mlx" });
      expect(promptPuts).toContainEqual({
        pauseReview: "pause-combined-strict",
      });
    });
  });
});
