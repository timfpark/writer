import { queryOptions } from "@tanstack/react-query";
import {
  client,
  type AbStatsExport,
  type PairWriterAbTrialResponse,
  type PairWriterPromptsResponse,
  type ReplacePairWriterAbTrialRequest,
  type ReplacePairWriterPromptsRequest,
} from "./client";
import { read, send } from "./queries";

// Prompt catalog, A/B trial configuration, and zero-prose statistics queries
// kept in a dedicated module so they stay in the lazy ModelSettingsDialog chunk
// rather than inflating the eager open-document bundle.
export const pairWriterPromptsQueryOptions = queryOptions({
  queryKey: ["pair-writer", "prompts"],
  staleTime: 0,
  gcTime: 0,
  retry: false,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  queryFn: ({ signal }) =>
    read(client.GET("/api/v1/pair-writer/prompts", { signal })),
});

export function replacePairWriterPrompts(
  body: ReplacePairWriterPromptsRequest,
  signal?: AbortSignal,
): Promise<PairWriterPromptsResponse> {
  return read(
    client.PUT("/api/v1/pair-writer/prompts", {
      body,
      ...(signal ? { signal } : {}),
    }),
  );
}

export const pairWriterAbTrialQueryOptions = queryOptions({
  queryKey: ["pair-writer", "ab-trial"],
  staleTime: 0,
  gcTime: 0,
  retry: false,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  queryFn: ({ signal }) =>
    read(client.GET("/api/v1/pair-writer/ab-trial", { signal })),
});

export function replacePairWriterAbTrial(
  body: ReplacePairWriterAbTrialRequest,
  signal?: AbortSignal,
): Promise<PairWriterAbTrialResponse> {
  return read(
    client.PUT("/api/v1/pair-writer/ab-trial", {
      body,
      ...(signal ? { signal } : {}),
    }),
  );
}

export function deletePairWriterAbTrial(signal?: AbortSignal): Promise<void> {
  return send(
    client.DELETE("/api/v1/pair-writer/ab-trial", {
      ...(signal ? { signal } : {}),
    }),
  );
}

export const pairWriterAbStatsQueryOptions = queryOptions({
  queryKey: ["pair-writer", "ab-stats"],
  staleTime: 0,
  gcTime: 0,
  retry: false,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  queryFn: ({ signal }) =>
    read(client.GET("/api/v1/pair-writer/ab-stats", { signal })),
});

export function exportPairWriterAbStats(
  signal?: AbortSignal,
): Promise<AbStatsExport> {
  return read(
    client.GET("/api/v1/pair-writer/ab-stats/export", {
      ...(signal ? { signal } : {}),
    }),
  );
}
