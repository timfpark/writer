import { infiniteQueryOptions, queryOptions } from "@tanstack/react-query";
import {
  client,
  type Commit,
  type CommitKind,
  type CommitList,
  type CommitRestoreResult,
  type CreateCommitRequest,
  type CreateCommitRestoreRequest,
} from "./client";
import { isDocumentId, read } from "./queries";

// ADR 0015 commit history queries and mutations, kept in a dedicated module so
// they stay in the lazy HistoryView chunk rather than inflating the eager
// open-document bundle.

export const commitsQueryKeyPrefix = ["commits"] as const;

export const workingContentQueryKeyPrefix = [
  "history",
  "working-content",
] as const;

export const defaultCommitsPageSize = 20;

export interface ListCommitsParams {
  cursor?: string;
  limit?: number;
  kind?: CommitKind;
  itemId?: string;
}

export function listCommits(
  params: ListCommitsParams = {},
  signal?: AbortSignal,
): Promise<CommitList> {
  const query: {
    cursor?: string;
    limit?: number;
    kind?: CommitKind;
    itemId?: string;
  } = {};
  if (params.cursor !== undefined) query.cursor = params.cursor;
  if (params.limit !== undefined) query.limit = params.limit;
  if (params.kind !== undefined) query.kind = params.kind;
  if (params.itemId !== undefined) query.itemId = params.itemId;
  return read(
    client.GET("/api/v1/commits", {
      params: { query },
      ...(signal ? { signal } : {}),
    }),
  );
}

export function commitsInfiniteQueryOptions(
  params: { itemId?: string; limit?: number } = {},
) {
  const limit = params.limit ?? defaultCommitsPageSize;
  return infiniteQueryOptions({
    queryKey: [
      ...commitsQueryKeyPrefix,
      "list",
      params.itemId ?? null,
      limit,
    ] as const,
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam, signal }) =>
      listCommits(
        {
          ...(pageParam !== undefined ? { cursor: pageParam } : {}),
          ...(params.itemId !== undefined ? { itemId: params.itemId } : {}),
          limit,
        },
        signal,
      ),
    getNextPageParam: (lastPage) => lastPage.nextCursor ?? undefined,
  });
}

export function isCommitId(value: string): boolean {
  return /^[0-9a-f]{64}$/.test(value);
}

export function commitTreeQueryOptions(commitId: string) {
  return queryOptions({
    queryKey: ["commits", commitId, "tree"] as const,
    enabled: isCommitId(commitId),
    staleTime: Infinity,
    queryFn: ({ signal }) =>
      read(
        client.GET("/api/v1/commits/{commitId}/tree", {
          params: { path: { commitId } },
          signal,
        }),
      ),
  });
}

export function commitDocumentQueryOptions(
  commitId: string,
  documentId: string,
) {
  return queryOptions({
    queryKey: ["commits", commitId, "documents", documentId] as const,
    enabled: isCommitId(commitId) && isDocumentId(documentId),
    staleTime: Infinity,
    queryFn: ({ signal }) =>
      read(
        client.GET("/api/v1/commits/{commitId}/documents/{documentId}", {
          params: { path: { commitId, documentId } },
          signal,
        }),
      ),
  });
}

// Reads a working document's content for history comparison without touching
// the open editor's cached content query.
export function workingDocumentContentQueryOptions(documentId: string) {
  return queryOptions({
    queryKey: [...workingContentQueryKeyPrefix, documentId] as const,
    enabled: isDocumentId(documentId),
    staleTime: 0,
    gcTime: 0,
    refetchOnWindowFocus: false,
    queryFn: ({ signal }) =>
      read(
        client.GET("/api/v1/documents/{documentId}/content", {
          params: { path: { documentId } },
          signal,
        }),
      ),
  });
}

export function createCommit(
  body: CreateCommitRequest,
  signal?: AbortSignal,
): Promise<Commit> {
  return read(
    client.POST("/api/v1/commits", {
      body,
      ...(signal ? { signal } : {}),
    }),
  );
}

export function createCommitRestore(
  commitId: string,
  body: CreateCommitRestoreRequest,
  signal?: AbortSignal,
): Promise<CommitRestoreResult> {
  return read(
    client.POST("/api/v1/commits/{commitId}/restores", {
      params: { path: { commitId } },
      body,
      ...(signal ? { signal } : {}),
    }),
  );
}
