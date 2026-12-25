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
    let state = include_str!("../src/state.rs");
    assert!(state.contains("SiteProxy::new(self.http.clone(), self.secrets.clone(), &base)"));
    let main = include_str!("../src/main.rs");
    assert!(main.contains("single::acquire_app()") && main.contains("single::refusal(&single::others())"));
    // the token is shown by its hint only
    let media = include_str!("../src/media_cmds.rs");
    assert!(media.contains("device_token: token.as_deref().map(site::token_hint)"));
}
