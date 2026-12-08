function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

/** Formats a Date as a local calendar date `YYYY-MM-DD`. */
export function localDateIso(date: Date = new Date()): string {
  return `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())}`;
}

const numberFormatter = new Intl.NumberFormat();

export function formatWordCount(words: number): string {
  const safe = Math.max(0, Math.floor(words));
  return safe === 1 ? "1 word" : `${numberFormatter.format(safe)} words`;
}

/**
 * Compact duration formatting for the title bar:
 * `0m`, `5s`..`59s`, `1m`..`59m`, `1h`, `2h 15m`.
 */
export function formatCompactDuration(totalSeconds: number): string {
  const safe = Math.max(0, Math.floor(totalSeconds));
  if (safe === 0) return "0m";
  if (safe < 60) return `${safe}s`;
  const totalMinutes = Math.floor(safe / 60);
  if (totalMinutes < 60) return `${totalMinutes}m`;
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
}

/** Exact human-readable duration for accessible labels and tooltips. */
export function formatExactDuration(totalSeconds: number): string {
  const safe = Math.max(0, Math.floor(totalSeconds));
  if (safe === 0) return "0 seconds";
  const hours = Math.floor(safe / 3600);
  const minutes = Math.floor((safe % 3600) / 60);
  const seconds = safe % 60;
  const parts: string[] = [];
  if (hours > 0) {
    parts.push(
      hours === 1 ? "1 hour" : `${numberFormatter.format(hours)} hours`,
    );
  }
  if (minutes > 0)
    parts.push(minutes === 1 ? "1 minute" : `${minutes} minutes`);
  if (seconds > 0)
    parts.push(seconds === 1 ? "1 second" : `${seconds} seconds`);
  return parts.join(" ");
}

export function documentMeasuresDescription(
  words: number,
  activeSeconds: number,
): string {
  return `Document: ${formatWordCount(words)} currently in this document; ${formatExactDuration(activeSeconds)} lifetime active writing time (includes up to 15 seconds of think time after each edit).`;
}

export function todayMeasuresDescription(
  words: number,
  activeSeconds: number,
): string {
  return `Today: ${formatWordCount(words)} typed or dictated across this workspace today (excludes pasted text); ${formatExactDuration(activeSeconds)} active writing time across this workspace today (includes up to 15 seconds of think time after each edit).`;
}

export interface LocalDaySegment {
  localDate: string;
  durationMs: number;
}

/**
 * Splits a `[startMs, endMs]` wall-clock interval across local calendar day
 * boundaries, respecting local timezone offsets and daylight saving shifts.
 */
export function splitIntervalByLocalDay(
  startMs: number,
  endMs: number,
): LocalDaySegment[] {
  if (endMs <= startMs) return [];
  const segments: LocalDaySegment[] = [];
  let cursor = startMs;
  while (cursor < endMs) {
    const current = new Date(cursor);
    const localDate = localDateIso(current);
    const nextMidnight = new Date(
      current.getFullYear(),
      current.getMonth(),
      current.getDate() + 1,
      0,
      0,
      0,
      0,
    ).getTime();
    const segmentEnd = Math.min(endMs, nextMidnight);
    if (segmentEnd <= cursor) {
      // Defensive guard against anomalous host clock/timezone behavior.
      segments.push({ localDate, durationMs: endMs - cursor });
      break;
    }
    segments.push({ localDate, durationMs: segmentEnd - cursor });
    cursor = segmentEnd;
  }
  return segments;
}

/** Milliseconds from `nowMs` until the next local calendar midnight. */
export function msUntilNextLocalMidnight(nowMs: number): number {
  const current = new Date(nowMs);
  const nextMidnight = new Date(
    current.getFullYear(),
    current.getMonth(),
    current.getDate() + 1,
    0,
    0,
    0,
    0,
  ).getTime();
  return Math.max(100, nextMidnight - nowMs);
}
