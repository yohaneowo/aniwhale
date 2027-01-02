import { cn } from "cn";
import type { AnimeStatistics } from "@/lib/member-types";
import { AXES, AXIS_LABEL, AXIS_NOTE, genreSlices, ringLabels } from "@/lib/taste";

/** A point `r` from the middle, `turn` of a circle clockwise from the top. */
const at = (turn: number, r: number) => [Math.sin(turn * 2 * Math.PI) * r, -Math.cos(turn * 2 * Math.PI) * r] as const;
const points = (radii: number[]) => radii.map((r, i) => at(i / radii.length, r).map((n) => n.toFixed(1)).join(",")).join(" ");
const anchor = (x: number) => (Math.abs(x) < 12 ? "middle" : x > 0 ? "start" : "end");

const RADIUS = 100;

/** 風格雷達. An axis that cannot be measured stays at the middle and is named 「—」 in its tooltip.
 * The names scale with the drawing, so a small one (`labels`) asks for bigger ones. */
export function StyleRadar({ style, className, labels = "text-[13px]" }: { style: AnimeStatistics["style"]; className?: string; labels?: string }) {
  const text = AXES.map((a) => `${AXIS_LABEL[a]} ${style[a] ?? "—"}`).join("、");
  return (
    <svg viewBox="-168 -128 336 242" role="img" aria-label={`風格雷達：${text}`} className={cn("overflow-visible", className)} fill="none">
      {[1 / 3, 2 / 3, 1].map((part) => (
        <polygon key={part} points={points(AXES.map(() => RADIUS * part))} className={part === 1 ? "stroke-foreground/35" : "stroke-foreground/15"} />
      ))}
      {AXES.map((a, i) => {
        const [x, y] = at(i / AXES.length, RADIUS);
        return <line key={a} x2={x} y2={y} className="stroke-foreground/15" />;
      })}
      <polygon points={points(AXES.map((a) => (RADIUS * (style[a] ?? 0)) / 100))} className="fill-foreground/20 stroke-foreground" strokeWidth="1.5" strokeLinejoin="round" />
      {AXES.map((a, i) => {
        const [dx, dy] = at(i / AXES.length, (RADIUS * (style[a] ?? 0)) / 100);
        const [x, y] = at(i / AXES.length, RADIUS + 15);
        return (
          <g key={a}>
            {style[a] !== null && <circle cx={dx} cy={dy} r="3" className="fill-foreground" />}
            <text x={x} y={y + 4} textAnchor={anchor(x)} className={cn("fill-foreground/85", labels)}>
              <title>{`${AXIS_LABEL[a]} ${style[a] ?? "—"}：${AXIS_NOTE[a]}`}</title>
              {AXIS_LABEL[a]}
            </text>
          </g>
        );
      })}
    </svg>
  );
}

/** What the works are about: every work counts once, split over its genres. One hue, biggest brightest. */
export function GenreRing({ genres, className }: { genres: AnimeStatistics["genres"]; className?: string }) {
  const slices = genreSlices(genres);
  const r = 92;
  const labels = ringLabels(
    slices.map((s) => s.percent),
    r + 18,
  );
  let from = 0;
  return (
    <svg viewBox="-168 -128 336 242" role="img" aria-label={`類型：${slices.map((s) => `${s.label} ${s.percent}%`).join("、")}`} className={cn("overflow-visible", className)} fill="none">
      {slices.map((s, i) => {
        const start = from;
        from += s.percent / 100;
        const { x, y, anchor } = labels[i];
        return (
          <g key={s.label}>
            <circle
              r={r}
              pathLength={100}
              transform="rotate(-90)"
              className="stroke-foreground"
              strokeWidth="10"
              strokeOpacity={Math.max(0.25, 1 - i * 0.14)}
              strokeDasharray={`${Math.max(0.4, s.percent - (slices.length > 1 ? 0.7 : 0))} 100`}
              strokeDashoffset={-start * 100}
            />
            <text x={x} y={y + 4} textAnchor={anchor} className="fill-foreground/85 text-[13px] tabular-nums">
              {s.label} {s.percent}%
            </text>
          </g>
        );
      })}
    </svg>
  );
}
