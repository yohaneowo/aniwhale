//! 登入會員 in the browser: the member allows this app on the website, and
//! the app gets the website's device token without it being seen or pasted
//! (the site's `docs/app-login.md`: OAuth's way for desktop programs, a
//! loopback address and PKCE, RFC 8252 and RFC 7636).
//!
//! 1. The app listens on a free port of 127.0.0.1 and opens
//!    `<site>/app-login?app=aniwhale&device=…&port=…&state=…&challenge=…`.
//! 2. The member signs in there if needed and presses 允許; the browser brings
//!    a code that works once, for two minutes, to that port.
//! 3. `POST <site>/api/app-login/token {code, verifier}` gives the device
//!    token.
//! 4. The app keeps the token and confirms it; only then is the browser sent
//!    on, to the site's page that says whether it worked.
//!
//! The page opened, the exchange and the token are all of one site. The
//! verifier and the state live in one call only. The token is never logged; what the site or the network says when something goes wrong is
//! turned into the app's own words.

use crate::danmaku::site::{self, USER_AGENT};
use crate::http::{Http, Method, Request};
use crate::trakt::auth::{pkce_of, random_token, Callback, LoginAttempt, LOGIN_TIMEOUT};
use anyhow::{bail, Result};
use serde_json::json;
use std::io::Write;
use std::net::TcpStream;
use std::time::Duration;

/// Setting: the token set ([`super::token_set_key`]) a browser login saved for
/// this site (`member_browser_login@<site origin>`). Logging out revokes only
/// such a token: a pasted one may be in use on another computer.
pub fn browser_login_key(site_origin: &str) -> String {
    format!("member_browser_login@{site_origin}")
}

/// The site's own page for this app's request.
fn page(base: &str, device: &str, port: u16, state: &str, challenge: &str) -> String {
    let mut u = url::Url::parse(&format!("{base}/app-login")).expect("the base was checked");
    u.query_pairs_mut()
        .append_pair("app", "aniwhale")
        .append_pair("device", device)
        .append_pair("port", &port.to_string())
        .append_pair("state", state)
        .append_pair("challenge", challenge);
    u.to_string()
}

/// Send the waiting browser tab to the site's last page.
fn send_on(mut s: TcpStream, base: &str, done: &str) {
    let _ = write!(s, "HTTP/1.1 302 Found\r\nLocation: {base}/app-login?done={done}\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
}

fn post(http: &dyn Http, base: &str, path: &str, token: Option<&str>, body: serde_json::Value) -> Result<crate::http::Response> {
    let mut headers = vec![("User-Agent".into(), USER_AGENT.into()), ("Accept".into(), "application/json".into())];
    if let Some(t) = token {
        headers.push(("Authorization".into(), format!("Bearer {t}")));
    }
    http.send(&Request { method: Method::Post, url: format!("{base}/api/app-login/{path}"), headers, body: Some(body) })
        // the network's own error text (addresses, the library's words) stays here
        .map_err(|_| anyhow::anyhow!("連不上網站，請檢查網路後再登入一次"))
}

/// Why the site gave no token, in the app's words.
fn refusal(status: u16, body: &str) -> &'static str {
    let error = serde_json::from_str::<serde_json::Value>(body).ok().and_then(|v| v["error"].as_str().map(str::to_string));
    match (status, error.as_deref()) {
        (_, Some("traktRequired" | "noProfile")) => "網站帳號還沒連接 Trakt（或要重新授權）：到網站的觀影統計連好，再登入一次",
        (_, Some("tooManyTokens")) => "已經登入了 10 台裝置：到網站的帳號設定撤銷一台不用的，再登入一次",
        (_, Some("badRequest")) => "這次登入已過期，請再登入一次",
        (_, Some("tooManyRequests")) => "登入太多次了，請過一分鐘再試",
        (404 | 405, _) => "這個網站還不支援用瀏覽器登入：可以用下面的「進階」貼上裝置 token",
        _ => "網站暫時無法登入，請稍後再試",
    }
}

/// Sign in to the site `base` in the browser as the device named `device`,
/// and `keep` the device token the site issued; the browser is told what
/// came of it. Cancelling `attempt` stops the wait at once; a token issued to
/// a login cancelled meanwhile is signed out again. Once `keep` is called the
/// login can't be cancelled; a token it does not keep is its to sign out.
pub fn sign_in<T>(http: &dyn Http, base: &str, device: &str, attempt: &LoginAttempt, open: impl FnOnce(&str) -> Result<()>, keep: impl FnOnce(&str) -> Result<T>) -> Result<T> {
    sign_in_within(http, base, device, attempt, LOGIN_TIMEOUT, open, keep)
}

fn sign_in_within<T>(
    http: &dyn Http,
    base: &str,
    device: &str,
    attempt: &LoginAttempt,
    timeout: Duration,
    open: impl FnOnce(&str) -> Result<()>,
    keep: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    let base = base.trim().trim_end_matches('/');
    if !site::is_bare_origin(base) {
        bail!("網站網址要是 https://…，後面不能有路徑");
    }
    // the site takes a verifier of exactly 43 characters
    let (verifier, challenge) = pkce_of(random_token(32));
    let state = random_token(32);
    let (tab, answer) = attempt.browser_answer("127.0.0.1:0", "/", &state, timeout, |port| page(base, device, port, &state, &challenge), open)?;
    let code = match answer {
        Callback::Code(code) => code,
        Callback::Error(e) => {
            send_on(tab, base, "denied");
            bail!(if e == "denied" { "你在瀏覽器按了不允許，沒有登入" } else { "網站沒有完成登入，請再試一次" });
        }
    };
    let got = (|| {
        // a code that came back as the member cancelled is not used
        attempt.check()?;
        let r = post(http, base, "token", None, json!({"code": code, "verifier": verifier}))?;
        if !r.ok() {
            bail!(refusal(r.status, &r.body));
        }
        match r.json().ok().and_then(|v| v["token"].as_str().map(str::to_string)) {
            Some(t) if site::fits(base, &t) => Ok(t),
            _ => bail!("看不懂網站的回答，沒有登入"),
        }
    })();
    let got = got.and_then(|t| match attempt.settle() {
        Ok(()) => keep(&t),
        Err(e) => {
            let _ = sign_out(http, base, &t);
            Err(e)
        }
    });
    send_on(tab, base, if got.is_ok() { "ok" } else { "failed" });
    got
}

/// Have the site revoke this very token. A token the site no longer knows is
/// as good as revoked.
pub fn sign_out(http: &dyn Http, base: &str, token: &str) -> Result<()> {
    let base = base.trim().trim_end_matches('/');
    if !site::is_bare_origin(base) || !site::fits(base, token) {
        bail!("這把 token 不屬於 {base}");
    }
    let r = post(http, base, "sign-out", Some(token), json!({}))?;
    if r.ok() || r.status == 401 {
        return Ok(());
    }
    bail!("網站暫時無法撤銷（{}）", r.status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{json_response, Recorder, Response};
    use crate::trakt::auth::{LoginControl, CANCELLED};
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::io::Read;
    use std::sync::{mpsc, Arc, Mutex};

    const SITE: &str = "https://site.example";
    const TOKEN: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";

    fn query(url: &str) -> HashMap<String, String> {
        url::Url::parse(url).unwrap().query_pairs().into_owned().collect()
    }

    /// The browser: one GET to the app's port; what it was answered.
    fn browse(port: &str, target: &str) -> String {
        let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        write!(s, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    /// One whole login; `visit` is the member in the browser, given the page's query.
    #[allow(clippy::type_complexity)]
    fn run(
        answer: impl Fn(&Request) -> Response + Send + Sync + 'static,
        visit: impl FnOnce(HashMap<String, String>) -> String + Send + 'static,
        keep: impl FnOnce(&str) -> Result<String>,
    ) -> (Result<String>, Vec<Request>, String, String) {
        let http = Recorder::new(answer);
        let ctl = LoginControl::default();
        let attempt = ctl.begin().unwrap();
        let (tx, rx) = mpsc::channel();
        let opened = Arc::new(Mutex::new(String::new()));
        let seen = opened.clone();
        let open = move |url: &str| {
            *seen.lock().unwrap() = url.to_string();
            let q = query(url);
            std::thread::spawn(move || tx.send(visit(q)).unwrap());
            Ok(())
        };
        let got = sign_in_within(&http, SITE, "My PC", &attempt, Duration::from_secs(10), open, |t| {
            assert!(!ctl.cancel() && ctl.pending(), "being kept: past cancelling, not over");
            assert!(ctl.begin().is_err() && ctl.pending(), "and no other login takes its place");
            keep(t)
        });
        let page = opened.lock().unwrap().clone();
        (got, http.requests(), rx.recv_timeout(Duration::from_secs(10)).unwrap(), page)
    }

    fn kept(token: &str) -> Result<String> {
        Ok(token.to_string())
    }

    fn allow(q: HashMap<String, String>) -> String {
        browse(&q["port"], &format!("/?code=yac_x&state={}", q["state"]))
    }

    #[test]
    fn the_whole_login_opens_the_sites_page_and_trades_the_code_there() {
        let (got, sent, tab, page) = run(|_| json_response(200, json!({"token": TOKEN, "account": {"name": "A", "avatar": null}})), allow, kept);
        assert_eq!(got.unwrap(), TOKEN);
        assert!(page.starts_with("https://site.example/app-login?"), "{page}");
        let q = query(&page);
        assert_eq!((q["app"].as_str(), q["device"].as_str()), ("aniwhale", "My PC"));
        assert!((22..=64).contains(&q["state"].len()));
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].url, "https://site.example/api/app-login/token");
        assert!(!sent[0].headers.iter().any(|(k, _)| k == "Authorization"));
        let body = sent[0].body.clone().unwrap();
        let verifier = body["verifier"].as_str().unwrap();
        assert_eq!(body["code"], "yac_x");
        assert_eq!(verifier.len(), 43, "the only length the site takes");
        assert_eq!(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())), q["challenge"]);
        assert!(!page.contains(verifier), "the secret stays in the app");
        assert!(tab.starts_with("HTTP/1.1 302") && tab.contains("Location: https://site.example/app-login?done=ok\r\n"), "{tab}");
    }

    /// The browser hears it worked only once the token is kept.
    #[test]
    fn a_token_that_could_not_be_kept_is_no_login_in_the_browser_either() {
        let (got, _, tab, _) = run(|_| json_response(200, json!({"token": TOKEN})), allow, |_| bail!("not kept"));
        assert_eq!(format!("{:#}", got.unwrap_err()), "not kept");
        assert!(tab.contains("done=failed"), "{tab}");
    }

    #[test]
    fn another_state_is_ignored_and_a_denial_ends_it() {
        let (got, sent, tab, _) = run(
            |_| panic!("nothing is traded"),
            |q| {
                browse(&q["port"], "/?code=yac_theirs&state=someone-elses-state-0123");
                browse(&q["port"], "/favicon.ico");
                browse(&q["port"], &format!("/?error=denied&state={}", q["state"]))
            },
            |_| panic!("nothing to keep"),
        );
        assert!(format!("{:#}", got.unwrap_err()).contains("不允許"));
        assert!(sent.is_empty());
        assert!(tab.contains("done=denied"), "{tab}");
    }

    #[test]
    fn what_the_site_refuses_is_said_in_the_apps_words() {
        for (status, body, says) in [
            (403, json!({"error": "traktRequired"}), "Trakt"),
            (403, json!({"error": "noProfile"}), "Trakt"),
            (409, json!({"error": "tooManyTokens"}), "10 台"),
            (400, json!({"error": "badRequest"}), "過期"),
            (503, json!({"error": "secret detail"}), "稍後再試"),
            (404, json!("<html>"), "進階"),
            (200, json!({"token": "yat_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG"}), "看不懂"),
            (200, json!({}), "看不懂"),
        ] {
            let (got, _, tab, _) = run(move |_| json_response(status, body.clone()), allow, |_| panic!("nothing to keep"));
            let e = format!("{:#}", got.unwrap_err());
            assert!(e.contains(says) && !e.contains("secret detail"), "{status}: {e}");
            assert!(tab.contains("done=failed"), "{tab}");
        }
    }

    #[test]
    fn a_login_cancelled_while_the_code_is_traded_signs_the_token_out_again() {
        let ctl = Arc::new(LoginControl::default());
        let c = ctl.clone();
        let http = Recorder::new(move |r| {
            if r.url.ends_with("/token") {
                c.cancel();
                return json_response(200, json!({"token": TOKEN}));
            }
            json_response(200, json!({}))
        });
        let attempt = ctl.begin().unwrap();
        let e = sign_in_within(
            &http,
            SITE,
            "PC",
            &attempt,
            Duration::from_secs(10),
            |url| {
                let q = query(url);
                std::thread::spawn(move || allow(q));
                Ok(())
            },
            |_| -> Result<()> { panic!("not kept") },
        )
        .unwrap_err();
        assert_eq!(format!("{e:#}"), CANCELLED);
        let sent = http.requests();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1].url, "https://site.example/api/app-login/sign-out");
        assert!(sent[1].headers.contains(&("Authorization".into(), format!("Bearer {TOKEN}"))));
    }

    #[test]
    fn cancelling_ends_the_wait_and_closes_the_port() {
        let ctl = Arc::new(LoginControl::default());
        let http = Recorder::new(|_| panic!("nothing is sent"));
        let port = Arc::new(Mutex::new(String::new()));
        let (c, p) = (ctl.clone(), port.clone());
        let attempt = ctl.begin().unwrap();
        let e = sign_in_within(
            &http,
            SITE,
            "PC",
            &attempt,
            Duration::from_secs(10),
            move |url| {
                *p.lock().unwrap() = query(url)["port"].clone();
                assert_eq!(c.authorize_url().as_deref(), Some(url), "it can be opened again");
                std::thread::spawn(move || c.cancel());
                Ok(())
            },
            |_| -> Result<()> { panic!("not kept") },
        )
        .unwrap_err();
        assert_eq!(format!("{e:#}"), CANCELLED);
        assert!(TcpStream::connect(format!("127.0.0.1:{}", port.lock().unwrap())).is_err());
    }

    #[test]
    fn only_a_bare_origin_is_opened_and_a_token_goes_only_to_its_kind_of_site() {
        let ctl = LoginControl::default();
        let http = Recorder::new(|_| json_response(401, json!({"error": "unauthorized"})));
        for base in ["http://site.example", "https://site.example/path", "https://a@site.example", "ftp://x", ""] {
            assert!(sign_in(&http, base, "PC", &ctl.begin().unwrap(), |_| panic!("not opened"), kept).is_err(), "{base}");
            assert!(sign_out(&http, base, TOKEN).is_err(), "{base}");
        }
        assert!(sign_out(&http, "http://127.0.0.1:3000", TOKEN).is_err(), "a real token never leaves over http");
        assert!(http.requests().is_empty());
        assert!(sign_out(&http, SITE, TOKEN).is_ok(), "one the site no longer knows is gone already");
    }
}
