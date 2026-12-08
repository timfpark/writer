import {
  client,
  type ActivityRecordResult,
  type CreateActivityRecordRequest,
  type DailyActivity,
} from "../api/client";
import { read, ServiceError } from "../api/queries";
import {
  localDateIso,
  msUntilNextLocalMidnight,
  splitIntervalByLocalDay,
} from "./activityFormatting";
import {
  openPendingActivityStore,
  type PendingActivityRecord,
  type PendingActivityStore,
} from "./activityPersistence";

export type ActivitySyncStatus = "ok" | "retrying" | "failed";

export interface ActivitySnapshot {
  openDocumentId: string | null;
  localDate: string;
  documentWords: number | null;
  documentActiveSeconds: number;
  todayWords: number;
  todayActiveSeconds: number;
  syncStatus: ActivitySyncStatus;
  pendingCount: number;
}

function acquireFlushLock(
  name: string,
  wait: number,
): Promise<(() => void) | null> {
  const locks = globalThis.navigator?.locks;
  if (!locks) return Promise.resolve(() => {});
  return new Promise((resolve) => {
    locks
      .request(name, { signal: AbortSignal.timeout(wait) }, (lock) => {
        if (!lock) {
          resolve(null);
          return undefined;
        }
        return new Promise<void>((release) => resolve(() => release()));
      })
      .catch(() => resolve(null));
  });
}

export const THINK_TIME_MS = 15_000;
const FLUSH_INTERVAL_MS = 5_000;
const UI_TICK_MS = 1_000;
const INITIAL_RETRY_MS = 2_000;
const MAX_RETRY_MS = 30_000;
const CHANNEL_NAME = "writer.activity";
const FLUSH_LOCK_NAME = "writer-activity-flush";

export interface ActivityApi {
  getDaily(date: string, signal?: AbortSignal): Promise<DailyActivity>;
  recordActivity(
    body: CreateActivityRecordRequest,
    options?: { keepalive?: boolean },
  ): Promise<ActivityRecordResult>;
}

const defaultActivityApi: ActivityApi = {
  getDaily(date, signal) {
    return read(
      client.GET("/api/v1/activity/daily", {
        params: { query: { date } },
        ...(signal ? { signal } : {}),
      }),
    );
  },
  recordActivity(body, options) {
    return read(
      client.POST("/api/v1/activity/records", {
        body,
        ...(options?.keepalive ? { keepalive: true } : {}),
      }),
    );
  },
};

type ActivityBroadcastMessage =
  | { type: "claim"; tabId: string; timestamp: number }
  | {
      type: "synced";
      tabId: string;
      documentId: string;
      localDate: string;
      documentActiveWritingSeconds: number;
      daily: DailyActivity;
    };

export interface ActivityChannel {
  post(message: ActivityBroadcastMessage): void;
  subscribe(listener: (message: ActivityBroadcastMessage) => void): () => void;
  close(): void;
}

function createBrowserChannel(): ActivityChannel | null {
  if (typeof BroadcastChannel === "undefined") return null;
  const bc = new BroadcastChannel(CHANNEL_NAME);
  return {
    post(message) {
      try {
        bc.postMessage(message);
      } catch {
        // Channel may already be closed during unload.
      }
    },
    subscribe(listener) {
      const onMessage = (event: MessageEvent<ActivityBroadcastMessage>) => {
        if (event.data && typeof event.data === "object") {
          listener(event.data);
        }
      };
      bc.addEventListener("message", onMessage);
      return () => bc.removeEventListener("message", onMessage);
    },
    close() {
      bc.close();
    },
  };
}

export interface ActivityTrackerOptions {
  api?: ActivityApi;
  persistence?: PendingActivityStore;
  channel?: ActivityChannel | null;
  now?: () => number;
  isVisible?: () => boolean;
  isFocused?: () => boolean;
  attachWindowEvents?: boolean;
  tabId?: string;
}

function bucketKey(documentId: string, localDate: string): string {
  return `${documentId}|${localDate}`;
}

function parseBucketKey(key: string): {
  documentId: string;
  localDate: string;
} {
  const sep = key.indexOf("|");
  return {
    documentId: key.slice(0, sep),
    localDate: key.slice(sep + 1),
  };
}

function isRetryableError(error: unknown): boolean {
  if (!(error instanceof ServiceError)) return true;
  if (error.httpStatus === undefined) return true;
  return (
    error.httpStatus >= 500 ||
    error.httpStatus === 408 ||
    error.httpStatus === 429
  );
}

/**
 * Tracks live document word count, document lifetime active writing time, and
 * workspace-wide daily words written & active writing time.
 *
 * Uses wall-clock elapsed time capped at THINK_TIME_MS (15 s) after each user
 * edit, retains fractional milliseconds across flushes, splits intervals across
 * local calendar midnights, coordinates across simultaneous tabs, and persists
 * unacknowledged increments in IndexedDB for safe idempotent retry.
 */
export class ActivityTracker {
  private readonly api: ActivityApi;
  private readonly persistence: PendingActivityStore;
  private readonly channel: ActivityChannel | null;
  private readonly now: () => number;
  private readonly isVisible: () => boolean;
  private readonly isFocused: () => boolean;
  private readonly tabId: string;

  private openDocumentId: string | null = null;
  private documentWords: number | null = null;
  private currentLocalDate: string;

  // Authoritative server baselines.
  private readonly serverDocSeconds = new Map<string, number>();
  private readonly serverDaily = new Map<
    string,
    { words: number; seconds: number }
  >();

  // Unflushed local increments (fractional ms + whole words) keyed by `docId|localDate`.
  private readonly unflushedMs = new Map<string, number>();
  private readonly unflushedWords = new Map<string, number>();

  // Sealed records persisted in IndexedDB waiting for server acknowledgement.
  private readonly pending = new Map<string, PendingActivityRecord>();
  private readonly inFlight = new Set<string>();
  // Records rejected with a non-retryable 4xx so newer records still flush.
  private readonly rejected = new Set<string>();

  // Active think-time interval state.
  private active = false;
  private lastSampleTimeMs: number | null = null;
  private lastEditTimeMs: number | null = null;

  private syncStatus: ActivitySyncStatus = "ok";
  private retryDelayMs = INITIAL_RETRY_MS;
  private disposed = false;

  private tickTimer: ReturnType<typeof setInterval> | null = null;
  private flushTimer: ReturnType<typeof setTimeout> | null = null;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private midnightTimer: ReturnType<typeof setTimeout> | null = null;

  private readonly listeners = new Set<() => void>();
  private snapshot: ActivitySnapshot;
  private readonly cleanups: Array<() => void> = [];

  constructor(options: ActivityTrackerOptions = {}) {
    this.api = options.api ?? defaultActivityApi;
    this.persistence = options.persistence ?? openPendingActivityStore();
    this.channel =
      options.channel === undefined ? createBrowserChannel() : options.channel;
    this.now = options.now ?? (() => Date.now());
    this.isVisible =
      options.isVisible ??
      (() =>
        typeof document === "undefined" ||
        document.visibilityState !== "hidden");
    this.isFocused =
      options.isFocused ??
      (() =>
        typeof document === "undefined" ||
        typeof document.hasFocus !== "function" ||
        document.hasFocus());
    this.tabId = options.tabId ?? crypto.randomUUID();
    this.currentLocalDate = localDateIso(new Date(this.now()));
    this.snapshot = this.computeSnapshot();

    if (this.channel) {
      const unsubscribe = this.channel.subscribe((msg) => {
        if (msg.tabId === this.tabId) return;
        if (msg.type === "claim") {
          this.pause("remote-claim", Math.min(this.now(), msg.timestamp));
        } else if (msg.type === "synced") {
          if (!this.hasPendingForDoc(msg.documentId)) {
            this.mergeServerDocSeconds(
              msg.documentId,
              msg.documentActiveWritingSeconds,
            );
          }
          if (!this.hasPendingForDate(msg.localDate)) {
            this.mergeServerDaily(
              msg.localDate,
              msg.daily.wordsWritten,
              msg.daily.activeWritingSeconds,
            );
          }
          this.emit();
        }
      });
      this.cleanups.push(unsubscribe);
    }

    if (options.attachWindowEvents !== false && typeof window !== "undefined") {
      const onBlur = () => {
        this.pause("blur");
      };
      const onVisibility = () => {
        if (document.visibilityState === "hidden") {
          this.pause("hidden");
        }
      };
      const onPageHide = () => {
        this.pause("unload");
      };
      const onOnline = () => {
        if (this.hasRetryablePending()) {
          this.retryDelayMs = INITIAL_RETRY_MS;
          void this.flushPending();
        }
      };
      window.addEventListener("blur", onBlur);
      document.addEventListener("visibilitychange", onVisibility);
      window.addEventListener("pagehide", onPageHide);
      window.addEventListener("online", onOnline);
      this.cleanups.push(() => {
        window.removeEventListener("blur", onBlur);
        document.removeEventListener("visibilitychange", onVisibility);
        window.removeEventListener("pagehide", onPageHide);
        window.removeEventListener("online", onOnline);
      });
    }

    this.scheduleMidnightRollover();
    void this.hydrateAndSync();
  }

  dispose(): void {
    if (this.disposed) return;
    this.pause("close");
    this.disposed = true;
    this.stopTickTimer();
    if (this.flushTimer !== null) {
      clearTimeout(this.flushTimer);
      this.flushTimer = null;
    }
    if (this.retryTimer !== null) {
      clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    if (this.midnightTimer !== null) {
      clearTimeout(this.midnightTimer);
      this.midnightTimer = null;
    }
    for (const cleanup of this.cleanups) cleanup();
    this.cleanups.length = 0;
    this.channel?.close();
    this.listeners.clear();
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getSnapshot = (): ActivitySnapshot => {
    return this.snapshot;
  };

  setOpenDocument(documentId: string | null): void {
    if (this.openDocumentId === documentId) return;
    if (this.openDocumentId !== null) {
      this.pause(documentId === null ? "close" : "switch");
    }
    this.openDocumentId = documentId;
    this.documentWords = null;
    this.emit();
  }

  setDocumentWordCount(documentId: string, words: number): void {
    if (this.openDocumentId !== documentId) return;
    const safe = Math.max(0, Math.floor(words));
    if (this.documentWords === safe) return;
    this.documentWords = safe;
    this.emit();
  }

  syncDocumentServerSeconds(
    documentId: string,
    activeWritingSeconds: number,
  ): void {
    if (this.hasInFlightForDoc(documentId)) return;
    if (this.mergeServerDocSeconds(documentId, activeWritingSeconds)) {
      this.emit();
    }
  }

  /**
   * Called on every document edit in the editor. Updates document words
   * immediately; when `isUserEdit` is true and the document is open, visible,
   * and focused, starts or extends active writing time and credits eligible words.
   */
  recordEditorActivity(
    documentId: string,
    totalDocumentWords: number,
    isUserEdit: boolean,
    eligibleWordsAdded: number,
  ): void {
    if (this.disposed || this.openDocumentId !== documentId) return;
    const safeDocWords = Math.max(0, Math.floor(totalDocumentWords));
    this.documentWords = safeDocWords;

    if (!isUserEdit) {
      this.emit();
      return;
    }

    const nowMs = this.now();
    this.checkMidnight(nowMs);

    const safeWords = Math.max(0, Math.floor(eligibleWordsAdded));
    if (safeWords > 0) {
      const key = bucketKey(documentId, this.currentLocalDate);
      this.unflushedWords.set(
        key,
        (this.unflushedWords.get(key) ?? 0) + safeWords,
      );
    }

    if (this.isVisible() && this.isFocused()) {
      if (this.active) {
        this.advanceActive(nowMs);
      }
      this.active = true;
      this.lastSampleTimeMs = nowMs;
      this.lastEditTimeMs = nowMs;
      this.startTickTimer();
      this.channel?.post({
        type: "claim",
        tabId: this.tabId,
        timestamp: nowMs,
      });
    }

    this.scheduleFlush();
    this.emit();
  }

  /** Advances active time to `now()` — exposed for deterministic tests as well as the 1 s tick. */
  tick(): void {
    if (this.disposed) return;
    const nowMs = this.now();
    const dateChanged = this.checkMidnight(nowMs);
    let stopped = false;
    if (this.active) {
      stopped = this.advanceActive(nowMs);
    }
    if (stopped) {
      this.stopTickTimer();
      void this.sealAndFlush(false);
    } else if (dateChanged) {
      void this.sealAndFlush(false);
    }
    this.emit();
  }

  /** Immediately pauses active time and flushes sealed records best-effort. */
  pause(
    reason:
      | "blur"
      | "hidden"
      | "switch"
      | "close"
      | "unload"
      | "remote-claim" = "blur",
    cutoffMs?: number,
  ): void {
    const nowMs = cutoffMs ?? this.now();
    this.checkMidnight(nowMs);
    if (this.active) {
      this.advanceActive(nowMs);
      this.active = false;
      this.lastSampleTimeMs = null;
      this.lastEditTimeMs = null;
      this.stopTickTimer();
    }
    const keepalive = reason === "unload" || reason === "hidden";
    void this.sealAndFlush(keepalive);
    this.emit();
  }

  /** Forces an immediate flush of whole seconds and words and retries any failed records. */
  async flushNow(): Promise<void> {
    const nowMs = this.now();
    this.checkMidnight(nowMs);
    if (this.active) {
      const stopped = this.advanceActive(nowMs);
      if (stopped) this.stopTickTimer();
    }
    this.retryDelayMs = INITIAL_RETRY_MS;
    await this.sealAndFlush(false);
    this.emit();
  }

  retrySync(): void {
    this.rejected.clear();
    this.retryDelayMs = INITIAL_RETRY_MS;
    if (this.retryTimer !== null) {
      clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    void this.flushPending();
  }

  private async hydrateAndSync(): Promise<void> {
    try {
      const stored = await this.persistence.all();
      if (this.disposed) return;
      for (const rec of stored) {
        if (!this.pending.has(rec.activityId)) {
          this.pending.set(rec.activityId, rec);
        }
      }
      if (this.pending.size > 0) {
        this.emit();
        await this.flushPending();
      }
    } catch {
      // Storage unavailable; continue with in-memory state.
    }
    if (!this.disposed) {
      await this.fetchDaily(this.currentLocalDate);
    }
  }

  private async fetchDaily(date: string): Promise<void> {
    if (this.hasInFlightForDate(date)) return;
    try {
      const daily = await this.api.getDaily(date);
      if (this.disposed || this.hasInFlightForDate(date)) return;
      if (
        this.mergeServerDaily(
          daily.date,
          daily.wordsWritten,
          daily.activeWritingSeconds,
        )
      ) {
        this.emit();
      }
    } catch {
      // Daily summary will reconcile on next successful activity flush or retry.
    }
  }

  /**
   * Advances elapsed active time up to `Math.min(nowMs, lastEditTimeMs + THINK_TIME_MS)`.
   * Returns `true` when the think-time allowance has expired and the timer stopped.
   */
  private advanceActive(nowMs: number): boolean {
    if (
      !this.active ||
      this.openDocumentId === null ||
      this.lastSampleTimeMs === null ||
      this.lastEditTimeMs === null
    ) {
      return false;
    }
    const deadlineMs = this.lastEditTimeMs + THINK_TIME_MS;
    const effectiveEndMs = Math.min(nowMs, deadlineMs);
    if (effectiveEndMs > this.lastSampleTimeMs) {
      const segments = splitIntervalByLocalDay(
        this.lastSampleTimeMs,
        effectiveEndMs,
      );
      for (const seg of segments) {
        const key = bucketKey(this.openDocumentId, seg.localDate);
        this.unflushedMs.set(
          key,
          (this.unflushedMs.get(key) ?? 0) + seg.durationMs,
        );
      }
      this.lastSampleTimeMs = effectiveEndMs;
    }
    if (nowMs >= deadlineMs) {
      this.active = false;
      this.lastSampleTimeMs = null;
      this.lastEditTimeMs = null;
      return true;
    }
    return false;
  }

  private checkMidnight(nowMs: number): boolean {
    const nextDate = localDateIso(new Date(nowMs));
    if (nextDate === this.currentLocalDate) return false;
    this.currentLocalDate = nextDate;
    this.scheduleMidnightRollover();
    void this.fetchDaily(nextDate);
    return true;
  }

  private scheduleMidnightRollover(): void {
    if (this.midnightTimer !== null) {
      clearTimeout(this.midnightTimer);
      this.midnightTimer = null;
    }
    if (this.disposed) return;
    const delay = msUntilNextLocalMidnight(this.now()) + 50;
    this.midnightTimer = setTimeout(() => {
      this.midnightTimer = null;
      this.tick();
    }, delay);
  }

  private startTickTimer(): void {
    if (this.tickTimer !== null || this.disposed) return;
    this.tickTimer = setInterval(() => {
      this.tick();
    }, UI_TICK_MS);
  }

  private stopTickTimer(): void {
    if (this.tickTimer !== null) {
      clearInterval(this.tickTimer);
      this.tickTimer = null;
    }
  }

  private scheduleFlush(): void {
    if (this.flushTimer !== null || this.disposed) return;
    this.flushTimer = setTimeout(() => {
      this.flushTimer = null;
      if (this.disposed) return;
      const nowMs = this.now();
      this.checkMidnight(nowMs);
      if (this.active) {
        const stopped = this.advanceActive(nowMs);
        if (stopped) this.stopTickTimer();
      }
      void this.sealAndFlush(false);
    }, FLUSH_INTERVAL_MS);
  }

  /**
   * Moves whole seconds (`>= 1 s`) and words (`>= 1`) from unflushed buckets into
   * durable IndexedDB pending records, retaining fractional ms (`< 1000`), then flushes.
   */
  private async sealAndFlush(keepalive: boolean): Promise<void> {
    const keys = new Set<string>([
      ...this.unflushedMs.keys(),
      ...this.unflushedWords.keys(),
    ]);
    const sealed: PendingActivityRecord[] = [];
    for (const key of keys) {
      const ms = this.unflushedMs.get(key) ?? 0;
      const wholeSeconds = Math.floor(ms / 1000);
      const words = this.unflushedWords.get(key) ?? 0;
      if (wholeSeconds <= 0 && words <= 0) continue;

      const remainderMs = ms - wholeSeconds * 1000;
      if (remainderMs > 0) this.unflushedMs.set(key, remainderMs);
      else this.unflushedMs.delete(key);
      this.unflushedWords.delete(key);

      const { documentId, localDate } = parseBucketKey(key);
      const record: PendingActivityRecord = {
        activityId: crypto.randomUUID(),
        documentId,
        localDate,
        activeSeconds: wholeSeconds,
        wordsWritten: words,
        createdAt: this.now(),
      };
      this.pending.set(record.activityId, record);
      sealed.push(record);
    }

    if (sealed.length > 0) {
      this.emit();
      await Promise.all(
        sealed.map((record) =>
          this.persistence.put(record).catch(() => {
            // Even if IndexedDB rejects, keep in memory and still attempt HTTP flush.
          }),
        ),
      );
    }

    if (this.pending.size > 0) {
      await this.flushPending(keepalive);
    }
  }

  private async flushPending(keepalive = false): Promise<void> {
    if (!this.hasRetryablePending()) return;

    const release = keepalive
      ? null
      : await acquireFlushLock(FLUSH_LOCK_NAME, 2_000);
    try {
      const queue = [...this.pending.values()]
        .filter((record) => !this.rejected.has(record.activityId))
        .sort((a, b) => a.createdAt - b.createdAt);
      for (const record of queue) {
        if (
          this.inFlight.has(record.activityId) ||
          this.rejected.has(record.activityId)
        ) {
          continue;
        }
        this.inFlight.add(record.activityId);
        try {
          const result = await this.api.recordActivity(
            {
              activityId: record.activityId,
              documentId: record.documentId,
              localDate: record.localDate,
              activeSeconds: record.activeSeconds,
              wordsWritten: record.wordsWritten,
            },
            { keepalive },
          );
          this.inFlight.delete(record.activityId);
          this.pending.delete(record.activityId);
          this.rejected.delete(record.activityId);
          await this.persistence.delete(record.activityId).catch(() => {});

          this.mergeServerDocSeconds(
            result.documentId,
            result.documentActiveWritingSeconds,
          );
          this.mergeServerDaily(
            result.daily.date,
            result.daily.wordsWritten,
            result.daily.activeWritingSeconds,
          );
          this.channel?.post({
            type: "synced",
            tabId: this.tabId,
            documentId: result.documentId,
            localDate: result.localDate,
            documentActiveWritingSeconds: result.documentActiveWritingSeconds,
            daily: result.daily,
          });

          if (this.pending.size === 0) {
            this.syncStatus = "ok";
            this.retryDelayMs = INITIAL_RETRY_MS;
          } else if (this.rejected.size > 0 && !this.hasRetryablePending()) {
            this.syncStatus = "failed";
          }
          this.emit();
        } catch (error) {
          this.inFlight.delete(record.activityId);
          if (isRetryableError(error)) {
            this.syncStatus = "retrying";
            this.scheduleRetry();
            this.emit();
            break;
          }
          this.rejected.add(record.activityId);
          this.syncStatus = "failed";
          this.emit();
        }
      }
    } finally {
      release?.();
    }
  }

  private scheduleRetry(): void {
    if (this.retryTimer !== null || this.disposed) return;
    const delay = this.retryDelayMs;
    this.retryDelayMs = Math.min(MAX_RETRY_MS, this.retryDelayMs * 2);
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null;
      if (!this.disposed && this.hasRetryablePending()) {
        void this.flushPending();
      }
    }, delay);
  }

  private mergeServerDocSeconds(documentId: string, seconds: number): boolean {
    const safe = Math.max(0, Math.floor(seconds));
    const prev = this.serverDocSeconds.get(documentId) ?? 0;
    const next = Math.max(prev, safe);
    if (this.serverDocSeconds.has(documentId) && next === prev) return false;
    this.serverDocSeconds.set(documentId, next);
    return true;
  }

  private mergeServerDaily(
    date: string,
    wordsWritten: number,
    activeWritingSeconds: number,
  ): boolean {
    const safeWords = Math.max(0, Math.floor(wordsWritten));
    const safeSeconds = Math.max(0, Math.floor(activeWritingSeconds));
    const prev = this.serverDaily.get(date);
    const nextWords = Math.max(prev?.words ?? 0, safeWords);
    const nextSeconds = Math.max(prev?.seconds ?? 0, safeSeconds);
    if (prev && prev.words === nextWords && prev.seconds === nextSeconds) {
      return false;
    }
    this.serverDaily.set(date, { words: nextWords, seconds: nextSeconds });
    return true;
  }

  private hasRetryablePending(): boolean {
    for (const id of this.pending.keys()) {
      if (!this.rejected.has(id)) return true;
    }
    return false;
  }

  private hasPendingForDoc(documentId: string): boolean {
    for (const rec of this.pending.values()) {
      if (rec.documentId === documentId) return true;
    }
    return false;
  }

  private hasInFlightForDoc(documentId: string): boolean {
    for (const id of this.inFlight) {
      if (this.pending.get(id)?.documentId === documentId) return true;
    }
    return false;
  }

  private hasPendingForDate(date: string): boolean {
    for (const rec of this.pending.values()) {
      if (rec.localDate === date) return true;
    }
    return false;
  }

  private hasInFlightForDate(date: string): boolean {
    for (const id of this.inFlight) {
      if (this.pending.get(id)?.localDate === date) return true;
    }
    return false;
  }

  private computeSnapshot(): ActivitySnapshot {
    const docId = this.openDocumentId;
    const today = this.currentLocalDate;

    let docSeconds = docId ? (this.serverDocSeconds.get(docId) ?? 0) : 0;
    if (docId) {
      for (const rec of this.pending.values()) {
        if (rec.documentId === docId) docSeconds += rec.activeSeconds;
      }
      for (const [key, ms] of this.unflushedMs) {
        if (parseBucketKey(key).documentId === docId) {
          docSeconds += Math.floor(ms / 1000);
        }
      }
    }

    const serverToday = this.serverDaily.get(today) ?? { words: 0, seconds: 0 };
    let todayWords = serverToday.words;
    let todaySeconds = serverToday.seconds;

    for (const rec of this.pending.values()) {
      if (rec.localDate === today) {
        todayWords += rec.wordsWritten;
        todaySeconds += rec.activeSeconds;
      }
    }
    for (const [key, words] of this.unflushedWords) {
      if (parseBucketKey(key).localDate === today) todayWords += words;
    }
    for (const [key, ms] of this.unflushedMs) {
      if (parseBucketKey(key).localDate === today) {
        todaySeconds += Math.floor(ms / 1000);
      }
    }

    return {
      openDocumentId: docId,
      localDate: today,
      documentWords: this.documentWords,
      documentActiveSeconds: docSeconds,
      todayWords,
      todayActiveSeconds: todaySeconds,
      syncStatus: this.syncStatus,
      pendingCount: this.pending.size,
    };
  }

  private emit(): void {
    const next = this.computeSnapshot();
    const prev = this.snapshot;
    if (
      prev.openDocumentId === next.openDocumentId &&
      prev.localDate === next.localDate &&
      prev.documentWords === next.documentWords &&
      prev.documentActiveSeconds === next.documentActiveSeconds &&
      prev.todayWords === next.todayWords &&
      prev.todayActiveSeconds === next.todayActiveSeconds &&
      prev.syncStatus === next.syncStatus &&
      prev.pendingCount === next.pendingCount
    ) {
      return;
    }
    this.snapshot = next;
    for (const listener of this.listeners) listener();
  }
}
