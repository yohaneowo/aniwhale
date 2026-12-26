; anime-desktop: tauri-bundler 2.10.6's installer.nsi with these changes, each
; marked "anime-desktop:" (docs/installer-updater.md §1):
;   - the uninstaller keeps the user's data (no "delete the app data" check box);
;   - WebView2: only the bootstrapper put in the installer (verified by
;     tools/build.ps1), never downloaded while installing, run by its quoted path;
;   - the installer and the uninstaller take the app's lock (the per-user mutex
;     the app holds) before anything changes and keep it until the files are in
;     place; while an app runs they wait (an update) or stop, never close it (no
;     Restart Manager, no CheckIfAppIsRunning);
;   - only an empty (or new) folder, or one with this app's mark, is installed
;     to (by hand, silent, passive and update installs alike), and only a folder
;     with the mark is uninstalled from;
;   - the reinstall page's "uninstall first" keeps the lock while the installed
;     version's uninstaller runs (/LOCKHELD tells it so) and until the new files
;     are in place, and the folder that had the mark is installed to again even
;     though only the user's own files are left in it after that uninstall.
; Update it from the new bundler's copy when tauri-cli is upgraded.
Unicode true
ManifestDPIAware true
; Add in `dpiAwareness` `PerMonitorV2` to manifest for Windows 10 1607+ (note this should not affect lower versions since they should be able to ignore this and pick up `dpiAware` `true` set by `ManifestDPIAware true`)
; Currently undocumented on NSIS's website but is in the Docs folder of source tree, see
; https://github.com/kichik/nsis/blob/5fc0b87b819a9eec006df4967d08e522ddd651c9/Docs/src/attributes.but#L286-L300
; https://github.com/tauri-apps/tauri/pull/10106
ManifestDPIAwareness PerMonitorV2

!if "{{compression}}" == "none"
  SetCompress off
!else
  ; Set the compression algorithm. We default to LZMA.
  SetCompressor /SOLID "{{compression}}"
!endif

; Keep above !include to stay ahead of any plugin command
; see https://github.com/tauri-apps/tauri/pull/15422#discussion_r3289239624
{{#if signed_plugins_path}}
!addplugindir "{{signed_plugins_path}}"
{{/if}}

!include MUI2.nsh
!include FileFunc.nsh
!include x64.nsh
!include WordFunc.nsh
!include "utils.nsh"
!include "FileAssociation.nsh"
!include "Win\COM.nsh"
!include "Win\Propkey.nsh"
; anime-desktop: no Win\RestartManager.nsh (the app is never closed by the installer)
!include "StrFunc.nsh"
${StrCase}
${StrLoc}

{{#if installer_hooks}}
!include "{{installer_hooks}}"
{{/if}}

!define WEBVIEW2APPGUID "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

!define MANUFACTURER "{{manufacturer}}"
!define PRODUCTNAME "{{product_name}}"
!define VERSION "{{version}}"
!define VERSIONWITHBUILD "{{version_with_build}}"
!define HOMEPAGE "{{homepage}}"
!define INSTALLMODE "{{install_mode}}"
!define LICENSE "{{license}}"
!define INSTALLERICON "{{installer_icon}}"
!define SIDEBARIMAGE "{{sidebar_image}}"
!define HEADERIMAGE "{{header_image}}"
!define UNINSTALLERICON "{{uninstaller_icon}}"
!define UNINSTALLERHEADERIMAGE "{{uninstaller_header_image}}"
!define MAINBINARYNAME "{{main_binary_name}}"
!define MAINBINARYSRCPATH "{{main_binary_path}}"
!define BUNDLEID "{{bundle_id}}"
!define COPYRIGHT "{{copyright}}"
!define OUTFILE "{{out_file}}"
!define ARCH "{{arch}}"
!define ADDITIONALPLUGINSPATH "{{additional_plugins_path}}"
!define ALLOWDOWNGRADES "{{allow_downgrades}}"
!define DISPLAYLANGUAGESELECTOR "{{display_language_selector}}"
!define INSTALLWEBVIEW2MODE "{{install_webview2_mode}}"
!define WEBVIEW2INSTALLERARGS "{{webview2_installer_args}}"
; anime-desktop: the WebView2 bootstrapper put in the installer is the one
; tools/build.ps1 downloaded from Microsoft (https) and whose Microsoft
; Authenticode signature it checked; it gives its path in this environment
; variable. Not set (a build that skipped that check): no installer is made.
; (The copy the bundler downloads for itself is not used.)
!define WEBVIEW2BOOTSTRAPPERPATH "$%ANIME_DESKTOP_WEBVIEW2_BOOTSTRAPPER%"
!if "${INSTALLWEBVIEW2MODE}" != "embedBootstrapper"
  !error "anime-desktop: bundle.windows.webviewInstallMode must be embedBootstrapper (nothing is downloaded while installing)"
!endif
!if /FileExists "${WEBVIEW2BOOTSTRAPPERPATH}"
!else
  !error "anime-desktop: no checked WebView2 bootstrapper (ANIME_DESKTOP_WEBVIEW2_BOOTSTRAPPER): build with tools/build.ps1"
!endif
!define MINIMUMWEBVIEW2VERSION "{{minimum_webview2_version}}"
!if "${MINIMUMWEBVIEW2VERSION}" != ""
  ; (that path runs the Edge updater found on the computer, which downloads)
  !error "anime-desktop: minimumWebview2Version is not used"
!endif
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define MANUKEY "Software\${MANUFACTURER}"
!define MANUPRODUCTKEY "${MANUKEY}\${PRODUCTNAME}"
!define UNINSTALLERSIGNCOMMAND "{{uninstaller_sign_cmd}}"
!define ESTIMATEDSIZE "{{estimated_size}}"
!define STARTMENUFOLDER "{{start_menu_folder}}"

Var PassiveMode
Var UpdateMode
Var NoShortcutMode
Var WixMode
Var OldMainBinaryName

; ---- anime-desktop: the app's lock (docs/installer-updater.md §1)
;
; The app holds two named mutexes for its whole life (src-tauri/src/single.rs):
; this Windows user's Global\<identifier>.single-instance.<SID> (one per user,
; every logon session) and fix 2's Local\<identifier>.single-instance. That they
; exist means an app runs. The installer (by hand, silent, passive, or the app's
; update) and the uninstaller make the same two before the first file changes
; and keep them until the last one is in place, so no app starts in between.
; While an app runs they wait (an update: for the app that started it to close)
; or stop with nothing changed. They never close the app.
;
; The reinstall page's "uninstall first" runs the installed version's
; uninstaller. The installer takes the lock before that and keeps it through
; the uninstall and the install that follows (no moment in between when an app
; could start, and an older uninstaller that would close an app finds none
; running); the uninstaller is told with /LOCKHELD, and goes on when it finds
; the lock held by an installer (its mark next to it), never when an app holds it.
!define APPLOCK "Global\${BUNDLEID}.single-instance."
!define APPLOCK_LEGACY "Local\${BUNDLEID}.single-instance"
; held next to the lock: an app start that finds the lock taken says an install runs
!define APPLOCK_INSTALLER "Global\${BUNDLEID}.installer."
; an update waits this long (ms) for the app that started it to close
!define UPDATE_WAIT_MS 30000
; exit codes: an app runs (nothing changed); the folder is refused (nothing changed)
!define EXIT_APP_RUNNING 3
!define EXIT_FOLDER_REFUSED 4
; the mark that says a folder is this app's: written first when installing,
; removed last when uninstalling; its text is the identifier
!define INSTALLMARK "${BUNDLEID}.installed"
; SECURITY_ATTRIBUTES (DWORD, pointer, BOOL) in this 32-bit installer
!if ${NSIS_PTR_SIZE} > 4
  !error "anime-desktop: the app lock code expects a 32-bit installer"
!endif
!define SA_SIZE 12

Var UserSid
Var AppLock
Var AppLockLegacy
Var AppLockInstaller
; the uninstaller: started by an installer that holds the lock (/LOCKHELD)
Var LockHeld
; the installed version's folder, checked (its mark) before its uninstaller ran
; from the reinstall page: installed to again, whatever the user's files left in it
Var ApprovedDir

!macro ANIME_APP_LOCK_FUNCTIONS UN
; $UserSid: the user this process runs as (S-1-5-…), "" when it cannot be read
Function ${UN}ReadUserSid
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  StrCpy $UserSid ""
  System::Call 'kernel32::GetCurrentProcess() p .r4'
  System::Call 'advapi32::OpenProcessToken(p r4, i 8, *p .r0) i .r1' ; TOKEN_QUERY
  ${If} $1 <> 0
    StrCpy $2 0
    System::Call 'advapi32::GetTokenInformation(p r0, i 1, p 0, i 0, *i .r2)' ; TokenUser
    ${If} $2 > 0
      System::Alloc $2
      Pop $3
      System::Call 'advapi32::GetTokenInformation(p r0, i 1, p r3, i r2, *i .r2) i .r1'
      ${If} $1 <> 0
        System::Call '*$3(p .r1)' ; TOKEN_USER.User.Sid
        System::Call 'advapi32::ConvertSidToStringSidW(p r1, *p .r2) i .r1'
        ${If} $1 <> 0
          System::Call '*$2(&w256 .s)'
          Pop $UserSid
          System::Call 'kernel32::LocalFree(p r2)'
        ${EndIf}
      ${EndIf}
      System::Free $3
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p r0)'
  ${EndIf}
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd

; Make the named mutex $R0 ($R1 "own": only this user and SYSTEM may open it,
; like the app's). $R2: its handle, or 0 when it exists already (someone holds
; it) or cannot be made (another user made it: no access).
Function ${UN}MakeMutex
  Push $0
  Push $1
  Push $2
  StrCpy $0 0
  StrCpy $1 0
  StrCpy $R2 0
  ${If} $R1 == "own"
    System::Call 'advapi32::ConvertStringSecurityDescriptorToSecurityDescriptorW(w "D:P(A;;GA;;;$UserSid)(A;;GA;;;SY)", i 1, *p .r1, p 0) i .r2'
    ${If} $2 = 0
      Goto make_mutex_done
    ${EndIf}
    System::Call '*(i ${SA_SIZE}, p r1, i 0) p .r0'
  ${EndIf}
  System::Call 'kernel32::CreateMutexW(p r0, i 0, w R0) p .R2 ?e'
  Pop $2
  ${If} $R2 <> 0
  ${AndIf} $2 = 183 ; ERROR_ALREADY_EXISTS
    System::Call 'kernel32::CloseHandle(p R2)'
    StrCpy $R2 0
  ${EndIf}
  make_mutex_done:
  ${If} $0 <> 0
    System::Free $0
  ${EndIf}
  ${If} $1 <> 0
    System::Call 'kernel32::LocalFree(p r1)'
  ${EndIf}
  Pop $2
  Pop $1
  Pop $0
FunctionEnd

; Take the app's lock. $R9 = 1: taken (kept until ReleaseAppLock or the end of
; this process); 0: an app runs ($R8 "installer": another installer or
; uninstaller has it; "sid": this user could not be read).
Function ${UN}TakeAppLock
  Push $R0
  Push $R1
  Push $R2
  StrCpy $R9 0
  StrCpy $R8 ""
  ; held already (the reinstall page took it before the installed version's
  ; uninstaller ran): kept, nothing to take
  ${If} $AppLock <> 0
    StrCpy $R9 1
    Goto take_app_lock_done
  ${EndIf}
  ${If} $UserSid == ""
    Call ${UN}ReadUserSid
  ${EndIf}
  ${If} $UserSid == ""
    StrCpy $R8 "sid"
    Goto take_app_lock_done
  ${EndIf}
  StrCpy $R0 "${APPLOCK}$UserSid"
  StrCpy $R1 "own"
  Call ${UN}MakeMutex
  ${If} $R2 = 0
    ; the app, or another installer (its mark is there)
    System::Call 'kernel32::OpenMutexW(i 0x00100000, i 0, w "${APPLOCK_INSTALLER}$UserSid") p .R2'
    ${If} $R2 <> 0
      System::Call 'kernel32::CloseHandle(p R2)'
      StrCpy $R8 "installer"
    ${EndIf}
    Goto take_app_lock_done
  ${EndIf}
  StrCpy $AppLock $R2
  StrCpy $R0 "${APPLOCK_LEGACY}"
  StrCpy $R1 ""
  Call ${UN}MakeMutex
  ${If} $R2 = 0
    System::Call 'kernel32::CloseHandle(p $AppLock)'
    StrCpy $AppLock 0
    Goto take_app_lock_done
  ${EndIf}
  StrCpy $AppLockLegacy $R2
  StrCpy $R0 "${APPLOCK_INSTALLER}$UserSid"
  StrCpy $R1 "own"
  Call ${UN}MakeMutex
  StrCpy $AppLockInstaller $R2
  StrCpy $R9 1
  take_app_lock_done:
  Pop $R2
  Pop $R1
  Pop $R0
FunctionEnd

; Give the lock back (the files are in place): an app may start again.
Function ${UN}ReleaseAppLock
  ${If} $AppLockInstaller <> 0
    System::Call 'kernel32::CloseHandle(p $AppLockInstaller)'
  ${EndIf}
  ${If} $AppLockLegacy <> 0
    System::Call 'kernel32::CloseHandle(p $AppLockLegacy)'
  ${EndIf}
  ${If} $AppLock <> 0
    System::Call 'kernel32::CloseHandle(p $AppLock)'
  ${EndIf}
  StrCpy $AppLockInstaller 0
  StrCpy $AppLockLegacy 0
  StrCpy $AppLock 0
FunctionEnd

; Say $R6 and stop with exit code $R5, nothing changed (silent: on the console).
Function ${UN}StopWith
  ${If} ${Silent}
    System::Call 'kernel32::AttachConsole(i -1) i .r0'
    ${If} $0 <> 0
      System::Call 'kernel32::GetStdHandle(i -11) i .r0'
      FileWrite $0 "$R6$\n"
    ${EndIf}
  ${Else}
    MessageBox MB_ICONEXCLAMATION|MB_OK "$R6"
  ${EndIf}
  SetErrorLevel $R5
  Quit
FunctionEnd

; Take the app's lock before anything changes, or stop (nothing changed). An
; update waits for the app that started it to close (it closes itself right
; after starting the update); by hand (with a window) the user may close the
; app and try again; silent and passive installs stop. An app is never closed.
Function ${UN}TakeAppLockOrStop
  Push $R7
  StrCpy $R7 0
  take_or_stop_retry:
  Call ${UN}TakeAppLock
  ${If} $R9 = 1
    Pop $R7
    Return
  ${EndIf}
  ; the uninstaller started by an installer (/LOCKHELD): the installer holds the
  ; lock for both (no app runs, none can start) and keeps it until the new files
  ; are in place; the lock held by an app (no installer's mark) still stops it
  ${If} $LockHeld = 1
  ${AndIf} $R8 == "installer"
    Pop $R7
    Return
  ${EndIf}
  ${If} $UpdateMode = 1
  ${AndIf} $R7 < ${UPDATE_WAIT_MS}
    Sleep 250
    IntOp $R7 $R7 + 250
    Goto take_or_stop_retry
  ${EndIf}
  ${If} $R8 == "installer"
    StrCpy $R6 "$(animeOtherInstaller)"
  ${ElseIf} $R8 == "sid"
    StrCpy $R6 "$(animeNoLock)"
  ${ElseIf} $UpdateMode = 1
    StrCpy $R6 "$(animeAppOpenUpdate)"
  ${Else}
    StrCpy $R6 "$(animeAppOpen)"
  ${EndIf}
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
    StrCpy $R5 ${EXIT_APP_RUNNING}
    Call ${UN}StopWith
  ${EndIf}
  MessageBox MB_ICONEXCLAMATION|MB_RETRYCANCEL "$R6$\n$\n$(animeCloseAndRetry)" IDRETRY take_or_stop_retry
  SetErrorLevel ${EXIT_APP_RUNNING}
  Quit
FunctionEnd

; $1 = 1 when $INSTDIR has this app's mark (its text is the identifier)
Function ${UN}IsAppFolder
  Push $0
  Push $2
  StrCpy $1 0
  ClearErrors
  FileOpen $0 "$INSTDIR\${INSTALLMARK}" r
  ${IfNot} ${Errors}
    FileRead $0 $2
    FileClose $0
    ${If} $2 == "${BUNDLEID}"
      StrCpy $1 1
    ${EndIf}
  ${EndIf}
  ClearErrors
  Pop $2
  Pop $0
FunctionEnd
!macroend
!insertmacro ANIME_APP_LOCK_FUNCTIONS ""
!insertmacro ANIME_APP_LOCK_FUNCTIONS "un."

; May the app be installed in $INSTDIR? $R9 = 1: the folder does not exist yet,
; is empty, or has this app's mark (this installer made it); 0: refused (another
; program's files may be there, it is a drive's root, or it is a file).
Function CheckInstallDir
  Push $0
  Push $1
  StrCpy $R9 0
  ; the folder the installed version was in, checked (its mark) before this
  ; installer ran its uninstaller from the reinstall page: the mark is gone with
  ; that version, the user's own files stay, and the new version goes back in
  ${If} $ApprovedDir != ""
  ${AndIf} $INSTDIR == $ApprovedDir
    StrCpy $R9 1
    Goto check_dir_done
  ${EndIf}
  ${GetRoot} "$INSTDIR" $0
  ${If} $0 != ""
    ${If} $INSTDIR == $0
    ${OrIf} $INSTDIR == "$0\"
      Goto check_dir_done
    ${EndIf}
  ${EndIf}
  ${IfNot} ${FileExists} "$INSTDIR\*.*"
    ; not a folder: nothing there yet (fine), or a file (refused)
    ${IfNot} ${FileExists} "$INSTDIR"
      StrCpy $R9 1
    ${EndIf}
    Goto check_dir_done
  ${EndIf}
  Call IsAppFolder
  ${If} $1 = 1
    StrCpy $R9 1
    Goto check_dir_done
  ${EndIf}
  ; an empty folder: only "." and ".." (one that cannot be read is refused)
  ClearErrors
  FindFirst $0 $1 "$INSTDIR\*.*"
  ${If} ${Errors}
    Goto check_dir_done
  ${EndIf}
  check_dir_next:
    ${If} $1 == ""
      StrCpy $R9 1
    ${ElseIf} $1 == "."
    ${OrIf} $1 == ".."
      FindNext $0 $1
      Goto check_dir_next
    ${EndIf}
  FindClose $0
  check_dir_done:
  Pop $1
  Pop $0
FunctionEnd

; Every mode, before anything changes: the folder (CheckInstallDir), or stop.
Function CheckInstallDirOrStop
  Call CheckInstallDir
  ${If} $R9 <> 1
    StrCpy $R6 "$(animeFolderRefused)"
    StrCpy $R5 ${EXIT_FOLDER_REFUSED}
    Call StopWith
  ${EndIf}
FunctionEnd

; The folder page (by hand): a refused folder is said at once, and the page stays.
Function DirectoryLeave
  Call CheckInstallDir
  ${If} $R9 <> 1
    MessageBox MB_ICONEXCLAMATION|MB_OK "$(animeFolderRefused)"
    Abort
  ${EndIf}
FunctionEnd

Name "${PRODUCTNAME}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"

; We don't actually use this value as default install path,
; it's just for nsis to append the product name folder in the directory selector
; https://nsis.sourceforge.io/Reference/InstallDir
!define PLACEHOLDER_INSTALL_DIR "placeholder\${PRODUCTNAME}"
InstallDir "${PLACEHOLDER_INSTALL_DIR}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${PRODUCTNAME}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

# additional plugins
!addplugindir "${ADDITIONALPLUGINSPATH}"

; Uninstaller signing command
!if "${UNINSTALLERSIGNCOMMAND}" != ""
  !uninstfinalize '${UNINSTALLERSIGNCOMMAND}'
!endif

; Handle install mode, `perUser`, `perMachine` or `both`
!if "${INSTALLMODE}" == "perMachine"
  RequestExecutionLevel admin
!endif

!if "${INSTALLMODE}" == "currentUser"
  RequestExecutionLevel user
!endif

!if "${INSTALLMODE}" == "both"
  !define MULTIUSER_MUI
  !define MULTIUSER_INSTALLMODE_INSTDIR "${PRODUCTNAME}"
  !define MULTIUSER_INSTALLMODE_COMMANDLINE
  !if "${ARCH}" == "x64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !else if "${ARCH}" == "arm64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !endif
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_KEY "${UNINSTKEY}"
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_VALUENAME "CurrentUser"
  !define MULTIUSER_INSTALLMODEPAGE_SHOWUSERNAME
  !define MULTIUSER_INSTALLMODE_FUNCTION RestorePreviousInstallLocation
  !define MULTIUSER_EXECUTIONLEVEL Highest
  !include MultiUser.nsh
!endif

; Installer icon
!if "${INSTALLERICON}" != ""
  !define MUI_ICON "${INSTALLERICON}"
!endif

; Installer sidebar image
!if "${SIDEBARIMAGE}" != ""
  !define MUI_WELCOMEFINISHPAGE_BITMAP "${SIDEBARIMAGE}"
!endif

; Enable header images for installer and uninstaller pages when either image is configured.
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
!else if "${UNINSTALLERHEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
!endif

; Installer header image
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE_BITMAP "${HEADERIMAGE}"
!endif

; Uninstaller header image
!if "${UNINSTALLERHEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE_UNBITMAP "${UNINSTALLERHEADERIMAGE}"
!endif

; Uninstaller icon
!if "${UNINSTALLERICON}" != ""
  !define MUI_UNICON "${UNINSTALLERICON}"
!endif

; Define registry key to store installer language
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${MANUPRODUCTKEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "Installer Language"

; Installer pages, must be ordered as they appear
; 1. Welcome Page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_WELCOME

; 2. License Page (if defined)
!if "${LICENSE}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MUI_PAGE_LICENSE "${LICENSE}"
!endif

; 3. Install mode (if it is set to `both`)
!if "${INSTALLMODE}" == "both"
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MULTIUSER_PAGE_INSTALLMODE
!endif

; 4. Custom page to ask user if he wants to reinstall/uninstall
;    only if a previous installation was detected
Var ReinstallPageCheck
Page custom PageReinstall PageLeaveReinstall

; Find a previous WiX installation and set $R6 to its uninstall registry key, or to "" if none.
;
; A WiX installer stores the installation info in registry
; using a UUID and so we have to loop through all keys under
; `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall`
; and check if `DisplayName` and `Publisher` keys match ${PRODUCTNAME} and ${MANUFACTURER}
;
; This has a potential issue that there maybe another installation that matches
; our ${PRODUCTNAME} and ${MANUFACTURER} but wasn't installed by our WiX installer,
; however, this should be fine since the user will have to confirm the uninstallation
; and they can chose to abort it if doesn't make sense.
Function FindWixInstall
  StrCpy $R6 ""
  StrCpy $0 0
  wix_loop:
    EnumRegKey $1 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall" $0
    StrCmp $1 "" wix_loop_done ; Exit loop if there is no more keys to loop on
    IntOp $0 $0 + 1
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "DisplayName"
    ReadRegStr $R1 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "Publisher"
    StrCmp "$R0$R1" "${PRODUCTNAME}${MANUFACTURER}" 0 wix_loop
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "UninstallString"
    ${StrCase} $R1 $R0 "L"
    ${StrLoc} $R0 $R1 "msiexec" ">"
    StrCmp $R0 0 0 wix_loop_done
    StrCpy $R6 "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1"
  wix_loop_done:
FunctionEnd

Function PageReinstall
  ; Uninstall previous WiX installation if exists.
  Call FindWixInstall
  ${If} $R6 != ""
    StrCpy $WixMode 1
    Goto compare_version
  ${EndIf}

  ; Check if there is an existing installation, if not, abort the reinstall page
  ReadRegStr $R0 SHCTX "${UNINSTKEY}" ""
  ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
  ${IfThen} "$R0$R1" == "" ${|} Abort ${|}

  ; Compare this installar version with the existing installation
  ; and modify the messages presented to the user accordingly
  compare_version:
  StrCpy $R4 "$(older)"
  ${If} $WixMode = 1
    ReadRegStr $R0 HKLM "$R6" "DisplayVersion"
  ${Else}
    ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ${EndIf}
  ${IfThen} $R0 == "" ${|} StrCpy $R4 "$(unknown)" ${|}

  nsis_tauri_utils::SemverCompare "${VERSION}" $R0
  Pop $R0

  ; Read the install choice header through $R5 so a custom language file that only
  ; defines the misspelled `choowHowToInstall` still shows its own text
  ; TODO: remove the `choowHowToInstall` fallback in a future major version
  StrCpy $R5 "$(chooseHowToInstall)"
  ${IfThen} $R5 == "" ${|} StrCpy $R5 "$(choowHowToInstall)" ${|}

  ; Reinstalling the same version
  ${If} $R0 = 0
    StrCpy $R1 "$(alreadyInstalledLong)"
    StrCpy $R2 "$(addOrReinstall)"
    StrCpy $R3 "$(uninstallBeforeInstalling)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(chooseMaintenanceOption)"
  ; Upgrading
  ${ElseIf} $R0 = 1
    StrCpy $R1 "$(olderOrUnknownVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    StrCpy $R3 "$(dontUninstall)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$R5"
  ; Downgrading
  ${ElseIf} $R0 = -1
    StrCpy $R1 "$(newerVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    !if "${ALLOWDOWNGRADES}" == "true"
      StrCpy $R3 "$(dontUninstall)"
    !else
      StrCpy $R3 "$(dontUninstallDowngrade)"
    !endif
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$R5"
  ${Else}
    Abort
  ${EndIf}

  ; Skip showing the page if passive
  ;
  ; Note that we don't call this earlier at the beginning
  ; of this function because we need to populate some variables
  ; related to current installed version if detected and whether
  ; we are downgrading or not.
  ${If} $PassiveMode = 1
    Call PageLeaveReinstall
  ${Else}
    nsDialogs::Create 1018
    Pop $R4
    ${IfThen} $(^RTL) = 1 ${|} nsDialogs::SetRTL $(^RTL) ${|}

    ${NSD_CreateLabel} 0 0 100% 24u $R1
    Pop $R1

    ${NSD_CreateRadioButton} 30u 50u -30u 8u $R2
    Pop $R2
    ${NSD_OnClick} $R2 PageReinstallUpdateSelection

    ${NSD_CreateRadioButton} 30u 70u -30u 8u $R3
    Pop $R3
    ; Disable this radio button if downgrading and downgrades are disabled
    !if "${ALLOWDOWNGRADES}" == "false"
      ${IfThen} $R0 = -1 ${|} EnableWindow $R3 0 ${|}
    !endif
    ${NSD_OnClick} $R3 PageReinstallUpdateSelection

    ; Check the first radio button if this the first time
    ; we enter this page or if the second button wasn't
    ; selected the last time we were on this page
    ${If} $ReinstallPageCheck <> 2
      SendMessage $R2 ${BM_SETCHECK} ${BST_CHECKED} 0
    ${Else}
      SendMessage $R3 ${BM_SETCHECK} ${BST_CHECKED} 0
    ${EndIf}

    ${NSD_SetFocus} $R2
    nsDialogs::Show
  ${EndIf}
FunctionEnd
Function PageReinstallUpdateSelection
  ${NSD_GetState} $R2 $R1
  ${If} $R1 == ${BST_CHECKED}
    StrCpy $ReinstallPageCheck 1
  ${Else}
    StrCpy $ReinstallPageCheck 2
  ${EndIf}
FunctionEnd
Function PageLeaveReinstall
  ${NSD_GetState} $R2 $R1

  ; If migrating from Wix, always uninstall
  ${If} $WixMode = 1
    Goto reinst_uninstall
  ${EndIf}

  ; In update mode, always proceeds without uninstalling
  ${If} $UpdateMode = 1
    Goto reinst_done
  ${EndIf}

  ; $R0 holds whether same(0)/upgrading(1)/downgrading(-1) version
  ; $R1 holds the radio buttons state:
  ;   1 => first choice was selected
  ;   0 => second choice was selected
  ${If} $R0 = 0 ; Same version, proceed
    ${If} $R1 = 1              ; User chose to add/reinstall
      Goto reinst_done
    ${Else}                    ; User chose to uninstall before reinstalling
      Goto reinst_uninstall
    ${EndIf}
  ${ElseIf} $R0 = 1 ; Upgrading
    ${If} $R1 = 1              ; User chose to uninstall
      Goto reinst_uninstall
    ${Else}
      Goto reinst_done         ; User chose NOT to uninstall
    ${EndIf}
  ${ElseIf} $R0 = -1 ; Downgrading
    ${If} $R1 = 1              ; User chose to uninstall
      Goto reinst_uninstall
    ${Else}
      Goto reinst_done         ; User chose NOT to uninstall
    ${EndIf}
  ${EndIf}

  reinst_uninstall:
    ; anime-desktop: before the installed version goes, the folder the new one
    ; goes to must be one it may go to (passive: checked in .onInit as well; by
    ; hand its page comes after this one), so the installed version is never
    ; removed with nothing installed after it
    Call CheckInstallDir
    ${If} $R9 <> 1
      ${If} $PassiveMode = 1
        StrCpy $R6 "$(animeFolderRefused)"
        StrCpy $R5 ${EXIT_FOLDER_REFUSED}
        Call StopWith
      ${EndIf}
      MessageBox MB_ICONEXCLAMATION|MB_OK "$(animeFolderRefused)"
      Abort
    ${EndIf}
    ; the installed version's folder, where its uninstaller runs: one with this
    ; app's mark is installed to again afterwards, whatever the user's own files
    ; (kept by the uninstaller) are left in it once the mark went with that version
    StrCpy $ApprovedDir ""
    StrCpy $4 ""
    ${If} $WixMode = 0
      ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
      ${If} $4 != ""
        Push $INSTDIR
        StrCpy $INSTDIR $4
        Call IsAppFolder
        Pop $INSTDIR
        ${If} $1 = 1
          StrCpy $ApprovedDir $4
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ; no app may run while the installed version is uninstalled, and none may
    ; start before the new one is in place: the app's lock is taken here and kept
    ; through that uninstaller (told with /LOCKHELD) and the install (given back at
    ; the end of Section Install). An app that runs is said here, never closed
    Call TakeAppLock
    ${If} $R9 <> 1
      ${If} $R8 == "installer"
        StrCpy $R6 "$(animeOtherInstaller)"
      ${Else}
        StrCpy $R6 "$(animeAppOpen)"
      ${EndIf}
      ${If} $PassiveMode = 1
        StrCpy $R5 ${EXIT_APP_RUNNING}
        Call StopWith
      ${EndIf}
      MessageBox MB_ICONEXCLAMATION|MB_OK "$R6"
      Abort
    ${EndIf}
    HideWindow
    ClearErrors

    ${If} $WixMode = 1
      ReadRegStr $R1 HKLM "$R6" "UninstallString"
      ExecWait '$R1' $0
    ${Else}
      ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
      ${IfThen} $UpdateMode = 1 ${|} StrCpy $R1 "$R1 /UPDATE" ${|} ; append /UPDATE
      ${IfThen} $PassiveMode = 1 ${|} StrCpy $R1 "$R1 /P" ${|} ; append /P
      StrCpy $R1 "$R1 /LOCKHELD" ; anime-desktop: this installer holds the app's lock for it
      StrCpy $R1 "$R1 _?=$4" ; append uninstall directory
      ExecWait '$R1' $0
    ${EndIf}

    BringToFront

    ${IfThen} ${Errors} ${|} StrCpy $0 2 ${|} ; ExecWait failed, set fake exit code

    ${If} $0 <> 0
    ${OrIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      ; User cancelled wix uninstaller? return to select un/reinstall page
      ${If} $WixMode = 1
      ${AndIf} $0 = 1602
        Abort
      ${EndIf}

      ; User cancelled NSIS uninstaller? return to select un/reinstall page
      ${If} $0 = 1
        Abort
      ${EndIf}

      ; anime-desktop: an uninstaller of a build before /LOCKHELD finds the lock
      ; held and stops (nothing deleted): said so, the lock is kept for the install
      ${If} $WixMode = 0
      ${AndIf} $0 = ${EXIT_APP_RUNNING}
        MessageBox MB_ICONEXCLAMATION "$(animeOldUninstaller)"
        Abort
      ${EndIf}

      ; Other errors? show generic error message and return to select un/reinstall page
      MessageBox MB_ICONEXCLAMATION "$(unableToUninstall)"
      Abort
    ${EndIf}

    ; The NSIS uninstaller was run in place (`_?=`), so it cannot delete itself
    ; and the install directory, clean them up here once the uninstall succeeded
    ; https://nsis.sourceforge.io/Docs/Chapter3.html#:~:text=path%20contains%20spaces.-,3.2.3%20Examples,-installer.exe%20/NCRC
    ${If} $WixMode = 0
    ${AndIf} $4 != ""
      Delete "$4\uninstall.exe"
      RMDir "$4"
    ${EndIf}
  reinst_done:
FunctionEnd

; 5. Choose install directory page
; anime-desktop: a folder with other files (another program's) is refused here
; (DirectoryLeave), and checked again before anything is written (every mode)
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE DirectoryLeave
!insertmacro MUI_PAGE_DIRECTORY

; 6. Start menu shortcut page
Var AppStartMenuFolder
!if "${STARTMENUFOLDER}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !define MUI_STARTMENUPAGE_DEFAULTFOLDER "${STARTMENUFOLDER}"
!else
  !define MUI_PAGE_CUSTOMFUNCTION_PRE Skip
!endif
!insertmacro MUI_PAGE_STARTMENU Application $AppStartMenuFolder

; 7. Installation page
!insertmacro MUI_PAGE_INSTFILES

; 8. Finish page
;
; Don't auto jump to finish page after installation page,
; because the installation page has useful info that can be used debug any issues with the installer.
!define MUI_FINISHPAGE_NOAUTOCLOSE
; Use show readme button in the finish page as a button create a desktop shortcut
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateOrUpdateDesktopShortcut
; Show run app after installation.
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION RunMainBinary
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_FINISH

Function RunMainBinary
  nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
FunctionEnd

; Uninstaller Pages
; 1. Confirm uninstall page
; anime-desktop: no "Delete the application data" check box. Uninstalling
; never removes the user's data (%APPDATA%\${BUNDLEID}: the database, the
; play journal); see docs/installer-updater.md
!define MUI_PAGE_CUSTOMFUNCTION_PRE un.SkipIfPassive
!insertmacro MUI_UNPAGE_CONFIRM

; 2. Uninstalling Page
!insertmacro MUI_UNPAGE_INSTFILES

;Languages
; PageReinstall reads the misspelled `choowHowToInstall` as a fallback, and makensis warns
; about a language string that is read but never set, so default it to an empty string for
; every language. This runs before the language files are included, so a custom language
; file that only defines the old spelling overrides the default and the fallback shows its
; text. `0` as the language id means the language inserted right above.
; TODO: remove the `choowHowToInstall` fallback in a future major version
{{#each languages}}
!insertmacro MUI_LANGUAGE "{{this}}"
LangString choowHowToInstall 0 ""
{{/each}}
!insertmacro MUI_RESERVEFILE_LANGDLL
{{#each language_files}}
  !include "{{this}}"
{{/each}}

; anime-desktop: what the app's lock and the folder check say (tauri.conf.json's languages)
LangString animeAppOpen ${LANG_TRADCHINESE} "${PRODUCTNAME} 還開著（也可能開在這個 Windows 使用者的另一個登入工作階段）。$\n$\n安裝程式不會關掉它：請先自己關掉 ${PRODUCTNAME}。什麼都還沒改。"
LangString animeAppOpen ${LANG_ENGLISH} "${PRODUCTNAME} is still open (perhaps in another logon session of this Windows user).$\n$\nThe installer does not close it: close ${PRODUCTNAME} first. Nothing was changed."
LangString animeAppOpenUpdate ${LANG_TRADCHINESE} "${PRODUCTNAME} 還開著，這次沒有更新，什麼都沒改。$\n$\n下次關閉或打開 ${PRODUCTNAME} 時會再試一次。"
LangString animeAppOpenUpdate ${LANG_ENGLISH} "${PRODUCTNAME} is still open, so it was not updated this time. Nothing was changed.$\n$\nThe update is tried again the next time ${PRODUCTNAME} is closed or opened."
LangString animeOtherInstaller ${LANG_TRADCHINESE} "另一個 ${PRODUCTNAME} 的安裝或解除安裝程式正在執行：等它結束再試。什麼都還沒改。"
LangString animeOtherInstaller ${LANG_ENGLISH} "Another ${PRODUCTNAME} installer or uninstaller is running: try again when it is done. Nothing was changed."
LangString animeNoLock ${LANG_TRADCHINESE} "讀不到這個 Windows 使用者的資料，沒辦法確定 ${PRODUCTNAME} 有沒有開著，所以不繼續。什麼都還沒改。"
LangString animeNoLock ${LANG_ENGLISH} "This Windows user could not be read, so whether ${PRODUCTNAME} is open cannot be told; not going on. Nothing was changed."
LangString animeCloseAndRetry ${LANG_TRADCHINESE} "關掉以後按「重試」，或按「取消」離開。"
LangString animeCloseAndRetry ${LANG_ENGLISH} "Close it and click Retry, or click Cancel to leave."
LangString animeFolderRefused ${LANG_TRADCHINESE} "不能安裝到這個資料夾：$INSTDIR$\n$\n裡面已經有別的檔案（可能是別的程式的），或它是磁碟的根目錄。請選一個空的（或還不存在的）資料夾，或原本安裝 ${PRODUCTNAME} 的資料夾。什麼都還沒改。"
LangString animeFolderRefused ${LANG_ENGLISH} "${PRODUCTNAME} cannot be installed in this folder: $INSTDIR$\n$\nIt already holds other files (perhaps another program's), or it is a drive's root. Choose an empty (or new) folder, or the folder ${PRODUCTNAME} was installed in. Nothing was changed."
LangString animeMarkFailed ${LANG_TRADCHINESE} "無法確認 $INSTDIR 的安裝標記。請檢查磁碟空間和資料夾權限後再試一次。"
LangString animeMarkFailed ${LANG_ENGLISH} "Could not verify the installation mark in $INSTDIR. Check disk space and folder permissions, then retry."
LangString animeNotAppFolder ${LANG_TRADCHINESE} "這個資料夾沒有 ${PRODUCTNAME} 安裝程式留下的標記（${INSTALLMARK}）：$INSTDIR$\n$\n它不是 ${PRODUCTNAME} 安裝的，解除安裝程式不刪任何檔案。"
LangString animeNotAppFolder ${LANG_ENGLISH} "This folder has no mark of the ${PRODUCTNAME} installer (${INSTALLMARK}): $INSTDIR$\n$\n${PRODUCTNAME} was not installed here; the uninstaller deletes nothing."
LangString animeOldUninstaller ${LANG_TRADCHINESE} "已安裝版本的解除安裝程式不認得這個安裝程式拿著的鎖（它是較舊的版本），所以停了下來，沒有刪任何檔案。$\n$\n請改選「增加或重新安裝元件」或「請勿解除安裝」直接裝上去，或先從 Windows 的「設定 → 應用程式」解除安裝它。"
LangString animeOldUninstaller ${LANG_ENGLISH} "The installed version's uninstaller does not know the lock this installer holds (it is an older build), so it stopped and deleted nothing.$\n$\nChoose Add/Reinstall or Do not uninstall to install over it, or uninstall it from Windows Settings > Apps first."

Function .onInit
  ${GetOptions} $CMDLINE "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/NS" $NoShortcutMode
  ${IfNot} ${Errors}
    StrCpy $NoShortcutMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}

  !if "${DISPLAYLANGUAGESELECTOR}" == "true"
    !insertmacro MUI_LANGDLL_DISPLAY
  !endif

  !insertmacro SetContext

  ; anime-desktop: a /D= that NSIS did not take (a drive's root, a path that is
  ; not a folder's) leaves the placeholder, and the install would silently go to
  ; the default or the last place instead (measured): silent, passive
  ; and update installs stop there (exit 4); by hand the folder page shows where
  ; it will go. NSIS cuts /D= out of $CMDLINE, so the process's own command line
  ; is read
  ${If} $INSTDIR == "${PLACEHOLDER_INSTALL_DIR}"
    System::Call 'kernel32::GetCommandLineW() t .r0'
    ${StrLoc} $1 $0 " /D=" ">"
    ${If} $1 != ""
      ${If} ${Silent}
      ${OrIf} $PassiveMode = 1
      ${OrIf} $UpdateMode = 1
        IntOp $1 $1 + 4
        StrCpy $INSTDIR $0 "" $1
        StrCpy $R6 "$(animeFolderRefused)"
        StrCpy $R5 ${EXIT_FOLDER_REFUSED}
        Call StopWith
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ${If} $INSTDIR == "${PLACEHOLDER_INSTALL_DIR}"
    ; Set default install location
    !if "${INSTALLMODE}" == "perMachine"
      ${If} ${RunningX64}
        !if "${ARCH}" == "x64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else if "${ARCH}" == "arm64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else
          StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
        !endif
      ${Else}
        StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
      ${EndIf}
    !else if "${INSTALLMODE}" == "currentUser"
      StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
    !endif

    Call RestorePreviousInstallLocation
  ${EndIf}


  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_INIT
  !endif

  ; Abort downgrades if they are disabled, in the modes that skip the reinstall page choice:
  ; silent, passive and update
  !if "${ALLOWDOWNGRADES}" == "false"
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    ; Compare with the same installation the reinstall page would: a WiX one first
    Call FindWixInstall
    ${If} $R6 != ""
      ReadRegStr $R0 HKLM "$R6" "DisplayVersion"
    ${Else}
      ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
    ${EndIf}
    nsis_tauri_utils::SemverCompare "${VERSION}" $R0
    Pop $R0
    ; If downgrading
    ${If} $R0 = -1
      ${If} ${Silent}
        System::Call 'kernel32::AttachConsole(i -1)i.r0'
        ${If} $0 <> 0
          System::Call 'kernel32::GetStdHandle(i -11)i.r0'
          System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
          FileWrite $0 "$(silentDowngrades)"
        ${EndIf}
      ${Else}
        MessageBox MB_ICONSTOP "$(silentDowngrades)"
      ${EndIf}
      Abort
    ${EndIf}
  ${EndIf}
  !endif

  ; anime-desktop: silent, passive and update installs check the folder here,
  ; before anything (a passive reinstall runs the installed version's
  ; uninstaller from the reinstall page, before the sections); by hand it is
  ; checked on the folder page. Either way again in Section -AnimePrepare
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    Call CheckInstallDirOrStop
  ${EndIf}
FunctionEnd

; anime-desktop: before anything changes, in every mode (by hand, silent,
; passive, the app's update): the folder is checked, and the app's lock is
; taken (kept until the files are in place, the end of Section Install)
Section -AnimePrepare
  Call CheckInstallDirOrStop
  Call TakeAppLockOrStop
SectionEnd

Section WebView2
  ; Check if Webview2 is already installed and skip this section
  ${If} ${RunningX64}
    ReadRegStr $4 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${Else}
    ReadRegStr $4 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${EndIf}
  ${If} $4 == ""
    ReadRegStr $4 HKCU "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${EndIf}

  ${If} $4 == ""
    ; Webview2 installation
    ;
    ; Skip if updating
    ${If} $UpdateMode <> 1
      ; anime-desktop: only the bootstrapper inside this installer (embedBootstrapper,
      ; checked when the installer was built); nothing is downloaded here (no NSISdl,
      ; which only speaks plain http). It goes into this run's own temporary folder
      ; ($PLUGINSDIR, removed when the installer ends) and runs by its quoted path.
      ; (Microsoft's bootstrapper then fetches the WebView2 runtime over https itself.)
      InitPluginsDir
      StrCpy $6 "$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe"
      File "/oname=$6" "${WEBVIEW2BOOTSTRAPPERPATH}"

      DetailPrint "$(installingWebview2)"
      ; $6 holds the path to the webview2 installer
      ClearErrors
      ExecWait '"$6" ${WEBVIEW2INSTALLERARGS} /install' $1
      ${If} ${Errors}
      ${OrIf} $1 <> 0
        DetailPrint "$(webview2InstallError)"
        Abort "$(webview2AbortError)"
      ${EndIf}
      DetailPrint "$(webview2InstallSuccess)"
    ${EndIf}
  ${EndIf}
  ; anime-desktop: no "minimum WebView2 version" path (it ran the Edge updater
  ; found on the computer, which downloads; minimumWebview2Version is refused above)
SectionEnd

Section Install
  SetOutPath $INSTDIR

  ; anime-desktop: this folder is the app's from now on: the mark is written
  ; before any other file (a later install here, and the uninstaller, check it)
  ; Never truncate an existing mark on upgrade. Only remove a failed new mark.
  Call IsAppFolder
  ${If} $1 <> 1
    ${If} ${FileExists} "$INSTDIR\${INSTALLMARK}"
      Abort "$(animeMarkFailed)"
    ${EndIf}
    ClearErrors
    FileOpen $0 "$INSTDIR\${INSTALLMARK}" w
    ${If} ${Errors}
      Abort "$(animeMarkFailed)"
    ${EndIf}
    FileWrite $0 "${BUNDLEID}"
    FileClose $0
    Call IsAppFolder
    ${If} $1 <> 1
      Delete "$INSTDIR\${INSTALLMARK}"
      Abort "$(animeMarkFailed)"
    ${EndIf}
  ${EndIf}

  !ifmacrodef NSIS_HOOK_PREINSTALL
    !insertmacro NSIS_HOOK_PREINSTALL
  !endif

  ; anime-desktop: no CheckIfAppIsRunning (it closed the app through the Restart
  ; Manager): the app's lock was taken in Section -AnimePrepare, so no app runs

  ; Copy main executable
  File "${MAINBINARYSRCPATH}"

  ; Copy resources
  {{#each resources_dirs}}
    CreateDirectory "$INSTDIR\\{{this}}"
  {{/each}}
  {{#each resources}}
    File /a "/oname={{this.[1]}}" "{{no-escape @key}}"
  {{/each}}

  ; Copy external binaries
  {{#each binaries}}
    File /a "/oname={{this}}" "{{no-escape @key}}"
  {{/each}}

  ; Create file associations
  {{#each file_associations as |association| ~}}
    {{#each association.ext as |ext| ~}}
       !insertmacro APP_ASSOCIATE "{{ext}}" "{{or association.name ext}}" "{{association-description association.description ext}}" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0" "Open with ${PRODUCTNAME}" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
    {{/each}}
  {{/each}}

  ; Register deep links
  {{#each deep_link_protocols as |protocol| ~}}
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "URL Protocol" ""
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "" "URL:${BUNDLEID} protocol"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\DefaultIcon" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  {{/each}}

  ; Create uninstaller
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Save $INSTDIR in registry for future installations
  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR

  !if "${INSTALLMODE}" == "both"
    ; Save install mode to be selected by default for the next installation such as updating
    ; or when uninstalling
    WriteRegStr SHCTX "${UNINSTKEY}" $MultiUser.InstallMode 1
  !endif

  ; Remove old main binary if it doesn't match new main binary name
  ReadRegStr $OldMainBinaryName SHCTX "${UNINSTKEY}" "MainBinaryName"
  ${If} $OldMainBinaryName != ""
  ${AndIf} $OldMainBinaryName != "${MAINBINARYNAME}.exe"
    ; anime-desktop: only a file name in this folder, never a path elsewhere
    ${StrLoc} $0 $OldMainBinaryName "\" ">"
    ${StrLoc} $1 $OldMainBinaryName "/" ">"
    ${StrLoc} $2 $OldMainBinaryName ":" ">"
    ${If} "$0$1$2" == ""
      Delete "$INSTDIR\$OldMainBinaryName"
    ${EndIf}
  ${EndIf}

  ; Save current MAINBINARYNAME for future updates
  WriteRegStr SHCTX "${UNINSTKEY}" "MainBinaryName" "${MAINBINARYNAME}.exe"

  ; Registry information for add/remove programs
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr SHCTX "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoModify" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" "1"

  ${GetSize} "$INSTDIR" "/M=uninstall.exe /S=0K /G=0" $0 $1 $2
  IntOp $0 $0 + ${ESTIMATEDSIZE}
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" "$0"

  !if "${HOMEPAGE}" != ""
    WriteRegStr SHCTX "${UNINSTKEY}" "URLInfoAbout" "${HOMEPAGE}"
    WriteRegStr SHCTX "${UNINSTKEY}" "URLUpdateInfo" "${HOMEPAGE}"
    WriteRegStr SHCTX "${UNINSTKEY}" "HelpLink" "${HOMEPAGE}"
  !endif

  ; Create start menu shortcut
  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
    Call CreateOrUpdateStartMenuShortcut
  !insertmacro MUI_STARTMENU_WRITE_END

  ; Create desktop shortcut for silent and passive installers
  ; because finish page will be skipped
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call CreateOrUpdateDesktopShortcut
  ${EndIf}

  !ifmacrodef NSIS_HOOK_POSTINSTALL
    !insertmacro NSIS_HOOK_POSTINSTALL
  !endif

  ; anime-desktop: the files are in place: the app's lock is given back, so the
  ; app may start again (/R in .onInstSuccess, the finish page's check box)
  Call ReleaseAppLock

  ; Auto close this page for passive mode
  ${If} $PassiveMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

Function .onInstSuccess
  ; Check for `/R` flag only in silent and passive installers because
  ; GUI installer has a toggle for the user to (re)start the app
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    ${GetOptions} $CMDLINE "/R" $R0
    ${IfNot} ${Errors}
      ${GetOptions} $CMDLINE "/ARGS" $R0
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "$R0"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function un.onInit
  !insertmacro SetContext

  ; anime-desktop: only a folder this app's installer made (its mark) is
  ; uninstalled from; an uninstall.exe copied or left anywhere else deletes
  ; nothing. Checked first, before anything is asked (the language box)
  Call un.IsAppFolder
  ${If} $1 <> 1
    StrCpy $R6 "$(animeNotAppFolder)"
    StrCpy $R5 ${EXIT_FOLDER_REFUSED}
    Call un.StopWith
  ${EndIf}

  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_UNINIT
  !endif

  !insertmacro MUI_UNGETLANGUAGE

  ${GetOptions} $CMDLINE "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}

  ; anime-desktop: started from an installer's reinstall page, which holds the
  ; app's lock through this uninstall and the install after it (un.TakeAppLockOrStop)
  ${GetOptions} $CMDLINE "/LOCKHELD" $LockHeld
  ${IfNot} ${Errors}
    StrCpy $LockHeld 1
  ${EndIf}
FunctionEnd

Section Uninstall

  !ifmacrodef NSIS_HOOK_PREUNINSTALL
    !insertmacro NSIS_HOOK_PREUNINSTALL
  !endif

  ; anime-desktop: no CheckIfAppIsRunning (it closed the app through the Restart
  ; Manager). The app's lock is taken first, kept until the files are gone: an
  ; app that runs is never closed, the uninstall stops (nothing deleted)
  Call un.TakeAppLockOrStop

  ; Delete the app directory and its content from disk
  ; (anime-desktop: only the files this installer put here, by name; the folder
  ; itself only once it is empty)
  ; Keep the mark, uninstaller and registration for a retry if any payload
  ; is locked. The in-place uninstaller itself is removed by its caller.
  ClearErrors
  Delete "$INSTDIR\${MAINBINARYNAME}.exe"

  ; Delete resources
  {{#each resources}}
    Delete "$INSTDIR\\{{this.[1]}}"
  {{/each}}

  ; Delete external binaries
  {{#each binaries}}
    Delete "$INSTDIR\\{{this}}"
  {{/each}}
  ${If} ${Errors}
    Abort "$(unableToUninstall)"
  ${EndIf}

  ; Delete app associations
  {{#each file_associations as |association| ~}}
    {{#each association.ext as |ext| ~}}
      !insertmacro APP_UNASSOCIATE "{{ext}}" "{{or association.name ext}}"
    {{/each}}
  {{/each}}

  ; Delete deep links
  {{#each deep_link_protocols as |protocol| ~}}
    ReadRegStr $R7 SHCTX "Software\Classes\\{{protocol}}\shell\open\command" ""
    ${If} $R7 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
      DeleteRegKey SHCTX "Software\Classes\\{{protocol}}"
    ${EndIf}
  {{/each}}


  ; Delete uninstaller
  Delete "$INSTDIR\uninstall.exe"

  ; anime-desktop: the mark goes last (an interrupted uninstall can run again)
  Delete "$INSTDIR\${INSTALLMARK}"

  ; anime-desktop: folders only when empty (no /REBOOTOK: nothing is left to
  ; be deleted at the next restart)
  {{#each resources_ancestors}}
  RMDir "$INSTDIR\\{{this}}"
  {{/each}}
  RMDir "$INSTDIR"

  ; Remove shortcuts if not updating
  ${If} $UpdateMode <> 1
    !insertmacro DeleteAppUserModelId

    ; Remove start menu shortcut
    !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
    !insertmacro IsShortcutTarget "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
      Delete "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
      RMDir "$SMPROGRAMS\$AppStartMenuFolder"
    ${EndIf}
    !insertmacro IsShortcutTarget "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk"
      Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    ${EndIf}

    ; Remove desktop shortcuts
    !insertmacro IsShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      !insertmacro UnpinShortcut "$DESKTOP\${PRODUCTNAME}.lnk"
      Delete "$DESKTOP\${PRODUCTNAME}.lnk"
    ${EndIf}
  ${EndIf}

  ; Remove registry information for add/remove programs
  !if "${INSTALLMODE}" == "both"
    DeleteRegKey SHCTX "${UNINSTKEY}"
  !else if "${INSTALLMODE}" == "perMachine"
    DeleteRegKey HKLM "${UNINSTKEY}"
  !else
    DeleteRegKey HKCU "${UNINSTKEY}"
  !endif

  ; Removes the Autostart entry for ${PRODUCTNAME} from the HKCU Run key if it exists.
  ; This ensures the program does not launch automatically after uninstallation if it exists.
  ; If it doesn't exist, it does nothing.
  ; We do this when not updating (to preserve the registry value on updates)
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
  ${EndIf}

  ; anime-desktop: the user's data is never removed here (no check box, see
  ; above). Only the updater's download cache goes, in NSIS_HOOK_POSTUNINSTALL
  ; (nsis/hooks.nsh)

  !ifmacrodef NSIS_HOOK_POSTUNINSTALL
    !insertmacro NSIS_HOOK_POSTUNINSTALL
  !endif

  ; anime-desktop: everything is removed: the app's lock is given back
  Call un.ReleaseAppLock

  ; Auto close if passive mode or updating
  ${If} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

Function RestorePreviousInstallLocation
  ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
  StrCmp $4 "" +2 0
    StrCpy $INSTDIR $4
FunctionEnd

Function Skip
  Abort
FunctionEnd

Function SkipIfPassive
  ${IfThen} $PassiveMode = 1  ${|} Abort ${|}
FunctionEnd
Function un.SkipIfPassive
  ${IfThen} $PassiveMode = 1  ${|} Abort ${|}
FunctionEnd

Function CreateOrUpdateStartMenuShortcut
  ; We used to use product name as MAINBINARYNAME
  ; migrate old shortcuts to target the new MAINBINARYNAME
  StrCpy $R0 0

  !insertmacro IsShortcutTarget "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\$OldMainBinaryName"
  Pop $0
  ${If} $0 = 1
    !insertmacro SetShortcutTarget "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $R0 1
  ${EndIf}

  !insertmacro IsShortcutTarget "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\$OldMainBinaryName"
  Pop $0
  ${If} $0 = 1
    !insertmacro SetShortcutTarget "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $R0 1
  ${EndIf}

  ${If} $R0 = 1
    Return
  ${EndIf}

  ; Skip creating shortcut if in update mode or no shortcut mode
  ; but always create if migrating from wix
  ${If} $WixMode = 0
    ${If} $UpdateMode = 1
    ${OrIf} $NoShortcutMode = 1
      Return
    ${EndIf}
  ${EndIf}

  !if "${STARTMENUFOLDER}" != ""
    CreateDirectory "$SMPROGRAMS\$AppStartMenuFolder"
    CreateShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    !insertmacro SetLnkAppUserModelId "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
  !else
    CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    !insertmacro SetLnkAppUserModelId "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  !endif
FunctionEnd

Function CreateOrUpdateDesktopShortcut
  ; We used to use product name as MAINBINARYNAME
  ; migrate old shortcuts to target the new MAINBINARYNAME
  !insertmacro IsShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\$OldMainBinaryName"
  Pop $0
  ${If} $0 = 1
    !insertmacro SetShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Return
  ${EndIf}

  ; Skip creating shortcut if in update mode or no shortcut mode
  ; but always create if migrating from wix
  ${If} $WixMode = 0
    ${If} $UpdateMode = 1
    ${OrIf} $NoShortcutMode = 1
      Return
    ${EndIf}
  ${EndIf}

  CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  !insertmacro SetLnkAppUserModelId "$DESKTOP\${PRODUCTNAME}.lnk"
FunctionEnd
