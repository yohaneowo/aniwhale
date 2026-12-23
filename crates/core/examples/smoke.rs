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
use anime_core::http::UreqHttp;
use anime_core::player::{self, PlayRequest};
use anime_core::secrets::MemoryStore;
use anime_core::store::{self, NewWork};
use anime_core::sync::{self, Prepared};
use anime_core::trakt::Trakt;
use anime_core::{bangumi, library};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("calendar") => calendar(),
        Some("play") => play(PathBuf::from(&args[2]), PathBuf::from(&args[3])),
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

fn play(mpv: PathBuf, dir: PathBuf) -> anyhow::Result<()> {
    let tmp = std::env::temp_dir().join(format!("anime-desktop-smoke-{}.sqlite3", std::process::id()));
    let db = Db::open(&tmp)?;
    let work = store::upsert_work(&db, &NewWork { bgm_id: None, name: "smoke".into(), eps: Some(2), platform: "TV".into(), ..Default::default() })?;
    let folder = store::add_folder(&db, &dir.to_string_lossy(), Some(work))?;
    let scan = library::scan(&db, folder)?;
    println!("scan: {scan:?}");
    let files = store::files_of_work(&db, work)?;
    let f = files.iter().find(|f| f.episode == Some(1)).expect("episode 1 file");
    println!("episode 1: {}", f.path);

    // run 1: stop after 8 s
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
    let p1 = player::follow(&player::spawn(&req)?, Duration::from_millis(500), |p| {
        if let Some(pos) = p.position {
            let _ = store::save_play_progress(&db, &play.token, pos, p.duration, p.watched_percent());
        }
    })?;
    println!("run 1 ({:.1}s): {p1:?} → watched {:.1}%", t.elapsed().as_secs_f64(), p1.watched_percent().unwrap_or(-1.0));
    let saved = store::file(&db, f.id)?;
    println!("saved: position {:?} duration {:?} percent {:?}", saved.position_sec, saved.duration_sec, saved.percent);
    let resume = player::resume_position(saved.position_sec, saved.duration_sec, saved.percent);
    println!("resume from: {resume:?}");
    println!("run 1 recorded: {:?}", store::end_play(&db, &play.token, p1.watched_percent())?);

    // run 2: resume and play to the end
    let req2 = PlayRequest { start: resume, extra_args: vec!["--vo=null".into(), "--ao=null".into(), "--speed=10".into()], ..req };
    println!("mpv args (run 2): {:?}", player::args(&req2, r"\\.\pipe\<generated>"));
    let t = Instant::now();
    let mut first_pos = None;
    let play = store::begin_play(&db, f.id)?;
    let p2 = player::follow(&player::spawn(&req2)?, Duration::from_millis(200), |p| {
        if first_pos.is_none() {
            first_pos = p.position;
        }
        if let Some(pos) = p.position {
            let _ = store::save_play_progress(&db, &play.token, pos, p.duration, p.watched_percent());
        }
    })?;
    println!("run 2 ({:.1}s): first position seen {:?}, end {p2:?} → watched {:.1}%", t.elapsed().as_secs_f64(), first_pos, p2.watched_percent().unwrap_or(-1.0));
    let end = store::end_play(&db, &play.token, p2.watched_percent())?;
    println!("episode 1: {end:?}; local watched set {:?}; shelf {:?}", store::watched_episodes(&db, work)?, store::work(&db, work)?.shelf);

    // try to prepare a plan without any Trakt setup: must not send anything
    let trakt = Trakt::new(Arc::new(UreqHttp::default()), Arc::new(MemoryStore::default()), "", "");
    match sync::prepare_plan(&db, &trakt, work)? {
        Prepared::NoPlan { reason } => println!("prepare_plan: no plan ({reason})"),
        other => println!("prepare_plan: {other:?}"),
    }
    drop(db);
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", tmp.display()));
    }
    Ok(())
}
