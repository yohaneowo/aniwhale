import { useEffect, useMemo, useRef, useState } from "react";
import { ExternalLinkIcon, PlayIcon, SearchIcon } from "lucide-react";
import { TheaterReminder } from "@/components/theater-reminder";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { errorText } from "@/lib/api";
import { formatBytes } from "@/lib/media";
import type { PlayStarted } from "@/lib/media-types";
import {
  allItems,
  asPlayStarted,
  BLOCK_TEXT,
  blockState,
  chargeLines,
  codeOf,
  gateText,
  IDENTITY_CHANGED,
  isMovie,
  itemLabel,
  needsReminder,
  NOT_MEMBER,
  pickSource,
  playArgs,
  playTheater,
  pressPlay,
  targetOf,
  theaterApi,
  type SeasonRule,
} from "@/lib/theater";
import { isTheaterGenNow, refreshTheaterIdentity } from "@/lib/theater-identity";
import { shownFor, theaterLoader, type Shown } from "@/lib/theater-loader";
import type { SearchHit, TheaterDetail, TheaterItem, TheaterMapping, TheaterStatus } from "@/lib/theater-types";

/** What one load of an episode's block brings: the member's mapping, and the mapped series or movie. */
export type Loaded = { mapping: TheaterMapping; detail: TheaterDetail | null };

export type ViewProps = {
  episode: number;
  rule: SeasonRule;
  status: TheaterStatus | null;
  loaded: Loaded | null;
  error: string | null;
  busy: boolean;
  /** the 改對照 search is open (always open while the work is not mapped) */
  searching: boolean;
  hits: SearchHit[] | null;
  sourceId: string | null;
  onSearch: (q: string) => void;
  onPickSeries: (hit: SearchHit) => void;
  onChangeMapping: () => void;
  onClearMapping: () => void;
  onPickEpisode: (itemId: string | null) => void;
  onSource: (id: string) => void;
  onOpenSite: (kind: string, id: string | null) => void;
  onPlay: (item: TheaterItem, sourceId: string) => void;
};

/**
 * 放映廳 for one episode (docs/phase3d-1-spec.md §7.2), at the top of its 來源 panel; shown to a
 * confirmed member only (the page decides). Manual mapping first: search by name, pick the series
 * or movie, pick an episode by hand where the season rule finds none. The app never unlocks, pays
 * or abandons: 到網站解鎖 opens the website.
 */
export function TheaterBlockView(p: ViewProps) {
  const gate = p.status ? gateText(p.status) : null;
  const detail = p.loaded?.detail ?? null;
  const mapping = p.loaded?.mapping ?? null;
  const target = detail && mapping ? targetOf(detail, mapping, p.episode, p.rule) : null;
  return (
    <div className="flex flex-col gap-2 rounded-lg border border-primary/30 p-3 text-sm" data-theater-block="">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium">放映廳</span>
        {detail && <Badge variant="outline">{detail.shape === "series" ? detail.seriesName : detail.item.name}</Badge>}
        {mapping?.itemId && !p.searching && (
          <>
            <Button size="xs" variant="ghost" disabled={p.busy} onClick={p.onChangeMapping}>
              更改對照
            </Button>
            <Button size="xs" variant="ghost" disabled={p.busy} onClick={p.onClearMapping}>
              取消對照
            </Button>
          </>
        )}
      </div>
      {gate && (
        <p className="text-xs text-amber-600 dark:text-amber-400">
          {gate}{" "}
          <Button size="xs" variant="link" onClick={() => p.onOpenSite("", null)}>
            到網站處理 <ExternalLinkIcon />
          </Button>
        </p>
      )}
      {p.error && <p className="text-xs text-destructive">{p.error}</p>}
      {p.loaded === null && !p.error && <p className="text-xs text-muted-foreground">讀取放映廳…</p>}
      {p.loaded && (p.searching || !mapping?.itemId) && <SearchBox busy={p.busy} hits={p.hits} onSearch={p.onSearch} onPick={p.onPickSeries} />}
      {detail && target && !p.searching && (
        <>
          {"missing" in target ? (
            <div className="flex flex-col gap-1">
              <p className="text-xs text-muted-foreground">{BLOCK_TEXT.missing}</p>
              <EpisodePicker detail={detail} busy={p.busy} picked={null} onPick={p.onPickEpisode} />
            </div>
          ) : (
            <ItemCard
              item={target.item}
              manual={target.manual}
              detail={detail}
              busy={p.busy}
              sourceId={p.sourceId}
              onSource={p.onSource}
              onPickEpisode={p.onPickEpisode}
              onOpenSite={p.onOpenSite}
              onPlay={p.onPlay}
            />
          )}
        </>
      )}
    </div>
  );
}

function SearchBox({ busy, hits, onSearch, onPick }: { busy: boolean; hits: SearchHit[] | null; onSearch: (q: string) => void; onPick: (h: SearchHit) => void }) {
  const [q, setQ] = useState("");
  return (
    <div className="flex flex-col gap-1">
      <p className="text-xs text-muted-foreground">還沒對照到放映廳：用片名搜尋，選這部作品在放映廳的劇或電影。</p>
      <form
        className="flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (q.trim()) onSearch(q.trim());
        }}
      >
        <Input value={q} placeholder="片名" onChange={(e) => setQ(e.target.value)} className="h-7" />
        <Button size="sm" type="submit" variant="outline" disabled={busy || !q.trim()}>
          <SearchIcon /> 搜尋
        </Button>
      </form>
      {hits !== null && hits.length === 0 && <p className="text-xs text-muted-foreground">放映廳沒有這個片名。</p>}
      {hits !== null && hits.length > 0 && (
        <ul className="flex flex-col divide-y">
          {hits.map((h) => (
            <li key={h.id} className="flex items-center gap-2 py-1">
              <span className="min-w-0 flex-1 truncate">
                {h.name}
                {h.year ? `（${h.year}）` : ""} · {h.type === "Movie" ? "電影" : "劇"}
              </span>
              <Button size="xs" variant="outline" disabled={busy} onClick={() => onPick(h)}>
                選這部
              </Button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function EpisodePicker({ detail, busy, picked, onPick }: { detail: TheaterDetail; busy: boolean; picked: string | null; onPick: (id: string | null) => void }) {
  return (
    <label className="flex flex-wrap items-center gap-2 text-xs">
      {BLOCK_TEXT.pick}
      <select className="h-7 max-w-full rounded-lg border bg-background px-2" disabled={busy} value={picked ?? ""} onChange={(e) => onPick(e.target.value || null)}>
        <option value="">（照季對照）</option>
        {allItems(detail).map((i) => (
          <option key={i.id} value={i.id}>
            {itemLabel(i)}
          </option>
        ))}
      </select>
    </label>
  );
}

function ItemCard({
  item,
  manual,
  detail,
  busy,
  sourceId,
  onSource,
  onPickEpisode,
  onOpenSite,
  onPlay,
}: {
  item: TheaterItem;
  manual: boolean;
  detail: TheaterDetail;
  busy: boolean;
  sourceId: string | null;
  onSource: (id: string) => void;
  onPickEpisode: (id: string | null) => void;
  onOpenSite: (kind: string, id: string | null) => void;
  onPlay: (item: TheaterItem, sourceId: string) => void;
}) {
  const state = blockState(item);
  const source = pickSource(item, sourceId);
  const siteKind = detail.shape === "series" ? "Series" : item.type;
  const siteId = detail.shape === "series" ? detail.seriesId : item.id;
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="font-medium">{item.name}</span>
        {item.runtimeSeconds ? <Badge variant="outline">{Math.round(item.runtimeSeconds / 60)} 分鐘</Badge> : null}
        {manual && <Badge variant="secondary">手動指定</Badge>}
        {item.appWatched && <Badge variant="secondary">在 app 看過</Badge>}
      </div>
      {item.sources.length > 1 ? (
        <label className="flex flex-wrap items-center gap-2 text-xs">
          版本
          <select className="h-7 rounded-lg border bg-background px-2" disabled={busy} value={source?.id ?? ""} onChange={(e) => onSource(e.target.value)}>
            {item.sources.map((s) => (
              <option key={s.id} value={s.id}>
                {s.label || s.container} · {formatBytes(s.size)}
              </option>
            ))}
          </select>
        </label>
      ) : (
        source && (
          <span className="text-xs text-muted-foreground">
            {[source.label, source.container, formatBytes(source.size)].filter(Boolean).join(" · ")}
          </span>
        )
      )}
      {state.kind === "locked" && (
        <div className="flex flex-wrap items-center gap-2">
          {state.price !== null && <span className="text-xs text-muted-foreground">現價 {state.price} owo</span>}
          <Button size="xs" variant="outline" onClick={() => onOpenSite(siteKind, siteId)}>
            {BLOCK_TEXT.unlock} <ExternalLinkIcon />
          </Button>
        </div>
      )}
      {state.kind === "playable" && (
        <div className="flex flex-col gap-1">
          <div>
            <Button size="xs" disabled={busy || source === null} onClick={() => source && onPlay(item, source.id)}>
              <PlayIcon /> {BLOCK_TEXT.play}
            </Button>
          </div>
          {state.charge &&
            chargeLines(item, state.refund).map((l, i) => (
              <span key={i} className={i === 0 && state.refund !== null ? "text-xs" : "text-xs text-muted-foreground"}>
                {l}
              </span>
            ))}
        </div>
      )}
      {state.kind === "blocked" && (
        <div className="flex flex-col gap-1" data-theater-blocked="">
          <div>
            <Button size="xs" disabled={busy || source === null} onClick={() => source && onPlay(item, source.id)}>
              <PlayIcon /> {BLOCK_TEXT.play}
            </Button>
          </div>
          <span className="text-xs text-destructive">{BLOCK_TEXT.blocked}</span>
        </div>
      )}
      {state.kind === "legacyActive" && <p className="text-xs text-muted-foreground">{BLOCK_TEXT.legacyActive}</p>}
      {state.kind === "moved" && <p className="text-xs text-muted-foreground">{BLOCK_TEXT.moved}</p>}
      {state.kind === "noSource" && <p className="text-xs text-muted-foreground">{BLOCK_TEXT.noSource}</p>}
      {detail.shape === "series" && <EpisodePicker detail={detail} busy={busy} picked={manual ? item.id : null} onPick={onPickEpisode} />}
    </div>
  );
}

/**
 * The block with its state: its loader (the last request of this episode wins; another identity
 * clears everything and drops what was on the way), the gate asked once per identity, the
 * reminder before a purchase is marked watched, and the play.
 *
 * Review H4: `gen` is the 放映廳's generation the page shows (null: not a confirmed member). Every
 * command carries it; an answer is used only while the block still shows that generation (a
 * search, a mapping change, a play: a late answer of the member before is dropped). Another
 * generation clears the status, the hits, the error and the reminder at once. An answer
 * theater-identity-changed reads the identity again and shows no error.
 */
export function TheaterBlock({
  gen,
  workId,
  episode,
  title,
  rule,
  locked,
  onStarted,
}: {
  gen: number | null;
  workId: number;
  episode: number;
  title: string;
  rule: SeasonRule;
  locked: boolean;
  onStarted: (r: PlayStarted) => void;
}) {
  const identity = gen === null ? null : String(gen);
  const [shown, setShown] = useState<Shown<Loaded> | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<TheaterStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [searching, setSearching] = useState(false);
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  const [sourceId, setSourceId] = useState<string | null>(null);
  const [remind, setRemind] = useState<{ item: TheaterItem; sourceId: string } | null>(null);
  // after a confirmRequired or a planChanged: the reminder shows again once the episode is read
  // anew (`note`: what to say when none is needed, for a planChanged)
  const [reconfirm, setReconfirm] = useState<{ id: string; note: string | null } | null>(null);
  // the generation shown now, for answers that come back later
  const genNow = useRef(gen);
  genNow.current = gen;
  // review 2 H4: unmounted, nothing that comes back later is used (its callbacks are the page's)
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const loader = useMemo(
    () =>
      theaterLoader<Loaded>(
        async (w, _e, who) => {
          const g = Number(who);
          const mapping = await theaterApi.mapping(g, w);
          return { mapping, detail: mapping.itemId ? await theaterApi.item(g, mapping.itemId) : null };
        },
        setShown,
        (e) => {
          // review of 9ef1222d, level 3 #2: the reread failed — nothing is asked again after it
          if (e !== null) setReconfirm(null);
          setError(e === null ? null : failText(e));
        },
      ),
    [],
  );
  useEffect(() => {
    loader.setIdentity(identity);
    setStatus(null);
    setHits(null);
    setSearching(false);
    setRemind(null);
    setReconfirm(null);
    setError(null);
    if (gen === null) return;
    let live = true;
    theaterApi.status(gen).then(
      (s) => live && genNow.current === gen && isTheaterGenNow(gen) && setStatus(s),
      (e) => {
        if (live) failText(e);
      },
    );
    return () => {
      live = false;
    };
  }, [gen, identity, loader]);
  useEffect(() => {
    loader.load(workId, episode);
    return () => loader.cancel();
  }, [identity, workId, episode, loader]);

  const loaded = shownFor(shown, identity, workId, episode)?.value ?? null;

  // the episode read anew after a confirmRequired or a planChanged: its reminder again; none needed
  // now, the owner presses again (nothing is sent by itself). Review of 9ef1222d, level 3 #2: only
  // for the item the block shows now, and only when it plays — locked, moved, legacyActive, no
  // source or missing say what the block says, nothing more. Level 2 #2: the reminder names the
  // source the block shows (`pickSource`); a source picked by hand that the new read no longer
  // lists opens no reminder — the owner sees the list and presses again.
  useEffect(() => {
    if (!reconfirm || !loaded?.detail) return;
    setReconfirm(null);
    const target = loaded.mapping ? targetOf(loaded.detail, loaded.mapping, episode, rule) : null;
    const item = target && !("missing" in target) && target.item.id === reconfirm.id ? target.item : null;
    if (!item) return;
    const state = blockState(item);
    // issue #52: read anew blocked — it says why, no reminder
    if (state.kind === "blocked") setError(BLOCK_TEXT.blocked);
    if (state.kind !== "playable") return;
    const source = pickSource(item, sourceId);
    if (source === null) return;
    if (sourceId !== null && source.id !== sourceId) setError(BLOCK_TEXT.sourceGone);
    else if (needsReminder(item)) setRemind({ item, sourceId: source.id });
    else if (reconfirm.note !== null) setError(reconfirm.note);
  }, [reconfirm, loaded, sourceId, episode, rule]);

  /**
   * One command at generation `at` = the one shown now; what it brings back is used only while that
   * is still shown — the block still mounted, and `at` still the identity's generation now (review
   * 2 H4: checked against the store itself, which an identity change empties at once, so even a
   * block the page has already taken away never calls the page back).
   */
  const act = async (f: (at: number, still: () => boolean) => Promise<void>) => {
    const at = genNow.current;
    if (at === null) return;
    const still = () => mounted.current && genNow.current === at && isTheaterGenNow(at);
    setBusy(true);
    setError(null);
    try {
      await f(at, still);
    } catch (e) {
      const text = failText(e);
      if (still() && text !== null) setError(text);
    } finally {
      setBusy(false);
    }
  };
  const reload = () => loader.load(workId, episode);

  const play = (item: TheaterItem, src: string, acked: boolean) =>
    act(async (at, still) => {
      // issue #52: a blocked item is never asked for (whatever path got here)
      if (item.blocked) {
        setError(BLOCK_TEXT.blocked);
        return;
      }
      const r = await playTheater(playArgs(at, item, src, acked, title, workId, episode));
      if (!still()) return;
      if ("started" in r) {
        onStarted(asPlayStarted(r.started, item.name, at));
        return;
      }
      // bought again or the holding changed since it was read (confirmRequired, planChanged): read
      // it again — what was shown goes at once — and ask again (§7.4); nothing is sent by itself
      setReconfirm({ id: item.id, note: "changed" in r ? BLOCK_TEXT.changed : null });
      reload();
    });

  if (gen === null) return null;
  return (
    <>
      <TheaterBlockView
        episode={episode}
        rule={rule}
        status={status}
        loaded={loaded}
        error={error}
        busy={busy || locked}
        searching={searching}
        hits={hits}
        sourceId={sourceId}
        onSearch={(q) =>
          act(async (at, still) => {
            const found = await theaterApi.search(at, q);
            if (still()) setHits(found);
          })
        }
        onPickSeries={(h) =>
          act(async (at, still) => {
            await theaterApi.setLink(at, workId, h.id);
            if (!still()) return;
            setSearching(false);
            setHits(null);
            reload();
          })
        }
        onChangeMapping={() => setSearching(true)}
        onClearMapping={() =>
          act(async (at, still) => {
            await theaterApi.setLink(at, workId, null);
            if (still()) reload();
          })
        }
        onPickEpisode={(id) =>
          act(async (at, still) => {
            await theaterApi.setEpisode(at, workId, episode, id);
            if (still()) reload();
          })
        }
        onSource={setSourceId}
        onOpenSite={(kind, id) => act(async (at) => void (await theaterApi.openSite(at, kind, id)))}
        onPlay={(item, src) => pressPlay(item, src, setRemind, play, () => setError(BLOCK_TEXT.blocked))}
      />
      {remind && (
        <TheaterReminder
          movie={isMovie(remind.item)}
          onCancel={() => setRemind(null)}
          onConfirm={() => {
            const r = remind;
            setRemind(null);
            play(r.item, r.sourceId, true);
          }}
        />
      )}
    </>
  );
}

/**
 * An error's words for the block, or null when there is nothing to say: the identity changed (or
 * is no member's any more) — it is read again and the block follows it.
 */
function failText(e: unknown): string | null {
  const code = codeOf(e);
  if (code === IDENTITY_CHANGED || code === NOT_MEMBER) {
    void refreshTheaterIdentity();
    return null;
  }
  return errorText(e);
}
