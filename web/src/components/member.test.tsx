import { renderToString } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { episodeLabel, groupByDay, MemberCalendarView } from "@/components/member-calendar";
import { MemberLoginCard } from "@/components/member-login-card";
import { cardQuotaLine, MemberPicks, owoLine, quotaExhausted, quotaLine } from "@/components/member-picks";
import { MemberWatches, watchLine } from "@/components/member-watches";
import { setInvoker } from "@/lib/api";
import { flushLine, identityKey, memberApi, memberErrorCode, quotaOfCard, quotaOfView, ROUND_RUNNING, shiftDate } from "@/lib/member";
import type { CalendarItem, MemberCalendar, MemberQueue, MemberStatus, PickCard, PicksView } from "@/lib/member-types";
import { loginDone, notifyLine, signedInLine } from "@/pages/member";

const noop = () => undefined;
const render = (el: React.ReactElement) => renderToString(el).replaceAll("<!-- -->", "");
/** the opening tag of the button with this label */
const button = (html: string, label: string) => {
  const match = (html.match(/<button\b[^>]*>.*?<\/button>/gs) ?? []).find((b) => b.replace(/<[^>]+>/g, "").trim() === label);
  expect(match, label).toBeDefined();
  return match!.slice(0, match!.indexOf(">"));
};

const queue = (over: Partial<MemberQueue> = {}): MemberQueue => ({ pending: 0, held: 0, last_sent_at: null, last_error: null, last_error_at: null, items: [], ...over });

const status = (over: Partial<MemberStatus> = {}): MemberStatus => ({
  site_base: "https://yohaneowo.com",
  admin_base: "https://admin.yohaneowo.com",
  admin_base_saved: false,
  admin_fixed: true,
  admin_rebind: false,
  logged_in: false,
  login_pending: false,
  token_hint: null,
  token_set: null,
  label: null,
  local_test: false,
  display_name: null,
  member_trakt: null,
  local_trakt: null,
  notify: null,
  notify_note: null,
  account: null,
  error: null,
  error_code: null,
  queue: queue(),
  ...over,
});

const owner = () => ({ member_id: "member-b", trakt_account: "uuid-owner", site_origin: "https://yohaneowo.com:443", admin_origin: "https://admin.yohaneowo.com:443" });

const view = (over: Partial<PicksView> = {}): PicksView => ({ today: "2026-11-29", quota: 5, remaining_today: 4, bonus: 13, discord_linked: true, today_picks: [], recent: [], ...over });

const card = (over: Partial<PickCard> = {}): PickCard => ({
  pick_id: "p-1",
  anilist_id: 101921,
  title: "かぐや様は告らせたい",
  title_native: null,
  title_english: null,
  cover: "https://s4.anilist.co/x.jpg",
  year: 2022,
  format: "MOVIE",
  episodes: 1,
  season: null,
  score: 8.6,
  genres: ["Comedy", "Romance"],
  studios: ["A-1 Pictures"],
  description: null,
  links: [["anilist", "https://anilist.co/anime/101921"]],
  mode: "sequel",
  mode_label: "续作",
  reason: "你看過前作",
  ai: true,
  used_bonus: false,
  remaining_today: 3,
  bonus_left: 13,
  owo_reward: 2,
  ...over,
});

const item = (over: Partial<CalendarItem> = {}): CalendarItem => ({
  airs_at: "2026-11-29T14:30:00Z",
  is_anime: true,
  source: "anilist",
  show_title: "转生贵族",
  show_original_title: "転生貴族",
  season: 1,
  episode: 9,
  episode_title: "第9话",
  tmdb_id: 1,
  anilist_id: 2,
  poster: "https://image.tmdb.org/t/p/w780/x.jpg",
  url: null,
  ...over,
});

const cal = (items: CalendarItem[], over: Partial<MemberCalendar> = {}): MemberCalendar => ({
  start: "2026-11-29",
  days: 7,
  window: { items, updated_at: "2026-11-29T10:00:00Z" },
  fetched_at: "2026-11-29T10:00:00Z",
  stale: false,
  error: null,
  ...over,
});

afterEach(() => setInvoker(async () => Promise.reject(new Error("no invoker"))));

describe("member login card", () => {
  const login = (over: Partial<MemberStatus> = {}, props: Partial<React.ComponentProps<typeof MemberLoginCard>> = {}) =>
    render(
      <MemberLoginCard status={status(over)} locked={false} loggingIn={false} onLogin={noop} onCancelLogin={noop} onReopen={noop} onPaste={noop} {...props} />,
    );

  it("logged out: one button, nothing to fill in; the pasted token is under 進階, a password field", () => {
    const html = login();
    expect(html).toContain("登入會員");
    expect(button(html, "登入（會打開瀏覽器）")).not.toContain('disabled=""');
    expect(html).not.toContain("取消登入");
    const advanced = html.slice(html.indexOf("<details"));
    expect(advanced.slice(0, advanced.indexOf(">"))).not.toContain("open");
    expect(advanced).toContain("設定 → 追番桌面軟體");
    expect(advanced).toContain('type="password"');
    expect(advanced).toContain("ydt_ 開頭，47 個字元");
    expect(button(advanced, "用 token 登入")).toContain('disabled=""');
    expect(html).toContain("留空＝https://yohaneowo.com");
    expect(html).not.toContain("不知道 ");
  });

  it("waiting for the browser: cancel and reopen work though the page is locked, also after it was left and opened again", () => {
    for (const html of [login({}, { loggingIn: true, locked: true }), login({ login_pending: true })]) {
      expect(button(html, "取消登入")).not.toContain('disabled=""');
      expect(button(html, "重新打開登入頁")).not.toContain('disabled=""');
      expect(html).not.toContain("登入（會打開瀏覽器）");
      expect(button(html, "用 token 登入")).toContain('disabled=""');
    }
    expect(button(login({}, { locked: true }), "登入（會打開瀏覽器）")).toContain('disabled=""');
  });

  it("a login kept while the server can't be asked says so", () => {
    expect(loginDone({ logged_in: true, error: null })).toBe("登入成功");
    expect(loginDone({ logged_in: true, error: "離線" })).toContain("離線");
    expect(loginDone({ logged_in: false, error: null })).toContain("途中改過");
  });

  it("a site without a known admin says so; a local test server asks for a test token", () => {
    const other = login({ site_base: "https://other.example", admin_base: null });
    expect(other).toContain("不知道 https://other.example 的 admin 網址");
    expect(other).toContain("網站：https://other.example");
    const local = login({ site_base: "http://127.0.0.1:3000", local_test: true });
    expect(local).toContain("本機測試用的 token（ydtest_ 開頭）");
  });

  it("the signed-in line names the site, the member (fix 1 H3), the token's hint and the device, never the token", () => {
    expect(signedInLine({ site_base: "https://yohaneowo.com", token_hint: "ydt_0123", label: "我的電腦", display_name: "Yohane" })).toBe("已登入 https://yohaneowo.com 會員 Yohane · 裝置 ydt_0123…（我的電腦）");
    expect(signedInLine({ site_base: "https://dev.example.test", token_hint: "ydt_0123", label: null, display_name: null })).toBe("已登入 https://dev.example.test 會員 · 裝置 ydt_0123…");
  });

  it("fix 1 H3: when notifications cannot be made the page says why; the server without /me is 尚未支援", () => {
    expect(notifyLine({ notify: "ready", notify_note: "會送" })).toBeNull();
    expect(notifyLine({ notify: null, notify_note: null })).toBeNull();
    expect(notifyLine({ notify: "unsupported", notify_note: "伺服器尚未支援（admin 沒有 /me）：不送觀看通知" })).toContain("伺服器尚未支援");
    expect(notifyLine({ notify: "trakt-mismatch", notify_note: "網站綁的 Trakt（a）和 app 登入的 Trakt（b）不是同一個帳號：不送觀看通知" })).toContain("不送觀看通知");
    expect(notifyLine({ notify: "rebind", notify_note: null })).toBe("rebind");
    // fix 2 H3: an admin whose /me has no Trakt uuid: the accounts cannot be compared, nothing is sent, the page says why
    const noUuid = { notify: "no-uuid" as const, notify_note: "伺服器沒有回網站綁的 Trakt 帳號 ID（admin 版本太舊：/me 沒有 uuid），沒辦法確認是不是同一個帳號：不送觀看通知" };
    expect(notifyLine(noUuid)).toContain("uuid");
    const page = render(<MemberWatches queue={queue({ pending: 0 })} notify="no-uuid" note={noUuid.notify_note} busy={false} onFlush={noop} />);
    expect(page).toContain('role="status"');
    expect(page).toContain("admin 版本太舊");
    expect(button(page, "立刻重送")).toContain('disabled=""');
  });
});

describe("member picks", () => {
  it("shows the shared quota and the draw button", () => {
    const html = render(<MemberPicks view={view()} quota={quotaOfView(view())} card={null} error={null} busy={false} onDraw={noop} onRefresh={noop} />);
    expect(html).toContain("今天 5 次，還剩 4 次；加送 13 次");
    expect(html).toContain("台北 2026-11-29");
    expect(button(html, "抽一張")).not.toContain('disabled=""');
    expect(html).not.toContain("今天的額度用完了");
    expect(html).not.toContain("換一張");
    expect(quotaLine(view())).toBe("今天 5 次，還剩 4 次；加送 13 次");
  });

  it("blocks quota mutations during a write while allowing read-only refresh", () => {
    const html = render(<MemberPicks view={view()} quota={quotaOfView(view())} card={card()} error={null} busy={false} sending onDraw={noop} onRefresh={noop} />);
    expect(button(html, "抽一張")).toContain('disabled=""');
    expect(button(html, "換一張（跳過這張）")).toContain('disabled=""');
    expect(button(html, "重新整理")).not.toContain('disabled=""');
  });

  it("the quota used up is one clear message and the draw button is off", () => {
    const html = render(<MemberPicks view={view({ remaining_today: 0, bonus: 0 })} quota={quotaOfView(view({ remaining_today: 0, bonus: 0 }))} card={null} error={null} busy={false} onDraw={noop} onRefresh={noop} />);
    expect(html).toContain("今天的額度用完了（網站、Discord 和 app 共用），明天台北時間 0 點之後再抽。");
    expect(button(html, "抽一張")).toContain('disabled=""');
    expect(quotaExhausted({ remaining_today: 0, bonus: 0 })).toBe(true);
    expect(quotaExhausted({ remaining_today: 0, bonus: 2 })).toBe(false);
    // the day's picks spent but bonus picks left: still drawable
    const bonus = render(<MemberPicks view={view({ remaining_today: 0, bonus: 2 })} quota={quotaOfView(view({ remaining_today: 0, bonus: 2 }))} card={null} error={null} busy={false} onDraw={noop} onRefresh={noop} />);
    expect(bonus).not.toContain("今天的額度用完了");
    expect(button(bonus, "抽一張")).not.toContain('disabled=""');
  });

  it("the card shows what it spent and the owo granted, and offers 換一張", () => {
    const html = render(<MemberPicks view={view()} quota={quotaOfCard(card(), quotaOfView(view()))} card={card()} error={null} busy={false} onDraw={noop} onRefresh={noop} />);
    expect(html).toContain("かぐや様は告らせたい");
    expect(html).toContain("续作");
    expect(html).toContain("你看過前作");
    expect(html).toContain("（AI 選的）");
    expect(html).toContain("這次抽到 +2 owo（網站的每日獎勵）");
    expect(html).toContain("今天還剩 3 次，加送 13 次");
    expect(html).toContain("換一張（跳過這張）");
    expect(html).toContain("2022 · MOVIE · 1 集 · AniList 8.6 · Comedy、Romance · A-1 Pictures");
    expect(owoLine({ owo_reward: 0 })).toContain("今天的獎勵已經領過");
  });

  it("3c-M8: the card and the 額度 line read the page's one quota, not the card's own numbers", () => {
    // the page asked again after the draw (another draw elsewhere, 重新確認): the quota says 2, the card said 3
    const q = { quota: 5, remaining_today: 2, bonus: 13 };
    const html = render(<MemberPicks view={view()} quota={q} card={card({ remaining_today: 3 })} error={null} busy={false} onDraw={noop} onRefresh={noop} />);
    expect(html).toContain("今天 5 次，還剩 2 次；加送 13 次");
    expect(html).toContain("今天還剩 2 次，加送 13 次");
    expect(html).not.toContain("還剩 3 次");
    expect(html).not.toContain("還剩 4 次");
    // before the day's total is known (a card alone)
    expect(quotaLine(quotaOfCard(card(), null))).toBe("還剩 3 次；加送 13 次");
    expect(quotaOfCard(card({ remaining_today: 1, bonus_left: 7 }), q)).toEqual({ quota: 5, remaining_today: 1, bonus: 7 });
    expect(cardQuotaLine(card({ used_bonus: true }), null)).toBe("今天還剩 3 次，加送 13 次（這張用的是加送）");
    // the quota used up says so whatever the card says
    const out = render(<MemberPicks view={view()} quota={{ quota: 5, remaining_today: 0, bonus: 0 }} card={card()} error={null} busy={false} onDraw={noop} onRefresh={noop} />);
    expect(out).toContain("今天的額度用完了");
    expect(button(out, "換一張（跳過這張）")).toContain('disabled=""');
  });

  it("3c-M8: the identity key changes with the token set, the site and the admin, and is null logged out", () => {
    const a = status({ logged_in: true, token_hint: "ydt_0123", token_set: "set-a" });
    expect(identityKey(a)).not.toBeNull();
    expect(identityKey(status())).toBeNull();
    const confirmed: MemberStatus = { ...a, display_name: "Yohane", notify: "ready" };
    expect(identityKey(confirmed)).toBe(identityKey(a));
    for (const other of [{ token_set: "set-b" }, { site_base: "https://dev.example.test" }, { admin_base: "https://admin-dev.example.test" }]) {
      expect(identityKey({ ...a, ...other })).not.toBe(identityKey(a));
    }
  });

  it("an error from the server is shown in the app's words, with its code", () => {
    const e = "今天的推薦額度用完了（網站、Discord 和 app 共用），明天台北時間 0 點之後再抽（member-daily-limit）";
    const html = render(<MemberPicks view={view()} quota={quotaOfView(view())} card={null} error={e} busy={false} onDraw={noop} onRefresh={noop} />);
    expect(html).toContain('role="alert"');
    expect(html).toContain("member-daily-limit");
    expect(memberErrorCode(e)).toBe("member-daily-limit");
    expect(memberErrorCode("something else")).toBeNull();
  });

  it("lists today's picks and the last 30 days with their outcome", () => {
    const p = { pick_id: "p1", day: "2026-11-29", shown_at: null, mode: "sequel", reason: "续作", action: "watchlist", rating: null, uses_bonus: true, title: "かぐや様", original_title: null, year: 2022, poster: null, people: ["A-1 Pictures"], genres: ["Comedy"], url: "https://bgm.tv/subject/1" };
    const html = render(<MemberPicks view={view({ today_picks: [p], recent: [p] })} quota={quotaOfView(view())} card={null} error={null} busy={false} onDraw={noop} onRefresh={noop} />);
    expect(html).toContain("今天抽到的");
    expect(html).toContain("最近 30 天");
    expect(html).toContain("2026-11-29 · Comedy · A-1 Pictures · 加送 · 已加想看");
    expect(html).toContain('href="https://bgm.tv/subject/1"');
  });
});

describe("member calendar", () => {
  it("groups the window by day with time, S/E and the episode title", () => {
    const items = [item({ airs_at: new Date(2026, 10, 29, 23).toISOString() }), item({ airs_at: new Date(2026, 10, 30, 1).toISOString(), show_title: "Show", is_anime: false, source: "trakt", season: 2, episode: 1, episode_title: null, poster: null })];
    const days = groupByDay(items);
    expect(days.map((d) => [d.day, d.items.length])).toEqual([["2026-11-29", 1], ["2026-11-30", 1]]);
    expect(episodeLabel(item())).toBe("S1E9");
    expect(episodeLabel({ season: null, episode: 3 })).toBe("E3");
    const html = render(<MemberCalendarView cal={cal(items)} error={null} busy={false} onLoad={noop} onShift={noop} />);
    expect(html).toContain("追番日曆");
    expect(html).toContain("转生贵族");
    expect(html).toContain("S1E9 第9话");
    expect(html).toContain("動畫 · 時間來源 AniList");
    expect(html).toContain("影集 · 時間來源 Trakt");
    expect(html).toContain('src="https://image.tmdb.org/t/p/w780/x.jpg"');
    expect(html).toContain("2026-11-29 起 7 天");
    expect(html).not.toContain("顯示上次的資料");
  });

  it("offline shows the cached window as stale with the error; nothing in the window says so", () => {
    const html = render(<MemberCalendarView cal={cal([item()], { stale: true, error: "連不上伺服器（member-network）" })} error={null} busy={false} onLoad={noop} onShift={noop} />);
    expect(html).toContain("連不上伺服器，顯示上次的資料：連不上伺服器（member-network）");
    expect(html).toContain("转生贵族");
    expect(render(<MemberCalendarView cal={cal([])} error={null} busy={false} onLoad={noop} onShift={noop} />)).toContain("這幾天沒有要播的集數");
    expect(render(<MemberCalendarView cal={null} error="被 Cloudflare Access 擋住（member-blocked）" busy={false} onLoad={noop} onShift={noop} />)).toContain("member-blocked");
  });

  it("the window moves by whole weeks", () => {
    expect(shiftDate("2026-11-29", 7)).toBe("2026-12-06");
    expect(shiftDate("2026-11-29", -7)).toBe("2026-11-22");
    expect(shiftDate("2026-12-31", 7)).toBe("2027-01-07");
  });
});

describe("member watches", () => {
  it("shows how many wait, the last failure and its retry rule, and 立刻重送", () => {
    const q = queue({
      pending: 1,
      last_error: "member-network",
      last_error_at: "2026-11-29T10:00:00Z",
      items: [{ event: { event_id: "e1", kind: "episode", trakt_id: 4242, bangumi_id: 7, season: 1, episode: 3, title: "Test (2020)", watched_at: "2026-11-29T09:00:00Z" }, owner: owner(), attempts: 2, next_at: "2026-11-29T10:05:00Z", created_at: "2026-11-29T09:30:00Z", last_error: "member-network", held: false }],
    });
    const html = render(<MemberWatches queue={q} notify="ready" note={null} busy={false} onFlush={noop} />);
    expect(html).toContain("待送出：<strong>1 筆</strong>");
    expect(html).not.toContain("暫停");
    expect(html).toContain("上次失敗：member-network");
    expect(html).toContain("1、5、15 分鐘，1、6 小時，之後每天一次，最多 20 次或 14 天");
    expect(html).toContain("Test (2020) S1E3");
    expect(html).toContain("試過 2 次，上次 member-network");
    expect(html).toContain("不算 owo");
    expect(button(html, "立刻重送")).not.toContain('disabled=""');
    expect(watchLine({ event_id: "x", kind: "movie", trakt_id: 9, bangumi_id: null, season: null, episode: null, title: null, watched_at: "" })).toBe("Trakt #9（電影）");
  });

  it("with nothing waiting the button is off", () => {
    const html = render(<MemberWatches queue={queue()} notify="ready" note={null} busy={false} onFlush={noop} />);
    expect(html).toContain("待送出：<strong>0 筆</strong>");
    expect(button(html, "立刻重送")).toContain('disabled=""');
  });

  it("fix 1 H3: another identity's events are shown as held and never offered for sending; the reason is shown", () => {
    const held = { event: { event_id: "e2", kind: "episode" as const, trakt_id: 4242, bangumi_id: 7, season: 1, episode: 4, title: "Test (2020)", watched_at: "2026-11-29T09:00:00Z" }, owner: { ...owner(), member_id: "member-a" }, attempts: 0, next_at: "2026-11-29T10:05:00Z", created_at: "2026-11-29T09:30:00Z", last_error: null, held: true };
    const html = render(<MemberWatches queue={queue({ pending: 0, held: 1, items: [held] })} notify="ready" note="會送" busy={false} onFlush={noop} />);
    expect(html).toContain("另有 1 筆是別的會員身分的，暫停不送");
    expect(html).toContain("暫停（別的會員身分的）");
    expect(button(html, "立刻重送")).toContain('disabled=""');
    // the server without /me: said so, nothing is sent
    const unsupported = render(<MemberWatches queue={queue({ pending: 1, items: [{ ...held, held: false }] })} notify="unsupported" note="伺服器尚未支援（admin 沒有 /me）：不送觀看通知" busy={false} onFlush={noop} />);
    expect(unsupported).toContain("伺服器尚未支援");
    expect(button(unsupported, "立刻重送")).toContain('disabled=""');
    const mismatch = render(<MemberWatches queue={queue()} notify="trakt-mismatch" note="網站綁的 Trakt（x）和 app 登入的 Trakt（y）不是同一個帳號：不送觀看通知" busy={false} onFlush={noop} />);
    expect(mismatch).toContain('role="status"');
    expect(mismatch).toContain("不是同一個帳號");
  });
});

describe("flushLine", () => {
  it("counts what the round did, names what it stopped on", () => {
    expect(flushLine({ sent: 2, duplicates: 1, retried: 0, dropped: 0, held: 0, stopped_on: null })).toBe("重送：送出 2 筆，伺服器已有 1 筆，待重送 0 筆，放棄 0 筆");
    expect(flushLine({ sent: 1, duplicates: 0, retried: 0, dropped: 0, held: 2, stopped_on: "member-credentials-changed" })).toBe(
      "重送：送出 1 筆，伺服器已有 0 筆，待重送 0 筆，放棄 0 筆，2 筆是別的身分的、暫停（停在 member-credentials-changed）",
    );
  });
  it("fix 3: a round that found the background sender at work says so, with no numbers", () => {
    const line = flushLine({ sent: 0, duplicates: 0, retried: 0, dropped: 0, held: 0, stopped_on: ROUND_RUNNING });
    expect(line).toContain("正在送");
    expect(line).not.toContain("送出 0 筆");
    expect(line).not.toContain(ROUND_RUNNING);
  });
});

describe("memberApi", () => {
  it("sends each command with its arguments; the token goes to Rust, nowhere else", async () => {
    const calls: { cmd: string; args?: Record<string, unknown> }[] = [];
    setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
      calls.push({ cmd, args });
      return null as T;
    });
    await memberApi.status(true);
    await memberApi.login("", "ydt_x", "my pc");
    await memberApi.calendar("2026-11-29", 7, true);
    await memberApi.draw({ genre: "Comedy", airing: true, skip: null });
    await memberApi.flushWatches();
    await memberApi.logout();
    expect(calls).toEqual([
      { cmd: "member_status", args: { check: true } },
      { cmd: "member_login", args: { base: "", token: "ydt_x", label: "my pc" } },
      { cmd: "member_calendar", args: { start: "2026-11-29", days: 7, lang: "zh", refresh: true } },
      { cmd: "member_draw", args: { filters: { genre: "Comedy", airing: true, skip: null } } },
      { cmd: "member_flush_watches", args: undefined },
      { cmd: "member_logout", args: undefined },
    ]);
  });
});
