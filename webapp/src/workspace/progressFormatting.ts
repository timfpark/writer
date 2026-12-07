import type { ProgressBucket } from "../api/client";
import { formatTimestamp } from "./historyGrouping";

export type ProgressMetric = "words" | "chars";

export type RangePreset = "7d" | "30d" | "90d" | "365d" | "custom";

function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

/** Formats a Date as a local calendar date `YYYY-MM-DD`. */
export function localDateIso(date: Date = new Date()): string {
  return `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())}`;
}

/** Shifts a `YYYY-MM-DD` calendar date by `daysDelta` days without DST drift. */
export function shiftIsoDate(isoDate: string, daysDelta: number): string {
  const parts = isoDate.split("-").map(Number);
  if (parts.length !== 3 || parts.some((n) => !Number.isFinite(n))) {
    return isoDate;
  }
  const [year, month, day] = parts;
  const utc = new Date(Date.UTC(year!, month! - 1, day! + daysDelta));
  return `${utc.getUTCFullYear()}-${pad2(utc.getUTCMonth() + 1)}-${pad2(utc.getUTCDate())}`;
}

/** Computes the preset inclusive `[from, to]` local `YYYY-MM-DD` bounds. */
export function presetDateRange(
  preset: Exclude<RangePreset, "custom">,
  today: string = localDateIso(),
): { from: string; to: string } {
  const days =
    preset === "7d" ? 7 : preset === "30d" ? 30 : preset === "90d" ? 90 : 365;
  return {
    from: shiftIsoDate(today, -(days - 1)),
    to: today,
  };
}

/** Returns the browser's current UTC offset in minutes (-840..840, positive east of UTC). */
export function localTzOffsetMin(date: Date = new Date()): number {
  const offset = -date.getTimezoneOffset();
  return offset === 0 ? 0 : offset;
}

const numberFormatter = new Intl.NumberFormat();

export function formatCount(value: number): string {
  return numberFormatter.format(value);
}

export function formatSigned(value: number): string {
  if (value > 0) return `+${formatCount(value)}`;
  if (value < 0) return `-${formatCount(Math.abs(value))}`;
  return "0";
}

export function formatShortDate(isoDate: string): string {
  const parts = isoDate.split("-").map(Number);
  if (parts.length !== 3 || parts.some((n) => !Number.isFinite(n))) {
    return isoDate;
  }
  const [year = 1970, month = 1, day = 1] = parts;
  const date = new Date(Date.UTC(year, month - 1, day));
  return new Intl.DateTimeFormat(undefined, {
    month: "short",
    day: "numeric",
    timeZone: "UTC",
  }).format(date);
}

export function formatLongDate(isoDate: string): string {
  const parts = isoDate.split("-").map(Number);
  if (parts.length !== 3 || parts.some((n) => !Number.isFinite(n))) {
    return isoDate;
  }
  const [year = 1970, month = 1, day = 1] = parts;
  const date = new Date(Date.UTC(year, month - 1, day));
  return new Intl.DateTimeFormat(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
    timeZone: "UTC",
  }).format(date);
}

export function bucketHeading(bucket: ProgressBucket): string {
  if (bucket.commitId !== null) {
    if (bucket.commitMessage) return bucket.commitMessage;
    return bucket.commitKind === "snapshot"
      ? "Automatic snapshot"
      : "Untitled commit";
  }
  return formatLongDate(bucket.date);
}

export function bucketSubtitle(bucket: ProgressBucket): string {
  if (bucket.createdAt !== null) {
    return formatTimestamp(bucket.createdAt);
  }
  return bucket.commitCount === 1
    ? "1 commit"
    : `${formatCount(bucket.commitCount)} commits`;
}

export function bucketMetrics(
  bucket: ProgressBucket,
  metric: ProgressMetric,
): { added: number; removed: number; net: number; total: number } {
  if (metric === "chars") {
    return {
      added: bucket.charsAdded,
      removed: bucket.charsRemoved,
      net: bucket.netChars,
      total: bucket.totalChars,
    };
  }
  return {
    added: bucket.wordsAdded,
    removed: bucket.wordsRemoved,
    net: bucket.netWords,
    total: bucket.totalWords,
  };
}

export function maxBucketActivity(
  buckets: readonly ProgressBucket[],
  metric: ProgressMetric,
): number {
  let max = 0;
  for (const bucket of buckets) {
    const { added, removed } = bucketMetrics(bucket, metric);
    if (added > max) max = added;
    if (removed > max) max = removed;
  }
  return max;
}
