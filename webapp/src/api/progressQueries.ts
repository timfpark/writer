import { queryOptions } from "@tanstack/react-query";
import { client, type ProgressGroupBy, type ProgressReport } from "./client";
import { read } from "./queries";

// ADR 0015 writing progress queries, kept in a dedicated module so they stay
// in the lazy ProgressView chunk rather than inflating the eager shell bundle.

export const progressQueryKeyPrefix = ["progress"] as const;

export interface ProgressQueryParams {
  from?: string;
  to?: string;
  itemId?: string;
  groupBy?: ProgressGroupBy;
  tzOffsetMin?: number;
}

export function getProgress(
  params: ProgressQueryParams = {},
  signal?: AbortSignal,
): Promise<ProgressReport> {
  const query: {
    from?: string;
    to?: string;
    itemId?: string;
    groupBy?: ProgressGroupBy;
    tzOffsetMin?: number;
  } = {};
  if (params.from !== undefined) query.from = params.from;
  if (params.to !== undefined) query.to = params.to;
  if (params.itemId !== undefined) query.itemId = params.itemId;
  if (params.groupBy !== undefined) query.groupBy = params.groupBy;
  if (params.tzOffsetMin !== undefined) query.tzOffsetMin = params.tzOffsetMin;
  return read(
    client.GET("/api/v1/progress", {
      params: { query },
      ...(signal ? { signal } : {}),
    }),
  );
}

export function progressQueryOptions(params: ProgressQueryParams = {}) {
  return queryOptions({
    queryKey: [
      ...progressQueryKeyPrefix,
      params.from ?? null,
      params.to ?? null,
      params.itemId ?? null,
      params.groupBy ?? "day",
      params.tzOffsetMin ?? 0,
    ] as const,
    staleTime: 10_000,
    queryFn: ({ signal }) => getProgress(params, signal),
  });
}
