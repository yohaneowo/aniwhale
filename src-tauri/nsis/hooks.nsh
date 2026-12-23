; anime-desktop installer hooks (bundle.windows.nsis.installerHooks).
;
; Uninstalling (not an update) removes what the installer and the updater
; made, and never the user's data: %APPDATA%\${BUNDLEID} (the database, the
; play journal, tables, danmaku) stays, so a reinstall picks up where it left.

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    ; the updater's download cache (a downloaded new version waiting to be installed)
    SetShellVarContext current
    RMDir /r "$LOCALAPPDATA\${BUNDLEID}\updates"
    RMDir "$LOCALAPPDATA\${BUNDLEID}"
    ; where the app was installed and the installer's language (registry only)
    DeleteRegKey HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"
  ${EndIf}
!macroend
