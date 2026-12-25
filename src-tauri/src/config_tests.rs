//! The web view must not be able to reach Trakt (or anything else) directly,
//! nor get plugin powers it does not need: every network call and every Trakt
//! write goes through Rust (and the dry-run gate).

fn conf() -> serde_json::Value {
    serde_json::from_str(include_str!("../tauri.conf.json")).unwrap()
}

#[test]
fn csp_only_allows_ipc_for_connections() {
    let csp = conf()["app"]["security"]["csp"].as_str().unwrap().to_string();
    let connect = csp.split(';').map(str::trim).find(|d| d.starts_with("connect-src")).expect("connect-src");
    assert_eq!(connect, "connect-src ipc: http://ipc.localhost");
    assert!(csp.contains("script-src 'self'"));
    assert!(!csp.contains("unsafe-eval"));
    assert!(!csp.contains("trakt"));
}

#[test]
fn capabilities_expose_no_plugin_permissions() {
    let cap: serde_json::Value = serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
    let perms: Vec<&str> = cap["permissions"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
    assert_eq!(perms, vec!["core:default"]);
}

#[test]
fn bundle_is_agpl_nsis() {
    let c = conf();
    assert_eq!(c["bundle"]["license"], "AGPL-3.0-only");
    assert_eq!(c["bundle"]["licenseFile"], "../LICENSE");
    assert!(include_str!("../../LICENSE").contains("GNU AFFERO GENERAL PUBLIC LICENSE"));
    // the notices of what is inside go into the installer too
    assert!(include_str!("../../tools/build.ps1").contains("THIRD-PARTY-LICENSES.txt"));
    assert_eq!(c["bundle"]["targets"], serde_json::json!(["nsis"]));
}

/// Owner decision 2026-11-27: while a write session runs, every command that
/// changes something is refused. Source scan: each Tauri command either only
/// reads (or is the session's own abort), or starts with `idle!`.
#[test]
fn every_changing_command_is_refused_while_sending() {
    const READ_ONLY: &[&str] = &[
        "app_info",
        "settings_get",
        "trakt_status",
        "calendar",
        "bangumi_subject",
        "shelf",
        "work_detail",
        "pick_folder",
        "folders",
        "trakt_search",
        "plans",
        "write_log",
        "holds",
        "abort_send",
        // only stop a Trakt login / reopen its page in the browser
        "trakt_login_cancel",
        "trakt_login_reopen",
    ];
    let src = include_str!("commands.rs");
    let mut seen = 0;
    for part in src.split("#[tauri::command").skip(1) {
        let name = part.split("pub fn ").nth(1).and_then(|r| r.split('(').next()).unwrap().trim();
        let body = part.split("\n}\n").next().unwrap();
        seen += 1;
        if READ_ONLY.contains(&name) {
            assert!(!body.contains("idle!("), "{name} is listed as read-only");
        } else {
            assert!(body.contains("idle!("), "{name} changes something but does not refuse while sending");
        }
    }
    assert!(seen >= 40, "found {seen} commands");
    // phase 2A commands (media_cmds.rs), same rule
    const MEDIA_READ_ONLY: &[&str] = &[
        "media_settings",
        "cache_list",
        "now_playing",
        "danmaku_status",
        "work_media",
        "shelf_media",
        // reads the public feeds; only the (unguarded) cache table is written
        "find_sources",
        // phase 3a: the player's window only (where it is, full screen), nothing in the database;
        // 停止播放 asks mpv to quit, which the owner could always do from mpv's own window: the
        // play's end then waits in the journal while Trakt is written to, as it always did
        "player_view",
        "player_fullscreen",
        "player_stop",
    ];
    let src = include_str!("media_cmds.rs");
    let mut seen = 0;
    for part in src.split("#[tauri::command").skip(1) {
        let name = part.split("pub fn ").nth(1).and_then(|r| r.split('(').next()).unwrap().trim();
        let body = part.split("\n}\n").next().unwrap();
        // review 3 M5: a command that only hands over to its `<name>_of` (which tests call) is checked there
        let body = if body.contains(&format!("{name}_of(")) {
            src.split(&format!("pub fn {name}_of(")).nth(1).unwrap_or_else(|| panic!("{name}_of")).split("\n}\n").next().unwrap()
        } else {
            body
        };
        seen += 1;
        if MEDIA_READ_ONLY.contains(&name) {
            assert!(!body.contains("idle!("), "{name} is listed as read-only");
        } else {
            assert!(body.contains("idle!("), "{name} changes something but does not refuse while sending");
        }
    }
    assert!(seen >= 18, "found {seen} media commands");
    // phase 3b (stats_cmds.rs): the 統計 page only reads; the refresh writes the (unguarded) cache table
    const STATS_READ_ONLY: &[&str] = &["stats_dashboard", "stats_refresh", "stats_open_moviehub"];
    let src = include_str!("stats_cmds.rs");
    let mut seen = 0;
    for part in src.split("#[tauri::command").skip(1) {
        let name = part.split("pub fn ").nth(1).and_then(|r| r.split('(').next()).unwrap().trim();
        let body = part
            .split(
                "
}
",
            )
            .next()
            .unwrap();
        seen += 1;
        assert!(STATS_READ_ONLY.contains(&name), "{name} is not listed as read-only");
        assert!(!body.contains("idle!("), "{name} is listed as read-only");
    }
    assert_eq!(seen, 3, "found {seen} stats commands");
}

/// Owner decision 2026-11-28 (fix 2, H08): while Trakt is written to the
/// whole app is locked. Every command that starts a play, switches BT or
/// danmaku, deletes from the cache or binds a source or a danmaku match holds
/// the media admission (the write session's own lock) for the whole command;
/// the danmaku loader takes it before it writes a file or touches the player.
#[test]
fn every_media_side_effect_holds_the_admission() {
    let lf = |s: &str| s.replace("\r\n", "\n");
    let (media, commands) = (lf(include_str!("media_cmds.rs")), lf(include_str!("commands.rs")));
    let one = |src: &str, cmd: &str| src.split(&format!("pub fn {cmd}(")).nth(1).unwrap_or_else(|| panic!("{cmd}")).split("\n}\n").next().unwrap().to_string();
    // review 3 M5: a command that only hands over to its `<cmd>_of` (which tests call) is checked there
    let body = |src: &str, cmd: &str| {
        let b = one(src, cmd);
        if b.contains(&format!("{cmd}_of(")) {
            one(src, &format!("{cmd}_of"))
        } else {
            b
        }
    };
    for cmd in ["set_media_flag", "bt_play", "cache_play", "cache_delete", "danmaku_set_offset", "danmaku_set_enabled", "danmaku_pick", "danmaku_recheck"] {
        let b = body(&media, cmd);
        let at = b.find("admit!(db)").unwrap_or_else(|| panic!("{cmd} does not hold the admission"));
        assert!(at < b.find("idle!(db)").unwrap_or(usize::MAX), "{cmd}: the admission first");
    }
    let play_file = body(&commands, "play_file");
    assert!(play_file.contains("gate::admit_media(&db,") && play_file.contains("media_cmds::play_local("), "a local file plays under the admission too");
    // the danmaku loader: network first, the file and the player under the admission
    let loader = body(&media, "start_danmaku");
    let adm = loader.find("admission_for(&st, id)").expect("the loader takes the admission");
    assert!(adm < loader.find("danmaku::write_ass(").unwrap() && adm < loader.find("load_if_on(").unwrap());
    assert!(!loader.contains("danmaku_load("), "the player is only changed through load_if_on");
    assert_eq!(media.matches("danmaku::write_ass(").count(), 2, "the loader and show_playing (a pick, a recheck)");
    // after the app's own send, plays that waited are recorded
    assert!(body(&commands, "confirm_plan_live").contains("plays::apply_pending(&state)"));
}

/// Owner decision 2026-11-27: BT only when the owner switched it on. The
/// engine is made in one place (the controller in state.rs); every command
/// that asks for it hands the controller the stored switch to read inside
/// its own lock (H01). The switch itself is changed through the controller.
#[test]
fn bt_starts_only_through_the_owners_switch() {
    // checked out with either line ending
    let lf = |s: &str| s.replace("\r\n", "\n");
    let (state, media, commands) = (lf(include_str!("state.rs")), lf(include_str!("media_cmds.rs")), lf(include_str!("commands.rs")));
    let (state, media, commands) = (state.as_str(), media.as_str(), commands.as_str());
    assert_eq!(state.matches("Engine::start(").count(), 1, "one place makes the engine");
    assert!(state.contains("bt: Bt::new(move || Engine::start(engine(root.clone())))"));
    assert!(state.contains("Self::with(data_dir, EngineConfig::app,"), "the app's engine is EngineConfig::app");
    assert!(!media.contains("Engine::start(") && !commands.contains("Engine::start("));
    assert!(!commands.contains(".bt.admit(") && !commands.contains(".bt.step("), "local playback never touches BT");
    let calls: Vec<&str> = media.split(".bt.admit(").skip(1).collect();
    assert_eq!(calls.len(), 2, "a release and an unfinished cache item");
    for c in &calls {
        let arg = c.split(')').next().unwrap();
        assert!(arg.contains("|| media::bt_enabled(db"), "engine asked without reading the switch: {arg}");
    }
    assert!(media.contains("state.bt.switch(on, || media::set_flag(&db, &key, on), || plays::stop_bt_seeding(&state))"), "the switch goes through the controller");
    // a torrent is added only as a step of a permit
    assert!(media.contains("st.bt.step(&permit, |e| e.add("));
    // H11: a release is bound only after the file for the episode was chosen
    let release = media.split("pub fn play_release(").nth(1).unwrap().split("\n}\n").next().unwrap();
    assert!(release.find("pick_file(").unwrap() < release.find("media::upsert_bt_item(").unwrap());
    // the app's engine: upload capped at 100 KiB/s for the whole session (H03)
    let engine = lf(include_str!("../../crates/bt/src/engine.rs"));
    assert!(engine.contains("pub const APP_UPLOAD_LIMIT: u32 = 100 * 1024;"));
    assert!(engine.contains("upload_limit_bps: APP_UPLOAD_LIMIT"));
    assert_eq!(engine.matches("ratelimits: upload_limits(").count(), 1, "the session's pace covers every torrent");
    // closing the app stops BT for good and ends every play
    let main = lf(include_str!("main.rs"));
    assert!(main.contains("tauri::RunEvent::Exit") && main.contains("plays::end_all_at_exit(&st)"));
    let plays = lf(include_str!("plays.rs"));
    assert!(plays.contains("pub fn end_all_at_exit(st: &AppState) {\n    stop_bt_seeding(st);\n    st.bt.exit();"));
}

/// Owner decision 2026-11-28 (fix 2): the app holds no danmaku credentials
/// at all — no build-time injection, no masked blob, no AppId or AppSecret
/// in any source — and danmaku go through the website's proxy with the
/// device token from Credential Manager. Only one app at a time.
#[test]
fn no_danmaku_credentials_in_the_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    assert!(!root.join("crates/core/build.rs").exists(), "no build script injects anything");
    assert!(!root.join("crates/core/src/danmaku/dandanplay.rs").exists());
    fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs" || x == "ps1" || x == "py" || x == "sh" || x == "toml") {
                out.push(p);
            }
        }
    }
    let mut files = vec![];
    for d in ["crates/core/src", "crates/core/examples", "crates/bt/src", "src-tauri/src", "tools"] {
        walk(&root.join(d), &mut files);
    }
    files.push(root.join("crates/core/Cargo.toml"));
    files.push(root.join("src-tauri/Cargo.toml"));
    for f in files.iter().filter(|f| !f.ends_with("config_tests.rs")) {
        let text = std::fs::read_to_string(f).unwrap();
        // the installer build reads the update signing key from Doppler (below)
        let text = if f.ends_with("tools/build.ps1") { text.replace("doppler", "") } else { text };
        for bad in ["DANDANPLAY", "AppSecret", "app_secret", "X-AppId", "X-Signature", "include_bytes!", "doppler", "OUT_DIR"] {
            assert!(!text.contains(bad), "{} still has {bad}", f.display());
        }
    }
    // installer-updater: tools/build.ps1 reads only the update signing key and
    // its password from Doppler, into the two variables tauri signs with
    // (never into the app); nothing else of Doppler is read
    let build = std::fs::read_to_string(root.join("tools/build.ps1")).unwrap();
    let reads: Vec<&str> = build.lines().filter(|l| l.contains("& doppler")).collect();
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert!(reads[0].trim_start().starts_with("$env:TAURI_SIGNING_PRIVATE_KEY =") && reads[0].contains("$DopplerKey"));
    assert!(reads[1].trim_start().starts_with("$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD =") && reads[1].contains("$DopplerPassword"));
    assert!(build.contains(r#"[string] $DopplerKey = "ANIME_DESKTOP_UPDATER_PRIVATE_KEY""#));
    assert!(build.contains(r#"[string] $DopplerPassword = "ANIME_DESKTOP_UPDATER_KEY_PASSWORD""#));
    let site = include_str!("../../crates/core/src/danmaku/site.rs");
    assert!(site.contains("/api/danmaku/match"));
    let state = include_str!("state.rs");
    assert!(state.contains("SiteProxy::new(self.http.clone(), self.secrets.clone(), &base)"));
    let main = include_str!("main.rs");
    assert!(main.contains("single::acquire_app()") && main.contains("single::refusal(&single::others())"));
    // the token is shown by its hint only
    let media = include_str!("media_cmds.rs");
    assert!(media.contains("device_token: token.as_deref().map(site::token_hint)"));
}

/// Owner decision 2026-11-27: the Trakt Client ID is built in (it is public),
/// a client secret never is: login is PKCE. A saved Client ID still wins.
#[test]
fn builtin_client_id_and_no_client_secret() {
    for (name, src) in [
        ("commands.rs", include_str!("commands.rs")),
        ("state.rs", include_str!("state.rs")),
        ("core trakt/mod.rs", include_str!("../../crates/core/src/trakt/mod.rs")),
        ("core trakt/auth.rs", include_str!("../../crates/core/src/trakt/auth.rs")),
    ] {
        assert!(!src.contains("client_secret"), "{name} mentions a client secret");
    }
    let state = include_str!("state.rs");
    assert!(state.contains("trakt::client_id_or_builtin(db.setting(S_CLIENT_ID)?.as_deref())"));
    assert!(state.contains("trakt::redirect_or_default(db.setting(S_REDIRECT)?.as_deref())"));
}
