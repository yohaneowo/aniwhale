import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { TraktCard, usesOwnTraktApp } from "@/components/trakt-card";
import type { Settings, TraktStatus } from "@/lib/types";

function settings(clientId = "", redirect = ""): Settings {
  return {
    trakt_client_id: clientId,
    trakt_redirect_uri: redirect,
    trakt_default_redirect_uri: "http://localhost:8765/callback",
    mpv_path: "",
    live_write: false,
    show_rating_write: false,
  };
}

const out: TraktStatus = { client_id_set: true, logged_in: false, username: null, error: null, login_pending: false };
const noop = () => undefined;
/** the opening tag of the button with this label */
const button = (html: string, label: string) => {
  const end = html.indexOf(`>${label}</button>`);
  expect(end).toBeGreaterThan(-1);
  return html.slice(html.lastIndexOf("<button", end), end);
};
const render = (s: Settings, status: TraktStatus | null = out, locked = false, loggingIn = false) =>
  renderToString(
    <TraktCard
      settings={s}
      status={status}
      locked={locked}
      loggingIn={loggingIn}
      onLogin={noop}
      onCancelLogin={noop}
      onReopen={noop}
      onLogout={noop}
      onSave={noop}
    />,
  );

describe("TraktCard", () => {
  it("with nothing filled in, the login button is ready and uses the built-in Client ID", () => {
    const html = render(settings());
    expect(button(html, "登入 Trakt（會打開瀏覽器）")).not.toContain('disabled=""');
    expect(html).toContain("用內建的 Client ID");
    expect(html).not.toContain("先填 Client ID");
    // 進階 stays folded
    expect(html).not.toMatch(/<details[^>]*open/);
    expect(html).toContain("留空＝用內建的 Client ID");
    expect(html).toContain("留空＝http://localhost:8765/callback");
    expect(html).not.toContain("改回內建");
  });

  it("a saved Client ID is shown and used, with 進階 open", () => {
    const html = render(settings("my-own-id"));
    expect(html).toContain("用你自己的 Client ID");
    expect(html).toContain('value="my-own-id"');
    expect(html).toMatch(/<details[^>]*open/);
    expect(html).toContain("改回內建");
  });

  it("a custom redirect alone keeps the built-in Client ID", () => {
    const html = render(settings("", "http://127.0.0.1:9000/cb"));
    expect(html).toContain("用內建的 Client ID");
    expect(html).toContain('value="http://127.0.0.1:9000/cb"');
    expect(html).toMatch(/<details[^>]*open/);
  });

  it("logged in shows logout; locked disables it", () => {
    const html = render(settings(), { client_id_set: true, logged_in: true, username: "someone", error: null, login_pending: false }, true);
    expect(html).toContain("已登入：someone");
    expect(button(html, "登出")).toContain('disabled=""');
    expect(html).not.toContain("登入 Trakt（會打開瀏覽器）");
  });

  it("not waiting: no cancel or reopen button", () => {
    const html = render(settings());
    expect(html).not.toContain("取消登入");
    expect(html).not.toContain("重新打開授權頁");
  });

  it("waiting for the browser: cancel and reopen work even though the page is locked", () => {
    // the login itself keeps the page busy (locked) until it ends
    const html = render(settings(), out, true, true);
    expect(button(html, "取消登入")).not.toContain('disabled=""');
    expect(button(html, "重新打開授權頁")).not.toContain('disabled=""');
    expect(html).not.toContain("登入 Trakt（會打開瀏覽器）");
    expect(html).toContain("等待你在瀏覽器按允許");
  });

  it("a login still waiting after the page was reopened shows cancel too", () => {
    const html = render(settings(), { ...out, login_pending: true });
    expect(button(html, "取消登入")).not.toContain('disabled=""');
    expect(html).not.toContain("登入 Trakt（會打開瀏覽器）");
  });

  it("only a non-empty saved Client ID counts as the owner's own", () => {
    expect(usesOwnTraktApp(settings())).toBe(false);
    expect(usesOwnTraktApp(settings("  "))).toBe(false);
    expect(usesOwnTraktApp(settings("x"))).toBe(true);
  });
});
