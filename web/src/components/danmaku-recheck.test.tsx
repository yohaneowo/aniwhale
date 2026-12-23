import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { DanmakuRecheckButton } from "@/components/danmaku-recheck";

const noop = () => undefined;
const render = (locked: boolean) => renderToString(<DanmakuRecheckButton mediaKey="abc:1" locked={locked} onRecheck={noop} />);

describe("DanmakuRecheckButton (owner 2026-11-29)", () => {
  it("is a 重新比對 button, disabled while Trakt is written to", () => {
    expect(render(false)).toContain("重新比對");
    expect(render(false)).not.toContain('disabled=""');
    expect(render(true)).toContain('disabled=""');
  });
});
