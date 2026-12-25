//! Local video folders: scan, recognise episode numbers with the prototype
//! parser (plus a small fallback for plain file names such as `01.mkv`).

use crate::db::Db;
use crate::parse::{self, Ep};
use crate::store;
use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const VIDEO_EXT: &[&str] = &["mkv", "mp4", "avi", "webm", "m4v", "ts", "m2ts", "flv", "mov", "wmv", "rmvb"];
const MAX_DEPTH: usize = 4;

fn re_trailing_groups() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?:\s*[\[(（【][^\])）】]*[\])）】])+\s*$").unwrap())
}

fn re_tail_number() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)(?:^|[\s_.\-\]])(?:E|EP|第)?([0-9]{1,3})(?:v[0-9])?(?:话|話|集)?$").unwrap())
}

/// Episode number of a local file, or None if it cannot be told.
pub fn episode_of(file_name: &str) -> Option<u32> {
    let stem = Path::new(file_name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    match parse::parse_episode(&stem) {
        Ep::One(n) => return Some(n),
        Ep::Range(..) | Ep::Special => return None,
        Ep::None => {}
    }
    let core = re_trailing_groups().replace(&stem, "");
    let core = core.trim();
    let c = re_tail_number().captures(core)?;
    let n: u32 = c[1].parse().ok()?;
    if [360, 480, 540, 576, 720].contains(&n) {
        return None;
    }
    Some(n)
}

pub fn is_video(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(|e| VIDEO_EXT.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false)
}

/// One directory entry as the scanner sees it.
pub struct Entry {
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_file: bool,
}

/// Lists a directory; the real one reads the disk, tests inject failures.
pub type Lister<'a> = &'a dyn Fn(&Path) -> std::io::Result<Vec<Entry>>;

pub fn read_dir_entries(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        out.push(Entry { path: e.path(), is_dir: t.is_dir(), is_file: t.is_file() });
    }
    Ok(out)
}

/// Collect video files. A directory that cannot be read is recorded in
/// `unreadable` instead of being treated as empty (M3).
fn walk(list: Lister, dir: &Path, depth: usize, out: &mut Vec<PathBuf>, unreadable: &mut Vec<PathBuf>) {
    let mut entries = match list(dir) {
        Ok(e) => e,
        Err(_) => {
            unreadable.push(dir.to_path_buf());
            return;
        }
    };
    entries.sort_by(|a, b| a.path.file_name().cmp(&b.path.file_name()));
    for e in entries {
        let name = e.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        if e.is_dir && depth < MAX_DEPTH {
            walk(list, &e.path, depth + 1, out, unreadable);
        } else if e.is_file && is_video(&e.path) {
            out.push(e.path);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScanReport {
    pub folder_id: i64,
    pub files: usize,
    pub with_episode: usize,
    pub removed: usize,
    /// sub-folders that could not be read this time (their files were kept)
    #[serde(default)]
    pub unreadable: Vec<String>,
}

/// Re-scan one folder and record what is there.
pub fn scan(db: &Db, folder_id: i64) -> Result<ScanReport> {
    scan_with(db, folder_id, &read_dir_entries)
}

pub fn scan_with(db: &Db, folder_id: i64, list: Lister) -> Result<ScanReport> {
    let folder = store::folders(db)?.into_iter().find(|f| f.id == folder_id).context("folder")?;
    let root = PathBuf::from(&folder.path);
    anyhow::ensure!(root.is_dir(), "找不到資料夾 {}", folder.path);
    let mut found = vec![];
    let mut unreadable = vec![];
    walk(list, &root, 0, &mut found, &mut unreadable);
    anyhow::ensure!(!unreadable.contains(&root), "讀不到資料夾 {}，這次沒有更新（原有的檔案與續播點都保留）", folder.path);
    // Upserts and the prune are one transaction, and only for the folder that
    // was read: if it was removed (and its id handed to another folder) while
    // the disk was being read, the result is dropped (review 2M4).
    let mut with_episode = 0;
    let removed = db.immediate(|| {
        if store::folder_path(db, folder_id)?.as_deref() != Some(folder.path.as_str()) {
            anyhow::bail!("資料夾 {} 在掃描途中被移除或換掉了，這次掃描結果作廢（沒有改任何東西）", folder.path);
        }
        // What the disk shows now wins over what this (maybe slow) read saw:
        // a file gone since is not added back, and a file the read did not
        // see but that is there now (a newer scan, the same path added
        // again) keeps its row and resume point (review 3M1).
        let gone = |p: &Path| matches!(std::fs::metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        let mut keep: HashSet<String> = store::files_of_folder(db, folder_id)?.into_iter().map(|f| f.path).filter(|p| !gone(Path::new(p))).collect();
        for p in &found {
            let path = p.to_string_lossy().to_string();
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let size = match std::fs::metadata(p) {
                Ok(m) => m.len(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => 0,
            };
            let ep = episode_of(&name);
            with_episode += ep.is_some() as usize;
            let parsed = serde_json::to_value(parse::parse(&name))?;
            store::upsert_file(db, folder_id, &path, size, ep, &parsed)?;
            keep.insert(path);
        }
        store::prune_files(db, folder_id, &keep, &unreadable)
    })?;
    Ok(ScanReport { folder_id, files: found.len(), with_episode, removed, unreadable: unreadable.iter().map(|p| p.to_string_lossy().to_string()).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_names() {
        assert_eq!(episode_of("[LoliHouse] Shiotaiou no Satou-san - 08 [WebRip 1080p HEVC-10bit AAC].mkv"), Some(8));
        assert_eq!(episode_of("【喵萌奶茶屋】★10月新番★[Horemajo][07][1080p][简日双语].mp4"), Some(7));
        assert_eq!(episode_of("Show.S02E05.1080p.WEB-DL.mkv"), Some(5));
        assert_eq!(episode_of("[Group] Title [01-12][1080p].mkv"), None, "batch is not one episode");
    }

    #[test]
    fn plain_names() {
        assert_eq!(episode_of("01.mkv"), Some(1));
        assert_eq!(episode_of("第3话.mp4"), Some(3));
        assert_eq!(episode_of("Title_12.mkv"), Some(12));
        assert_eq!(episode_of("Title EP07 (720).mkv"), Some(7));
        assert_eq!(episode_of("movie.mkv"), None);
        assert_eq!(episode_of("clip 720.mkv"), None);
    }

    #[test]
    fn scan_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("[G] T - 01 [1080p].mkv"), b"x").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub").join("02.mp4"), b"xy").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        let db = Db::open_in_memory().unwrap();
        let f = store::add_folder(&db, &dir.path().to_string_lossy(), None).unwrap();
        let r = scan(&db, f).unwrap();
        assert_eq!((r.files, r.with_episode, r.removed), (2, 2, 0));
        assert_eq!(scan(&db, f).unwrap(), r, "a stable rescan keeps every row");
        std::fs::remove_file(dir.path().join("sub").join("02.mp4")).unwrap();
        let r = scan(&db, f).unwrap();
        assert_eq!((r.files, r.removed), (1, 1));
        let files = store::files_of_folder(&db, f).unwrap();
        assert_eq!(files[0].episode, Some(1));
    }

    #[test]
    fn unreadable_subfolder_keeps_its_files_and_resume_points() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("01.mkv"), b"x").unwrap();
        std::fs::create_dir(dir.path().join("nas")).unwrap();
        std::fs::write(dir.path().join("nas").join("02.mkv"), b"xy").unwrap();
        let db = Db::open_in_memory().unwrap();
        let f = store::add_folder(&db, &dir.path().to_string_lossy(), None).unwrap();
        scan(&db, f).unwrap();
        let two = store::files_of_folder(&db, f).unwrap().into_iter().find(|x| x.episode == Some(2)).unwrap();
        let play = store::begin_play(&db, two.id).unwrap();
        assert!(store::save_play_progress(&db, &play.token, 600.0, Some(1400.0), Some(43.0)).unwrap());
        // the network share drops out for a moment: "nas" cannot be read
        let flaky = |p: &Path| -> std::io::Result<Vec<Entry>> {
            if p.ends_with("nas") {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "offline"));
            }
            read_dir_entries(p)
        };
        let r = scan_with(&db, f, &flaky).unwrap();
        assert_eq!(r.removed, 0);
        assert_eq!(r.unreadable.len(), 1);
        let kept = store::file(&db, two.id).unwrap();
        assert_eq!(kept.position_sec, Some(600.0), "resume point survives");
        // the root itself unreadable: nothing changes, an error is reported
        let dead = |_: &Path| -> std::io::Result<Vec<Entry>> { Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone")) };
        assert!(scan_with(&db, f, &dead).is_err());
        assert_eq!(store::files_of_folder(&db, f).unwrap().len(), 2);
    }

    /// 2M4: while a slow scan of folder A reads the disk, A is removed and B
    /// is added with A's id and played. The old scan must not touch B.
    #[test]
    fn a_scan_of_a_removed_folder_does_not_touch_its_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(a.join("01.mkv"), b"x").unwrap();
        std::fs::write(b.join("01.mkv"), b"y").unwrap();
        let path = dir.path().join("t.sqlite3");
        let db = Db::open(&path).unwrap();
        let other = Db::open(&path).unwrap();
        let id = store::add_folder(&db, &a.to_string_lossy(), None).unwrap();
        let b_file = std::cell::Cell::new(None);
        let swap = |p: &Path| -> std::io::Result<Vec<Entry>> {
            let entries = read_dir_entries(p)?;
            if p == a {
                store::remove_folder(&other, id).unwrap();
                let nb = store::add_folder(&other, &b.to_string_lossy(), None).unwrap();
                assert_eq!(nb, id, "SQLite hands the id on");
                let f = store::upsert_file(&other, nb, &b.join("01.mkv").to_string_lossy(), 1, Some(1), &serde_json::json!({})).unwrap();
                let play = store::begin_play(&other, f).unwrap();
                assert!(store::save_play_progress(&other, &play.token, 60.0, Some(100.0), Some(60.0)).unwrap());
                b_file.set(Some(f));
            }
            Ok(entries)
        };
        assert!(scan_with(&db, id, &swap).is_err(), "the old scan is dropped");
        let kept = store::file(&other, b_file.get().unwrap()).unwrap();
        assert_eq!(kept.position_sec, Some(60.0), "B keeps its file and resume point");
        assert_eq!(store::files_of_folder(&other, id).unwrap().len(), 1);
    }
}
