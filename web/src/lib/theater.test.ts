import { afterEach, describe, expect, it } from "vitest";
import { setInvoker } from "@/lib/api";
import {
  blockState,
  chargeLines,
  gateText,
  isConfirmedMember,
  pickSource,
  playArgs,
  playTheater,
  needsReminder,
  pressPlay,
  reminderKey,
  reminderText,
  targetOf,
  theaterCode,
} from "@/lib/theater";
import { item, series } from "@/lib/theater-fixtures";
import type { TheaterDetail, TheaterMapping } from "@/lib/theater-types";

const mapping = (episodes: TheaterMapping["episodes"] = []): TheaterMapping => ({ itemId: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", how: "manual", episodes });

afterEach(() => setInvoker(async () => Promise.reject(new Error("no invoker"))));

describe("who sees the 放映廳 (§7.1)", () => {
  it("only a logged-in member whose identity /me confirmed", () => {
    expect(isConfirmedMember(null)).toBe(false);
    expect(isConfirmedMember({ logged_in: false, notify: null })).toBe(false);
    for (const n of ["unsupported", "unconfirmed", "rebind"] as const) expect(isConfirmedMember({ logged_in: true, notify: n })).toBe(false);
    for (const n of ["ready", "no-trakt", "no-uuid", "trakt-mismatch"] as const) expect(isConfirmedMember({ logged_in: true, notify: n })).toBe(true);
  });

  it("reads the app's code from a message", () => {
    expect(theaterCode("這一集的持有狀態變了，請再確認一次（theater-confirm-required）")).toBe("theater-confirm-required");
    expect(theaterCode("放映廳只給已確認身分的會員使用：到 會員 頁登入（theater-not-member）")).toBe("theater-not-member");
    expect(theaterCode("其他錯誤")).toBeNull();
  });

  it("says why the gate is closed; linkTrakt only at plans and renew", () => {
    const s = (gate: string, jellyfin = "ok") => ({ memberId: "m", gate, jellyfin });
    expect(gateText(s("ready"))).toBeNull();
    expect(gateText(s("linkTrakt"))).toBeNull();
    expect(gateText(s("notMember"))).toContain("還不是會員");
    expect(gateText(s("linkDiscord"))).toContain("Discord");
    expect(gateText(s("reauthorize"))).toContain("重新授權");
    expect(gateText(s("notConfigured"))).toContain("還沒開放");
    expect(gateText(s("ready", "openWebsite"))).toContain("打開放映廳");
  });
});

describe("the block of one episode (§7.2)", () => {
  it("by class: unlock on the website, play, or why not", () => {
    expect(blockState(item({}, { locked: true }))).toEqual({ kind: "locked", price: 50 });
    expect(blockState(item())).toEqual({ kind: "playable", refund: 12, charge: true });
    expect(blockState(item({}, { class: "settled", refund: null }))).toEqual({ kind: "playable", refund: null, charge: false });
    expect(blockState(item({}, { class: "special" })).kind).toBe("playable");
    expect(blockState(item({}, { class: "legacyActive" })).kind).toBe("legacyActive");
    expect(blockState(item({}, { class: "moved", locked: true })).kind).toBe("moved");
    expect(blockState(item({ sources: [] })).kind).toBe("noSource");
    expect(blockState(item({}, { class: "unknown" })).kind).toBe("noSource");
  });

  it("issue #52: a blocked item is shown blocked (charge or not); locked and the website's states come first", () => {
    expect(blockState(item({ blocked: true }))).toEqual({ kind: "blocked" });
    expect(blockState(item({ blocked: true, confirm: null }, { purchaseNo: null }))).toEqual({ kind: "blocked" });
    expect(blockState(item({ blocked: true, confirm: null }, { class: "settled" }))).toEqual({ kind: "blocked" });
    expect(blockState(item({ blocked: true }, { locked: true })).kind).toBe("locked");
    expect(blockState(item({ blocked: true }, { class: "moved" })).kind).toBe("moved");
    expect(blockState(item({ blocked: true, sources: [] })).kind).toBe("noSource");
    expect(needsReminder(item({ blocked: true }))).toBe(false);
  });

  it("charge: the refund now, and that a play in the app counts as watched", () => {
    expect(chargeLines(item(), 12)).toEqual(["現在棄坑可拿回 12 owo", "在 app 播放就算看完這一集"]);
    expect(chargeLines(item({ type: "Movie" }), null)).toEqual(["在 app 播放就算看完這部電影"]);
  });

  it("an episode by hand first, then the season rule; another numbering is missing", () => {
    const d = series();
    const rule = { season: 2, episodeStart: 13 };
    const t = targetOf(d, mapping(), 2, rule);
    expect("item" in t && [t.item.season, t.item.episode, t.manual]).toEqual([2, 14, false]);
    expect("missing" in targetOf(d, mapping(), 4, rule)).toBe(true);
    expect("missing" in targetOf(d, mapping(), 1, null)).toBe(true);
    const picked = d.shape === "series" ? d.seasons[0].episodes[4].id : "";
    const m = targetOf(d, mapping([{ episode: 4, itemId: picked }]), 4, rule);
    expect("item" in m && [m.item.episode, m.manual]).toEqual([5, true]);
    // a movie is itself
    const movie: TheaterDetail = { shape: "item", item: item({ type: "Movie", season: null, episode: null }) };
    const mv = targetOf(movie, mapping(), 1, null);
    expect("item" in mv && mv.item.type).toBe("Movie");
  });
});

describe("the reminder (§2.9, §7.4)", () => {
  it("says every point, with the web resume line", () => {
    const t = reminderText(false);
    const all = [t.title, ...t.lines].join("\n");
    // 10.3: 網頁照進度算, 一開始播放就算看完, 沒看過的網頁進度歸零、看過的不變, 還沒開始播也可能記成看完, 重買後照已看過
    for (const s of ["在網頁看，退幣照你看到的進度算", "一開始播放就算看完", "還沒看過的話，網站記住的續看進度會清掉", "之後在網頁打開通常會從頭播", "已看過的集，進度不變", "即使影片還沒開始播", "也可能已經記成看完", "重買後即使不再播，棄坑時也照「已看過」計算"]) {
      expect(all).toContain(s);
    }
    expect(t.title).toBe("在 app 播放就算看完這一集，不能退");
    expect([t.cancel, t.confirm]).toEqual(["取消", "播放並記帳"]);
    expect(all).not.toContain("這部電影");
  });

  it("a movie: 這部電影, and it is settled at once", () => {
    const t = reminderText(true);
    const all = [t.title, ...t.lines].join("\n");
    expect(t.title).toBe("在 app 播放就算看完這部電影，不能退");
    expect(all).toContain("在網頁看，退幣照你看到的進度算；在 app 看，一開始播放就算看完這部電影，之後棄坑這部電影不退 owo。");
    expect(all).toContain("在 app 開始播放後這部電影直接結清，之後不能棄坑。");
    expect(all).not.toContain("這一集");
  });

  it("a movie is not marked watched on the web: no 已看過 sentence, no resume line (§2.3 marks episodes only)", () => {
    const movie = reminderText(true);
    const all = [movie.title, ...movie.lines].join("\n");
    expect(all).not.toContain("顯示為已看過");
    expect(all).not.toContain("續看進度會清掉");
    expect(all).not.toContain("從頭播");
    expect(all).not.toContain("進度不變");
    // an episode's reminder keeps both
    const episode = reminderText(false);
    expect(episode.lines[0]).toContain("網頁上這一集也會顯示為已看過。");
    expect(episode.lines).toContain("這一集在網頁上還沒看過的話，網站記住的續看進度會清掉，之後在網頁打開通常會從頭播；已看過的集，進度不變。");
  });

  it("a movie has no re-buy line: settled once played, never abandoned or bought again; an episode keeps it word for word", () => {
    const movie = reminderText(true);
    const all = [movie.title, ...movie.lines].join("\n");
    expect(all).not.toContain("重買");
    expect(all).not.toContain("這一季");
    expect(movie.lines).toEqual([
      "在網頁看，退幣照你看到的進度算；在 app 看，一開始播放就算看完這部電影，之後棄坑這部電影不退 owo。",
      "在 app 開始播放後這部電影直接結清，之後不能棄坑。",
      "按下「播放並記帳」後，即使影片還沒開始播、或播放失敗，這部電影也可能已經記成看完。",
    ]);
    expect(reminderText(false).lines).toEqual([
      "在網頁看，退幣照你看到的進度算；在 app 看，一開始播放就算看完這一集，之後棄坑這一集不退 owo。網頁上這一集也會顯示為已看過。",
      "這一集在網頁上還沒看過的話，網站記住的續看進度會清掉，之後在網頁打開通常會從頭播；已看過的集，進度不變。",
      "按下「播放並記帳」後，即使影片還沒開始播、或播放失敗，這一集也可能已經記成看完。",
      "以後棄坑再重買這一季，這一集仍算看過：重買後即使不再播，棄坑時也照「已看過」計算。",
    ]);
  });

  it("Enter and Esc never confirm; Enter on 播放並記帳 is the button's own", () => {
    expect(reminderKey("Escape", false)).toBe("cancel");
    expect(reminderKey("Escape", true)).toBe("cancel");
    expect(reminderKey("Enter", false)).toBe("cancel");
    expect(reminderKey("Enter", true)).toBeNull();
    expect(reminderKey(" ", false)).toBeNull();
    expect(reminderKey("Tab", false)).toBeNull();
  });

  it("線上看 with a confirm shows the reminder and sends nothing; without one it plays with no ack", () => {
    const calls: string[] = [];
    setInvoker(async <T,>(cmd: string) => {
      calls.push(cmd);
      return {} as T;
    });
    const reminded: string[] = [];
    const played: [string, boolean][] = [];
    const blocked: string[] = [];
    const press = (i: ReturnType<typeof item>) =>
      pressPlay(
        i,
        "src",
        (r) => reminded.push(r.item.id),
        (x, _s, acked) => played.push([x.id, acked]),
        () => blocked.push(i.id),
      );
    press(item());
    expect(reminded.length).toBe(1);
    expect(played).toEqual([]);
    expect(calls).toEqual([]);
    press(item({ confirm: null }));
    expect(played).toEqual([[item().id, false]]);
    expect(blocked).toEqual([]);
  });

  it("issue #52: 線上看 on a blocked item only says why — no reminder, no play, nothing sent", () => {
    const calls: string[] = [];
    setInvoker(async <T,>(cmd: string) => {
      calls.push(cmd);
      return {} as T;
    });
    const seen: string[] = [];
    for (const i of [item({ blocked: true }), item({ blocked: true, confirm: null }), item({ blocked: true, confirm: null }, { class: "settled" })]) {
      pressPlay(
        i,
        "src",
        () => seen.push("reminder"),
        () => seen.push("play"),
        () => seen.push("blocked"),
      );
    }
    expect(seen).toEqual(["blocked", "blocked", "blocked"]);
    expect(calls).toEqual([]);
  });

  it("ack only when confirmed in the reminder, bound to the purchase shown", () => {
    expect(playArgs(1, item(), "src", true, "t", 1, 3).ack).toEqual({ holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: 1 });
    expect(playArgs(1, item(), "src", false, "t", 1, 3).ack).toBeNull();
    expect(playArgs(1, item({ confirm: null }), "src", true, "t", 1, 3).ack).toBeNull();
    // review 2 M1: the purchase it is held by goes with or without a reminder
    const held = playArgs(1, item({ confirm: null }), "src", false, "t", 1, 3).holding;
    expect(held).toEqual({ holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: 1 });
    expect(playArgs(1, item(), "src", true, "t", 1, 3).holding).toEqual(held);
  });

  it("issue #52: the ack is the reminder's purchase, all three fields as they came; the holding's number may be null", () => {
    const again = item({ confirm: { holderId: "h-1", unlockedAt: "2026-12-14T08:56:18", purchaseNo: 2, class: "charge" } }, { unlockedAt: "2026-12-14T08:56:18", purchaseNo: 2 });
    const a = playArgs(1, again, "src", true, "t", 1, 3);
    expect(a.ack).toEqual({ holderId: "h-1", unlockedAt: "2026-12-14T08:56:18", purchaseNo: 2 });
    expect(a.holding).toEqual({ holderId: "h-1", unlockedAt: "2026-12-14T08:56:18", purchaseNo: 2 });
    // a settled item of a site before #52: no number, no reminder
    const old = playArgs(1, item({ confirm: null }, { class: "settled", purchaseNo: null }), "src", false, "t", 1, 3);
    expect(old.ack).toBeNull();
    expect(old.holding).toEqual({ holderId: "h-1", unlockedAt: "2026-12-01T00:00:00Z", purchaseNo: null });
    expect(playArgs(1, item({ confirm: null }, { holderId: null, unlockedAt: null, purchaseNo: null, class: "special" }), "src", false, "t", 1, 3).holding).toBeNull();
  });

  it("review of 9ef1222d: the press hands back the read it was shown from; the source is the picked one while listed, else the first", () => {
    expect(playArgs(1, item({ readId: 7 }), "src", true, "t", 1, 3).readId).toBe(7);
    const two = item({ sources: [{ id: "a", container: "mkv", label: "", size: 1 }, { id: "b", container: "mkv", label: "", size: 1 }] });
    expect(pickSource(two, "b")?.id).toBe("b");
    expect(pickSource(two, "c")?.id).toBe("a");
    expect(pickSource(two, null)?.id).toBe("a");
    expect(pickSource(item({ sources: [] }), "a")).toBeNull();
  });

  it("confirmRequired: asked again, not an error; other errors stay errors", async () => {
    const sent: unknown[] = [];
    setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
      sent.push([cmd, args]);
      throw "這一集的持有狀態變了，請再確認一次（theater-confirm-required）";
      return undefined as T;
    });
    expect(await playTheater(playArgs(1, item(), "src", true, "t", 1, 3))).toEqual({ reconfirm: true });
    expect(sent).toEqual([["theater_play", { args: playArgs(1, item(), "src", true, "t", 1, 3) }]]);
    setInvoker(async () => Promise.reject("連不上網站（theater-network）"));
    await expect(playTheater(playArgs(1, item(), "src", true, "t", 1, 3))).rejects.toBe("連不上網站（theater-network）");
    setInvoker(async <T,>() => ({ playId: 7, resumeFrom: 600, charged: true, already: false, raised: false }) as T);
    expect(await playTheater(playArgs(1, item(), "src", true, "t", 1, 3))).toEqual({ started: { playId: 7, resumeFrom: 600, charged: true, already: false, raised: false } });
  });

  it("review of 941c87ef, level 2 #2: planChanged reads anew (not an error, sent once); planPending stays an error", async () => {
    let sent = 0;
    setInvoker(async () => {
      sent++;
      return Promise.reject("這部片的持有狀態變了，請重新按播放（theater-plan-changed）");
    });
    expect(await playTheater(playArgs(1, item(), "src", true, "t", 1, 3))).toEqual({ changed: true });
    expect(sent).toBe(1);
    setInvoker(async () => Promise.reject("上一個播放請求還在處理，幾秒後再試（theater-plan-pending）"));
    await expect(playTheater(playArgs(1, item(), "src", true, "t", 1, 3))).rejects.toBe("上一個播放請求還在處理，幾秒後再試（theater-plan-pending）");
  });
});
