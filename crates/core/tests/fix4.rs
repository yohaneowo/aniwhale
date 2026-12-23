//! Phase 2A fix 4 (the e33d368 check), anime-core: R3-10. Only what
//! e33d368 already had is used here, so this same file runs on e33d368 too
//! (docs/phase2a-fix4.md §5: there, it fails).

use anime_core::danmaku::site::{self, SiteProxy};
use anime_core::danmaku::{DanmakuSource, MatchQuery};
use anime_core::http::{json_response, Recorder};
use anime_core::secrets::{MemoryStore, SecretStore};
use std::sync::Arc;

/// A token the website issued (`ydt_` and 43 characters).
const WEBSITE: &str = "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";
const LOCAL: &str = "http://127.0.0.1:3000";

fn q() -> MatchQuery {
    MatchQuery { file_name: "[G] A - 01 [1080p]".into(), file_hash: "0123456789abcdef0123456789abcdef".into(), file_size: 734_003_200, duration: 0, bangumi_episode: None }
}

/// R3-10 (owner 2026-11-29): plain HTTP to a local test server always uses
/// a test token kept apart, whether or not the website's own entry holds
/// anything. A token the website issued is never sent over HTTP: pasting
/// it for the local server is refused, and put there any other way — the
/// local server's entry, the per-site entry fix 3 used, the test versions'
/// entry — no request carries it.
#[test]
fn fix4_r3_10_plain_http_never_carries_a_token_the_website_issued() {
    for website_entry in [false, true] {
        let secrets = Arc::new(MemoryStore::default());
        if website_entry {
            site::store_token(secrets.as_ref(), site::DEFAULT_BASE, WEBSITE).unwrap();
        }
        let pasted = site::store_token(secrets.as_ref(), LOCAL, WEBSITE);
        for k in [site::token_key(LOCAL), "site_device_token@http://127.0.0.1:3000".to_string(), site::LEGACY_TOKEN_KEY.to_string()] {
            secrets.set(&k, WEBSITE).unwrap();
        }
        let http = Arc::new(Recorder::new(|_| json_response(200, serde_json::json!({"isMatched": false, "matches": [], "comments": []}))));
        let p = SiteProxy::new(http.clone(), secrets.clone(), LOCAL);
        let _ = p.match_file(&q());
        let _ = p.comments("1");
        let carried: Vec<String> = http.requests().iter().filter(|r| r.headers.iter().any(|(_, v)| v.contains(WEBSITE))).map(|r| r.url.clone()).collect();
        println!("{{\"website_entry\":{website_entry},\"pasted_for_http\":{},\"requests_with_the_websites_token\":{carried:?}}}", pasted.is_ok());
        assert!(pasted.is_err(), "the website's token was taken for plain http (website entry: {website_entry})");
        assert!(carried.is_empty(), "sent over plain http: {carried:?} (website entry: {website_entry})");
        assert!(http.requests().iter().all(|r| !r.url.starts_with("http://") || r.headers.iter().all(|(k, _)| k != "Authorization")), "no other token either");
    }
}
