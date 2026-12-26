//! The installer, the uninstaller and the release workflow (the 5 High
//! findings of the installer review, docs/installer-updater.md §1, §3).
//! What only the built installer shows (an app open, a folder with another
//! program) is measured by hand: docs §7.

const NSI: &str = include_str!("../nsis/installer.nsi");
const HOOKS: &str = include_str!("../nsis/hooks.nsh");
const BUILD: &str = include_str!("../../tools/build.ps1");
const WORKFLOW: &str = include_str!("../../.github/workflows/release.yml");

fn conf() -> serde_json::Value {
    serde_json::from_str(include_str!("../tauri.conf.json")).unwrap()
}

/// Lines that are not NSIS comments (`;` or `#` first).
fn code(src: &str) -> String {
    src.replace("\r\n", "\n").lines().filter(|l| !l.trim_start().starts_with([';', '#'])).collect::<Vec<_>>().join("\n")
}

/// The body of `Section <name>` / `Function <name>` up to its end.
fn block(src: &str, start: &str, end: &str) -> String {
    let src = code(src);
    let from = src.find(&format!("\n{start}\n")).unwrap_or_else(|| panic!("no {start}"));
    let rest = &src[from + 1..];
    rest[..rest.find(&format!("\n{end}")).unwrap_or_else(|| panic!("no end of {start}"))].to_string()
}

/// 1. WebView2: the bootstrapper is put inside the installer and run by its
/// quoted path; nothing is downloaded while installing (NSISdl only spoke
/// http); the build checks its Microsoft signature before it goes in.
#[test]
fn h1_webview2_is_inside_the_installer_and_never_downloaded() {
    let mode = &conf()["bundle"]["windows"]["webviewInstallMode"];
    assert_eq!(mode["type"].as_str(), Some("embedBootstrapper"));
    let nsi = code(NSI);
    for gone in ["NSISdl", "http://", "https://", "downloadBootstrapper\"\n", "offlineInstaller", "inetc::", "update_webview"] {
        assert!(!nsi.contains(gone), "{gone} in the installer");
    }
    // only the file build.ps1 checked; without it no installer is made
    assert!(nsi.contains(r#"!define WEBVIEW2BOOTSTRAPPERPATH "$%ANIME_DESKTOP_WEBVIEW2_BOOTSTRAPPER%""#));
    assert!(nsi.contains(r#"!if "${INSTALLWEBVIEW2MODE}" != "embedBootstrapper""#));
    assert!(nsi.contains(r#"!if /FileExists "${WEBVIEW2BOOTSTRAPPERPATH}""#));
    let wv2 = block(NSI, "Section WebView2", "SectionEnd");
    assert!(wv2.contains(r#"StrCpy $6 "$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe""#));
    assert!(wv2.contains(r#"File "/oname=$6" "${WEBVIEW2BOOTSTRAPPERPATH}""#));
    assert!(wv2.contains(r#"ExecWait '"$6" ${WEBVIEW2INSTALLERARGS} /install' $1"#), "the path is quoted");
    assert_eq!(wv2.matches("ExecWait").count(), 1);
    let (before, after) = wv2.split_once("ExecWait").unwrap();
    assert!(before.trim_end().ends_with("ClearErrors"));
    assert!(after.contains("${If} ${Errors}\n      ${OrIf} $1 <> 0"));
    assert!(after.find("Abort \"$(webview2AbortError)\"").unwrap() < after.find("$(webview2InstallSuccess)").unwrap());
    // build.ps1: https from Microsoft, Authenticode valid, Microsoft Corporation, a Microsoft root
    assert!(BUILD.contains(r#"Invoke-WebRequest "https://go.microsoft.com/fwlink/p/?LinkId=2124703""#));
    assert!(BUILD.contains("Get-AuthenticodeSignature -FilePath $path"));
    assert!(BUILD.contains(r#"$cert.Subject -ne "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US""#));
    assert!(BUILD.contains("8F43288AD272F3103B6FB1428485EA3014C0BCFE"), "Microsoft Root Certificate Authority 2011");
    let checked = BUILD.find("Assert-MicrosoftSigned $wv2\n").or_else(|| BUILD.find("Assert-MicrosoftSigned $wv2\r\n")).unwrap();
    let given = BUILD.find("$env:ANIME_DESKTOP_WEBVIEW2_BOOTSTRAPPER = $wv2").unwrap();
    let built = BUILD.find("cargo tauri build --config $buildConf").unwrap();
    assert!(checked < given && given < built, "checked before every build, then given to the template");
}

/// setup.exe and uninstall.exe have the app's icon, not NSIS's own (the
/// template keeps NSIS's when none is given).
#[test]
fn the_installer_and_the_uninstaller_have_the_apps_icon() {
    let nsis = &conf()["bundle"]["windows"]["nsis"];
    let nsi = code(NSI);
    for (key, from, define, mui) in [("installerIcon", "installer_icon", "INSTALLERICON", "MUI_ICON"), ("uninstallerIcon", "uninstaller_icon", "UNINSTALLERICON", "MUI_UNICON")] {
        assert_eq!(nsis[key].as_str(), Some("icons/icon.ico"), "{key}");
        assert!(nsi.contains(&format!("!define {define} \"{{{{{from}}}}}\"")), "{define}");
        assert!(nsi.contains(&format!("!define {mui} \"${{{define}}}\"")), "{mui}");
    }
}

/// 2. The installer (every mode) and the uninstaller take the app's own
/// lock before any file changes and keep it until the files are in place;
/// they never close the app (no Restart Manager).
#[test]
fn h2_the_installer_takes_the_apps_lock_and_never_closes_the_app() {
    let nsi = code(NSI);
    for gone in ["CheckIfAppIsRunning", "RestartManager", "RmShutdown", "RmStartSession", "KillProcess", "FindProcess", "taskkill"] {
        assert!(!nsi.contains(gone), "{gone} in the installer");
    }
    // the same names as the app's (single.rs), with the identifier of tauri.conf.json
    let id = conf()["identifier"].as_str().unwrap().to_string();
    let with_id = |s: &str| s.replace("${BUNDLEID}", &id);
    let def = |name: &str| -> String {
        let l = nsi.lines().find(|l| l.starts_with(&format!("!define {name} "))).unwrap_or_else(|| panic!("no {name}"));
        with_id(l.split('"').nth(1).unwrap())
    };
    let sid = "S-1-5-21-1-2-3-1001";
    assert_eq!(format!("{}{sid}", def("APPLOCK")), crate::single::app_lock_name(sid));
    assert_eq!(def("APPLOCK_LEGACY"), crate::single::LEGACY_LOCK);
    assert_eq!(format!("{}{sid}", def("APPLOCK_INSTALLER")), crate::single::installer_mark_name(sid));
    // only this user and SYSTEM may open it, like the app's (single.rs acquire_for)
    assert!(nsi.contains(r#"w "D:P(A;;GA;;;$UserSid)(A;;GA;;;SY)""#));
    assert!(include_str!("single.rs").contains(r#"wide(&format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)"))"#));
    // that it exists = held: the installer makes it, ERROR_ALREADY_EXISTS = an app runs
    assert!(nsi.contains("System::Call 'kernel32::CreateMutexW(p r0, i 0, w R0) p .R2 ?e'"));
    assert!(nsi.contains("${AndIf} $2 = 183"));
    // every install mode: before anything changes (the first section), the folder and the lock
    let sections: Vec<&str> = nsi.lines().filter(|l| l.starts_with("Section ")).collect();
    assert_eq!(sections, ["Section -AnimePrepare", "Section WebView2", "Section Install", "Section Uninstall"]);
    let prep = block(NSI, "Section -AnimePrepare", "SectionEnd");
    assert!(prep.find("Call CheckInstallDirOrStop").unwrap() < prep.find("Call TakeAppLockOrStop").unwrap());
    // kept until the files are in place, then given back (the new version may start: /R)
    let inst = block(NSI, "Section Install", "SectionEnd");
    let last_file = inst.rfind("WriteUninstaller").unwrap().max(inst.rfind("File ").unwrap());
    assert!(inst.find("Call ReleaseAppLock").unwrap() > last_file);
    assert!(inst.find("Call ReleaseAppLock").unwrap() > inst.find("NSIS_HOOK_POSTINSTALL").unwrap());
    // an update waits for the app that started it to close itself; nothing else waits or closes
    let wait = block(NSI, "Function ${UN}TakeAppLockOrStop", "FunctionEnd");
    assert!(wait.contains("${If} $UpdateMode = 1\n  ${AndIf} $R7 < ${UPDATE_WAIT_MS}"));
    assert!(wait.contains("SetErrorLevel ${EXIT_APP_RUNNING}"));
    assert!(nsi.contains("!define UPDATE_WAIT_MS 30000"));
    // the uninstaller: the lock first, before the first file goes
    let un = block(NSI, "Section Uninstall", "SectionEnd");
    assert!(un.find("Call un.TakeAppLockOrStop").unwrap() < un.find("Delete ").unwrap());
    assert!(un.find("Call un.ReleaseAppLock").unwrap() > un.rfind("RMDir").unwrap());
    // running the installed version's uninstaller first (the reinstall page): not while an app runs
    let reinst = nsi.split("reinst_uninstall:").nth(1).unwrap();
    assert!(reinst.find("Call TakeAppLock").unwrap() < reinst.find("ExecWait").unwrap());
    // the app: a start that finds the lock taken by an installer says so (main.rs)
    assert!(include_str!("main.rs").contains("None if single::installing() => single::message(single::INSTALLER_RUNNING)"));
    // the updater: the plugin starts the installer and ends this process (it closes itself)
    let up = include_str!("updates.rs");
    assert!(up.contains("update.clone().restart_after_install(restart).install(bytes)"));
}

/// Fix 2 (installer-fix2), 1: the reinstall page's "uninstall first" keeps the
/// app's lock from before the installed version's uninstaller runs until the
/// new files are in place (no moment when an app could start, and nothing to
/// close for any uninstaller); that uninstaller is told (/LOCKHELD) and goes
/// on only when an installer holds the lock, never when an app does.
#[test]
fn fix2_the_lock_is_held_through_the_installed_versions_uninstaller() {
    let nsi = code(NSI);
    let leave = block(NSI, "Function PageLeaveReinstall", "FunctionEnd");
    let reinst = &leave[leave.find("reinst_uninstall:").unwrap()..leave.find("reinst_done:").unwrap()];
    // taken before the uninstaller runs, and not given back anywhere on that page
    assert!(reinst.find("Call TakeAppLock").unwrap() < reinst.find("ExecWait").unwrap());
    assert!(!leave.contains("ReleaseAppLock"), "the lock is kept: {leave}");
    // the installed version's NSIS uninstaller is told, on its command line, before the folder
    let told = reinst.find("StrCpy $R1 \"$R1 /LOCKHELD\"").unwrap();
    assert!(told < reinst.find("StrCpy $R1 \"$R1 _?=$4\"").unwrap());
    assert!(told < reinst.rfind("ExecWait '$R1' $0").unwrap());
    // an app that runs is said (never closed) and nothing is run
    assert!(reinst.find("Call TakeAppLock").unwrap() < reinst.find("HideWindow").unwrap());
    assert!(reinst.contains(
        "${If} $R9 <> 1
      ${If} $R8 == \"installer\""
    ));
    // the lock the page took is the one the sections keep: taking it again is a no-op
    let take = block(NSI, "Function ${UN}TakeAppLock", "FunctionEnd");
    assert!(
        take.contains(
            "StrCpy $R8 \"\"
  ${If} $AppLock <> 0
    StrCpy $R9 1
    Goto take_app_lock_done"
        ),
        "{take}"
    );
    // the uninstaller: /LOCKHELD read when it starts; it goes on only for an installer's lock
    let uninit = block(NSI, "Function un.onInit", "FunctionEnd");
    assert!(uninit.contains(
        "${GetOptions} $CMDLINE \"/LOCKHELD\" $LockHeld
  ${IfNot} ${Errors}
    StrCpy $LockHeld 1"
    ));
    let wait = block(NSI, "Function ${UN}TakeAppLockOrStop", "FunctionEnd");
    assert!(
        wait.contains(
            "${If} $LockHeld = 1
  ${AndIf} $R8 == \"installer\"
    Pop $R7
    Return"
        ),
        "{wait}"
    );
    // "installer" means the installer's own mark is held next to the lock, which only an installer makes
    assert!(take.contains("OpenMutexW(i 0x00100000, i 0, w \"${APPLOCK_INSTALLER}$UserSid\")"));
    assert!(!block(NSI, "Section Uninstall", "SectionEnd").contains("${APPLOCK_INSTALLER}"));
    assert!(nsi.contains("Var LockHeld"));
    // an older uninstaller (before /LOCKHELD) stops when it finds the lock held: said so, nothing closed
    assert!(reinst.contains(
        "${AndIf} $0 = ${EXIT_APP_RUNNING}
        MessageBox MB_ICONEXCLAMATION \"$(animeOldUninstaller)\""
    ));
    assert!(nsi.contains("LangString animeOldUninstaller ${LANG_TRADCHINESE}") && nsi.contains("LangString animeOldUninstaller ${LANG_ENGLISH}"));
    // still: no Restart Manager or kill anywhere
    for gone in ["CheckIfAppIsRunning", "RestartManager", "RmShutdown", "KillProcess", "taskkill", "TerminateProcess"] {
        assert!(!nsi.contains(gone), "{gone} in the installer");
    }
}

/// Fix 2 (installer-fix2), 2: a passive reinstall of the same version (and the
/// "uninstall first" of an upgrade) never ends with the installed version
/// removed and nothing installed: the folder the new version goes to is
/// checked before that uninstall, and the folder that had this app's mark is
/// installed to again afterwards, whatever the user's own files left in it.
#[test]
fn fix2_an_uninstall_first_never_leaves_nothing_installed() {
    let nsi = code(NSI);
    assert!(nsi.contains("StrCpy $R2 \"$(addOrReinstall)\"\n    StrCpy $R3 \"$(uninstallBeforeInstalling)\""));
    let leave = block(NSI, "Function PageLeaveReinstall", "FunctionEnd");
    let reinst = &leave[leave.find("reinst_uninstall:").unwrap()..leave.find("reinst_done:").unwrap()];
    // the destination first (passive: stop, exit 4; by hand: said, the page stays), before the lock and the uninstaller
    let check = reinst.find("Call CheckInstallDir").unwrap();
    assert!(check < reinst.find("Call TakeAppLock").unwrap() && check < reinst.find("ExecWait").unwrap());
    assert!(
        reinst[check..].starts_with(
            "Call CheckInstallDir
    ${If} $R9 <> 1
      ${If} $PassiveMode = 1
        StrCpy $R6 \"$(animeFolderRefused)\"
        StrCpy $R5 ${EXIT_FOLDER_REFUSED}
        Call StopWith
      ${EndIf}
      MessageBox MB_ICONEXCLAMATION|MB_OK \"$(animeFolderRefused)\"
      Abort"
        ),
        "{reinst}"
    );
    // the installed version's folder with the mark is remembered before its uninstaller runs there
    let approved = reinst.find("StrCpy $ApprovedDir $4").unwrap();
    assert!(check < approved && approved < reinst.find("ExecWait").unwrap());
    assert!(reinst[..approved].contains(
        "StrCpy $INSTDIR $4
        Call IsAppFolder
        Pop $INSTDIR
        ${If} $1 = 1"
    ));
    // ... and accepted again by every later check (Section -AnimePrepare, the folder page), that folder only
    let dir = block(NSI, "Function CheckInstallDir", "FunctionEnd");
    assert!(
        dir.contains(
            "${If} $ApprovedDir != \"\"
  ${AndIf} $INSTDIR == $ApprovedDir
    StrCpy $R9 1"
        ),
        "{dir}"
    );
    assert!(dir.find("$ApprovedDir").unwrap() < dir.find("${GetRoot}").unwrap());
    assert_eq!(nsi.matches("StrCpy $ApprovedDir $4").count(), 1);
    assert!(nsi.contains("Var ApprovedDir"));
    // the uninstaller still keeps the user's own files (by name, no wildcard; folders only when empty)
    let un = block(NSI, "Section Uninstall", "SectionEnd");
    assert!(un.lines().map(str::trim).filter(|l| l.starts_with("Delete ")).all(|l| !l.contains('*')));
    assert!(!un.contains("RMDir /r"));
}

/// 2. The installer's mark is seen while it is held, and gone with its holder.
#[cfg(windows)]
#[test]
fn h2_a_held_mutex_is_seen_and_gone_with_its_holder() {
    let sid = crate::single::user_sid().unwrap();
    // (a name of its own: a real app or installer of this user running meanwhile is not disturbed)
    let name = format!("{}.test-{}", crate::single::installer_mark_name(&sid), std::process::id());
    assert!(!crate::single::exists(&name));
    let held = crate::single::acquire_for(&name, Some(&sid)).unwrap().expect("free");
    assert!(crate::single::exists(&name), "seen while held");
    assert!(crate::single::acquire_for(&name, Some(&sid)).unwrap().is_none(), "taken: the next one waits");
    drop(held);
    assert!(!crate::single::exists(&name), "gone with its holder");
}

/// 3. Only an empty (or new) folder, or one with this app's mark, is
/// installed to, in every mode; the uninstaller only removes its own files
/// from a folder with the mark.
#[test]
fn h3_only_an_empty_folder_or_the_apps_own_is_installed_to() {
    let nsi = code(NSI);
    let id = conf()["identifier"].as_str().unwrap().to_string();
    assert!(nsi.contains(r#"!define INSTALLMARK "${BUNDLEID}.installed""#));
    // the check: a drive's root, a file, a folder with anything but the mark: refused
    let check = block(NSI, "Function CheckInstallDir", "FunctionEnd");
    for must in ["${GetRoot} \"$INSTDIR\" $0", "Call IsAppFolder", "FindFirst $0 $1 \"$INSTDIR\\*.*\"", "${If} $1 == \"\"\n      StrCpy $R9 1"] {
        assert!(check.contains(must), "{must}");
    }
    let mark = block(NSI, "Function ${UN}IsAppFolder", "FunctionEnd");
    assert!(mark.contains("FileOpen $0 \"$INSTDIR\\${INSTALLMARK}\" r") && mark.contains("${If} $2 == \"${BUNDLEID}\""));
    assert!(!id.is_empty());
    // every mode: the folder page (by hand), and again before anything changes (silent, passive, update)
    assert!(nsi.contains("!define MUI_PAGE_CUSTOMFUNCTION_LEAVE DirectoryLeave\n!insertmacro MUI_PAGE_DIRECTORY"));
    let prep = block(NSI, "Section -AnimePrepare", "SectionEnd");
    assert!(prep.contains("Call CheckInstallDirOrStop"));
    assert!(block(NSI, "Function CheckInstallDirOrStop", "FunctionEnd").contains("StrCpy $R5 ${EXIT_FOLDER_REFUSED}"));
    // silent, passive and update: already in .onInit, before the pages (a passive reinstall
    // runs the installed version's uninstaller from the reinstall page, before the sections;
    // measured)
    let init = block(NSI, "Function .onInit", "FunctionEnd");
    // a /D= NSIS did not take (a drive's root, a file) is refused, not replaced by the last place
    // (NSIS cuts /D= out of $CMDLINE: the process's own command line is read)
    let d = init.find("System::Call 'kernel32::GetCommandLineW() t .r0'").unwrap();
    assert!(d < init.find("Call RestorePreviousInstallLocation").unwrap());
    assert!(init[d..].starts_with("System::Call 'kernel32::GetCommandLineW() t .r0'\n    ${StrLoc} $1 $0 \" /D=\" \">\"\n    ${If} $1 != \"\"\n      ${If} ${Silent}"));
    assert!(init[d..init.find("Call RestorePreviousInstallLocation").unwrap()].contains("StrCpy $R5 ${EXIT_FOLDER_REFUSED}"));
    assert!(init.ends_with("  ${If} ${Silent}\n  ${OrIf} $PassiveMode = 1\n  ${OrIf} $UpdateMode = 1\n    Call CheckInstallDirOrStop\n  ${EndIf}"), "{init}");
    // the mark is written before any other file
    let inst = block(NSI, "Section Install", "SectionEnd");
    let marked = inst.find("FileOpen $0 \"$INSTDIR\\${INSTALLMARK}\" w").unwrap();
    assert!(inst[..marked].contains("Call IsAppFolder\n  ${If} $1 <> 1"), "preserve the previous mark on upgrade");
    let write = &inst[marked..inst.find("File \"${MAINBINARYSRCPATH}\"").unwrap()];
    assert!(write.contains("FileWrite $0 \"${BUNDLEID}\"\n    FileClose $0\n    Call IsAppFolder"));
    assert!(write.contains("${If} $1 <> 1\n      Delete \"$INSTDIR\\${INSTALLMARK}\"\n      Abort \"$(animeMarkFailed)\""));
    // an old main binary name from the registry is only a file name here
    assert!(inst.contains("${If} \"$0$1$2\" == \"\"\n      Delete \"$INSTDIR\\$OldMainBinaryName\""));
    // the uninstaller: only from a folder with the mark (checked when it starts) ...
    let uninit = block(NSI, "Function un.onInit", "FunctionEnd");
    assert!(uninit.contains("Call un.IsAppFolder") && uninit.contains("StrCpy $R5 ${EXIT_FOLDER_REFUSED}"));
    assert!(uninit.find("Call un.IsAppFolder").unwrap() < uninit.find("MUI_UNGETLANGUAGE").unwrap(), "before anything is asked");
    // ... and only its own files, by name; folders only when empty; the mark last
    let un = block(NSI, "Section Uninstall", "SectionEnd");
    for l in un.lines().map(str::trim) {
        if l.starts_with("Delete ") {
            assert!(l.starts_with("Delete \"$INSTDIR\\") || l.starts_with("Delete \"$SMPROGRAMS\\") || l.starts_with("Delete \"$DESKTOP\\"), "{l}");
            assert!(!l.contains('*'), "no wildcard: {l}");
        }
        if l.starts_with("RMDir") {
            assert!(!l.contains("/r") && !l.contains("/REBOOTOK"), "{l}");
        }
    }
    assert!(un.find("Delete \"$INSTDIR\\${INSTALLMARK}\"").unwrap() > un.find("Delete \"$INSTDIR\\uninstall.exe\"").unwrap());
    assert!(un.find("Delete \"$INSTDIR\\${INSTALLMARK}\"").unwrap() < un.find("RMDir \"$INSTDIR\"").unwrap());
    let payload = &un[..un.find("Delete \"$INSTDIR\\uninstall.exe\"").unwrap()];
    assert!(payload.contains("ClearErrors\n  Delete \"$INSTDIR\\${MAINBINARYNAME}.exe\""));
    let abort = payload.find("${If} ${Errors}\n    Abort \"$(unableToUninstall)\"").unwrap();
    assert!(payload.rfind("Delete ").unwrap() < abort);
    assert!(abort < un.find("DeleteRegKey").unwrap());
    // the hook removes only the updater's own cache under the identifier's folder
    let rm: Vec<&str> = HOOKS.lines().map(str::trim).filter(|l| l.starts_with("RMDir")).collect();
    assert_eq!(rm, [r#"RMDir /r "$LOCALAPPDATA\${BUNDLEID}\updates""#, r#"RMDir "$LOCALAPPDATA\${BUNDLEID}""#]);
}

#[cfg(windows)]
#[test]
fn output_helpers_preserve_existing_files_on_failure() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("tools/test-build-lib.ps1");
    let output = std::process::Command::new("powershell.exe").args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(script).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// 4. Every action is pinned to a full commit, with the version as a comment.
#[test]
fn h4_every_action_is_pinned_to_a_full_commit() {
    let uses: Vec<&str> = WORKFLOW.lines().map(str::trim).filter(|l| l.starts_with("- uses:") || l.starts_with("uses:")).collect();
    assert_eq!(uses.len(), 4, "{uses:?}");
    for u in &uses {
        let spec = u.split("uses:").nth(1).unwrap().trim();
        let (action, rest) = spec.split_once('@').unwrap_or_else(|| panic!("{u}"));
        let (sha, comment) = rest.split_once(" # ").unwrap_or_else(|| panic!("no version comment: {u}"));
        assert!(!action.is_empty() && !action.starts_with("./"));
        assert!(sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "not a full commit: {u}");
        assert!(comment.starts_with('v') && comment[1..].split('.').count() == 3, "version comment: {u}");
    }
}

/// 5. Only a tag on a commit of main is built and signed, and the signing
/// secrets come from the `release` environment (the owner's approval).
#[test]
fn h5_only_main_is_signed_and_the_secrets_wait_for_approval() {
    let w = WORKFLOW.replace("\r\n", "\n");
    assert!(w.contains("on:\n  push:\n    tags: [\"v*\"]"));
    assert!(w.contains("\npermissions: {}\n"));
    let (check, release) = w.split_once("\n  release:\n").unwrap();
    let check = check.split_once("\n  check:\n").unwrap().1;
    // check: no secrets, read only, the tag's commit is an ancestor of main
    assert!(!check.contains("secrets."));
    assert!(check.contains("permissions:\n      contents: read"));
    assert!(check.contains("git merge-base --is-ancestor \"$GITHUB_SHA\" \"refs/remotes/origin/$RELEASE_BRANCH\""));
    assert!(check.contains("tagged=$(git rev-parse \"refs/tags/$TAG^{commit}\")"));
    assert!(check.contains("RELEASE_BRANCH: main"));
    assert!(check.contains("fetch-depth: 0"));
    assert!(check.contains(r#"if ($tag -cne "v$version")"#));
    // release: after the check, in the environment, which alone holds the secrets
    assert!(release.contains("needs: check"));
    assert!(release.contains("environment: release"));
    assert!(release.contains("git merge-base --is-ancestor $env:GITHUB_SHA \"refs/remotes/origin/$env:RELEASE_BRANCH\""));
    let live: Vec<&str> = w.lines().filter(|l| !l.trim_start().starts_with('#')).collect();
    assert_eq!(live.iter().filter(|l| l.contains("secrets.")).count(), 2);
    assert!(release.contains("TAURI_SIGNING_PRIVATE_KEY: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}"));
    // nothing from the run is pasted into a script
    for l in &live {
        if l.contains("${{") {
            let t = l.trim_start();
            assert!(t.contains(": ${{") && !t.starts_with("run:") && !t.starts_with("- run:"), "{l}");
        }
    }
    // the docs say what to turn on in the repo's settings
    let docs = include_str!("../../docs/releasing.md");
    for must in ["Environments", "Required reviewers", "v*", "Rulesets", "environment secret"] {
        assert!(docs.contains(must), "docs: {must}");
    }
}
