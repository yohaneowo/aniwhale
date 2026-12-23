import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { TheaterBlock, TheaterBlockView, type ViewProps } from "@/components/theater-block";
import { TheaterReminder } from "@/components/theater-reminder";
import { item, series } from "@/lib/theater-fixtures";
import type { TheaterDetail, TheaterMapping } from "@/lib/theater-types";

const noop = () => undefined;
const mapped: TheaterMapping = { itemId: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", how: "manual", episodes: [] };
const movie = (over: Parameters<typeof item>[0] = {}, lock: Parameters<typeof item>[1] = {}): TheaterDetail => ({
  shape: "item",
  item: item({ type: "Movie", season: null, episode: null, name: "某電影", ...over }, lock),
});

function view(p: Partial<ViewProps>) {
  const props: ViewProps = {
    episode: 3,
    rule: { season: 1, episodeStart: 1 },
    status: { memberId: "m", gate: "ready", jellyfin: "ok" },
    loaded: { mapping: mapped, detail: series() },
    error: null,
    busy: false,
    searching: false,
    hits: null,
    sourceId: null,
    onSearch: noop,
    onPickSeries: noop,
    onChangeMapping: noop,
    onClearMapping: noop,
    onPickEpisode: noop,
    onSource: noop,
    onOpenSite: noop,
    onPlay: noop,
    ...p,
  };
  return renderToString(<TheaterBlockView {...props} />).replaceAll("<!-- -->", "");
}

describe("TheaterBlock (§7.1, §7.2)", () => {
  it("nothing of it outside member mode", () => {
    const html = renderToString(<TheaterBlock gen={null} workId={1} episode={1} title="t" rule={null} locked={false} onStarted={noop} />);
    expect(html).toBe("");
  });

  it("not mapped yet: manual mapping first — search by name", () => {
    const html = view({ loaded: { mapping: { itemId: null, how: null, episodes: [] }, detail: null } });
    expect(html).toContain("還沒對照到放映廳");
    expect(html).toContain("搜尋");
    expect(view({ loaded: { mapping: { itemId: null, how: null, episodes: [] }, detail: null }, hits: [{ id: "x", type: "Series", name: "某劇", year: 2024, tmdbId: null }] })).toContain("選這部");
  });

  it("playable charge: 線上看, the refund now, and that a play counts as watched", () => {
    const html = view({});
    expect(html).toContain("第 3 集");
    expect(html).toContain("線上看");
    expect(html).toContain("現在棄坑可拿回 12 owo");
    expect(html).toContain("在 app 播放就算看完這一集");
    expect(html).toContain("更改對照");
    expect(html).not.toContain("到網站解鎖");
  });

  it("settled: 線上看 with no refund line", () => {
    const d = series();
    if (d.shape === "series") d.seasons[0].episodes[2] = item({ confirm: null }, { class: "settled", refund: null });
    const html = view({ loaded: { mapping: mapped, detail: d } });
    expect(html).toContain("線上看");
    expect(html).not.toContain("棄坑");
  });

  it("issue #52: blocked: 線上看 with the error, no refund line; pressed, it goes to the page's onPlay (which says why)", () => {
    const html = view({ loaded: { mapping: mapped, detail: movie({ blocked: true, confirm: null }, { purchaseNo: null }) } });
    expect(html).toContain("線上看");
    expect(html).toContain("data-theater-blocked");
    expect(html).toContain("網站給的這一集購買資料不完整，app 不能播放");
    expect(html).not.toContain("棄坑");
  });

  it("locked: the price and 到網站解鎖, no play", () => {
    const html = view({ loaded: { mapping: mapped, detail: movie({}, { locked: true, price: 80 }) } });
    expect(html).toContain("現價 80 owo");
    expect(html).toContain("到網站解鎖");
    expect(html).not.toContain("線上看");
  });

  it("legacyActive, moved, and no source to play: words, no button", () => {
    expect(view({ loaded: { mapping: mapped, detail: movie({}, { class: "legacyActive" }) } })).toContain("請先在網站打開這部劇");
    expect(view({ loaded: { mapping: mapped, detail: movie({}, { class: "moved" }) } })).toContain("放映廳正在整理這部片，請稍後再試");
    const none = view({ loaded: { mapping: mapped, detail: movie({ sources: [] }) } });
    expect(none).toContain("這個檔案請用網頁播放");
    for (const html of [none, view({ loaded: { mapping: mapped, detail: movie({}, { class: "moved" }) } })]) expect(html).not.toContain("線上看");
  });

  it("an episode the season rule cannot find: say so and offer the list", () => {
    const html = view({ episode: 9 });
    expect(html).toContain("這一集在放映廳找不到");
    expect(html).toContain("從集數清單挑");
    expect(html).toContain("S1E5 第 5 集");
  });

  it("several versions: the owner picks one, the first by default", () => {
    const d = movie({
      sources: [
        { id: "11111111111111111111111111111111", container: "mkv", label: "1080p", size: 2e9 },
        { id: "22222222222222222222222222222222", container: "mp4", label: "720p", size: 1e9 },
      ],
    });
    const html = view({ loaded: { mapping: mapped, detail: d } });
    expect(html).toContain("版本");
    expect(html).toMatch(/<option value="11111111111111111111111111111111" selected="">/);
  });

  it("the gate closed: why, and the way to the website", () => {
    const html = view({ status: { memberId: "m", gate: "linkDiscord", jellyfin: "ok" } });
    expect(html).toContain("要先在網站連 Discord");
    expect(html).toContain("到網站處理");
  });
});

describe("TheaterReminder (§2.9)", () => {
  const html = renderToString(<TheaterReminder movie={false} onCancel={noop} onConfirm={noop} />).replaceAll("<!-- -->", "");
  const buttons = html.split("<button").slice(1);

  it("the text, with the web resume line", () => {
    expect(html).toContain("在 app 播放就算看完這一集，不能退");
    expect(html).toContain("這一集在網頁上還沒看過的話，網站記住的續看進度會清掉，之後在網頁打開通常會從頭播；已看過的集，進度不變。");
    expect(html).toContain('role="alertdialog"');
  });

  it("a movie's text: settled at once, nothing about being marked watched, the web resume point or a re-buy", () => {
    const movie = renderToString(<TheaterReminder movie={true} onCancel={noop} onConfirm={noop} />).replaceAll("<!-- -->", "");
    expect(movie).toContain("在 app 播放就算看完這部電影，不能退");
    expect(movie).toContain("在 app 開始播放後這部電影直接結清，之後不能棄坑。");
    expect(movie).not.toContain("顯示為已看過");
    expect(movie).not.toContain("續看進度會清掉");
    expect(movie).not.toContain("進度不變");
    expect(movie).not.toContain("重買");
    expect(html).toContain("以後棄坑再重買這一季，這一集仍算看過：重買後即使不再播，棄坑時也照「已看過」計算。");
    expect(movie.split("<button").length - 1).toBe(2);
  });

  it("取消 first and focused; 播放並記帳 is no default and submits nothing", () => {
    expect(buttons.length).toBe(2);
    expect(buttons[0]).toContain("取消");
    expect(buttons[0]).toContain("data-initial-focus");
    expect(buttons[1]).toContain("播放並記帳");
    expect(buttons[1]).not.toContain("data-initial-focus");
    expect(buttons[1]).not.toContain("autofocus");
    for (const b of buttons) expect(b).toContain('type="button"');
    expect(html).not.toContain("<form");
  });
});
