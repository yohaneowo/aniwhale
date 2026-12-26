//! Real-environment smoke checks (manual; not part of `cargo test`).
//!
//! `cargo run -p anime-core --example smoke -- calendar`
//!     GET Bangumi /calendar for real (read-only, the app's User-Agent).
//! `cargo run -p anime-core --example smoke -- play <mpv.exe> <video dir>`
//!     The library + player path end to end on a scratch database: scan the
//!     folder, play episode 1 in mpv to 60 s (`--end`, at 10× speed), store the position,
//!     resume from it and play to the end, record progress, then try to prepare
//!     a Trakt plan (no client id / login here → it must say so and send nothing).

use anime_core::db::Db;
use anime_core::http::{Http, Request, Response, UreqHttp};
use anime_core::model::Kind;
use anime_core::player::{self, PlayRequest, Progress};
use anime_core::secrets::MemoryStore;
use anime_core::store::{self, NewWork};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::Trakt;
use anime_core::{bangumi, library};
use anyhow::{ensure, Context};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    run(&std::env::args().skip(1).collect::<Vec<_>>())
}

fn run(args: &[String]) -> anyhow::Result<()> {
    match args {
        [command] if command == "calendar" => calendar(),
        [command, mpv, dir] if command == "play" => play(mpv.into(), dir.into()),
        _ => anyhow::bail!("usage: smoke calendar | smoke play <mpv.exe> <dir>"),
    }
}

fn calendar() -> anyhow::Result<()> {
    let t = Instant::now();
    let days = bangumi::calendar(&UreqHttp::default())?;
    let items: usize = days.iter().map(|d| d.items.len()).sum();
    println!("UA: {}", bangumi::USER_AGENT);
    println!("calendar: {} days, {} items, {:.2}s", days.len(), items, t.elapsed().as_secs_f64());
    for d in &days {
        let first = d.items.first().map(|i| if i.name_cn.is_empty() { i.name.clone() } else { i.name_cn.clone() }).unwrap_or_default();
        println!("  {} ({}) {} items, e.g. {}", d.label, d.weekday, d.items.len(), first);
    }
    let with_image = days.iter().flat_map(|d| &d.items).filter(|i| i.image.starts_with("https://lain.bgm.tv/")).count();
    println!("items with https://lain.bgm.tv image: {with_image}/{items}");
    Ok(())
}

fn save_position(db: &Db, token: &str, p: &Progress, pos: f64) -> anyhow::Result<()> {
    ensure!(store::save_play_progress(db, token, pos, p.duration, p.watched_percent())?, "play session no longer matches the file");
    Ok(())
}

fn follow_and_save(db: &Db, token: &str, req: &PlayRequest, tick: Duration) -> anyhow::Result<(Progress, f64)> {
    let mut first_pos = None;
    let mut saved = Ok(());
    let result = player::follow(&player::spawn(req)?, tick, |p| {
        if let Some(pos) = p.position {
            first_pos.get_or_insert(pos);
            if saved.is_ok() {
                saved = save_position(db, token, p, pos);
            }
        }
    });
    saved?;
    Ok((result?, first_pos.context("mpv reported no playback position")?))
}

fn checked_resume(progress: &Progress, saved: &store::FileRow) -> anyhow::Result<Option<f64>> {
    let resume = player::resume_position(saved.position_sec, saved.duration_sec, saved.percent);
    if player::resume_position(progress.position, progress.duration, progress.watched_percent()).is_some() {
        ensure!(resume.is_some(), "first run reached a resumable position but none was saved");
    }
    Ok(resume)
}

fn play(mpv: PathBuf, dir: PathBuf) -> anyhow::Result<()> {
    let db = Db::open_in_memory()?;
    let work = store::upsert_work(&db, &NewWork { bgm_id: None, name: "smoke".into(), eps: Some(2), platform: "TV".into(), ..Default::default() })?;
    let folder = store::add_folder(&db, &dir.to_string_lossy(), Some(work))?;
    let scan = library::scan(&db, folder)?;
    println!("scan: {scan:?}");
    let files = store::files_of_work(&db, work)?;
    let f = files.iter().find(|f| f.episode == Some(1)).context("no episode 1 file in the scanned directory")?;
    println!("episode 1: {}", f.path);

    // run 1: stop at 60 s of video
    let req = PlayRequest {
        mpv: mpv.clone(),
        file: PathBuf::from(&f.path),
        url: None,
        start: None,
        title: "smoke 第 1 集".into(),
        extra_args: vec!["--vo=null".into(), "--ao=null".into(), "--end=60".into(), "--speed=10".into()],
        contain: false,
        wid: None,
        config_dir: None,
    };
    let t = Instant::now();
    // the same play session the app uses (bound to work, path and file)
    let play = store::begin_play(&db, f.id)?;
    let (p1, _) = follow_and_save(&db, &play.token, &req, Duration::from_millis(500))?;
    println!("run 1 ({:.1}s): {p1:?} → watched {:.1}%", t.elapsed().as_secs_f64(), p1.watched_percent().unwrap_or(-1.0));
    let saved = store::file(&db, f.id)?;
    println!("saved: position {:?} duration {:?} percent {:?}", saved.position_sec, saved.duration_sec, saved.percent);
    let resume = checked_resume(&p1, &saved)?;
    println!("resume from: {resume:?}");
    println!("run 1 recorded: {:?}", store::end_play(&db, &play.token, p1.watched_percent())?);

    // run 2: resume and play to the end
    let req2 = PlayRequest { start: resume, extra_args: vec!["--vo=null".into(), "--ao=null".into(), "--speed=10".into()], ..req };
    println!("mpv args (run 2): {:?}", player::args(&req2, r"\\.\pipe\<generated>"));
    let t = Instant::now();
    let play = store::begin_play(&db, f.id)?;
    let (p2, first_pos) = follow_and_save(&db, &play.token, &req2, Duration::from_millis(200))?;
    println!("run 2 ({:.1}s): first position seen {:?}, end {p2:?} → watched {:.1}%", t.elapsed().as_secs_f64(), first_pos, p2.watched_percent().unwrap_or(-1.0));
    let end = store::end_play(&db, &play.token, p2.watched_percent())?;
    println!("episode 1: {end:?}; local watched set {:?}; shelf {:?}", store::watched_episodes(&db, work)?, store::work(&db, work)?.shelf);

    check_logged_out(&db, work)
}

fn check_logged_out(db: &Db, work: i64) -> anyhow::Result<()> {
    struct Offline;
    impl Http for Offline {
        fn send(&self, _: &Request) -> anyhow::Result<Response> {
            anyhow::bail!("unexpected network request while logged out")
        }
    }
    let trakt = Trakt::new(Arc::new(Offline), Arc::new(MemoryStore::default()), "", "");
    // A writable movie mapping avoids the season lookup that a show would make.
    sync::set_manual_mapping(db, &trakt, work, Kind::Movie, 1, "smoke", 1, 1)?;
    match sync::prepare_plan(db, &trakt, work)? {
        Prepared::NoPlan { reason } if reason.starts_with("還沒登入 Trakt") => println!("prepare_plan: no plan ({reason})"),
        other => anyhow::bail!("expected a Trakt login rejection, got {other:?}"),
    }
    Ok(())
}

#[test]
fn missing_play_paths_return_usage() {
    for args in [vec!["play".into()], vec!["play".into(), "mpv".into()]] {
        assert!(run(&args).unwrap_err().to_string().contains("usage"));
    }
}

#[test]
fn logged_out_plan_reaches_the_login_check() -> anyhow::Result<()> {
    let db = Db::open_in_memory()?;
    let work = store::upsert_work(&db, &NewWork { name: "smoke".into(), ..Default::default() })?;
    check_logged_out(&db, work)
}

#[test]
fn resume_requires_a_saved_position_for_a_long_clip() -> anyhow::Result<()> {
    let db = Db::open_in_memory()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("01.mkv");
    std::fs::write(&path, b"x")?;
    let folder = store::add_folder(&db, &dir.path().to_string_lossy(), None)?;
    let file = store::upsert_file(&db, folder, &path.to_string_lossy(), 1, Some(1), &serde_json::json!({}))?;
    let mut p = Progress::default();
    p.position = Some(60.0);
    p.duration = Some(120.0);
    assert!(save_position(&db, "missing", &p, 60.0).is_err());
    let saved = store::file(&db, file)?;
    assert!(checked_resume(&p, &saved).is_err());
    let play = store::begin_play(&db, file)?;
    save_position(&db, &play.token, &p, 60.0)?;
    assert_eq!(checked_resume(&p, &store::file(&db, file)?)?, Some(60.0 - player::RESUME_REWIND_SEC));
    p.duration = Some(70.0);
    assert_eq!(checked_resume(&p, &saved)?, None);
    Ok(())
}
