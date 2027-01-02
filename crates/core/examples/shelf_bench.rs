//! Compare the shelf and folders reads without Tauri, IPC or rendering.
//! Each size uses a temporary database with one folder, 12 files and 12
//! watched events per work. The original loops can be slow at large sizes.
//! cargo run --locked --release -p anime-core --example shelf_bench -- 10 100 500 1000
use anime_core::{
    db::Db,
    store::{self, FolderView, ShelfItem},
};
use anyhow::Result;
use rusqlite::params;
use std::{collections::BTreeSet, hint::black_box, time::Instant};

fn populate(db: &mut Db, n: i64) -> Result<()> {
    let tx = db.conn.transaction()?;
    {
        let mut work = tx.prepare("INSERT INTO works(id,uid,name,added_at,updated_at,eps) VALUES (?1,'local:'||?1,'Series '||?1,'now','now',12)")?;
        let mut folder = tx.prepare("INSERT INTO folders(id,path,work_id,added_at) VALUES (?1,'folder'||?1,?1,'now')")?;
        let mut file = tx.prepare("INSERT INTO files(folder_id,path,size,episode,seen_at) VALUES (?1,?2,12345,?3,'now')")?;
        let mut event = tx.prepare(r#"INSERT INTO events(work_id,ep,event,at) VALUES (?1,?2,'"MarkWatched"','2026-01-01T00:00:00Z')"#)?;
        for id in 1..=n {
            work.execute([id])?;
            folder.execute([id])?;
            for ep in 1..=12 {
                let path = format!("folder{id}/[Example] Fake video title - {ep:02} [1080p].mkv");
                file.execute(params![id, path, ep])?;
                event.execute([id, ep])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

// Reference implementations using the single-work and single-folder queries.
fn original_shelf(db: &Db) -> Result<Vec<ShelfItem>> {
    let pending: BTreeSet<i64> = store::plans(db, &["pending"], 100_000)?.into_iter().map(|p| p.work_id).collect();
    let mut out = vec![];
    for work in store::works(db)? {
        let status = store::mapping(db, work.id)?.map(|m| m.status.as_str().to_string());
        let files = store::files_of_work(db, work.id)?.len();
        let watched = store::watched_episodes(db, work.id)?.len();
        let rating = store::local_rating(db, work.id)?;
        let planned = pending.contains(&work.id);
        out.push(ShelfItem { work, mapping_status: status, files, watched, rating, pending_plan: planned });
    }
    Ok(out)
}

fn original_folders(db: &Db) -> Result<Vec<FolderView>> {
    let mut out = vec![];
    for folder in store::folders(db)? {
        let name = folder.work_id.and_then(|id| store::work(db, id).ok()).map(|w| if w.name_cn.is_empty() { w.name } else { w.name_cn });
        let files = store::files_of_folder(db, folder.id)?;
        out.push(FolderView { folder, work_name: name, files });
    }
    Ok(out)
}

fn measure<T: PartialEq>(db: &Db, name: &str, n: i64, original: fn(&Db) -> Result<T>, batched: fn(&Db) -> Result<T>) -> Result<()> {
    assert!(original(db)? == batched(db)?, "{name} results differ at {n} works");
    let runs = if n <= 100 { 11 } else { 5 };
    let mut times = [Vec::new(), Vec::new()];
    for run in 0..runs {
        // Alternate which implementation runs first in each pair.
        for i in [run % 2, 1 - run % 2] {
            let read = [original, batched][i];
            let start = Instant::now();
            black_box(read(db)?);
            times[i].push(start.elapsed());
        }
    }
    let [before, after] = times.map(|mut samples| {
        samples.sort();
        samples[runs / 2].as_secs_f64() * 1000.
    });
    println!("{n} works {name}: {before:.3} -> {after:.3} ms (median of {runs} pairs)");
    Ok(())
}

fn main() -> Result<()> {
    println!("SQLite {} schema {}", rusqlite::version(), anime_core::db::SCHEMA_VERSION);
    let mut sizes = std::env::args().skip(1).map(|s| s.parse()).collect::<Result<Vec<i64>, _>>()?;
    if sizes.is_empty() {
        sizes = vec![10, 100, 500, 1000];
    }
    for n in sizes {
        let tmp = tempfile::tempdir()?;
        let mut db = Db::open(&tmp.path().join("bench.db"))?;
        populate(&mut db, n)?;
        measure(&db, "shelf", n, original_shelf, store::shelf_items)?;
        measure(&db, "folders", n, original_folders, store::folder_views)?;
    }
    Ok(())
}
