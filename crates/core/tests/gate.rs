//! The dry-run gate end to end, against a fake Trakt that records every request.
//!
//! The property under test: nothing is POSTed to Trakt unless (1) the owner
//! confirmed that exact pending plan (id + hash), and (2) live writing was
//! switched on; and even then only confirmed items that Trakt still lacks.

use anime_core::db::Db;
use anime_core::gate::{self, Outcome};
use anime_core::http::{json_response, Http, Method, Recorder, Request, Response};
use anime_core::model::{Kind, MapStatus, WriteOp};
use anime_core::secrets::{MemoryStore, SecretStore};
use anime_core::store::{self, MappingRow, NewWork};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::write::bodies;
use anime_core::trakt::{Trakt, TOKEN_KEY};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

const SHOW: u64 = 4242;

/// A tiny Trakt: 12 aired episodes in S1; history writes are applied.
struct FakeTrakt {
    watched: Mutex<BTreeSet<u32>>,
}

impl FakeTrakt {
    fn answer(&self, r: &Request) -> Response {
        let path = r.url.trim_start_matches("https://api.trakt.tv");
        if r.method == Method::Post {
            if path == "/sync/history" {
                let mut n = 0;
                for s in r.body.as_ref().unwrap()["shows"][0]["seasons"].as_array().unwrap() {
                    for e in s["episodes"].as_array().unwrap() {
                        self.watched.lock().unwrap().insert(e["number"].as_u64().unwrap() as u32);
                        n += 1;
                    }
                }
                return json_response(201, json!({"added": {"episodes": n}, "not_found": {"shows": [], "episodes": []}}));
            }
            return json_response(201, json!({"added": {}}));
        }
        if path == "/users/settings" {
            return json_response(200, json!({"user": {"username": "owner", "ids": {"slug": "owner", "uuid": "uuid-owner"}}}));
        }
        if path.starts_with(&format!("/shows/{SHOW}/seasons")) {
            let eps: Vec<Value> = (1..=12).map(|e| json!({"number": e, "first_aired": format!("2020-01-{:02}T10:00:00.000Z", e)})).collect();
            return json_response(200, json!([{"number": 1, "episodes": eps}]));
        }
        if path.starts_with(&format!("/sync/history/shows/{SHOW}")) {
            let items: Vec<Value> = self.watched.lock().unwrap().iter().map(|e| json!({"episode": {"season": 1, "number": e}})).collect();
            return json_response(200, json!(items));
        }
        json_response(200, json!([]))
    }
}

struct World {
    db: Db,
    http: Arc<Recorder>,
    fake: Arc<FakeTrakt>,
    trakt: Trakt,
    work: i64,
}

fn world(status: MapStatus, logged_in: bool) -> World {
    let db = Db::open_in_memory().unwrap();
    let work = store::upsert_work(
        &db,
        &NewWork { bgm_id: Some(1), name: "テスト".into(), eps: Some(12), platform: "TV".into(), air_date: Some("2020-01-01".into()), ..Default::default() },
    )
    .unwrap();
    store::save_mapping(
        &db,
        work,
        &MappingRow {
            status,
            kind: Some(Kind::Show),
            trakt_id: Some(SHOW),
            trakt_slug: "test".into(),
            trakt_title: "Test (2020)".into(),
            season: 1,
            episode_start: 1,
            trakt_season_eps: None,
            trakt_aired: None,
            airing: false,
            source: "date".into(),
            reasons: vec![],
            candidates: json!({}),
            updated_at: String::new(),
            version: 0,
            air_status: String::new(),
        },
    )
    .unwrap();
    let fake = Arc::new(FakeTrakt { watched: Mutex::new(BTreeSet::new()) });
    let f2 = fake.clone();
    let http = Arc::new(Recorder::new(move |r| f2.answer(r)));
    let secrets = Arc::new(MemoryStore::default());
    if logged_in {
        let tok = json!({"access_token": "AT", "refresh_token": "RT", "created_at": chrono::Utc::now().timestamp(), "expires_in": 7776000});
        secrets.set(TOKEN_KEY, &tok.to_string()).unwrap();
        store::set_account(&db, Some(("uuid-owner", "owner"))).unwrap();
    }
    let trakt = Trakt::new(http.clone(), secrets, "cid", "").unpaced();
    World { db, http, fake, trakt, work }
}

fn finish_episode(w: &World, ep: u32) {
    assert!(sync::record_progress(&w.db, w.work, ep, 93.0).unwrap());
}

fn pending(w: &World) -> store::StoredPlan {
    match sync::prepare_plan(&w.db, &w.trakt, w.work).unwrap() {
        Prepared::Plan { plan } => plan,
        other => panic!("expected a plan, got {other:?}"),
    }
}

fn posts(w: &World) -> usize {
    w.http.count(Method::Post)
}

/// The button the page shows for the current setting (two separate commands).
fn confirm(w: &World, id: i64, hash: &str) -> anyhow::Result<Outcome> {
    if gate::live_write_enabled(&w.db).unwrap() {
        gate::confirm_live(&w.db, &w.trakt, id, hash)
    } else {
        gate::confirm_dry_run(&w.db, id, hash)
    }
}

#[test]
fn finishing_an_episode_only_creates_a_pending_plan() {
    let w = world(MapStatus::Auto, true);
    finish_episode(&w, 1);
    let p = pending(&w);
    assert_eq!(p.status, "pending");
    assert!(matches!(&p.ops[..], [WriteOp::AddHistory { season: 1, episodes, .. }] if episodes == &vec![1]));
    assert_eq!(posts(&w), 0);
    assert!(!gate::live_write_enabled(&w.db).unwrap(), "live writing is off by default");
}

#[test]
fn a_reset_after_a_rating_match_neither_saves_a_plan_nor_sends_a_confirmed_one() {
    struct Reset(Arc<Recorder>);
    impl Http for Reset {
        fn send(&self, req: &Request) -> anyhow::Result<Response> {
            let resp = self.0.send(req)?;
            if req.url.ends_with("/sync/ratings/shows?page=1&limit=100") {
                let mut first = json_response(200, json!([{"show":{"ids":{"trakt":SHOW}}, "rating":7}]));
                first.headers.push(("X-Pagination-Page-Count".into(), "3".into()));
                return Ok(first);
            }
            // Page two has no count header. The client must still request page three.
            if req.url.ends_with("/sync/ratings/shows?page=3&limit=100") {
                return Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into());
            }
            Ok(resp)
        }
    }

    let w = world(MapStatus::Auto, true);
    finish_episode(&w, 1);
    let interrupted = Trakt::new(Arc::new(Reset(w.http.clone())), w.trakt.secrets.clone(), "cid", "").unpaced();
    let err = sync::prepare_plan(&w.db, &interrupted, w.work).unwrap_err();
    assert_eq!(err.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::ConnectionReset);
    assert!(store::plans_of_work(&w.db, w.work, 1).unwrap().is_empty());

    // A complete read makes a plan. A reset during the mandatory re-read must leave it pending.
    gate::set_live_write(&w.db, true).unwrap();
    let p = pending(&w);
    let err = gate::confirm_live(&w.db, &interrupted, p.id, &p.hash).unwrap_err();
    assert_eq!(err.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::ConnectionReset);
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "pending");
    assert_eq!(posts(&w), 0);
}

#[test]
fn confirm_while_live_is_off_is_a_dry_run_with_no_request_at_all() {
    let w = world(MapStatus::Auto, true);
    finish_episode(&w, 1);
    let p = pending(&w);
    let before = w.http.requests().len();
    match confirm(&w, p.id, &p.hash).unwrap() {
        Outcome::DryRun { bodies: b, .. } => assert_eq!(b, bodies(&p.target, &p.ops)),
        o => panic!("{o:?}"),
    }
    assert_eq!(w.http.requests().len(), before, "dry run makes no network request of any kind");
    assert_eq!(posts(&w), 0);
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "dry_run_confirmed");
    let log = store::write_log(&w.db, Some(p.id)).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].mode, "dry_run");
    assert!(confirm(&w, p.id, &p.hash).is_err(), "a plan is confirmed once");
    assert!(w.fake.watched.lock().unwrap().is_empty());
}

#[test]
fn live_write_without_the_exact_hash_sends_nothing() {
    let w = world(MapStatus::Auto, true);
    gate::set_live_write(&w.db, true).unwrap();
    finish_episode(&w, 1);
    let p = pending(&w);
    for bad in ["", "deadbeef", &p.hash[..10]] {
        assert!(confirm(&w, p.id, bad).is_err());
    }
    assert_eq!(posts(&w), 0);
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "pending");
}

#[test]
fn tampered_plan_is_refused() {
    let w = world(MapStatus::Auto, true);
    gate::set_live_write(&w.db, true).unwrap();
    finish_episode(&w, 1);
    let p = pending(&w);
    w.db.conn
        .execute("UPDATE write_plans SET ops_json = ?2 WHERE id = ?1", rusqlite::params![p.id, r#"[{"op":"add_history","season":1,"episodes":[1,2,3,4,5,6,7,8,9,10,11,12]}]"#])
        .unwrap();
    assert!(confirm(&w, p.id, &p.hash).is_err());
    assert_eq!(posts(&w), 0);
}

#[test]
fn live_confirm_sends_exactly_the_confirmed_bodies() {
    let w = world(MapStatus::Auto, true);
    gate::set_live_write(&w.db, true).unwrap();
    finish_episode(&w, 1);
    finish_episode(&w, 2);
    let p = pending(&w);
    let expect = bodies(&p.target, &p.ops);
    match confirm(&w, p.id, &p.hash).unwrap() {
        Outcome::Written { results, .. } => assert_eq!(results.len(), expect.len()),
        o => panic!("{o:?}"),
    }
    let sent: Vec<Request> = w.http.requests().into_iter().filter(|r| r.method == Method::Post).collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://api.trakt.tv/sync/history");
    assert_eq!(sent[0].body.as_ref().unwrap(), &expect[0].body);
    assert!(sent[0].headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer AT"));
    assert_eq!(*w.fake.watched.lock().unwrap(), BTreeSet::from([1, 2]));
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "written");
    // nothing left to write afterwards
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, w.work).unwrap(), Prepared::NothingToWrite { .. }));
}

#[test]
fn new_unconfirmed_items_make_the_plan_stale() {
    let w = world(MapStatus::Auto, true);
    gate::set_live_write(&w.db, true).unwrap();
    finish_episode(&w, 1);
    let p = pending(&w);
    finish_episode(&w, 2); // happened after the owner looked
    assert!(confirm(&w, p.id, &p.hash).is_err());
    assert_eq!(posts(&w), 0);
    assert_eq!(store::get_plan(&w.db, p.id).unwrap().status, "stale");
}

#[test]
fn items_trakt_already_has_are_not_sent_again() {
    let w = world(MapStatus::Auto, true);
    gate::set_live_write(&w.db, true).unwrap();
    finish_episode(&w, 1);
    finish_episode(&w, 2);
    let p = pending(&w);
    w.fake.watched.lock().unwrap().insert(1); // e.g. the website marked it meanwhile
    confirm(&w, p.id, &p.hash).unwrap();
    let sent: Vec<Request> = w.http.requests().into_iter().filter(|r| r.method == Method::Post).collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].body.as_ref().unwrap()["shows"][0]["seasons"][0]["episodes"],
        json!([{"number": 2, "watched_at": sent[0].body.as_ref().unwrap()["shows"][0]["seasons"][0]["episodes"][0]["watched_at"]}])
    );
}

#[test]
fn an_older_plan_cannot_be_confirmed_after_a_new_one() {
    let w = world(MapStatus::Auto, true);
    gate::set_live_write(&w.db, true).unwrap();
    finish_episode(&w, 1);
    let a = pending(&w);
    let b = pending(&w);
    assert_eq!(store::get_plan(&w.db, a.id).unwrap().status, "superseded");
    assert!(confirm(&w, a.id, &a.hash).is_err());
    assert_eq!(posts(&w), 0);
    confirm(&w, b.id, &b.hash).unwrap();
    assert_eq!(posts(&w), 1);
}

#[test]
fn unconfirmed_mapping_or_no_login_never_produces_a_plan() {
    for status in [MapStatus::Uncertain, MapStatus::NotFound, MapStatus::Skip] {
        let w = world(status, true);
        gate::set_live_write(&w.db, true).unwrap();
        finish_episode(&w, 1);
        assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, w.work).unwrap(), Prepared::NoPlan { .. }), "{status:?}");
        assert_eq!(w.http.requests().len(), 0);
    }
    let w = world(MapStatus::Auto, false);
    finish_episode(&w, 1);
    assert!(matches!(sync::prepare_plan(&w.db, &w.trakt, w.work).unwrap(), Prepared::NoPlan { .. }));
    assert_eq!(w.http.requests().len(), 0);
}

#[test]
fn discarded_plan_cannot_be_confirmed() {
    let w = world(MapStatus::Auto, true);
    gate::set_live_write(&w.db, true).unwrap();
    finish_episode(&w, 1);
    let p = pending(&w);
    gate::discard(&w.db, p.id).unwrap();
    assert!(confirm(&w, p.id, &p.hash).is_err());
    assert_eq!(posts(&w), 0);
}

#[test]
fn turning_live_on_does_not_send_earlier_dry_runs() {
    let w = world(MapStatus::Auto, true);
    finish_episode(&w, 1);
    let p = pending(&w);
    confirm(&w, p.id, &p.hash).unwrap();
    gate::set_live_write(&w.db, true).unwrap();
    assert!(confirm(&w, p.id, &p.hash).is_err());
    assert_eq!(posts(&w), 0);
}

/// Source scan: the only code that may POST to Trakt's write endpoints is the
/// gate (via `post_sync` in trakt/write.rs). OAuth token calls live in auth.rs.
#[test]
fn no_other_write_paths() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let mut files = vec![];
    for dir in ["crates/core/src", "crates/bt/src", "src-tauri/src"] {
        let d = root.join(dir);
        if d.exists() {
            walk(&d, &mut files);
        }
    }
    assert!(files.len() > 10);
    let mut problems = vec![];
    for f in &files {
        let rel = f.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(f).unwrap();
        // strip the test module (test doubles) and comment lines
        let code: String = text.split("#[cfg(test)]").next().unwrap().lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join(
            "
",
        );
        let code = code.as_str();
        for (needle, allowed) in [
            ("post_sync(", &["crates/core/src/gate.rs", "crates/core/src/trakt/write.rs"][..]),
            // phase 3c: member_tests drives a live write end to end to check what the server is told afterwards
            ("confirm_live(", &["crates/core/src/gate.rs", "src-tauri/src/commands.rs", "src-tauri/src/member_tests.rs"][..]),
            // the danmaku match is a POST to the website's proxy (it never names a Trakt host: see below)
            // phase 3c: member/mod.rs POSTs to admin's desktop API (抽一張, 觀看通知), never to a Trakt host
            // phase 3d: member/theater.rs POSTs only at its three call sites of the website's theater API (checked below)
            // browser login: member/login.rs has one POST, to the website's own login routes (checked below)
            (
                "Method::Post",
                &[
                    "crates/core/src/trakt/write.rs",
                    "crates/core/src/trakt/auth.rs",
                    "crates/core/src/http.rs",
                    "crates/core/src/danmaku/site.rs",
                    "crates/core/src/member/mod.rs",
                    "crates/core/src/member/login.rs",
                    "src-tauri/src/member_tests.rs",
                ][..],
            ),
            ("\"/sync/history\"", &["crates/core/src/trakt/write.rs"][..]),
            ("\"/sync/ratings\"", &["crates/core/src/trakt/write.rs"][..]),
            ("\"/sync/ratings/remove\"", &["crates/core/src/trakt/write.rs"][..]),
            ("\"/sync/history/remove\"", &[][..]),
            ("\"/sync/watchlist/remove\"", &[][..]),
            ("\"/sync/watchlist\"", &["crates/core/src/trakt/write.rs"][..]),
            ("/scrobble", &[][..]),
            ("/checkin", &[][..]),
            ("api.trakt.tv", &["crates/core/src/trakt/mod.rs"][..]),
            ("set_live_write(", &["crates/core/src/gate.rs", "src-tauri/src/commands.rs"][..]),
            // only the write session switches its own connection's guard off
            ("set_session_guard(false)", &["crates/core/src/gate.rs"][..]),
            ("INSERT INTO write_session", &["crates/core/src/gate.rs"][..]),
        ] {
            // member/theater.rs: its POSTs are checked call site by call site below
            let by_site = needle == "Method::Post" && rel == "crates/core/src/member/theater.rs";
            if code.contains(needle) && !allowed.contains(&rel.as_str()) && !by_site {
                problems.push(format!("{rel}: {needle}"));
            }
        }
        // phase 3d (review 1, narrowing D2): in member/theater.rs a POST is
        // only `plans`, `renew` and `end`, each through the client's own
        // `send`, which puts the website's theater prefix before the path
        if rel == "crates/core/src/member/theater.rs" {
            const SITES: [&str; 3] = [
                "self.send(Method::Post, \"/plans\", Some(Value::Object(body)))?;",
                "self.send(Method::Post, &format!(\"/plans/{plan_id}/renew\"), Some(body))?;",
                "self.send(Method::Post, &format!(\"/plans/{plan_id}/end\"), Some(body))?;",
            ];
            let posts: Vec<&str> = code.lines().filter(|l| l.contains("Method::Post")).collect();
            for line in &posts {
                if !SITES.iter().any(|site| line.contains(site)) {
                    problems.push(format!("{rel}: a POST outside plans/renew/end: {}", line.trim()));
                }
            }
            if posts.len() != SITES.len() {
                problems.push(format!("{rel}: {} POST lines, expected {}", posts.len(), SITES.len()));
            }
            if !code.contains("let url = format!(\"{}{API_PREFIX}{path_and_query}\", self.site_base);") || !code.contains("pub const API_PREFIX: &str = \"/api/desktop/theater\";")
            {
                problems.push(format!("{rel}: send() no longer builds the website's theater prefix"));
            }
        }
        // browser login: its one POST goes to the website's login routes
        if rel == "crates/core/src/member/login.rs" {
            let posts: Vec<&str> = code.lines().filter(|l| l.contains("Method::Post")).collect();
            if posts.len() != 1 || !posts[0].contains("url: format!(\"{base}/api/app-login/{path}\")") {
                problems.push(format!("{rel}: a POST outside the website's login routes: {posts:?}"));
            }
        }
        // every other /sync/ literal must be a GET in read.rs
        if rel != "crates/core/src/trakt/write.rs" {
            for line in code.lines().filter(|l| l.contains("\"/sync/") || l.contains("(\"/sync/")) {
                // 3b fix 1: get_guarded / get_pages are the same GETs with a login guard and a page cap
                let ok = rel == "crates/core/src/trakt/read.rs"
                    && (line.contains("self.get(")
                        || line.contains("self.get_all(")
                        || line.contains("self.list(")
                        || line.contains(".list(\"/sync/")
                        || line.contains("self.get_guarded(")
                        || line.contains("self.get_pages("));
                if !ok {
                    problems.push(format!("{rel}: {}", line.trim()));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(d).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Review M1: a release build has no local-test theater — the local test
/// site's media origin and its `yo_media_l` cookie are compiled in debug
/// builds only. Checked here: the code keeps both behind
/// `cfg(debug_assertions)`, and nothing turns debug assertions on for a
/// release build (the workspace's and each crate's release profile, a
/// `.cargo/config.toml`). `cargo test --release -p anime-core
/// m1_the_local_test_media_exception` runs the code's own check in release.
#[test]
fn m1_release_builds_have_no_local_test_theater() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let theater = std::fs::read_to_string(root.join("crates/core/src/member/theater.rs")).unwrap();
    let code = theater.split("#[cfg(test)]").next().unwrap();
    // the cookie: only under debug assertions
    let cookie = code.find("return Some(\"yo_media_l\")").expect("the local cookie name");
    assert!(code[..cookie].trim_end().ends_with("#[cfg(debug_assertions)]"), "yo_media_l is for debug builds only");
    assert_eq!(code.matches("yo_media_l").count(), 1, "the local cookie is named in one place");
    // the media origin: the local check exists in debug builds; release has the one that says no
    let debug_fn = code
        .find("#[cfg(debug_assertions)]\nfn local_test_media_ok(")
        .or_else(|| code.find("#[cfg(debug_assertions)]\r\nfn local_test_media_ok("))
        .expect("the debug-only local media check");
    let release_fn = code
        .find("#[cfg(not(debug_assertions))]\nfn local_test_media_ok(")
        .or_else(|| code.find("#[cfg(not(debug_assertions))]\r\nfn local_test_media_ok("))
        .expect("the release answer");
    assert!(code[release_fn..].contains("    false\n") || code[release_fn..].contains("    false\r\n"));
    assert_eq!(code.matches("fn local_test_media_ok(").count(), 2);
    assert!(debug_fn != release_fn);
    assert!(code.contains("return local_test_media_ok(&u);"));
    // nothing turns debug assertions on in release
    for f in ["Cargo.toml", "src-tauri/Cargo.toml", "crates/core/Cargo.toml", "crates/bt/Cargo.toml", ".cargo/config.toml", ".cargo/config"] {
        let Ok(text) = std::fs::read_to_string(root.join(f)) else { continue };
        let flat: String = text.lines().filter(|l| !l.trim_start().starts_with('#')).collect::<Vec<_>>().join("\n");
        assert!(!flat.contains("debug-assertions"), "{f} sets debug-assertions");
        assert!(!flat.contains("debug_assertions"), "{f} names debug_assertions");
    }
}
