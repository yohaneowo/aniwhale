//! One app at a time (owner 2026-11-28, phase 2A fix 2 and fix 3).
//!
//! The app takes a named Windows mutex before it opens anything. Fix 3
//! (review R3-01): the mutex is in the `Global\` namespace and named after
//! the Windows user (`…single-instance.<SID>`), so it is one per user across
//! every logon session (fast user switching, a remote desktop session of the
//! same user), not one per session. Only that user (and SYSTEM) may open it.
//! A second start finds it taken, brings the open window to the front (or
//! says it is open in another session) and quits, so two processes never
//! share the database, the cache, BT or the Trakt token.
//!
//! Versions before this one do not know that mutex. Fix 2's version holds
//! the per-session one ([`LEGACY_LOCK`]), which this version takes too; any
//! older version is found by its window: the title `anime-desktop` in a
//! program whose version resource says it is anime-desktop (`ProductName`,
//! whatever the file is called — R3-01), or whose file name starts with
//! anime-desktop. Either stops the start before the database is touched.
//! (And the database of a test version is never upgraded, only moved aside,
//! which Windows refuses while a test version has it open: `anime_core::db`.)
//!
//! The installer and the uninstaller (`src-tauri/nsis/installer.nsi`) take
//! the same two mutexes before they change any file and keep them until the
//! files are in place: while an app runs they wait or stop (they never close
//! it), and while they run no app starts. Next to them they hold
//! [`installer_mark_name`], so a start that finds the lock taken says an
//! install runs ([`INSTALLER_RUNNING`]).

/// The fix 2 mutex (one per logon session), taken too so that version
/// stays out while this one runs.
pub const LEGACY_LOCK: &str = r"Local\com.yohaneowo.anime-desktop.single-instance";
/// The main window's title (tauri.conf.json), and the program's product name.
pub const WINDOW_TITLE: &str = "anime-desktop";

/// The mutex of this Windows user (`sid` as `S-1-5-…`).
pub fn app_lock_name(sid: &str) -> String {
    format!(r"Global\com.yohaneowo.anime-desktop.single-instance.{sid}")
}

/// What the installer and the uninstaller hold next to this user's lock while they run.
pub fn installer_mark_name(sid: &str) -> String {
    format!(r"Global\com.yohaneowo.anime-desktop.installer.{sid}")
}

/// What a start says while the installer or the uninstaller holds the app's lock.
pub const INSTALLER_RUNNING: &str = "anime-desktop 正在安裝、更新或解除安裝。\n\n等安裝程式結束再打開 app（什麼都沒改）。";

/// Held for the life of the process (the OS lets go when the process ends,
/// a crash included); closed when dropped.
pub struct Lock(isize);

#[cfg(windows)]
impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: our own mutex handle, closed once
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0 as windows_sys::Win32::Foundation::HANDLE) };
    }
}

/// Another app window: its process and program file name.
#[derive(Debug, Clone, PartialEq)]
pub struct OtherApp {
    pub pid: u32,
    pub exe: String,
    window: isize,
}

/// A window that is an anime-desktop window (any version): the main
/// window's title, in a program that says it is anime-desktop (its version
/// resource, kept when the file is renamed) or is named anime-desktop… (the
/// desktop copies are named like 「anime-desktop（phase2a）.exe」).
pub fn is_app_window(title: &str, exe_name: &str, product: Option<&str>) -> bool {
    title == WINDOW_TITLE && (product.is_some_and(|p| p.trim().eq_ignore_ascii_case(WINDOW_TITLE)) || exe_name.to_lowercase().starts_with("anime-desktop"))
}

/// What a start says when another app window is open (none: go on).
pub fn refusal(others: &[OtherApp]) -> Option<String> {
    let o = others.first()?;
    Some(format!("另一個 anime-desktop 還開著（{}，程序 {}），可能是舊版。\n\n一次只能開一個 app：請先關掉它，再開這一版（這次沒有打開資料庫，什麼都沒改）。", o.exe, o.pid))
}

/// What a start says when this version runs in another logon session of the same user.
pub const IN_ANOTHER_SESSION: &str = "anime-desktop 已經在這個 Windows 使用者的另一個登入工作階段開著。\n\n一次只能開一個 app：請到那個工作階段使用它，或先把它關掉。";
/// What a start says when fix 2's version runs in this session.
pub const OLDER_RUNNING: &str = "舊版的 anime-desktop 還開著。\n\n一次只能開一個 app：請先關掉它，再開這一版（這次沒有打開資料庫，什麼都沒改）。";

#[cfg(windows)]
mod os {
    use super::{is_app_window, Lock, OtherApp};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM};
    use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsIconic, MessageBoxW, SetForegroundWindow, ShowWindow, MB_ICONWARNING, SW_RESTORE,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn from_wide(p: *const u16) -> String {
        // SAFETY: a NUL-terminated string from the OS
        unsafe {
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        }
    }

    /// The SID of the user this process runs as (`S-1-5-21-…`).
    pub fn user_sid() -> std::io::Result<String> {
        // SAFETY: plain Win32 calls; every handle and buffer is released below
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
            let mut buf = vec![0u8; len as usize];
            let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) != 0;
            CloseHandle(token);
            if !ok {
                return Err(std::io::Error::last_os_error());
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut s: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let out = from_wide(s);
            LocalFree(s.cast());
            Ok(out)
        }
    }

    /// The named mutex, or `None` when another process holds it. `owner`:
    /// only this SID (and SYSTEM) may open it. A mutex of that name another
    /// user made first (no access) is an error: the start cannot tell.
    pub fn acquire_for(name: &str, owner: Option<&str>) -> std::io::Result<Option<Lock>> {
        let n = wide(name);
        // SAFETY: a NUL-terminated name; the security descriptor lives until CreateMutexW returned
        unsafe {
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            if let Some(sid) = owner {
                let sddl = wide(&format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)"));
                if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
            let h = CreateMutexW(if sd.is_null() { std::ptr::null() } else { &sa }, 0, n.as_ptr());
            let last = GetLastError();
            if !sd.is_null() {
                LocalFree(sd);
            }
            if h.is_null() {
                if last == ERROR_ACCESS_DENIED {
                    return Err(std::io::Error::other(format!("另一個 Windows 使用者佔用了這個 app 的鎖（{name}），沒辦法確定 app 有沒有在別處開著")));
                }
                return Err(std::io::Error::from_raw_os_error(last as i32));
            }
            if last == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                return Ok(None);
            }
            Ok(Some(Lock(h as isize)))
        }
    }

    /// [`acquire_for`] without an owner (tests, the legacy name).
    pub fn acquire(name: &str) -> std::io::Result<Option<Lock>> {
        acquire_for(name, None)
    }

    /// Does a mutex of that name exist (someone holds it)? Only looked at.
    pub fn exists(name: &str) -> bool {
        use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
        use windows_sys::Win32::System::Threading::OpenMutexW;
        let n = wide(name);
        // SAFETY: a NUL-terminated name; the handle is closed at once
        unsafe {
            let h = OpenMutexW(SYNCHRONIZE, 0, n.as_ptr());
            if h.is_null() {
                return false;
            }
            CloseHandle(h);
            true
        }
    }

    /// Does the installer or the uninstaller run (it holds its mark)?
    pub fn installing() -> bool {
        user_sid().is_ok_and(|sid| exists(&super::installer_mark_name(&sid)))
    }

    fn exe_path(pid: u32) -> Option<String> {
        // SAFETY: plain calls; the handle is closed below
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(h);
            ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
        }
    }

    /// The `ProductName` of a program's version resource (kept when the file is renamed).
    pub fn product_name(path: &str) -> Option<String> {
        let p = wide(path);
        // SAFETY: buffers sized by the OS; VerQueryValueW points into `data`
        unsafe {
            let size = GetFileVersionInfoSizeW(p.as_ptr(), std::ptr::null_mut());
            if size == 0 {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            if GetFileVersionInfoW(p.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
                return None;
            }
            let mut tr: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut n = 0u32;
            let mut langs = vec![];
            if VerQueryValueW(data.as_ptr().cast(), wide(r"\VarFileInfo\Translation").as_ptr(), &mut tr, &mut n) != 0 && n >= 4 {
                let pairs = std::slice::from_raw_parts(tr as *const u16, (n / 2) as usize);
                for c in pairs.chunks(2) {
                    langs.push(format!("{:04x}{:04x}", c[0], c[1]));
                }
            }
            langs.push("040904b0".into());
            for l in langs {
                let mut v: *mut core::ffi::c_void = std::ptr::null_mut();
                let mut vn = 0u32;
                if VerQueryValueW(data.as_ptr().cast(), wide(&format!(r"\StringFileInfo\{l}\ProductName")).as_ptr(), &mut v, &mut vn) != 0 && vn > 0 {
                    return Some(from_wide(v as *const u16));
                }
            }
            None
        }
    }

    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: `out` is the Vec passed by `others` for the length of EnumWindows
        let out = unsafe { &mut *(out as *mut Vec<(isize, String, u32)>) };
        let mut buf = [0u16; 64];
        // SAFETY: a valid window handle from EnumWindows and a sized buffer
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if n > 0 {
            let mut pid = 0u32;
            // SAFETY: as above
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            out.push((hwnd as isize, String::from_utf16_lossy(&buf[..n as usize]), pid));
        }
        1
    }

    /// App windows of other processes (any version).
    pub fn others() -> Vec<OtherApp> {
        let mut all: Vec<(isize, String, u32)> = vec![];
        // SAFETY: the callback only writes into `all`, which outlives the call
        unsafe { EnumWindows(Some(each), &mut all as *mut _ as LPARAM) };
        // SAFETY: no arguments
        let me = unsafe { GetCurrentProcessId() };
        all.into_iter()
            .filter(|(_, title, pid)| *pid != me && title == super::WINDOW_TITLE)
            .filter_map(|(w, title, pid)| {
                let path = exe_path(pid)?;
                let exe = path.rsplit(['\\', '/']).next().unwrap_or("").to_string();
                is_app_window(&title, &exe, product_name(&path).as_deref()).then_some(OtherApp { pid, exe, window: w })
            })
            .collect()
    }

    /// Bring a window to the front (restored if minimized).
    pub fn focus(o: &OtherApp) {
        let h = o.window as HWND;
        // SAFETY: a window handle from EnumWindows; a stale one is ignored by Windows
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            SetForegroundWindow(h);
        }
    }

    /// Programs other than this one running from `dir` or a folder in it
    /// (an update replaces those files: the bundled mpv still open, R-U1),
    /// as their full paths.
    pub fn running_from(dir: &std::path::Path) -> Vec<String> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
        let mut found = vec![];
        // SAFETY: a process snapshot, walked with a sized entry and closed below
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return found;
            }
            let me = GetCurrentProcessId();
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                if e.th32ProcessID != me {
                    if let Some(p) = exe_path(e.th32ProcessID) {
                        if super::is_under(&p, dir) {
                            found.push(p);
                        }
                    }
                }
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        found
    }

    pub fn message(text: &str) {
        let (t, c) = (wide(text), wide("anime-desktop"));
        // SAFETY: NUL-terminated strings, no owner window
        unsafe { MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), MB_ICONWARNING) };
    }
}

#[cfg(all(windows, test))]
pub use os::exists;
#[cfg(windows)]
pub use os::{acquire, acquire_for, focus, installing, message, others, running_from, user_sid};

/// Is the program `path` in `dir` or a folder in it (Windows paths: any
/// case, either slash)?
pub fn is_under(path: &str, dir: &std::path::Path) -> bool {
    let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let (p, d) = (norm(path), norm(&dir.to_string_lossy()));
    !d.is_empty() && p.len() > d.len() && p.starts_with(&d) && p[d.len()..].starts_with('\\')
}

#[cfg(all(windows, test))]
use os::product_name;

/// The locks a start holds: this user's, and fix 2's per-session one.
#[cfg(windows)]
pub struct AppLocks(#[allow(dead_code)] Lock, #[allow(dead_code)] Lock);

/// Why a start does not go on.
#[cfg(windows)]
pub enum Taken {
    /// this version runs already (this session: its window is focused)
    Running,
    /// fix 2's version runs in this session
    Older,
}

/// Take this user's lock (every session), then fix 2's per-session one.
#[cfg(windows)]
pub fn acquire_app() -> std::io::Result<Result<AppLocks, Taken>> {
    let sid = user_sid()?;
    let Some(mine) = acquire_for(&app_lock_name(&sid), Some(&sid))? else { return Ok(Err(Taken::Running)) };
    let Some(legacy) = acquire(LEGACY_LOCK)? else { return Ok(Err(Taken::Older)) };
    Ok(Ok(AppLocks(mine, legacy)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name() -> String {
        format!(r"Local\anime-desktop-test-{}", std::process::id())
    }

    /// The helper process of the next tests: hold the mutex named in the
    /// environment until stdin closes.
    #[test]
    #[ignore = "a helper started by h01_a_second_start_finds_the_app_running"]
    fn hold_the_lock_for_the_parent() {
        let Ok(name) = std::env::var("ANIME_DESKTOP_TEST_LOCK") else { return };
        let _l = acquire(&name).unwrap().expect("free");
        println!("HELD");
        let mut s = String::new();
        let _ = std::io::stdin().read_line(&mut s);
    }

    fn helper_holding(n: &str) -> std::process::Child {
        use std::io::BufRead;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "single::tests::hold_the_lock_for_the_parent", "--ignored", "--nocapture", "--test-threads=1"])
            .env("ANIME_DESKTOP_TEST_LOCK", n)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("HELD") {
            line.clear();
            assert!(out.read_line(&mut line).unwrap() > 0, "the helper did not start");
        }
        child
    }

    /// H01 (fix 2): one app at a time. While another process holds the
    /// app's mutex, a start gets nothing (it focuses that window and quits);
    /// once that process is gone the mutex is free again, a crash included.
    #[test]
    fn h01_a_second_start_finds_the_app_running() {
        use std::io::Write;
        let n = name();
        let mut child = helper_holding(&n);
        assert!(acquire(&n).unwrap().is_none(), "another process has the app open: this start must not go on");
        // the other process ends (here: killed, like a crash; our own child, by its handle)
        child.stdin.take().unwrap().write_all(b"\n").unwrap();
        let _ = child.kill();
        let _ = child.wait();
        let l = acquire(&n).unwrap();
        assert!(l.is_some(), "free again once that process is gone");
        // within one process the second take is refused too
        assert!(acquire(&n).unwrap().is_none());
    }

    /// R3-01 (fix 3): the app's lock is this Windows user's, in the global
    /// namespace every logon session shares (a per-session `Local\` lock is
    /// invisible to the user's other sessions), and only this user may open
    /// it. While the app holds it, another process of the user that looks
    /// for it in `Global\` finds it; fix 2's per-session lock is held too.
    #[test]
    fn r3_01_the_lock_is_the_users_in_every_session() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
        use windows_sys::Win32::System::Threading::OpenMutexW;
        let sid = user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
        let name = app_lock_name(&sid);
        assert!(name.starts_with(r"Global\") && name.ends_with(&sid), "{name}");
        let open = |n: &str| -> bool {
            let w: Vec<u16> = n.encode_utf16().chain([0]).collect();
            // SAFETY: a NUL-terminated name; the handle is closed at once
            unsafe {
                let h = OpenMutexW(SYNCHRONIZE, 0, w.as_ptr());
                let found = !h.is_null();
                if found {
                    CloseHandle(h);
                }
                found
            }
        };
        // (a name of its own, so a real app of this user running meanwhile is not disturbed)
        let test_name = format!("{name}.test-{}", std::process::id());
        let held = acquire_for(&test_name, Some(&sid)).unwrap().expect("free");
        assert!(open(&test_name), "found in the global namespace, where every session of the user looks");
        assert!(acquire_for(&test_name, Some(&sid)).unwrap().is_none(), "a second start cannot take it");
        drop(held);
        assert!(!open(&test_name), "gone with its holder");
        // another process of the user holds it (the app in another session): this start does not go on
        let mut child = helper_holding(&test_name);
        assert!(acquire_for(&test_name, Some(&sid)).unwrap().is_none());
        let _ = child.kill();
        let _ = child.wait();
        assert!(acquire_for(&test_name, Some(&sid)).unwrap().is_some(), "free again once that process is gone");
        // the app's own: both names
        let src = include_str!("single.rs");
        assert!(src.contains(r#"format!(r"Global\com.yohaneowo.anime-desktop.single-instance.{sid}")"#));
        let main = include_str!("main.rs");
        assert!(main.contains("single::acquire_app()"), "the app takes this user's lock at start");
    }

    /// H05 / R3-01: an older version (which does not know this mutex) is
    /// found by its window — by its program's product name too, so a
    /// renamed copy is found — and the start stops before the database is
    /// touched.
    #[test]
    fn r3_01_an_older_version_still_open_is_found_whatever_its_file_is_called() {
        assert!(is_app_window("anime-desktop", "anime-desktop（round8）.exe", None));
        assert!(is_app_window("anime-desktop", "Anime-Desktop.exe", None));
        assert!(is_app_window("anime-desktop", "old-test-build.exe", Some("anime-desktop")), "renamed, but it says it is anime-desktop");
        assert!(!is_app_window("anime-desktop", "old-test-build.exe", None));
        assert!(!is_app_window("anime-desktop", "explorer.exe", Some("Microsoft® Windows® Operating System")), "a folder named anime-desktop is not the app");
        assert!(!is_app_window("anime-desktop - 記事本", "anime-desktop.exe", Some("anime-desktop")));
        let o = OtherApp { pid: 42, exe: "anime-desktop（phase2a）.exe".into(), window: 0 };
        let r = refusal(&[o]).unwrap();
        assert!(r.contains("anime-desktop（phase2a）.exe") && r.contains("沒有打開資料庫"), "{r}");
        assert!(refusal(&[]).is_none());
        // the product name comes from the program's version resource (this
        // test binary carries the app's: tauri-build embeds it)
        let me = std::env::current_exe().unwrap();
        let renamed = std::env::temp_dir().join(format!("renamed-old-build-{}.exe", std::process::id()));
        std::fs::copy(&me, &renamed).unwrap();
        assert_eq!(product_name(&renamed.to_string_lossy()).as_deref(), Some("anime-desktop"), "kept by a renamed copy");
        let _ = std::fs::remove_file(&renamed);
        // this test process has no app window: nothing found for it
        assert!(others().iter().all(|o| o.pid != std::process::id()));
    }
}
