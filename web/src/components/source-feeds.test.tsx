import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { SourceFeeds } from "@/components/source-feeds";
import type { SourceFeed } from "@/lib/media-types";

const render = (feeds: SourceFeed[], locked = false) =>
  renderToString(<SourceFeeds feeds={feeds} locked={locked} onAdd={async () => true} onRemove={() => undefined} />).replaceAll("<!-- -->", "");

describe("SourceFeeds", () => {
  it("starts with none and says so", () => {
    const html = render([]);
    expect(html).toContain("還沒有加");
    expect(html).toContain("app 沒有內建任何來源");
    expect(html).toContain("{query}");
  });

  it("lists a feed with its address, and only that it has a key", () => {
    const html = render([{ id: "0a0b0c0d", name: "站A", kind: "torznab", url: "http://127.0.0.1:9117/x", has_key: true }]);
    expect(html).toContain("站A");
    expect(html).toContain("http://127.0.0.1:9117/x");
    expect(html).toContain("有 API key");
    expect(html).toContain('aria-label="移除來源 站A"');
  });

  it("adds and removes nothing while Trakt is written to", () => {
    const html = render([{ id: "0a0b0c0d", name: "站A", kind: "rss", url: "https://a.example/?q={query}", has_key: false }], true);
    const button = (text: string) => html.split("<button").find((b) => b.includes(text));
    expect(button("移除</button>")).toContain('disabled=""');
    expect(button("加入來源")).toContain('disabled=""');
  });
});
