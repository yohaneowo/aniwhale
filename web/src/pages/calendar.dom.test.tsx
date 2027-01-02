// @vitest-environment jsdom
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "@/lib/api";
import type { Calendar } from "@/lib/types";
import { CalendarPage } from "./calendar";

function calendar(name: string, stale: boolean): Calendar {
  const item = { id: 1, name, name_cn: "", air_date: null, image: "", score: null };
  return { fetched_at: "2026-10-01T00:00:00Z", days: [{ weekday: 1, label: "Mon", items: [item] }], stale };
}

function pending() {
  let answer!: (value: Calendar) => void;
  const promise = new Promise<Calendar>((resolve) => (answer = resolve));
  return { promise, answer };
}

const saved = calendar("Saved", true);
const fresh = calendar("Updated", false);
let box: HTMLDivElement;
let root: Root;
const show = (key = 0) =>
  act(async () => {
    root.render(
      <StrictMode>
        <CalendarPage key={key} />
      </StrictMode>,
    );
  });
const reload = () => box.querySelector("button")!;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  box = document.body.appendChild(document.createElement("div"));
  root = createRoot(box);
});

afterEach(async () => {
  await act(async () => root.unmount());
  box.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("shows saved titles during revalidation, keeps them offline and replaces them on a single manual retry", async () => {
  const slow = pending();
  const retry = pending();
  const load = vi.spyOn(api, "calendar").mockResolvedValueOnce(saved).mockReturnValueOnce(slow.promise).mockReturnValueOnce(retry.promise);
  await show();
  expect(box.querySelector("li")?.textContent).toContain("Saved");
  expect(box.textContent).toContain("正在更新，顯示上次的資料");
  expect(box.textContent).not.toContain("連不上");
  expect(reload().disabled).toBe(true);
  await act(async () => reload().click());
  await act(async () => slow.answer(saved));
  expect(box.textContent).toContain("連不上 Bangumi，顯示上次的資料");
  expect(box.textContent).toContain("Saved");
  expect(reload().disabled).toBe(false);
  await act(async () => reload().click());
  expect(box.textContent).not.toContain("連不上");
  expect(box.textContent).toContain("正在更新");
  await act(async () => retry.answer(fresh));
  expect(box.textContent).toContain("Updated");
  expect(box.textContent).not.toMatch(/Saved|正在更新|連不上/);
  expect(load.mock.calls).toEqual([["load"], ["revalidate"], ["refresh"]]);
});

it("a day without works shows the week, and a work is added once however fast the buttons are pressed", async () => {
  const item = fresh.days[0].items[0];
  const weekday = ((new Date().getDay() + 6) % 7) + 1;
  const other = (weekday % 7) + 1;
  vi.spyOn(api, "calendar").mockResolvedValue({ ...fresh, days: [{ weekday, label: "Empty", items: [] }, { weekday: other, label: "Other", items: [item] }] });
  let fail!: (e: unknown) => void;
  const add = vi.spyOn(api, "addWork").mockReturnValueOnce(new Promise((_, reject) => (fail = reject))).mockResolvedValue(1 as never);
  await show();
  expect(box.querySelector("li")?.textContent).toContain("Updated");
  const buttons = () => [...box.querySelectorAll<HTMLButtonElement>("li button")];
  await act(async () => buttons().forEach((b) => b.click()));
  expect(add).toHaveBeenCalledTimes(1);
  expect(buttons().every((b) => b.disabled)).toBe(true);
  await act(async () => fail("offline"));
  expect(box.querySelector('[role="alert"]')?.textContent).toBe("offline");
  await act(async () => buttons()[1].click());
  expect(box.querySelector('[role="alert"]')).toBeNull();
  expect(box.textContent).toContain("已加入在看");
});

it("replaces the saved list when background revalidation succeeds", async () => {
  const slow = pending();
  const load = vi.spyOn(api, "calendar").mockResolvedValueOnce(saved).mockReturnValueOnce(slow.promise);
  await show();
  expect(box.textContent).toContain("Saved");
  await act(async () => slow.answer(fresh));
  expect(box.textContent).toContain("Updated");
  expect(box.textContent).not.toMatch(/Saved|正在更新|連不上/);
  expect(reload().disabled).toBe(false);
  expect(load.mock.calls).toEqual([["load"], ["revalidate"]]);
});

it("a fresh answer needs no second call, and a failed explicit refresh does not start another", async () => {
  const load = vi.spyOn(api, "calendar").mockResolvedValueOnce(fresh).mockResolvedValueOnce({ ...fresh, stale: true });
  await show();
  expect(box.textContent).toContain("Updated");
  expect(load.mock.calls).toEqual([["load"]]);
  await act(async () => reload().click());
  expect(box.textContent).toContain("連不上 Bangumi");
  expect(load.mock.calls).toEqual([["load"], ["refresh"]]);
});

it("does not revalidate an unmounted preview or apply an old result after remount", async () => {
  const preview = pending();
  const slow = pending();
  const load = vi
    .spyOn(api, "calendar")
    .mockReturnValueOnce(preview.promise)
    .mockResolvedValueOnce(saved)
    .mockReturnValueOnce(slow.promise)
    .mockResolvedValueOnce(fresh);
  await show();
  await show(1);
  await act(async () => preview.answer(saved));
  expect(load.mock.calls).toEqual([["load"], ["load"], ["revalidate"]]);
  await show(2);
  await act(async () => slow.answer(saved));
  expect(box.textContent).toContain("Updated");
  expect(box.textContent).not.toMatch(/Saved|連不上/);
  expect(load).toHaveBeenCalledTimes(4);
});

it("shows a cold error and lets the user retry", async () => {
  const load = vi.spyOn(api, "calendar").mockRejectedValueOnce("offline").mockResolvedValueOnce(fresh);
  await show();
  expect(box.textContent).toContain("offline");
  expect(box.textContent).not.toContain("顯示上次");
  await act(async () => reload().click());
  expect(box.textContent).toContain("Updated");
  expect(load.mock.calls).toEqual([["load"], ["refresh"]]);
});

it("retains the saved list on an IPC error without claiming Bangumi disconnected", async () => {
  vi.spyOn(api, "calendar").mockResolvedValueOnce(saved).mockRejectedValueOnce("cache error");
  await show();
  expect(box.textContent).toContain("Saved");
  expect(box.textContent).toContain("更新失敗，顯示上次的資料");
  expect(box.textContent).toContain("cache error");
  expect(box.textContent).not.toMatch(/正在更新|連不上/);
});
