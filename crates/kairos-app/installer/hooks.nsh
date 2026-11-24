; Kairos installer hooks (see docs/RELEASING.md).
;
; Tauri's per-user default install folder is $LOCALAPPDATA\<product name>, which is also where
; Kairos keeps its data (config, conversations, memory). Install the program next to it instead,
; so the program folder and the data folder never mix and uninstalling cannot touch the data.
; A folder the user chose (or passed with /D=) is left alone.
!macro NSIS_HOOK_PREINSTALL
  ${If} "$INSTDIR" == "$LOCALAPPDATA\${PRODUCTNAME}"
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\${PRODUCTNAME}"
    SetOutPath "$INSTDIR"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
!macroend

!macro NSIS_HOOK_PREUNINSTALL
!macroend

; Uninstalling removes what the program registered for the current user, so nothing points at a
; deleted program: the "start with Windows" entry and the toast identity. It never touches the
; data folder (%LOCALAPPDATA%\Kairos). An upgrade over an existing install (/UPDATE) keeps both.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Kairos"
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Kairos"
    DeleteRegKey HKCU "Software\Classes\AppUserModelId\${BUNDLEID}"
  ${EndIf}
!macroend
