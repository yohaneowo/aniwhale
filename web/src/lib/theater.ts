import { invokeCommand as call } from "@/lib/api";
import type { MemberStatus } from "@/lib/member-types";
import type { PlayStarted } from "@/lib/media-types";
import type {
  PlayArgs,
  SearchHit,
  TheaterDetail,
  TheaterIdentity,
  TheaterItem,
  TheaterMapping,
  TheaterSource,
  TheaterStarted,
  TheaterStatus,
} from "@/lib/theater-types";

// 放映廳 (phase 3d part 1, docs/phase3d-1-spec.md §7). Only a member whose identity /me confirmed
// sees it; every command answers theater-not-member otherwise, before anything goes on the
// network. The app never unlocks, pays or abandons: those open the website in the browser.
// Review H4: every command carries the generation the page shows (`gen`, from `identity`); the
// backend answers theater-identity-changed when it is not the one now, or moved on meanwhile.
export const theaterApi = {
  identity: () => call<TheaterIdentity>("theater_identity"),
  status: (gen: number) => call<TheaterStatus>("theater_status", { gen }),
  lookupShow: (gen: number, tmdbId: number, season: number, episode: number) => call<TheaterItem[]>("theater_lookup", { gen, tmdbId, season, episode }),
  lookupMovie: (gen: number, tmdbId: number) => call<TheaterItem[]>("theater_lookup", { gen, tmdbId, season: null, episode: null }),
  search: (gen: number, q: string) => call<SearchHit[]>("theater_search", { gen, q }),
  item: (gen: number, id: string) => call<TheaterDetail>("theater_item", { gen, id }),
  // ack only after the owner pressed 播放並記帳 in the reminder (§2.9, §7.4)
  play: (args: PlayArgs) => call<TheaterStarted>("theater_play", { args }),
  // the work ↔ 放映廳 mapping, the member's own (local; nothing asked)
  mapping: (gen: number, workId: number) => call<TheaterMapping>("theater_mapping", { gen, workId }),
  setLink: (gen: number, workId: number, itemId: string | null) => call<TheaterMapping>("theater_set_link", { gen, workId, itemId }),
  setEpisode: (gen: number, workId: number, episode: number, itemId: string | null) => call<TheaterMapping>("theater_set_episode", { gen, workId, episode, itemId }),
  // the website's 放映廳 page of a series or movie (or its front page), in the browser
  openSite: (gen: number, kind: string, id: string | null) => call<boolean>("theater_open_site", { gen, kind, id }),
};

/** The notify states in which /me confirmed the identity for this very token (member_cmds::is_member). */
const CONFIRMED = new Set(["ready", "no-trakt", "no-uuid", "trakt-mismatch"]);

/** Member mode with a confirmed identity: the only state in which anything of the 放映廳 shows (§7.1). */
export function isConfirmedMember(s: Pick<MemberStatus, "logged_in" | "notify"> | null): boolean {
  return !!s && s.logged_in && s.notify !== null && CONFIRMED.has(s.notify);
}

/** The app's own codes end the message in brackets: "…（theater-confirm-required）". */
export function theaterCode(message: string): string | null {
  const m = message.match(/（(theater-[a-z-]+)）/);
  return m ? m[1] : null;
}

export const NOT_MEMBER = "theater-not-member";
export const CONFIRM_REQUIRED = "theater-confirm-required";
/** 409 planChanged to a new or repeated plan (and the app's own "not as the page was shown it"): read anew, press again. */
export const PLAN_CHANGED = "theater-plan-changed";
/** The page's generation is not the one now (review H4): read the identity again, show nothing of the answer. */
export const IDENTITY_CHANGED = "theater-identity-changed";

/** The app's code of an error thrown by a command (a string, or an Error's message). */
export function codeOf(e: unknown): string | null {
  return theaterCode(typeof e === "string" ? e : e instanceof Error ? e.message : "");
}

/** What `status`'s gate says, in words, and whether the website has to be visited (§7.1). */
export function gateText(s: TheaterStatus): string | null {
  // linkTrakt is shown only when plans or renew answer it (§6.1)
  switch (s.gate) {
    case "ready":
    case "linkTrakt":
      break;
    case "notMember":
      return "這個網站帳號還不是會員，放映廳要會員才能看";
    case "linkDiscord":
      return "要先在網站連 Discord 才能用放映廳";
    case "reauthorize":
      return "要先在網站重新授權才能用放映廳";
    case "notConfigured":
      return "網站的放映廳還沒開放";
    default:
      return "放映廳現在不能用，請到網站看看";
  }
  if (s.jellyfin === "openWebsite") return "要先在網站打開放映廳一次，app 才能播";
  return null;
}

// ── one episode's block (§7.2) ──────────────────────────────────────────────────────────────────

export type BlockState =
  | { kind: "locked"; price: number | null }
  | { kind: "playable"; refund: number | null; charge: boolean }
  | { kind: "legacyActive" }
  | { kind: "moved" }
  | { kind: "noSource" }
  /** issue #52: its purchase does not read whole — shown with an error, never played */
  | { kind: "blocked" };

/** What the block of one item shows. */
export function blockState(item: TheaterItem): BlockState {
  const c = item.lock.class;
  if (c === "moved") return { kind: "moved" };
  if (c === "legacyActive") return { kind: "legacyActive" };
  if (item.lock.locked) return { kind: "locked", price: item.lock.price };
  // a class this app does not know plays nothing
  if (item.sources.length === 0 || c === "unknown") return { kind: "noSource" };
  if (item.blocked) return { kind: "blocked" };
  return { kind: "playable", refund: c === "charge" ? item.lock.refund : null, charge: c === "charge" };
}

export const BLOCK_TEXT = {
  unlock: "到網站解鎖",
  play: "線上看",
  legacyActive: "請先在網站打開這部劇",
  moved: "放映廳正在整理這部片，請稍後再試",
  noSource: "這個檔案請用網頁播放",
  blocked: "網站給的這一集購買資料不完整，app 不能播放：請到網站看，或稍後再試",
  changed: "持有狀態變了，已重新讀取：請再按一次播放",
  sourceGone: "持有狀態變了，已重新讀取；你選的版本已不在清單裡：請確認版本後再按一次播放",
  missing: "這一集在放映廳找不到",
  pick: "從集數清單挑",
};

export function isMovie(item: Pick<TheaterItem, "type">): boolean {
  return item.type.toLowerCase() === "movie";
}

/** 「現在棄坑可拿回 N owo」and the line under it (charge only). */
export function chargeLines(item: TheaterItem, refund: number | null): string[] {
  const what = isMovie(item) ? "這部電影" : "這一集";
  return [...(refund !== null ? [`現在棄坑可拿回 ${refund} owo`] : []), `在 app 播放就算看完${what}`];
}

// ── the reminder (§2.9) ─────────────────────────────────────────────────────────────────────────

/**
 * The reminder's title and lines; for a movie 「這一集」 is 「這部電影」 and the movie line is added.
 * Only an episode is marked watched on the web (§2.3 marks a season's episodes; a movie is not
 * marked), so a movie has neither of those two sentences. The web resume point goes back to 0 only
 * when the episode is newly marked; one already watched on the web is not marked again and keeps
 * the point a rewatch left (§2.9), so the second sentence says both. Nor the
 * re-buy line: a movie is settled once played in the app, never abandoned or bought again after it.
 */
export function reminderText(movie: boolean): { title: string; lines: string[]; cancel: string; confirm: string } {
  const what = movie ? "這部電影" : "這一集";
  const lines = [
    `在網頁看，退幣照你看到的進度算；在 app 看，一開始播放就算看完${what}，之後棄坑${what}不退 owo。${movie ? "" : "網頁上這一集也會顯示為已看過。"}`,
    ...(movie ? [] : ["這一集在網頁上還沒看過的話，網站記住的續看進度會清掉，之後在網頁打開通常會從頭播；已看過的集，進度不變。"]),
    ...(movie ? ["在 app 開始播放後這部電影直接結清，之後不能棄坑。"] : []),
    `按下「播放並記帳」後，即使影片還沒開始播、或播放失敗，${what}也可能已經記成看完。`,
    ...(movie ? [] : ["以後棄坑再重買這一季，這一集仍算看過：重買後即使不再播，棄坑時也照「已看過」計算。"]),
  ];
  return { title: `在 app 播放就算看完${what}，不能退`, lines, cancel: "取消", confirm: "播放並記帳" };
}

/**
 * A key pressed in the reminder (§2.9): Esc cancels; Enter cancels unless the focus is on
 * 播放並記帳 (then the button's own Enter, like Space, presses it). Nothing else is handled.
 */
export function reminderKey(key: string, onConfirmButton: boolean): "cancel" | null {
  if (key === "Escape") return "cancel";
  if (key === "Enter" && !onConfirmButton) return "cancel";
  return null;
}

/** The reminder shows before any request when the item carries a `confirm` (§7.4); never for a blocked one (issue #52). */
export function needsReminder(item: TheaterItem): boolean {
  return !item.blocked && item.confirm !== null;
}

/**
 * The source an item is played from: the one picked, while the item still lists it; else its first
 * (review of 9ef1222d, level 2 #2: what the block shows and what the reminder after a reread names
 * are this one).
 */
export function pickSource(item: TheaterItem, sourceId: string | null): TheaterSource | null {
  return item.sources.find((s) => s.id === sourceId) ?? item.sources[0] ?? null;
}

export function playArgs(gen: number, item: TheaterItem, sourceId: string, acked: boolean, title: string, workId: number | null, episode: number | null): PlayArgs {
  return {
    gen,
    itemId: item.id,
    mediaSourceId: sourceId,
    // issue #52: all three fields of the purchase the reminder named, as they came
    ack: acked && item.confirm ? { holderId: item.confirm.holderId, unlockedAt: item.confirm.unlockedAt, purchaseNo: item.confirm.purchaseNo } : null,
    // the operation is this purchase's: the same after a reminder or without one (review 2 M1)
    holding: item.lock.holderId && item.lock.unlockedAt ? { holderId: item.lock.holderId, unlockedAt: item.lock.unlockedAt, purchaseNo: item.lock.purchaseNo } : null,
    readId: item.readId,
    title,
    workId,
    episode,
  };
}

/**
 * 線上看 pressed (§7.4): an item with a `confirm` shows the reminder first and nothing is sent;
 * otherwise it plays at once, with no ack. Issue #52: a blocked item only says why (`blocked`):
 * no reminder, nothing sent.
 */
export function pressPlay(
  item: TheaterItem,
  sourceId: string,
  remind: (r: { item: TheaterItem; sourceId: string }) => void,
  play: (item: TheaterItem, sourceId: string, acked: boolean) => void,
  blocked: () => void,
) {
  if (item.blocked) blocked();
  else if (needsReminder(item)) remind({ item, sourceId });
  else play(item, sourceId, false);
}

/**
 * One play request. `reconfirm`: the server wants the purchase confirmed again (bought again or
 * the holding changed since it was read): the caller reads the episode anew and shows the
 * reminder again; the next press is a new operation (a refusal is an answer). Issue #52 (design
 * v3 2.6): the purchase the 409 names is never sent back as an ack — only the owner's own press
 * of 播放並記帳 on the episode read anew confirms. Review M2: the
 * requestId is made and kept in Rust: a press whose answer was lost (the network, a busy
 * server) is asked again with the same one — after a restart too — until it is answered or
 * another purchase is confirmed.
 *
 * `changed` (review of 941c87ef, level 2 #2): 409 planChanged to the plan made or asked again
 * (the app answers the same when the press is not of the item as the page was shown it): the
 * caller reads the episode anew as for `reconfirm`; nothing is sent again by itself — read anew
 * with a reminder the owner confirms again, blocked it only says why, with neither the owner
 * presses again. Not a renewal's planChanged (that stops the play in the app) nor planPending
 * (an ordinary error: the same operation is asked again on the next press).
 */
export async function playTheater(args: PlayArgs): Promise<{ started: TheaterStarted } | { reconfirm: true } | { changed: true }> {
  try {
    return { started: await theaterApi.play(args) };
  } catch (e) {
    const code = codeOf(e);
    if (code === CONFIRM_REQUIRED) return { reconfirm: true };
    if (code === PLAN_CHANGED) return { changed: true };
    throw e;
  }
}

/** For the page's own "it started" handling: a 放映廳 play in the shape of the other plays (L2: raised as it was). */
export function asPlayStarted(r: TheaterStarted, name: string, gen: number): PlayStarted {
  return { file_id: 0, item_id: 0, resume_from: r.resumeFrom, source: "theater", file_name: name, already: r.already, raised: r.raised, theater_gen: gen };
}

// ── which 放映廳 item an app episode is (§7.2) ─────────────────────────────────────────────────

/** The app's season mapping of the work (`model.rs`): its season and first episode. */
export type SeasonRule = { season: number; episodeStart: number } | null;

export type Target = { item: TheaterItem; manual: boolean } | { missing: true };

/**
 * App episode `episode` of the work → the 放映廳 item: the episode picked by hand first; then, for
 * a series, season `rule.season`, episode `rule.episodeStart + episode − 1`; a movie is itself.
 * Nothing found (no rule, another numbering): missing — the owner picks from the list.
 */
export function targetOf(detail: TheaterDetail, mapping: TheaterMapping, episode: number, rule: SeasonRule): Target {
  const all = allItems(detail);
  const picked = mapping.episodes.find((e) => e.episode === episode);
  if (picked) {
    const item = all.find((i) => i.id === picked.itemId);
    return item ? { item, manual: true } : { missing: true };
  }
  if (detail.shape === "item") return { item: detail.item, manual: false };
  if (!rule) return { missing: true };
  const want = rule.episodeStart + episode - 1;
  const season = detail.seasons.find((s) => s.number === rule.season);
  const item = season?.episodes.find((i) => i.episode === want);
  return item ? { item, manual: false } : { missing: true };
}

/** Every item of a detail, in order (the 從集數清單挑 list). */
export function allItems(detail: TheaterDetail): TheaterItem[] {
  return detail.shape === "item" ? [detail.item] : detail.seasons.flatMap((s) => s.episodes);
}

/** How an item is named in the list: Jellyfin's own name (a merged file is never claimed as one episode). */
export function itemLabel(i: TheaterItem): string {
  const where = i.season !== null && i.episode !== null ? `S${i.season}E${i.episode} ` : "";
  return `${where}${i.name}`;
}
