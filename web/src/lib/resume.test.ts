import { expect, it } from "vitest";
import { remainingText, resumeTitle } from "@/lib/resume";
import type { ResumeRow } from "@/lib/stats-types";

const row = (over: Partial<ResumeRow>): ResumeRow => ({
  work_id: 1, title: "A", episode: 1, position_sec: 324, duration_sec: 1440, percent: 23, updated_at: "2026-12-01T00:00:00Z", source: { kind: "file", file_id: 1 }, ...over,
});

it("names loose files without the extension and says what is left", () => {
  expect(resumeTitle(row({ work_id: null, title: "x - S01E01.mkv" }))).toBe("x - S01E01");
  expect(resumeTitle(row({ title: "No. 6.ts" }))).toBe("No. 6.ts");
  expect(remainingText(row({}))).toBe("還有 19 分鐘");
  expect(remainingText(row({ duration_sec: null }))).toBeNull();
});
