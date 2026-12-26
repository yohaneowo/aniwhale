//! Phase 3 OSC fix 2 (review round 2, 2026-11-29): the two High findings.
//!
//! * H1 — a play's end could fall between the bar worker's check of the
//!   closed flag and its wait: the one wake-up was lost and the worker (with
//!   its `AppState`) stayed for good, one per play that ended so. Now the
//!   closed flag lives under the queue's own mutex, the worker checks and
//!   waits in one step, the follower closes the bar before the play's end
//!   and waits for the worker to be gone after it; every app counts its
//!   live workers.
//! * H2 — `tools/build.ps1` removed whatever `mpv-config\` was in `-Out`
//!   before copying, the source tree's own folder included when `-Out`
//!   pointed at `src-tauri`. Now an output folder overlapping the source
//!   tree is refused before anything is built, the copy is prepared in a new
//!   folder of the run's own, and an `mpv-config\` already in `-Out` is
//!   replaced only when it is this script's own untouched output.
//!
//! With the stand-in mpv of `crate::testkit`; nothing leaves the machine.

use crate::osc::{self, Admitted, Queue, Request};
use crate::osc_tests::{app, bar, play};
use crate::plays;
use crate::testkit::{self, wait};
use anime_core::gate;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

// ------------------------------------------------------------ H1

/// A closed queue takes nothing more and forgets what waited; the flag is
/// the queue's own, under its lock.
#[test]
fn h1_a_closed_queue_takes_nothing_and_forgets_what_waited() {
    let t = Instant::now();
    let mut q = Queue::new(t);
    assert_eq!(q.push(Request::Ready, t), Admitted::Queued);
    assert_eq!(q.push(Request::Next, t), Admitted::Queued);
    assert_eq!(q.push(Request::Mini, t), Admitted::Queued);
    assert_eq!(q.len(), 3);
    assert!(!q.closed);
    q.close();
    assert!(q.closed);
    assert_eq!(q.len(), 0, "what waited is forgotten with the play");
    assert_eq!(q.pop(), None);
    assert_eq!(q.push(Request::Ready, t), Admitted::Ignored, "nothing is taken after the close");
    assert_eq!(q.len(), 0);
}

/// The order review 2 pinned: the worker has seen the queue empty and the
/// play not over, and is about to wait, when the play ends. Its worker must
/// still end (the old code's notification went out before the wait and was
/// lost; the worker stayed with its `AppState`).
#[test]
fn h1_a_close_as_the_worker_is_about_to_wait_is_not_missed() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    const ID: u64 = 4_242_000;
    let (tx, rx) = mpsc::channel::<u64>();
    let released = Arc::new(AtomicBool::new(false));
    let r = released.clone();
    // every time this play's worker is about to wait it says so and stands
    // there (the queue's lock in hand, as the worker always has it at this
    // point) until the test lets it go
    st.bar_workers.before_wait(move |id| {
        if id != ID {
            return;
        }
        let _ = tx.send(id);
        while !r.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let b = osc::Bar::new(&st, ID);
    rx.recv_timeout(Duration::from_secs(5)).expect("the worker is about to wait");
    assert_eq!(st.bar_workers.live(), 1);
    // the play ends now, on the follower's thread (a close that takes the
    // queue's lock waits here for the worker to reach its wait)
    let ender = std::thread::spawn(move || drop(b));
    std::thread::sleep(Duration::from_millis(300));
    // only now does the worker go on to its wait
    released.store(true, Ordering::SeqCst);
    ender.join().unwrap();
    let t = Instant::now();
    while st.bar_workers.live() != 0 && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(st.bar_workers.live(), 0, "the worker did not end: the close fell between its check and its wait, and the wake-up was lost");
}

/// Plays one after the other, each ending at the very moment its worker is
/// about to wait: no worker is left behind, so their number never grows.
#[test]
fn h1_plays_one_after_another_leave_no_worker_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (_w, file_a, path_a, _key) = crate::danmaku_recheck_tests::local_episode(&db, &lib, 1);
    // every worker of this app stands before its wait until let go, so the
    // play's end is made to come exactly then
    let (tx, rx) = mpsc::channel::<u64>();
    let released = Arc::new(AtomicU64::new(0));
    let r = released.clone();
    st.bar_workers.before_wait(move |id| {
        let _ = tx.send(id);
        while r.load(Ordering::SeqCst) < id {
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let mut last = 0;
    for round in 1..=5 {
        play(&st, &db, file_a);
        let mpv = testkit::mpv_for(&path_a.to_string_lossy());
        let id = loop {
            let id = rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("round {round}: the play's worker is about to wait"));
            if id > last {
                break id;
            }
        };
        last = id;
        assert_eq!(st.bar_workers.live(), 1, "round {round}: this play's worker alone, the earlier ones gone");
        // mpv quits now: the follower closes the bar while the worker stands before its wait
        mpv.say(r#"{"event":"end-file","reason":"quit","playlist_entry_id":1}"#);
        std::thread::sleep(Duration::from_millis(300));
        released.store(id, Ordering::SeqCst);
        wait(&format!("round {round}: the play ends"), 20.0, || st.plays.all().is_empty());
        wait(&format!("round {round}: the worker is gone"), 5.0, || st.bar_workers.live() == 0);
    }
    assert_eq!(st.bar_workers.live(), 0, "five plays, no worker left");
    plays::end_all_at_exit(&st);
}

/// The follower's confirmation: an idle worker is gone at once; one in the
/// middle of a slow request is not gone within a short wait (the follower
/// says so and goes on), and still ends once its request is done.
#[test]
fn h1_the_end_of_a_bar_confirms_its_worker_is_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let (st, _events) = app(tmp.path());
    let b = osc::Bar::new(&st, 5_000_001);
    wait("the worker runs", 5.0, || st.bar_workers.live() == 1);
    let t = Instant::now();
    assert!(b.end(Duration::from_secs(5)), "an idle worker is gone at once");
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert_eq!(st.bar_workers.live(), 0);
    // a play, and a second bar of it whose request waits for the media
    // admission the test holds (up to 5 s)
    let db = st.db().unwrap();
    let lib = tmp.path().join("lib");
    let (_w, file_a, path_a, _key) = crate::danmaku_recheck_tests::local_episode(&db, &lib, 1);
    play(&st, &db, file_a);
    let mpv = testkit::mpv_for(&path_a.to_string_lossy());
    wait("the danmaku lookup is over", 10.0, || st.now.lock().unwrap().as_ref().is_some_and(|n| n.danmaku != "loading"));
    let id = st.now.lock().unwrap().as_ref().unwrap().id;
    let hold = gate::admit_media(&db, Duration::from_secs(5)).unwrap();
    let b = osc::Bar::new(&st, id);
    wait("both workers run", 5.0, || st.bar_workers.live() == 2);
    let rx = st.bar_workers.next_episode_admission();
    assert_eq!(b.on_message(&["aniwhale-play-episode".to_string(), "9".to_string()]), Admitted::Queued);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), id);
    let t = Instant::now();
    assert!(!b.end(Duration::from_millis(500)), "the request in hand waits for the admission: not gone yet");
    assert!(t.elapsed() >= Duration::from_millis(450) && t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    assert_eq!(st.bar_workers.live(), 2);
    drop(hold);
    // admitted, the request is refused on the video (no source), and the closed worker ends
    wait("the request is answered", 10.0, || crate::osc_tests::said(&mpv).iter().any(|t| t.contains("沒有來源")));
    wait("the worker is gone once its request is done", 5.0, || st.bar_workers.live() == 1);
    // the play's own worker goes with the play
    mpv.say(r#"{"event":"end-file","reason":"quit","playlist_entry_id":1}"#);
    wait("the play ends", 20.0, || st.plays.all().is_empty());
    wait("no worker left", 5.0, || st.bar_workers.live() == 0);
    bar(&mpv, &["aniwhale-ready"]);
    plays::end_all_at_exit(&st);
}

/// Both followers close the bar before the play's end and confirm the
/// worker gone after it; nothing drops the bar without that.
#[test]
fn h1_the_followers_close_the_bar_first_and_see_the_worker_gone_last() {
    let media = include_str!("media_cmds.rs").replace("\r\n", "\n");
    assert_eq!(media.matches("let bar = crate::osc::Bar::new(&st, a.id);").count(), 2);
    assert_eq!(media.matches("bar.close();").count(), 2, "both followers close the bar before the play ends");
    assert_eq!(media.matches("bar.end(crate::osc::WORKER_END_WAIT);").count(), 2, "and see the worker gone after");
    assert_eq!(media.matches("drop(bar);").count(), 0);
    for f in ["pub fn follow_play(", "fn follow_bt("] {
        let body = media.split(f).nth(1).unwrap().split("\n}\n").next().unwrap();
        let close = body.find("bar.close();").unwrap();
        let end_play = body.find("plays::end(&st, &a, Cause::Player(result))").unwrap();
        let confirm = body.find("bar.end(").unwrap();
        assert!(close < end_play && end_play < confirm, "{f}: close, the play's end, the confirmation — in that order");
    }
}

// ------------------------------------------------------------ H2

/// Every file under `dir` (relative path, forward slashes) with its size.
fn files_of(dir: &Path) -> BTreeMap<String, u64> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, u64>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), p.metadata().unwrap().len());
            }
        }
    }
    let mut out = BTreeMap::new();
    if dir.is_dir() {
        walk(dir, dir, &mut out);
    }
    out
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (f, t) = (e.path(), to.join(e.file_name()));
        if f.is_dir() {
            copy_tree(&f, &t);
        } else {
            std::fs::copy(&f, &t).unwrap();
        }
    }
}

static PS_RUNS: AtomicUsize = AtomicUsize::new(0);

/// `powershell` running `script` with `args`, its output in a file of `dir`
/// (none of this process's pipes is inherited: a child left behind could
/// hold one open and the wait would never end), waited for with a bound.
/// The exit code and everything it wrote; an error that stopped the script
/// comes as one `ERROR: …` line (the error record's own rendering wraps
/// long lines at the console width).
fn powershell(dir: &Path, script: &Path, args: &[&str]) -> (i32, String) {
    let out = dir.join(format!("ps-{}.out", PS_RUNS.fetch_add(1, Ordering::SeqCst)));
    let f = std::fs::File::create(&out).unwrap();
    let e = f.try_clone().unwrap();
    // a parameter name (-Out) stays bare, a value is quoted
    let quoted: Vec<String> =
        args.iter().map(|a| if a.starts_with('-') && !a.contains(['\\', '/', ' ']) { a.to_string() } else { format!("'{}'", a.replace('\'', "''")) }).collect();
    let command = format!(
        "& {{ $ErrorActionPreference = 'Stop'; try {{ & '{}' {}; if ($LASTEXITCODE) {{ exit $LASTEXITCODE }} else {{ exit 0 }} }} catch {{ Write-Output ('ERROR: ' + $_.Exception.Message); exit 1 }} }}",
        script.to_string_lossy().replace('\'', "''"),
        quoted.join(" ")
    );
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &command])
        .stdin(Stdio::null())
        .stdout(Stdio::from(f))
        .stderr(Stdio::from(e))
        .env_remove("RELEASE_REPO")
        .env_remove("UPDATE_URL")
        .env_remove("DOWNLOAD_BASE")
        .env_remove("APP_PRODUCT_NAME")
        .env_remove("MPV_DIR")
        .spawn()
        .expect("powershell starts");
    let t = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if t.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            panic!("powershell {script:?} {args:?} did not end in 120 s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = String::from_utf8_lossy(&std::fs::read(&out).unwrap()).to_string();
    (status.code().unwrap_or(-1), text)
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// `build.ps1 -Out` at the source tree (src-tauri, its mpv-config, a folder
/// inside either, the repo itself) is refused at once — before mpv is even
/// looked for, let alone anything built or copied — and the source
/// mpv-config is as it was. An ordinary folder goes through to the next
/// check.
#[test]
fn h2_an_output_folder_over_the_source_tree_is_refused_before_anything_is_built() {
    let repo = repo();
    let build = repo.join("tools").join("build.ps1");
    let source = repo.join("src-tauri").join("mpv-config");
    let before = files_of(&source);
    for f in osc::REQUIRED {
        assert!(before.contains_key(f), "{f} in the source tree before");
    }
    let tmp = tempfile::tempdir().unwrap();
    let no_mpv = tmp.path().join("no-mpv");
    std::fs::create_dir_all(&no_mpv).unwrap();
    let no_mpv = no_mpv.to_string_lossy().to_string();
    let outs: Vec<String> = vec![
        repo.join("src-tauri").to_string_lossy().to_string(),
        "src-tauri".to_string(),
        source.to_string_lossy().to_string(),
        source.join("scripts").to_string_lossy().to_string(),
        repo.join("src-tauri").join("src").to_string_lossy().to_string(),
        repo.join("crates").to_string_lossy().to_string(),
        ".".to_string(),
    ];
    for out in &outs {
        let (code, text) = powershell(tmp.path(), &build, &["-Out", out, "-MpvDir", &no_mpv]);
        assert_ne!(code, 0, "-Out {out}: refused");
        assert!(text.contains("refused, nothing was built or copied"), "-Out {out}: the refusal names itself — got:\n{text}");
        assert!(text.contains("source tree") || text.contains("the repo itself"), "-Out {out}: and says why:\n{text}");
        assert!(!text.contains("no mpv.exe"), "-Out {out}: refused before mpv is looked for:\n{text}");
        assert!(!text.contains("cargo tauri build"), "-Out {out}: nothing built:\n{text}");
        assert_eq!(files_of(&source), before, "-Out {out}: the source tree is untouched");
    }
    // an ordinary folder passes this check and reaches the next one (mpv)
    let fine = tmp.path().join("out").to_string_lossy().to_string();
    let (code, text) = powershell(tmp.path(), &build, &["-Out", &fine, "-MpvDir", &no_mpv]);
    assert_ne!(code, 0);
    assert!(text.contains(&format!("output folder {fine}")) && text.contains("no mpv.exe"), "{text}");
    assert_eq!(files_of(&source), before);
}

/// The program copy is prepared in a new folder of the run's own, checked
/// there, then put in place. An `mpv-config\` already in the output folder
/// is replaced only when it is, file for file, what an earlier run left;
/// a folder made by hand, or one with a file added, stops the copy and is
/// left as it is. An output folder overlapping the source is refused.
#[test]
fn h2_the_program_copy_is_made_in_a_new_folder_and_never_over_someone_elses() {
    let repo = repo();
    let lib = repo.join("tools").join("build-lib.ps1");
    assert!(lib.is_file(), "tools/build-lib.ps1 holds the copy step");
    let tmp = tempfile::tempdir().unwrap();
    // a source tree of the test's own: the real mpv-config, a stand-in program
    let src = tmp.path().join("src");
    let config = src.join("mpv-config");
    copy_tree(&repo.join("src-tauri").join("mpv-config"), &config);
    let exe = src.join("anime-desktop.exe");
    std::fs::write(&exe, b"exe v1").unwrap();
    let source_files = files_of(&config);
    assert!(source_files.len() >= osc::REQUIRED.len());
    let driver = tmp.path().join("copy.ps1");
    std::fs::write(
        &driver,
        r#"param([string] $OutDir, [string] $Exe, [string] $MpvConfig, [string] $Library)
$ErrorActionPreference = "Stop"
. $Library
$c = Copy-ProgramBeside -OutDir $OutDir -Exe $Exe -MpvConfig $MpvConfig -Verify { param($d) if (-not (Test-Path (Join-Path $d "mpv.conf"))) { throw "incomplete" } }
Write-Output "copied to $c"
"#,
    )
    .unwrap();
    let run = |out: &Path| powershell(tmp.path(), &driver, &[&out.to_string_lossy(), &exe.to_string_lossy(), &config.to_string_lossy(), &lib.to_string_lossy()]);
    let entries = |dir: &Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    };
    // a new output folder: the program with its folder beside it, and the manifest of what was put there
    let out1 = tmp.path().join("out1");
    let (code, text) = run(&out1);
    assert_eq!(code, 0, "{text}");
    assert_eq!(std::fs::read(out1.join("anime-desktop.exe")).unwrap(), b"exe v1");
    let copied = files_of(&out1.join("mpv-config"));
    for f in osc::REQUIRED {
        assert!(copied.contains_key(f), "{f} copied");
    }
    assert!(copied.contains_key(".build-manifest.json"), "{copied:?}");
    assert_eq!(copied.len(), source_files.len() + 1, "every source file and the manifest, nothing else");
    assert_eq!(entries(&out1), vec!["anime-desktop.exe", "mpv-config"], "no staging folder left");
    // built again over its own untouched output: replaced
    std::fs::write(&exe, b"exe v2").unwrap();
    let (code, text) = run(&out1);
    assert_eq!(code, 0, "{text}");
    assert_eq!(std::fs::read(out1.join("anime-desktop.exe")).unwrap(), b"exe v2");
    assert_eq!(files_of(&out1.join("mpv-config")), copied);
    assert_eq!(entries(&out1), vec!["anime-desktop.exe", "mpv-config"]);
    // a file someone added to that folder: refused, everything left as it is
    let mine = out1.join("mpv-config").join("scripts").join("mine.lua");
    std::fs::write(&mine, "-- mine").unwrap();
    std::fs::write(&exe, b"exe v3").unwrap();
    let with_mine = files_of(&out1.join("mpv-config"));
    let (code, text) = run(&out1);
    assert_ne!(code, 0, "a folder that is not this script's untouched output is refused:\n{text}");
    assert!(text.contains("not untouched output of this script") && text.contains("left as it is"), "{text}");
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), "-- mine");
    assert_eq!(files_of(&out1.join("mpv-config")), with_mine, "nothing removed");
    assert_eq!(std::fs::read(out1.join("anime-desktop.exe")).unwrap(), b"exe v2", "the program copy was not touched either");
    assert_eq!(entries(&out1), vec!["anime-desktop.exe", "mpv-config"]);
    // a file of the output changed by hand: refused too
    std::fs::remove_file(&mine).unwrap();
    std::fs::write(out1.join("mpv-config").join("mpv.conf"), "osc=yes\n").unwrap();
    let (code, text) = run(&out1);
    assert_ne!(code, 0, "{text}");
    assert_eq!(std::fs::read_to_string(out1.join("mpv-config").join("mpv.conf")).unwrap(), "osc=yes\n");
    // a folder made by hand (no manifest): refused, kept
    let out2 = tmp.path().join("out2");
    std::fs::create_dir_all(out2.join("mpv-config").join("scripts")).unwrap();
    std::fs::write(out2.join("mpv-config").join("mpv.conf"), "mine").unwrap();
    std::fs::write(out2.join("mpv-config").join("scripts").join("x.lua"), "x").unwrap();
    let hand_made = files_of(&out2.join("mpv-config"));
    let (code, text) = run(&out2);
    assert_ne!(code, 0, "{text}");
    assert!(text.contains("not untouched output of this script"), "{text}");
    assert_eq!(files_of(&out2.join("mpv-config")), hand_made);
    assert!(!out2.join("anime-desktop.exe").exists());
    assert_eq!(entries(&out2), vec!["mpv-config"]);
    // an output folder that exists but holds no mpv-config: fine
    let out3 = tmp.path().join("out3");
    std::fs::create_dir_all(&out3).unwrap();
    std::fs::write(out3.join("notes.txt"), "keep").unwrap();
    let (code, text) = run(&out3);
    assert_eq!(code, 0, "{text}");
    assert_eq!(entries(&out3), vec!["anime-desktop.exe", "mpv-config", "notes.txt"]);
    // the output over the source itself, or inside it: refused, the source as it was
    for out in [src.clone(), config.clone(), config.join("scripts"), config.join("shaders").join("anime4k")] {
        let (code, text) = run(&out);
        assert_ne!(code, 0, "-Out {}: refused\n{text}", out.display());
        assert!(text.contains("overlaps the source mpv-config"), "{text}");
        assert_eq!(files_of(&config), source_files, "-Out {}: the source is untouched", out.display());
        assert_eq!(std::fs::read(&exe).unwrap(), b"exe v3");
    }
}

/// The build script resolves and checks the output folder before anything
/// is built, and makes the program copy through the shared step.
#[test]
fn h2_the_build_script_checks_the_output_folder_first() {
    let build = std::fs::read_to_string(repo().join("tools").join("build.ps1")).unwrap().replace("\r\n", "\n");
    let resolve = build.find("$outDir = Resolve-OutDir $Out $repo").expect("the output folder is resolved and checked");
    let mpv = build.find("if (-not (Test-Path $mpvExe))").expect("the mpv check");
    let build_step = build.find("cargo tauri build --config").unwrap();
    assert!(resolve < mpv && mpv < build_step, "checked before mpv is looked for and before the build");
    assert!(build.contains(". (Join-Path $PSScriptRoot \"build-lib.ps1\")"));
    assert!(build.contains("Copy-ProgramBeside -OutDir $outDir -Exe $exe -MpvConfig $mpvConfig"), "the copy goes through the shared step");
    assert!(!build.contains("Remove-Item $outConfig"), "nothing in the output folder is removed outright");
    let lib = std::fs::read_to_string(repo().join("tools").join("build-lib.ps1")).unwrap();
    assert!(!lib.contains("Remove-Item"), "the lib removes only what it checked, through .NET (no junction followed)");
}
