import { describe, expect, it } from "vitest";
import {
  documentMeasuresDescription,
  formatCompactDuration,
  formatExactDuration,
  formatWordCount,
  splitIntervalByLocalDay,
  todayMeasuresDescription,
} from "./activityFormatting";

describe("activity formatting", () => {
  it("formats word counts with singular and plural forms", () => {
    expect(formatWordCount(0)).toBe("0 words");
    expect(formatWordCount(1)).toBe("1 word");
    expect(formatWordCount(1240)).toMatch(/1.?240 words/);
  });

  it("formats compact durations cleanly across zero, seconds, minutes, and hours", () => {
    expect(formatCompactDuration(0)).toBe("0m");
    expect(formatCompactDuration(5)).toBe("5s");
    expect(formatCompactDuration(59)).toBe("59s");
    expect(formatCompactDuration(60)).toBe("1m");
    expect(formatCompactDuration(840)).toBe("14m");
    expect(formatCompactDuration(3600)).toBe("1h");
    expect(formatCompactDuration(8100)).toBe("2h 15m");
  });

  it("formats exact durations for accessible labels and tooltips", () => {
    expect(formatExactDuration(0)).toBe("0 seconds");
    expect(formatExactDuration(1)).toBe("1 second");
    expect(formatExactDuration(20)).toBe("20 seconds");
    expect(formatExactDuration(60)).toBe("1 minute");
    expect(formatExactDuration(65)).toBe("1 minute 5 seconds");
    expect(formatExactDuration(8105)).toBe("2 hours 15 minutes 5 seconds");
  });

  it("includes scope and the 15-second think-time allowance in descriptions", () => {
    expect(documentMeasuresDescription(1240, 8100)).toContain("15 seconds");
    expect(documentMeasuresDescription(1240, 8100)).toContain("lifetime");
    expect(todayMeasuresDescription(500, 840)).toContain("15 seconds");
    expect(todayMeasuresDescription(500, 840)).toContain("excludes pasted");
  });

  it("splits intervals crossing local midnight into each local calendar day", () => {
    const start = new Date(2026, 11, 6, 23, 59, 55, 0).getTime();
    const end = new Date(2026, 11, 7, 0, 0, 10, 0).getTime();
    expect(splitIntervalByLocalDay(start, end)).toEqual([
      { localDate: "2026-12-06", durationMs: 5000 },
      { localDate: "2026-12-07", durationMs: 10000 },
    ]);
  });
});
