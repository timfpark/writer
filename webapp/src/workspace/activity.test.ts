import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  ActivityRecordResult,
  CreateActivityRecordRequest,
  DailyActivity,
} from "../api/client";
import { ServiceError } from "../api/queries";
import {
  ActivityTracker,
  type ActivityApi,
  type ActivityChannel,
} from "./activity";
import { memoryPendingActivityStore } from "./activityPersistence";

class MockServer implements ActivityApi {
  readonly records = new Map<string, CreateActivityRecordRequest>();
  readonly docSeconds = new Map<string, number>();
  readonly daily = new Map<string, { words: number; seconds: number }>();
  failNext = 0;
  failStatus: number | undefined = undefined;

  getDaily(date: string): Promise<DailyActivity> {
    const day = this.daily.get(date) ?? { words: 0, seconds: 0 };
    return Promise.resolve({
      date,
      wordsWritten: day.words,
      activeWritingSeconds: day.seconds,
    });
  }

  recordActivity(
    body: CreateActivityRecordRequest,
  ): Promise<ActivityRecordResult> {
    if (this.failNext > 0) {
      this.failNext -= 1;
      return Promise.reject(new ServiceError(undefined, this.failStatus));
    }
    if (!this.records.has(body.activityId)) {
      this.records.set(body.activityId, body);
      this.docSeconds.set(
        body.documentId,
        (this.docSeconds.get(body.documentId) ?? 0) + body.activeSeconds,
      );
      const day = this.daily.get(body.localDate) ?? { words: 0, seconds: 0 };
      day.words += body.wordsWritten;
      day.seconds += body.activeSeconds;
      this.daily.set(body.localDate, day);
    }
    const day = this.daily.get(body.localDate) ?? { words: 0, seconds: 0 };
    return Promise.resolve({
      activityId: body.activityId,
      documentId: body.documentId,
      localDate: body.localDate,
      documentActiveWritingSeconds: this.docSeconds.get(body.documentId) ?? 0,
      daily: {
        date: body.localDate,
        wordsWritten: day.words,
        activeWritingSeconds: day.seconds,
      },
    });
  }
}

class MockChannelBus {
  private readonly listeners = new Set<
    (msg: Parameters<ActivityChannel["post"]>[0]) => void
  >();

  createPeer(): ActivityChannel {
    return {
      post: (msg) => {
        for (const listener of this.listeners) listener(msg);
      },
      subscribe: (listener) => {
        this.listeners.add(listener);
        return () => this.listeners.delete(listener);
      },
      close: () => {},
    };
  }
}

describe("ActivityTracker", () => {
  const trackers: ActivityTracker[] = [];
  afterEach(() => {
    while (trackers.length > 0) trackers.pop()?.dispose();
    vi.useRealTimers();
  });

  function makeTracker(
    opts: {
      api?: MockServer;
      now?: () => number;
      isVisible?: () => boolean;
      isFocused?: () => boolean;
      persistence?: ReturnType<typeof memoryPendingActivityStore>;
      channel?: ActivityChannel | null;
    } = {},
  ) {
    const tracker = new ActivityTracker({
      api: opts.api ?? new MockServer(),
      persistence: opts.persistence ?? memoryPendingActivityStore(),
      channel: opts.channel ?? null,
      now: opts.now ?? (() => Date.now()),
      isVisible: opts.isVisible ?? (() => true),
      isFocused: opts.isFocused ?? (() => true),
      attachWindowEvents: false,
    });
    trackers.push(tracker);
    return tracker;
  }

  it("credits exactly 20 seconds for edits at 0s and 5s with no edits until 25s, and never backfills idle time", async () => {
    const server = new MockServer();
    let clock = new Date(2026, 11, 7, 10, 0, 0, 0).getTime();
    const tracker = makeTracker({ api: server, now: () => clock });
    const docId = "00000000-0000-4000-8000-000000000001";

    tracker.setOpenDocument(docId);
    // Edit at t = 0s
    tracker.recordEditorActivity(docId, 1, true, 1);

    // Edit at t = 5s (5s thinking pause counts continuously)
    clock += 5_000;
    tracker.recordEditorActivity(docId, 2, true, 1);
    expect(tracker.getSnapshot().documentActiveSeconds).toBe(5);
    expect(tracker.getSnapshot().todayActiveSeconds).toBe(5);

    // Remain focused with no edits until t = 25s (think-time cuts off at t = 20s)
    clock += 20_000;
    tracker.tick();
    expect(tracker.getSnapshot().documentActiveSeconds).toBe(20);
    expect(tracker.getSnapshot().todayActiveSeconds).toBe(20);

    // Edit later at t = 40s must NOT backfill the 20s idle gap [20s..40s].
    clock += 15_000;
    tracker.recordEditorActivity(docId, 3, true, 1);
    expect(tracker.getSnapshot().documentActiveSeconds).toBe(20);
    expect(tracker.getSnapshot().todayActiveSeconds).toBe(20);

    await tracker.flushNow();
    expect(server.docSeconds.get(docId)).toBe(20);
    expect(server.daily.get("2026-12-07")).toEqual({ words: 3, seconds: 20 });
  });

  it("stops immediately on blur/hide, does not restart on focus return, and retains fractional seconds", async () => {
    const server = new MockServer();
    let clock = new Date(2026, 11, 7, 10, 0, 0, 0).getTime();
    let focused = true;
    const tracker = makeTracker({
      api: server,
      now: () => clock,
      isFocused: () => focused,
    });
    const docId = "00000000-0000-4000-8000-000000000002";

    tracker.setOpenDocument(docId);
    tracker.recordEditorActivity(docId, 1, true, 1);

    // Blur at 2.4s -> credits 2s, retains 400ms fractional carry.
    clock += 2_400;
    focused = false;
    tracker.pause("blur");
    await tracker.flushNow();
    expect(server.docSeconds.get(docId)).toBe(2);

    // Focus returns at 6s without an edit -> adds 0s!
    clock += 3_600;
    focused = true;
    tracker.tick();
    expect(tracker.getSnapshot().documentActiveSeconds).toBe(2);

    // Another 1.7s edit session -> 400ms carry + 1700ms = 2100ms -> +2s (total 4s)!
    tracker.recordEditorActivity(docId, 2, true, 1);
    clock += 1_700;
    tracker.pause("blur");
    await tracker.flushNow();
    expect(server.docSeconds.get(docId)).toBe(4);
    expect(tracker.getSnapshot().documentActiveSeconds).toBe(4);
  });

  it("splits active intervals across local midnight and resets only today's display", async () => {
    const server = new MockServer();
    let clock = new Date(2026, 11, 6, 23, 59, 55, 0).getTime();
    const tracker = makeTracker({ api: server, now: () => clock });
    const docId = "00000000-0000-4000-8000-000000000003";

    tracker.setOpenDocument(docId);
    tracker.recordEditorActivity(docId, 10, true, 10);

    // Advance across midnight to 00:00:10 (5s on Dec 6, 10s on Dec 7).
    clock += 15_000;
    tracker.tick();
    await tracker.flushNow();

    expect(tracker.getSnapshot().localDate).toBe("2026-12-07");
    // Document lifetime time keeps all 15 seconds across both days!
    expect(tracker.getSnapshot().documentActiveSeconds).toBe(15);
    // Today (Dec 7) shows only the 10 post-midnight seconds and 0 new words.
    expect(tracker.getSnapshot().todayActiveSeconds).toBe(10);
    expect(tracker.getSnapshot().todayWords).toBe(0);
    expect(server.daily.get("2026-12-06")).toEqual({ words: 10, seconds: 5 });
    expect(server.daily.get("2026-12-07")).toEqual({ words: 0, seconds: 10 });
  });

  it("prevents simultaneous tabs from multiplying active time credit", async () => {
    const server = new MockServer();
    const bus = new MockChannelBus();
    let clock = new Date(2026, 11, 7, 11, 0, 0, 0).getTime();
    const doc1 = "00000000-0000-4000-8000-000000000011";
    const doc2 = "00000000-0000-4000-8000-000000000012";

    const tabA = makeTracker({
      api: server,
      now: () => clock,
      channel: bus.createPeer(),
    });
    const tabB = makeTracker({
      api: server,
      now: () => clock,
      channel: bus.createPeer(),
    });

    tabA.setOpenDocument(doc1);
    tabB.setOpenDocument(doc2);

    // Tab A edits at t = 0s.
    tabA.recordEditorActivity(doc1, 1, true, 1);

    // Tab B edits at t = 4s -> immediately pauses Tab A at t = 4s!
    clock += 4_000;
    tabB.recordEditorActivity(doc2, 1, true, 1);

    // Advance to t = 10s -> only Tab B accumulated [4s..10s] (6s), Tab A stopped at 4s.
    clock += 6_000;
    tabA.tick();
    tabB.tick();
    await tabA.flushNow();
    await tabB.flushNow();

    expect(server.docSeconds.get(doc1)).toBe(4);
    expect(server.docSeconds.get(doc2)).toBe(6);
    expect(server.daily.get("2026-12-07")?.seconds).toBe(10);
  });

  it("persists unacknowledged records for retry across reload with original date and surfaces failures", async () => {
    const server = new MockServer();
    const persistence = memoryPendingActivityStore();
    let clock = new Date(2026, 11, 6, 23, 50, 0, 0).getTime();
    const docId = "00000000-0000-4000-8000-000000000020";

    // Simulate transient service failure during flush on Dec 6.
    server.failNext = 2;
    server.failStatus = 503;

    const firstSession = makeTracker({
      api: server,
      persistence,
      now: () => clock,
    });
    firstSession.setOpenDocument(docId);
    firstSession.recordEditorActivity(docId, 5, true, 5);
    clock += 8_000;
    firstSession.pause("unload");
    await firstSession.flushNow();
    server.failNext = 0;

    // Persistence failure is visible and record remains durably queued.
    expect(firstSession.getSnapshot().syncStatus).toBe("retrying");
    expect(firstSession.getSnapshot().pendingCount).toBe(1);
    const queued = await persistence.all();
    expect(queued).toHaveLength(1);
    expect(queued[0]?.localDate).toBe("2026-12-06");
    firstSession.dispose();

    // Reload happens AFTER midnight on Dec 7!
    clock = new Date(2026, 11, 7, 0, 5, 0, 0).getTime();
    const secondSession = makeTracker({
      api: server,
      persistence,
      now: () => clock,
    });
    // Wait for startup hydration and flush to complete.
    await vi.waitFor(() => {
      expect(secondSession.getSnapshot().pendingCount).toBe(0);
    });
    expect(secondSession.getSnapshot().syncStatus).toBe("ok");
    // Original localDate (Dec 6) was preserved, not moved to Dec 7!
    expect(server.daily.get("2026-12-06")).toEqual({ words: 5, seconds: 8 });
    expect(server.daily.get("2026-12-07")).toBeUndefined();
    expect(server.docSeconds.get(docId)).toBe(8);
  });

  it("never double-counts pending credit when reconciling an acknowledged response", async () => {
    const server = new MockServer();
    let clock = new Date(2026, 11, 7, 12, 0, 0, 0).getTime();
    const tracker = makeTracker({ api: server, now: () => clock });
    const docId = "00000000-0000-4000-8000-000000000030";

    tracker.setOpenDocument(docId);
    tracker.syncDocumentServerSeconds(docId, 100);
    tracker.recordEditorActivity(docId, 12, true, 12);
    clock += 10_000;
    tracker.tick();
    expect(tracker.getSnapshot().documentActiveSeconds).toBe(110);
    expect(tracker.getSnapshot().todayWords).toBe(12);

    // Server already had 100s on docId; simulate matching baseline.
    server.docSeconds.set(docId, 100);
    await tracker.flushNow();

    expect(tracker.getSnapshot().documentActiveSeconds).toBe(110);
    expect(tracker.getSnapshot().todayWords).toBe(12);
    expect(tracker.getSnapshot().todayActiveSeconds).toBe(10);
  });

  it("skips a permanently rejected 4xx record so later records still flush while preserving failure state", async () => {
    const server = new MockServer();
    const persistence = memoryPendingActivityStore();
    let clock = new Date(2026, 11, 7, 13, 0, 0, 0).getTime();
    const docId = "00000000-0000-4000-8000-000000000040";

    const tracker = makeTracker({ api: server, persistence, now: () => clock });
    tracker.setOpenDocument(docId);

    // First record gets a non-retryable 409/422 from the service.
    server.failNext = 1;
    server.failStatus = 409;
    tracker.recordEditorActivity(docId, 4, true, 4);
    clock += 5_000;
    await tracker.flushNow();

    expect(tracker.getSnapshot().syncStatus).toBe("failed");
    expect(tracker.getSnapshot().pendingCount).toBe(1);
    expect(server.docSeconds.get(docId)).toBeUndefined();

    // A later edit flushes cleanly past the permanently rejected record while
    // keeping the visible failure status for the rejected record.
    server.failStatus = undefined;
    tracker.recordEditorActivity(docId, 10, true, 6);
    clock += 7_000;
    await tracker.flushNow();

    expect(server.docSeconds.get(docId)).toBe(7);
    expect(server.daily.get("2026-12-07")).toEqual({ words: 6, seconds: 7 });
    expect(tracker.getSnapshot().syncStatus).toBe("failed");
    expect(tracker.getSnapshot().pendingCount).toBe(1);

    // Manual retry retries the rejected record and clears failure once accepted.
    tracker.retrySync();
    await vi.waitFor(() => {
      expect(tracker.getSnapshot().pendingCount).toBe(0);
    });
    expect(tracker.getSnapshot().syncStatus).toBe("ok");
    expect(server.docSeconds.get(docId)).toBe(12);
    expect(server.daily.get("2026-12-07")).toEqual({ words: 10, seconds: 12 });
  });

  it("never steps document or daily totals backward on stale server baselines", async () => {
    const server = new MockServer();
    let resolveStaleDaily: ((daily: DailyActivity) => void) | null = null;
    const staleDailyApi: ActivityApi = {
      getDaily(date) {
        return new Promise<DailyActivity>((resolve) => {
          resolveStaleDaily = resolve;
          void date;
        });
      },
      recordActivity(body) {
        return server.recordActivity(body);
      },
    };
    let clock = new Date(2026, 11, 7, 14, 0, 0, 0).getTime();
    const docId = "00000000-0000-4000-8000-000000000050";

    const tracker = new ActivityTracker({
      api: staleDailyApi,
      persistence: memoryPendingActivityStore(),
      channel: null,
      now: () => clock,
      isVisible: () => true,
      isFocused: () => true,
      attachWindowEvents: false,
    });
    trackers.push(tracker);

    tracker.setOpenDocument(docId);
    server.docSeconds.set(docId, 50);
    tracker.syncDocumentServerSeconds(docId, 50);
    tracker.recordEditorActivity(docId, 5, true, 5);
    clock += 10_000;
    await tracker.flushNow();

    expect(tracker.getSnapshot().documentActiveSeconds).toBe(60);
    expect(tracker.getSnapshot().todayWords).toBe(5);
    expect(tracker.getSnapshot().todayActiveSeconds).toBe(10);

    // A stale cached document baseline (e.g. from an earlier autosave PUT or
    // TanStack Query cache hit) must not reduce documentActiveSeconds.
    tracker.syncDocumentServerSeconds(docId, 50);
    expect(tracker.getSnapshot().documentActiveSeconds).toBe(60);

    // A stale in-flight getDaily response resolving after the activity POST ack
    // must not reduce todayWords or todayActiveSeconds.
    await vi.waitFor(() => {
      expect(resolveStaleDaily).not.toBeNull();
    });
    resolveStaleDaily!({
      date: "2026-12-07",
      wordsWritten: 0,
      activeWritingSeconds: 0,
    });
    await Promise.resolve();
    expect(tracker.getSnapshot().todayWords).toBe(5);
    expect(tracker.getSnapshot().todayActiveSeconds).toBe(10);
  });
});
