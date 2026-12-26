import { useState } from "react";
import { DicesIcon, RefreshCwIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { DECADES, GENRES } from "@/lib/member";
import type { DrawFilters, PickCard, PickItem, PicksView, Quota } from "@/lib/member-types";

type Props = {
  /** the lists (today's picks, the last 30 days) and the Taipei date */
  view: PicksView | null;
  /** 3c-M8: the page's one quota — the 額度 line, the card and the draw buttons read this, never their own */
  quota: Quota | null;
  card: PickCard | null;
  error: string | null;
  busy: boolean;
  sending?: boolean;
  onDraw: (filters: DrawFilters) => void;
  onRefresh: () => void;
};

/** "今天 5 次，還剩 4 次；加送 13 次" ("還剩 4 次；加送 13 次" before the day's total is known) */
export function quotaLine(v: Pick<Quota, "quota" | "remaining_today" | "bonus">): string {
  const left = `還剩 ${v.remaining_today} 次；加送 ${v.bonus} 次`;
  return v.quota === null ? left : `今天 ${v.quota} 次，${left}`;
}

/** Nothing left today: the day's picks and the bonus are both spent. */
export function quotaExhausted(v: Pick<Quota, "remaining_today" | "bonus">): boolean {
  return v.remaining_today === 0 && v.bonus === 0;
}

/** What the card says is left: the page's one quota (3c-M8), the card's own numbers only before there is one. */
export function cardQuotaLine(card: Pick<PickCard, "remaining_today" | "bonus_left" | "used_bonus">, quota: Quota | null): string {
  const left = quota ? quota.remaining_today : card.remaining_today;
  const bonus = quota ? quota.bonus : card.bonus_left;
  return `今天還剩 ${left} 次，加送 ${bonus} 次${card.used_bonus ? "（這張用的是加送）" : ""}`;
}

/** What the card says about owo: the server decided, the app only repeats it. */
export function owoLine(card: Pick<PickCard, "owo_reward">): string {
  return card.owo_reward > 0 ? `這次抽到 +${card.owo_reward} owo（網站的每日獎勵）` : "這次沒有 owo（今天的獎勵已經領過，或網站沒發）";
}

const ACTION: Record<string, string> = {
  skip: "跳過",
  watchlist: "已加想看",
  watched: "已看過",
  watched_existing: "本來就看過",
  rated: "已補評分",
};

function PickRow({ p }: { p: PickItem }) {
  return (
    <li className="flex gap-3 rounded-lg border p-2 text-sm">
      <div className="h-16 w-11 shrink-0 overflow-hidden rounded bg-muted">{p.poster && <img src={p.poster} alt="" loading="lazy" className="size-full object-cover" />}</div>
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="truncate font-medium">
          {p.url ? (
            <a href={p.url} target="_blank" rel="noreferrer" className="underline-offset-2 hover:underline">
              {p.title}
            </a>
          ) : (
            p.title
          )}
          {p.year ? <span className="text-muted-foreground">（{p.year}）</span> : null}
        </span>
        <span className="text-xs text-muted-foreground">
          {p.day ?? ""}
          {p.genres.length ? ` · ${p.genres.join("、")}` : ""}
          {p.people.length ? ` · ${p.people.join("、")}` : ""}
          {p.uses_bonus ? " · 加送" : ""}
          {p.action ? ` · ${ACTION[p.action] ?? p.action}` : ""}
        </span>
        {p.reason && <span className="line-clamp-2 text-xs text-muted-foreground">{p.reason}</span>}
      </div>
    </li>
  );
}

/** 推薦 and 抽推薦: the website's anime recommendation, its shared daily quota and owo rules. */
export function MemberPicks({ view, quota, card, error, busy, sending, onDraw, onRefresh }: Props) {
  const [genre, setGenre] = useState("");
  const [decade, setDecade] = useState("");
  const [format, setFormat] = useState("");
  const [length, setLength] = useState("");
  const [airing, setAiring] = useState(false);
  const filters = (skip?: string): DrawFilters => ({
    genre: genre || null,
    decade: decade ? Number(decade) : null,
    format: (format || null) as DrawFilters["format"],
    length: (length || null) as DrawFilters["length"],
    airing,
    skip: skip ?? null,
  });
  const exhausted = quota ? quotaExhausted(quota) : false;
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-lg font-semibold">推薦</h2>
        <span className="text-xs text-muted-foreground">網站的 /anime recommend：額度和 owo 獎勵跟網站、Discord 共用，一天一次</span>
        <Button variant="outline" size="sm" className="ml-auto" disabled={busy} onClick={onRefresh}>
          <RefreshCwIcon /> 重新整理
        </Button>
      </div>
      {error && (
        <p role="alert" className="rounded-lg border border-destructive/40 bg-destructive/5 px-3 py-2 text-sm text-destructive">
          {error}
        </p>
      )}
      {quota && (
        <p className="text-sm">
          額度：<strong>{quotaLine(quota)}</strong>
          {view?.today ? <span className="text-muted-foreground">（台北 {view.today}）</span> : null}
        </p>
      )}
      {exhausted && (
        <p role="status" className="rounded-lg border border-destructive/40 bg-destructive/5 px-3 py-2 text-sm text-destructive">
          今天的額度用完了（網站、Discord 和 app 共用），明天台北時間 0 點之後再抽。
        </p>
      )}
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <DicesIcon className="size-4" /> 抽推薦
          </CardTitle>
          <CardDescription>條件可留空。抽一張用掉一次今天的額度；想看／看過請在作品頁操作，由 app 自己寫 Trakt（伺服器不會代寫）。</CardDescription>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 text-sm">
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-5">
            <label className="flex flex-col gap-1">
              類型
              <select className="h-8 rounded-lg border bg-background px-2" value={genre} onChange={(e) => setGenre(e.target.value)}>
                <option value="">不限</option>
                {GENRES.map((g) => (
                  <option key={g} value={g}>
                    {g}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1">
              年代
              <select className="h-8 rounded-lg border bg-background px-2" value={decade} onChange={(e) => setDecade(e.target.value)}>
                <option value="">不限</option>
                {DECADES.map((d) => (
                  <option key={d} value={d}>
                    {d} 年代
                  </option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1">
              形式
              <select className="h-8 rounded-lg border bg-background px-2" value={format} onChange={(e) => setFormat(e.target.value)}>
                <option value="">不限</option>
                <option value="TV">TV</option>
                <option value="MOVIE">電影</option>
                <option value="ONA">ONA</option>
              </select>
            </label>
            <label className="flex flex-col gap-1">
              長度
              <select className="h-8 rounded-lg border bg-background px-2" value={length} onChange={(e) => setLength(e.target.value)}>
                <option value="">不限</option>
                <option value="short">短（≤13 集）</option>
                <option value="cour2">兩季（14–26 集）</option>
                <option value="long">長（&gt;26 集）</option>
              </select>
            </label>
            <label className="flex items-end gap-2 pb-1">
              <input type="checkbox" checked={airing} onChange={(e) => setAiring(e.target.checked)} /> 只要本季新番
            </label>
          </div>
          <div className="flex items-center gap-2">
            <Button disabled={busy || sending || exhausted} onClick={() => onDraw(filters())}>
              {busy ? "抽卡中…（最多 3 分多鐘）" : "抽一張"}
            </Button>
            {card && (
              <Button variant="outline" disabled={busy || sending || exhausted} onClick={() => onDraw(filters(card.pick_id))}>
                換一張（跳過這張）
              </Button>
            )}
          </div>
          {card && (
            <div className="flex gap-4 rounded-lg border p-3">
              <div className="h-40 w-28 shrink-0 overflow-hidden rounded bg-muted">{card.cover && <img src={card.cover} alt="" className="size-full object-cover" />}</div>
              <div className="flex min-w-0 flex-col gap-1">
                <span className="text-base font-semibold">{card.title}</span>
                {card.title_native && card.title_native !== card.title && <span className="text-muted-foreground">{card.title_native}</span>}
                <span className="text-xs text-muted-foreground">
                  {[card.year, card.format, card.episodes ? `${card.episodes} 集` : null, card.score ? `AniList ${card.score}` : null].filter(Boolean).join(" · ")}
                  {card.genres.length ? ` · ${card.genres.join("、")}` : ""}
                  {card.studios.length ? ` · ${card.studios.join("、")}` : ""}
                </span>
                {card.reason && (
                  <p>
                    <span className="rounded bg-muted px-1.5 text-xs">{card.mode_label ?? card.mode ?? "推薦"}</span> {card.reason}
                    {card.ai && <span className="text-xs text-muted-foreground">（AI 選的）</span>}
                  </p>
                )}
                <p className="text-sm">
                  {owoLine(card)} · {cardQuotaLine(card, quota)}
                </p>
                {card.links.length > 0 && (
                  <p className="flex flex-wrap gap-2 text-xs">
                    {card.links.map(([k, u]) => (
                      <a key={k} href={u} target="_blank" rel="noreferrer" className="underline-offset-2 hover:underline">
                        {k}
                      </a>
                    ))}
                  </p>
                )}
              </div>
            </div>
          )}
        </CardContent>
      </Card>
      {view && view.today_picks.length > 0 && (
        <section className="flex flex-col gap-2">
          <h3 className="font-medium">今天抽到的</h3>
          <ul className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            {view.today_picks.map((p) => (
              <PickRow key={p.pick_id} p={p} />
            ))}
          </ul>
        </section>
      )}
      {view && view.recent.length > 0 && (
        <section className="flex flex-col gap-2">
          <h3 className="font-medium">最近 30 天</h3>
          <ul className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            {view.recent.map((p) => (
              <PickRow key={`r-${p.pick_id}`} p={p} />
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
