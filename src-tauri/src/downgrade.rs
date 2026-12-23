//! Phase 3d part 1 (spec `docs/phase3d-1-spec.md` §7.6): the hidden start
//! flag `--db-downgrade-to-v2`, the preferred way back from schema version
//! 3. It runs before the start's upgrade and instead of the app: take the
//! single-instance lock (refused while the app runs), then
//! [`anime_core::db::downgrade_to_v2`] on the data folder (the same one the
//! start uses, `ANIME_DESKTOP_DATA_DIR` included), then say what was lost
//! and where the version-3 copy is. The app does not start after it.

use std::path::Path;

/// The flag. Not in any menu or help text.
pub const FLAG: &str = "--db-downgrade-to-v2";

/// What the downgrade says while the app (this version or an older one) runs.
pub const APP_RUNNING: &str = "anime-desktop 正在執行，沒有降版。請先關掉 app，再用同一個參數執行一次。";

/// Is the downgrade asked for (the flag anywhere after the program)?
pub fn requested<I: IntoIterator<Item = std::ffi::OsString>>(args: I) -> bool {
    args.into_iter().skip(1).any(|a| a == FLAG)
}

/// Steps 1–7: `lock` takes the single-instance lock (`None`: someone holds
/// it); it is held until the downgrade is done. `dir`: the data folder.
/// `Ok`: what to print; `Err`: why nothing was downgraded.
pub fn run<L>(lock: impl FnOnce() -> std::io::Result<Option<L>>, dir: Option<&Path>) -> Result<String, String> {
    let _held = match lock() {
        Ok(Some(l)) => l,
        Ok(None) => return Err(APP_RUNNING.to_string()),
        Err(e) => return Err(format!("拿不到單一執行的鎖，沒有降版：{e}")),
    };
    let Some(dir) = dir else { return Err("找不到資料夾（沒有 APPDATA），沒有降版".to_string()) };
    anime_core::db::downgrade_to_v2(&dir.join(crate::state::DB_FILE), &dir.join(crate::state::JOURNAL_DIR)).map(|d| d.to_string()).map_err(|e| format!("沒有降版：{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn v3_in(dir: &Path) {
        let db = anime_core::db::open_at_start(&dir.join(crate::state::DB_FILE), &dir.join(crate::state::JOURNAL_DIR)).unwrap();
        db.conn.execute("INSERT INTO works(name, added_at, updated_at, uid) VALUES ('x', 'n', 'n', 'local:1')", []).unwrap();
        db.conn.execute("INSERT INTO theater_links VALUES ('m', 1, 'i', 'manual', 'n')", []).unwrap();
    }

    fn version(dir: &Path) -> i64 {
        Connection::open(dir.join(crate::state::DB_FILE)).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn d1_the_flag_is_found_only_as_an_argument() {
        let a = |v: &[&str]| requested(v.iter().map(std::ffi::OsString::from));
        assert!(a(&["anime-desktop.exe", "--db-downgrade-to-v2"]));
        assert!(a(&["anime-desktop.exe", "x", "--db-downgrade-to-v2"]));
        assert!(!a(&["--db-downgrade-to-v2"]), "the program's own name is not an argument");
        assert!(!a(&["anime-desktop.exe", "--db-downgrade-to-v2=1"]));
        assert!(!a(&["anime-desktop.exe"]));
        let main = include_str!("main.rs");
        let at = |s: &str| main.find(s).unwrap_or_else(|| panic!("{s}"));
        assert!(at("downgrade::requested(") < at("let _one = match single::acquire_app()"), "before the start takes its lock and before any upgrade");
    }

    /// §7.6 step 1: while the app runs (the single-instance lock is held,
    /// here a lock of the test's own held in this process) nothing changes.
    #[cfg(windows)]
    #[test]
    fn d1_the_downgrade_is_refused_while_the_app_runs() {
        let tmp = tempfile::tempdir().unwrap();
        v3_in(tmp.path());
        let name = format!(r"Local\anime-desktop-test-downgrade-{}", std::process::id());
        let held = crate::single::acquire(&name).unwrap().expect("free");
        let e = run(|| crate::single::acquire(&name), Some(tmp.path())).unwrap_err();
        assert_eq!(e, APP_RUNNING);
        assert_eq!(version(tmp.path()), 3);
        assert!(!tmp.path().join(anime_core::db::V3_BACKUP).exists());
        drop(held);
        let out = run(|| crate::single::acquire(&name), Some(tmp.path())).unwrap();
        assert!(out.contains("作品對照 1 列"), "{out}");
        assert_eq!(version(tmp.path()), 2);
    }

    #[test]
    fn d1_the_downgrade_says_what_was_lost_or_why_not() {
        let tmp = tempfile::tempdir().unwrap();
        v3_in(tmp.path());
        assert!(run(|| Ok(Some(())), None).unwrap_err().contains("找不到資料夾"));
        let out = run(|| Ok(Some(())), Some(tmp.path())).unwrap();
        assert!(out.contains("資料庫已降回第 2 版") && out.contains("v3-backup"), "{out}");
        let e = run(|| Ok(Some(())), Some(tmp.path())).unwrap_err();
        assert!(e.contains("第 2 版，不是第 3 版"), "{e}");
        assert!(run(|| Err::<Option<()>, _>(std::io::Error::other("x")), Some(tmp.path())).unwrap_err().contains("拿不到單一執行的鎖"));
    }
}
