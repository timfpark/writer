import { QueryClientProvider } from "@tanstack/react-query";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PairWriterModelsResponse } from "../api/client";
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

function stubFetch(respond: (request: Request) => Promise<Response>) {
  const fetchMock = vi.fn<(request: Request) => Promise<Response>>(respond);
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

function renderDialog(props?: { onModelsUpdated?: () => void }) {
  const queryClient = createQueryClient();
  return render(
    <QueryClientProvider client={queryClient}>
      <ModelSettingsDialog
        onClose={() => {}}
        {...(props?.onModelsUpdated
          ? { onModelsUpdated: props.onModelsUpdated }
          : {})}
      />
    </QueryClientProvider>,
  );
}

function sampleResponse(
  overrides: Partial<PairWriterModelsResponse> = {},
): PairWriterModelsResponse {
  return {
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
        ready: false,
        issue: "modelMissing",
        detail:
          "Model 'muse-glimmer:30b-mlx' is not installed in Ollama. Run: ollama pull muse-glimmer:30b-mlx",
        memoryWarning: null,
      },
    },
    combinedMemoryWarning:
      "Selected models together need about 35.6 GB when loaded side by side (recommended for 48 GB+ machines), exceeding this 32 GB machine's ~20.0 GB model budget.",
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
        sizeBytes: 19_000_000_000,
        family: "gemma4",
        parameterSize: "31.7B",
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
        name: "qwen3.8:27b-mlx",
        locality: "local",
        provider: "ollama",
        tier: null,
        sku: null,
        dataBoundary: null,
        pricing: null,
        recommended: false,
        note: null,
        sizeBytes: 16_000_000_000,
        family: "qwen3",
        parameterSize: "27B",
        quantization: "nvfp4",
        measured: {
          peakMemoryGb: 15.0,
          ttftSeconds: 15.1,
          tokensPerSecond: 48,
          recommendedMachineGb: 32,
        },
        estimatedMemoryGb: 15.0,
        exceedsMachineMemory: false,
      },
    ],
    ...overrides,
  };
}

describe("ModelSettingsDialog", () => {
  it("lists pulled models with ADR 0010 measurements, warns on missing/memory, and switches models", async () => {
    const initial = sampleResponse();
    const switched = sampleResponse({
      settings: {
        ...initial.settings,
        conversation: {
          ...initial.settings.conversation,
          model: "qwen3.8:27b-mlx",
          customized: true,
        },
      },
    });

    const putBodies: unknown[] = [];
    stubFetch(async (request) => {
      if (request.method === "GET") {
        return jsonResponse(initial);
      }
      if (request.method === "PUT") {
        putBodies.push(await request.json());
        return jsonResponse(switched);
      }
      return new Response(null, { status: 404 });
    });
    const onModelsUpdated = vi.fn<() => void>();

    renderDialog({ onModelsUpdated });

    expect(await screen.findByText(/Machine memory: 32 GB/i)).toBeTruthy();
    expect(
      screen.getByText(/Selected models together need about 35\.6 GB/i),
    ).toBeTruthy();
    expect(
      screen.getByText(/Model 'muse-glimmer:30b-mlx' is not installed/i),
    ).toBeTruthy();
    expect(
      screen.getAllByText(
        /ADR 0010 measured · 18\.3 GB peak · 2\.0 s first token · 38 tok\/s/,
      ).length,
    ).toBeGreaterThanOrEqual(1);

    const convTrigger = screen.getByRole("button", {
      name: /Conversation model/i,
    });
    fireEvent.click(convTrigger);
    const qwenOption = await screen.findByRole("option", {
      name: /qwen3\.8:27b-mlx/i,
    });
    fireEvent.click(qwenOption);

    await waitFor(() => {
      expect(putBodies).toEqual([{ conversation: "qwen3.8:27b-mlx" }]);
    });
    expect(onModelsUpdated).toHaveBeenCalledTimes(1);
    expect(
      await screen.findByText(
        /Switched Conversation model to qwen3\.8:27b-mlx/i,
      ),
    ).toBeTruthy();
  });

  it("refuses an unpulled model tag and explains why", async () => {
    const initial = sampleResponse();
    stubFetch(async (request) => {
      if (request.method === "GET") {
        return jsonResponse(initial);
      }
      return problemResponse(422, {
        type: "about:blank",
        title: "Unprocessable Entity",
        status: 422,
        detail: "The request body is invalid.",
        code: "validationFailed",
        errors: [
          {
            pointer: "/conversation",
            detail:
              "The selected model is not pulled in Ollama. Pull it with `ollama pull` first.",
          },
        ],
      });
    });

    renderDialog();
    await screen.findByText(/Machine memory: 32 GB/i);

    const input = screen.getByRole("textbox", { name: "Model tag" });
    fireEvent.change(input, { target: { value: "llama3:99b-missing" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/llama3:99b-missing/);
    expect(alert.textContent).toMatch(/ollama pull llama3:99b-missing/);
  });

  it("rejects malformed model tags without suggesting ollama pull", async () => {
    const initial = sampleResponse();
    const fetchMock = stubFetch(async (request) => {
      if (request.method === "GET") {
        return jsonResponse(initial);
      }
      return new Response(null, { status: 500 });
    });

    renderDialog();
    await screen.findByText(/Machine memory: 32 GB/i);

    const input = screen.getByRole("textbox", { name: "Model tag" });
    fireEvent.change(input, { target: { value: "gemma4 31b" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/spaces or control characters/i);
    expect(alert.textContent).not.toMatch(/ollama pull/i);
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("warns when Ollama is unreachable and disables switching", async () => {
    const unreachable = sampleResponse({
      runtimeReachable: false,
      runtimeIssue: "runtimeUnreachable",
      runtimeDetail:
        "Ollama is not reachable at http://127.0.0.1:11434. Start Ollama or check OLLAMA_HOST.",
      items: [],
      combinedMemoryWarning: null,
    });
    stubFetch(async () => jsonResponse(unreachable));

    renderDialog();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/Ollama is not reachable/i);
    const convTrigger = screen.getByRole("button", {
      name: /Conversation model/i,
    });
    expect(convTrigger).toHaveProperty("disabled", true);
  });
});
