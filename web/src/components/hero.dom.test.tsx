// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { HeroArt } from "@/components/hero";
import { titleLang } from "@/components/page";
import { api } from "@/lib/api";

let box: HTMLDivElement;
let root: Root;
const show = (id: number) => act(async () => root.render(<HeroArt work={{ id, image_url: `cover-${id}` }} />));
const wide = () => box.querySelector('[data-slot="wide-art"] img')?.getAttribute("src");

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

it("lays the wide picture over the cover, and keeps the cover when there is none", async () => {
  vi.spyOn(api, "workArt").mockResolvedValueOnce("data:1").mockResolvedValueOnce(null).mockRejectedValueOnce("offline");
  await show(1);
  expect(wide()).toBe("data:1");
  for (const id of [2, 3]) {
    await show(id);
    expect(wide()).toBeUndefined();
    expect(box.querySelector(`.hero-cover img[src="cover-${id}"]`)).not.toBeNull();
  }
});

it("never shows one work's late picture on another, and asks again on the next visit", async () => {
  let late!: (url: string) => void;
  const ask = vi.spyOn(api, "workArt").mockReturnValueOnce(new Promise((resolve) => (late = resolve))).mockResolvedValueOnce("data:5").mockResolvedValueOnce("data:4, matched anew");
  await show(4);
  await show(5);
  await act(async () => late("data:4"));
  expect(wide()).toBe("data:5");
  await show(4);
  expect(wide()).toBe("data:4, matched anew");
  expect(ask.mock.calls).toEqual([[4], [5], [4]]);
});

it("drops the picture when asking again fails, or when it cannot be drawn", async () => {
  vi.spyOn(api, "workArt").mockResolvedValueOnce("data:6").mockRejectedValueOnce("offline").mockRejectedValueOnce("offline").mockResolvedValueOnce("data:broken");
  await show(6);
  expect(wide()).toBe("data:6");
  await show(7);
  await show(6);
  expect(wide()).toBeUndefined();
  await show(8);
  await act(async () => box.querySelector('[data-slot="wide-art"] img')!.dispatchEvent(new Event("error")));
  expect(wide()).toBeUndefined();
  expect(box.querySelector('.hero-cover img[src="cover-8"]')).not.toBeNull();
});

it("a title of Chinese characters alone is Chinese", () => {
  expect(titleLang({ name: "罗小黑战记 学前篇", name_cn: "" })).toBe("zh-Hans");
  expect(titleLang({ name: "氷の城壁", name_cn: "" })).toBe("ja");
  expect(titleLang({ name: "氷の城壁", name_cn: "冰之城墙" })).toBe("zh-Hans");
  for (const name of ["BLEACH", "頭文字D", ""]) expect(titleLang({ name, name_cn: "" })).toBe("ja");
});
