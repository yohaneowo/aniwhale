import { afterEach, describe, expect, it } from "vitest";
import { api, setInvoker } from "@/lib/api";
import { memberApi } from "@/lib/member";
import { theaterApi } from "@/lib/theater";

type Call = { cmd: string; args?: Record<string, unknown> };

function record(answer: unknown = null) {
  const calls: Call[] = [];
  setInvoker(async <T,>(cmd: string, args?: Record<string, unknown>) => {
    calls.push({ cmd, args });
    return answer as T;
  });
  return calls;
}

afterEach(() => setInvoker(async () => Promise.reject(new Error("no invoker"))));

describe("api", () => {
  it("uses separate commands for header status and full Settings details", async () => {
    const status = { live_write: true, pending_plans: 2, sending: true };
    const calls = record(status);
    expect(await api.appStatus()).toEqual(status);
    await api.appInfo();
    expect(calls).toEqual([{ cmd: "app_status" }, { cmd: "app_info" }]);
  });

  it("confirming a plan sends the plan id and the hash that was shown", async () => {
    const calls = record({ outcome: "dry_run", plan_id: 3, bodies: [] });
    await api.confirmPlanDryRun(3, "abc123");
    await api.confirmPlanLive(3, "abc123");
    expect(calls).toEqual([
      { cmd: "confirm_plan_dry_run", args: { planId: 3, hash: "abc123" } },
      { cmd: "confirm_plan_live", args: { planId: 3, hash: "abc123" } },
    ]);
  });

  it("no adapter outside confirmPlanLive dispatches a live Trakt write command", async () => {
    const calls = record([]);
    // The adapters only forward arguments to the recording invoker. Include new keys automatically.
    for (const group of [api, memberApi, theaterApi]) {
      for (const [name, invoke] of Object.entries(group)) {
        if (group === api && name === "confirmPlanLive") continue;
        const before = calls.length;
        await Reflect.apply(invoke, undefined, []);
        expect(calls.length, name).toBe(before + 1);
      }
    }
    expect(calls.map((c) => c.cmd)).not.toContain("confirm_plan_live");
    const sent = new Set(calls.map((c) => c.cmd));
    for (const cmd of sent) expect(cmd).not.toMatch(/post|scrobble|sync_write|write_trakt/);
  });

  it("uses camelCase argument names (Tauri maps them to snake_case)", async () => {
    const calls = record();
    await api.addFolder("D:\\anime", 5);
    await api.setManualMapping(1, "show", 42, "T", 1, 13);
    expect(calls[0].args).toEqual({ path: "D:\\anime", workId: 5 });
    expect(calls[1].args).toEqual({ workId: 1, kind: "show", traktId: 42, title: "T", season: 1, episodeStart: 13 });
  });

  it("requests only the latest 20 completed plans without limiting the active lists", async () => {
    const calls = record([]);
    await api.plans(["pending"]);
    await api.plans(["sending", "interrupted"]);
    await api.recentPlans();
    expect(calls).toStrictEqual([
      { cmd: "plans", args: { statuses: ["pending"] } },
      { cmd: "plans", args: { statuses: ["sending", "interrupted"] } },
      {
        cmd: "plans",
        args: {
          statuses: ["dry_run_confirmed", "written", "partial", "failed", "stale", "discarded", "cancelled"],
          historyLimit: 20,
        },
      },
    ]);
  });

  it("phase 2A commands and their argument names", async () => {
    const calls = record();
    const release = { site: "站A", title: "t", torrent: "magnet:?xt=urn:btih:" + "a".repeat(40), info_hash: "a".repeat(40), size: null, published: null, page: null };
    await api.findSources(7, 3);
    await api.btPlay(7, 3, release);
    await api.cachePlay(9);
    await api.setMediaFlag("auto_source", true);
    await api.danmakuPick("abc:1", "42");
    await api.danmakuRecheck("abc:1", 7, 3);
    await api.danmakuRecheck("abc:1", null, null);
    await api.saveDanmakuSite("https://dev.example.test", "ydt_x");
    await api.removeDeviceToken();
    await api.addSourceFeed("A", "torznab", "http://127.0.0.1:9117/x", "k");
    await api.removeSourceFeed("0a0b0c0d");
    expect(calls).toEqual([
      { cmd: "find_sources", args: { workId: 7, episode: 3, refresh: false } },
      { cmd: "bt_play", args: { workId: 7, episode: 3, release } },
      { cmd: "cache_play", args: { itemId: 9 } },
      { cmd: "set_media_flag", args: { key: "auto_source", on: true } },
      { cmd: "danmaku_pick", args: { mediaKey: "abc:1", episodeId: "42" } },
      // 重新比對: from the work page with its work and episode, from the bar without
      { cmd: "danmaku_recheck", args: { mediaKey: "abc:1", workId: 7, episode: 3 } },
      { cmd: "danmaku_recheck", args: { mediaKey: "abc:1", workId: null, episode: null } },
      // the site and its token in one call: the token is bound to this base
      { cmd: "save_danmaku_site", args: { base: "https://dev.example.test", token: "ydt_x" } },
      { cmd: "remove_device_token", args: undefined },
      { cmd: "add_source_feed", args: { name: "A", kind: "torznab", url: "http://127.0.0.1:9117/x", key: "k" } },
      { cmd: "remove_source_feed", args: { id: "0a0b0c0d" } },
    ]);
  });

  it("phase 3a player commands and their argument names", async () => {
    const calls = record(true);
    await api.playerView({ x: 16, y: 56.3, w: 1168, h: 657 }, 4);
    await api.playerView(null, 5);
    await api.playerFullscreen(false);
    await api.playerStop();
    expect(calls).toEqual([
      { cmd: "player_view", args: { rect: { x: 16, y: 56.3, w: 1168, h: 657 }, seq: 4 } },
      { cmd: "player_view", args: { rect: null, seq: 5 } },
      { cmd: "player_fullscreen", args: { on: false } },
      { cmd: "player_stop", args: undefined },
    ]);
  });

  it("live writing is switched by its own command", async () => {
    const calls = record(true);
    await api.setLiveWrite(true);
    expect(calls).toEqual([{ cmd: "set_live_write", args: { enabled: true } }]);
  });
});
