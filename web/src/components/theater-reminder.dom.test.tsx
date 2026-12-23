// @vitest-environment jsdom
// Review M5: the reminder as a modal, in a real DOM (jsdom): the focus starts on 取消, Tab and
// Shift+Tab stay inside, the page behind cannot take the focus, Esc and Enter cancel, Space and
// Enter on a button are left to the button itself, and closing gives the focus back to 線上看.
// Cancelling sends no plans. (jsdom does not turn a key into a click by itself: for Space/Enter
// on a button the test checks the dialog leaves the key to the button — not prevented — and then
// presses the button as the browser would.)
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { TheaterBlock } from "@/components/theater-block";
import { setInvoker } from "@/lib/api";
import { resetTheaterIdentity, takeTheaterIdentity } from "@/lib/theater-identity";
import { series } from "@/lib/theater-fixtures";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root;
let box: HTMLDivElement;
let outside: HTMLButtonElement;
let calls: string[];

const flush = () => act(async () => new Promise((r) => setTimeout(r, 0)));
const button = (label: string) => [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === label)!;
const dialog = () => document.querySelector<HTMLElement>('[role="alertdialog"]');
const focused = () => document.activeElement?.textContent?.trim();

/** A key pressed on the element with the focus; whether the dialog took it (prevented). */
async function press(key: string, shift = false): Promise<boolean> {
  const target = (document.activeElement as HTMLElement) ?? document.body;
  const ev = new KeyboardEvent("keydown", { key, shiftKey: shift, bubbles: true, cancelable: true });
  await act(async () => {
    target.dispatchEvent(ev);
  });
  return ev.defaultPrevented;
}

beforeEach(async () => {
  calls = [];
  setInvoker(async <T,>(cmd: string) => {
    calls.push(cmd);
    switch (cmd) {
      case "theater_identity":
        return { gen: 1, member: true } as T;
      case "theater_status":
        return { memberId: "m", gate: "ready", jellyfin: "ok" } as T;
      case "theater_mapping":
        return { itemId: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", how: "manual", episodes: [] } as T;
      case "theater_item":
        return series() as T;
      case "theater_play":
        return { playId: 1, resumeFrom: null, charged: true, already: false, raised: false } as T;
      default:
        throw new Error(cmd);
    }
  });
  resetTheaterIdentity();
  takeTheaterIdentity({ gen: 1, member: true });
  outside = document.createElement("button");
  outside.textContent = "背景的按鈕";
  document.body.appendChild(outside);
  box = document.createElement("div");
  document.body.appendChild(box);
  root = createRoot(box);
  await act(async () => root.render(<TheaterBlock gen={1} workId={1} episode={3} title="某劇 第 3 集" rule={{ season: 1, episodeStart: 1 }} locked={false} onStarted={() => undefined} />));
  await flush();
  await flush();
  // 線上看 (a purchase to confirm): the reminder opens, the focus on 取消
  button("線上看").focus();
  await act(async () => button("線上看").click());
  expect(dialog()).not.toBeNull();
});

afterEach(async () => {
  await act(async () => root.unmount());
  box.remove();
  outside.remove();
  setInvoker(async () => Promise.reject(new Error("no invoker")));
});

const plans = () => calls.filter((c) => c === "theater_play").length;

describe("the reminder is a modal (review M5)", () => {
  it("the focus starts on 取消; Tab and Shift+Tab go round the two buttons, never out", async () => {
    expect(focused()).toBe("取消");
    expect(await press("Tab")).toBe(true);
    expect(focused()).toBe("播放並記帳");
    expect(await press("Tab")).toBe(true);
    expect(focused()).toBe("取消");
    expect(await press("Tab", true)).toBe(true);
    expect(focused()).toBe("播放並記帳");
    expect(await press("Tab", true)).toBe(true);
    expect(focused()).toBe("取消");
    expect(dialog()!.contains(document.activeElement)).toBe(true);
    expect(plans()).toBe(0);
  });

  it("the page behind cannot take the focus", async () => {
    await act(async () => outside.focus());
    expect(focused()).toBe("取消");
    await act(async () => button("線上看").focus());
    expect(focused()).toBe("取消");
  });

  it("Esc cancels: nothing sent, the focus back on 線上看", async () => {
    expect(await press("Escape")).toBe(true);
    expect(dialog()).toBeNull();
    expect(plans()).toBe(0);
    expect(focused()).toBe("線上看");
  });

  it("Enter on 取消 cancels, and Enter anywhere but 播放並記帳 too", async () => {
    expect(await press("Enter")).toBe(true);
    expect(dialog()).toBeNull();
    expect(plans()).toBe(0);
    expect(focused()).toBe("線上看");
  });

  it("Space on 取消 is the button's own: it cancels", async () => {
    expect(await press(" ")).toBe(false);
    await act(async () => (document.activeElement as HTMLButtonElement).click());
    expect(dialog()).toBeNull();
    expect(plans()).toBe(0);
    expect(focused()).toBe("線上看");
  });

  it("Enter and Space on 播放並記帳 are the button's own: only that confirms", async () => {
    await press("Tab");
    expect(focused()).toBe("播放並記帳");
    expect(await press("Enter")).toBe(false);
    expect(await press(" ")).toBe(false);
    expect(dialog()).not.toBeNull();
    expect(plans()).toBe(0);
    await act(async () => (document.activeElement as HTMLButtonElement).click());
    await flush();
    expect(dialog()).toBeNull();
    expect(plans()).toBe(1);
  });
});
