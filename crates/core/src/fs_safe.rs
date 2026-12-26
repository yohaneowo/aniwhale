//! Paths that come from outside (a torrent's file names, a row in the
//! database) are only ever used inside the cache folder (review H04).
//!
//! Windows resolves more than `..`: a drive prefix (`C:x`), a device name
//! (`CON`, `COM1.txt`), a stream (`a:b`), a trailing dot or space (dropped
//! when the file is opened) or a reparse point (junction, symlink) can each
//! put a file somewhere else. Every component is checked against all of
//! them. The cache folder itself is used only while nothing in it is a link
//! ([`check_tree`], phase 2A fix 2): no reparse point and no hard link at any
//! level, and (fix 3, R3-04) no reparse point on the way to it from the
//! disk's root ([`check_ancestors`]); its folders are made one level at a
//! time where nothing is yet ([`make_dirs`]).

use anyhow::{bail, Context, Result};
use std::path::{Component, Path, PathBuf};

/// Components deeper than this are refused (no torrent needs them).
pub const MAX_DEPTH: usize = 32;
/// Longest component in UTF-16 units (NTFS allows 255).
pub const MAX_COMPONENT: usize = 255;

const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];

fn is_device_name(c: &str) -> bool {
    // the part before the first dot decides (`CON.txt`, `com1.mkv` are devices too),
    // and trailing spaces there are ignored by Windows
    let stem = c.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return true;
    }
    let digits = ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '¹', '²', '³'];
    for p in ["COM", "LPT"] {
        if let Some(rest) = stem.strip_prefix(p) {
            let mut cs = rest.chars();
            if matches!((cs.next(), cs.next()), (Some(d), None) if digits.contains(&d)) {
                return true;
            }
        }
    }
    false
}

/// One file or folder name: never a path, a drive, a device, a stream or a
/// name Windows would open as something else.
pub fn check_component(c: &str) -> Result<()> {
    if c.is_empty() {
        bail!("空的名稱");
    }
    if c == "." || c == ".." {
        bail!("名稱「{c}」會指到別的資料夾");
    }
    if let Some(bad) = c.chars().find(|ch| matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (*ch as u32) < 0x20 || *ch == '\u{7f}') {
        bail!("名稱裡有 Windows 不允許的字元（{}）", bad.escape_default());
    }
    if c.ends_with(' ') || c.ends_with('.') {
        bail!("名稱結尾是空白或句點（Windows 會改名打開）");
    }
    if is_device_name(c) {
        bail!("名稱「{c}」是 Windows 的裝置名稱");
    }
    if c.encode_utf16().count() > MAX_COMPONENT {
        bail!("名稱太長");
    }
    Ok(())
}

/// A relative path given as components (a torrent's file name).
pub fn check_components<S: AsRef<str>>(parts: &[S]) -> Result<()> {
    if parts.is_empty() {
        bail!("沒有檔名");
    }
    if parts.len() > MAX_DEPTH {
        bail!("資料夾太深");
    }
    for p in parts {
        check_component(p.as_ref())?;
    }
    Ok(())
}

/// `rel` ("a/b.mkv", `/`- or `\`-separated, as stored) joined under `root`,
/// after every component was checked. Lexically inside `root` by construction.
pub fn join_checked(root: &Path, rel: &str) -> Result<PathBuf> {
    let parts: Vec<&str> = rel.split(['/', '\\']).collect();
    check_components(&parts).with_context(|| format!("檔名不安全：{rel}"))?;
    let mut p = root.to_path_buf();
    for c in parts {
        p.push(c);
    }
    // belt and braces: what `push` made has no root, prefix or parent part beyond `root`
    let tail = p.strip_prefix(root).context("檔名跑到快取資料夾外")?;
    if !tail.components().all(|c| matches!(c, Component::Normal(_))) {
        bail!("檔名跑到快取資料夾外：{rel}");
    }
    Ok(p)
}

/// A reparse point (junction, symlink, mount point) or a plain symlink.
pub fn is_reparse(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|md| is_reparse_md(&md))
}

/// `target` is `root` or lexically under it (no prefix, root or `..` part).
pub fn inside(root: &Path, target: &Path) -> Result<()> {
    let tail = target.strip_prefix(root).with_context(|| format!("{} 不在 {} 裡", target.display(), root.display()))?;
    if !tail.components().all(|c| matches!(c, Component::Normal(_))) {
        bail!("{} 不在 {} 裡", target.display(), root.display());
    }
    Ok(())
}

/// How many names (hard links) a file has. Opened for its attributes only,
/// without following a link.
#[cfg(windows)]
pub fn link_count(p: &Path) -> std::io::Result<u32> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    let f = std::fs::OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).open(p)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid handle owned by `f` and a properly sized out struct
    if unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks)
}

#[cfg(not(windows))]
pub fn link_count(p: &Path) -> std::io::Result<u32> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::symlink_metadata(p)?.nlink() as u32)
}

fn is_reparse_md(md: &std::fs::Metadata) -> bool {
    if md.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Review R3-04 (fix 3): every folder from the disk's root down to `p`, and
/// `p` itself if it is there, is a real folder — none is a junction, symlink,
/// mount point or other reparse point (an AppData or data folder moved
/// elsewhere through a junction is refused, not followed). Checked one level
/// at a time without following anything; the levels that do not exist yet
/// are fine (they are made by [`make_dirs`]). Returns how many levels exist.
pub fn check_ancestors(p: &Path) -> Result<usize> {
    let abs = std::path::absolute(p).with_context(|| format!("看不懂路徑 {}", p.display()))?;
    let mut cur = PathBuf::new();
    let mut existing = 0;
    for c in abs.components() {
        cur.push(c);
        if matches!(c, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        if !matches!(c, Component::Normal(_)) {
            bail!("路徑裡有 . 或 ..：{}", p.display());
        }
        match std::fs::symlink_metadata(&cur) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(existing),
            Err(e) => return Err(anyhow::Error::new(e).context(format!("讀不了 {}", cur.display()))),
            Ok(md) if is_reparse_md(&md) => {
                bail!("快取的路徑上有連結（junction、symlink 或重解析點），整個快取都不使用：{}。請把快取或資料夾移回原位", cur.display())
            }
            Ok(md) if !md.is_dir() => bail!("快取的路徑上有一個不是資料夾的東西：{}", cur.display()),
            Ok(_) => existing += 1,
        }
    }
    Ok(existing)
}

/// Make the folder `p` (and the missing levels above it) after
/// [`check_ancestors`]: each missing level is made only where nothing is
/// (`create_dir`, never `create_dir_all`): something that appears there
/// meanwhile is checked like the rest and never followed (R3-04).
pub fn make_dirs(p: &Path) -> Result<()> {
    check_ancestors(p)?;
    let abs = std::path::absolute(p)?;
    let mut cur = PathBuf::new();
    for c in abs.components() {
        cur.push(c);
        if !matches!(c, Component::Normal(_)) {
            continue;
        }
        match std::fs::create_dir(&cur) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match std::fs::symlink_metadata(&cur) {
                Ok(md) if md.is_dir() && !is_reparse_md(&md) => {}
                _ => bail!("快取的路徑上有連結或不是資料夾的東西，不使用：{}", cur.display()),
            },
            Err(e) => return Err(anyhow::Error::new(e).context(format!("建立 {}", cur.display()))),
        }
    }
    Ok(())
}

/// Review H04 (phase 2A fix 2, owner 2026-11-28): the cache is used only if
/// the cache root and every level below it hold no link of any kind — no
/// junction, symlink or other reparse point, and no file with a second name
/// (a hard link). Fix 3 (R3-04): nor any level above it, from the disk's
/// root ([`check_ancestors`]). One found: nothing in the cache is used, the
/// owner is told where it is. A root that does not exist yet is fine (it is
/// made fresh, [`make_dirs`]). Nothing a torrent names can make a link (its
/// names are checked, link entries refused), so a link here was put there by
/// something else.
pub fn check_tree(root: &Path) -> Result<()> {
    check_tree_files(root, |_, _| {})
}

/// Observe file metadata during the same full check. Discard all observations
/// on error, even if the requested files were visited before the bad entry.
pub(crate) fn check_tree_files(root: &Path, mut file: impl FnMut(&Path, std::fs::Metadata)) -> Result<()> {
    check_ancestors(root)?;
    fn walk(dir: &Path, depth: usize, file: &mut impl FnMut(&Path, std::fs::Metadata)) -> Result<()> {
        if depth > MAX_DEPTH + 2 {
            bail!("快取資料夾太深：{}", dir.display());
        }
        for e in std::fs::read_dir(dir).with_context(|| format!("讀不了快取資料夾 {}", dir.display()))? {
            let p = e?.path();
            if is_reparse(&p) {
                bail!("快取裡有連結（junction、symlink 或重解析點），整個快取都不使用：{}。請把它移走", p.display());
            }
            let md = std::fs::symlink_metadata(&p)?;
            if md.is_dir() {
                walk(&p, depth + 1, file)?;
            } else {
                let n = link_count(&p).with_context(|| format!("讀不了 {}", p.display()))?;
                if n > 1 {
                    bail!("快取裡的檔案有硬連結（同一個檔案還有 {} 個別的名字），整個快取都不使用：{}。請把它移走", n - 1, p.display());
                }
                if md.is_file() {
                    file(&p, md);
                }
            }
        }
        Ok(())
    }
    if std::fs::symlink_metadata(root).is_err() {
        return Ok(());
    }
    if is_reparse(root) {
        bail!("快取資料夾本身是連結（junction／symlink），不使用：{}", root.display());
    }
    walk(root, 0, &mut file)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn names_windows_would_open_elsewhere_are_refused() {
        for bad in [
            "",
            ".",
            "..",
            "C:",
            "C:evil.mkv",
            "a:stream",
            "a/b",
            r"a\b",
            "CON",
            "con.txt",
            "Com1.mkv",
            "LPT9",
            "NUL .mkv",
            "aux",
            "COM¹",
            "x.",
            "x ",
            "a\u{0}b",
            "a\nb",
            "a*b",
            "a?b",
            "a|b",
            "a\"b",
            "a<b",
            "a>b",
            "CONIN$",
        ] {
            assert!(check_component(bad).is_err(), "{bad:?} must be refused");
        }
        for ok in ["[G] Show - 05 [1080p].mkv", "tears_of_steel_1080p.webm", ".pad", "123", "第 5 話.mp4", "COM10.mkv", "console.mkv", "CONx", "a.b.c"] {
            check_component(ok).unwrap_or_else(|e| panic!("{ok:?}: {e:#}"));
        }
        assert!(check_component(&"a".repeat(256)).is_err());
        assert!(check_components::<&str>(&[]).is_err());
        assert!(check_components(&vec!["a"; MAX_DEPTH + 1]).is_err());
    }

    #[test]
    fn a_checked_join_stays_under_the_root() {
        let root = Path::new(r"C:\cache\0123");
        assert_eq!(join_checked(root, "S/ep05.mkv").unwrap(), root.join("S").join("ep05.mkv"));
        for bad in ["C:evil.mkv", r"\\?\C:\x", "/abs.mkv", r"\abs.mkv", "../x", "a/../../x", "a//b", "D:/x"] {
            assert!(join_checked(root, bad).is_err(), "{bad:?}");
        }
    }

    /// A junction (no admin rights needed) from `link` to `to`.
    pub(crate) fn junction(link: &Path, to: &Path) -> bool {
        #[cfg(windows)]
        return std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(to).stdout(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
        #[cfg(not(windows))]
        return std::os::unix::fs::symlink(to, link).is_ok();
    }

    /// H04 (fix 2): any link anywhere in the cache — the root, a folder deep
    /// below it, a file with a second name — stops the cache from being used.
    #[test]
    fn h04_a_link_anywhere_in_the_cache_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("cache");
        let deep = root.join("0123").join("Show").join("Extras");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("a.mkv"), b"x").unwrap();
        std::fs::write(root.join("0123.torrent"), b"d").unwrap();
        check_tree(&root).unwrap();
        check_tree(&tmp.path().join("not-yet")).unwrap();
        assert!(inside(&root, &deep.join("a.mkv")).is_ok());
        assert!(inside(&root, &tmp.path().join("other")).is_err());
        assert!(inside(&root, &root.join("..").join("x")).is_err());
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("owner.txt"), b"mine").unwrap();
        // a junction three levels down
        let link = deep.join("link");
        assert!(junction(&link, &outside));
        assert!(is_reparse(&link));
        let e = check_tree(&root).unwrap_err().to_string();
        assert!(e.contains("連結") && e.contains("link"), "{e}");
        std::fs::remove_dir(&link).unwrap();
        check_tree(&root).unwrap();
        // the cache root itself
        let other_root = tmp.path().join("cache2");
        assert!(junction(&other_root, &outside));
        assert!(check_tree(&other_root).is_err());
        std::fs::remove_dir(&other_root).unwrap();
        // a hard link: a file in the cache that is also a file outside it
        let hard = deep.join("ep01.mkv");
        std::fs::hard_link(outside.join("owner.txt"), &hard).unwrap();
        assert_eq!(link_count(&hard).unwrap(), 2);
        let e = check_tree(&root).unwrap_err().to_string();
        assert!(e.contains("硬連結"), "{e}");
        std::fs::remove_file(&hard).unwrap();
        check_tree(&root).unwrap();
    }

    /// R3-04 (fix 3): a junction anywhere above the cache root — the data
    /// folder or AppData moved elsewhere — stops the cache too: nothing is
    /// made, nothing is opened or removed through it.
    #[test]
    fn r3_04_a_link_above_the_cache_root_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(real.join("data").join("bt-cache").join("0123")).unwrap();
        let link = tmp.path().join("moved");
        assert!(junction(&link, &real));
        let root = link.join("data").join("bt-cache");
        assert!(check_ancestors(&root).is_err());
        let e = check_tree(&root).unwrap_err().to_string();
        assert!(e.contains("連結") && e.contains("moved"), "{e}");
        assert!(make_dirs(&root.join("new")).is_err());
        assert!(make_dirs(&link.join("other")).is_err());
        assert!(!real.join("data").join("bt-cache").join("new").exists() && !real.join("other").exists(), "nothing made through the link");
        // the same tree without the link is fine, and a missing tail is made level by level
        check_tree(&real.join("data").join("bt-cache")).unwrap();
        let fresh = real.join("data").join("bt-cache").join("a").join("b");
        assert_eq!(check_ancestors(&fresh).unwrap(), check_ancestors(&real.join("data").join("bt-cache")).unwrap());
        make_dirs(&fresh).unwrap();
        assert!(fresh.is_dir());
        make_dirs(&fresh).unwrap();
        // a file where a folder should be
        std::fs::write(real.join("file"), b"x").unwrap();
        assert!(make_dirs(&real.join("file").join("sub")).is_err());
    }
}
