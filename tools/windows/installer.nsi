; ShareZone for Windows: per-user installer, no administrator rights (DESIGN.md §12.6).
; Built by tools/build-windows.sh:  makensis -DVERSION=… -DEXE=… -DICON=… -DOUT=… installer.nsi
; Silent: ShareZone-Setup.exe /S      Uninstall: Settings → Apps → ShareZone
Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!include "MUI2.nsh"
!include "x64.nsh"
!include "WinVer.nsh"

!define APP "ShareZone"
!define RUN "Software\Microsoft\Windows\CurrentVersion\Run"
!define UNINST "Software\Microsoft\Windows\CurrentVersion\Uninstall\ShareZone"
!define VERB "Software\Classes\*\shell\ShareZone"
!define AUMID "Software\Classes\AppUserModelId\dev.sharezone.ShareZone"

Name "${APP}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\ShareZone"
InstallDirRegKey HKCU "${UNINST}" "InstallLocation"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "FileDescription" "${APP} Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "ShareZone"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\sharezone.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "German"

; Ask a running ShareZone to exit, and wait until its program file can be replaced.
!macro STOP_APP un
Function ${un}StopApp
  IfFileExists "$INSTDIR\sharezone.exe" 0 done
  ExecWait '"$INSTDIR\sharezone.exe" --quit'
  StrCpy $0 0
  wait:
    ClearErrors
    FileOpen $1 "$INSTDIR\sharezone.exe" a
    IfErrors busy
    FileClose $1
    Goto done
  busy:
    IntOp $0 $0 + 1
    IntCmp $0 40 ask
    Sleep 250
    Goto wait
  ask:
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "ShareZone is still running. Quit it from its tray icon, then try again." /SD IDCANCEL IDRETRY again
    SetErrorLevel 2
    Quit
  again:
    StrCpy $0 0
    Goto wait
  done:
FunctionEnd
!macroend
!insertmacro STOP_APP ""
!insertmacro STOP_APP "un."

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_OK|MB_ICONSTOP "ShareZone needs 64-bit Windows 10 or 11." /SD IDOK
    SetErrorLevel 2
    Quit
  ${EndIf}
FunctionEnd

Section "Install"
  Call StopApp
  SetOutPath "$INSTDIR"
  File "/oname=sharezone.exe" "${EXE}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortcut "$SMPROGRAMS\ShareZone.lnk" "$INSTDIR\sharezone.exe"
  ; "Send to" hands over the whole selection at once; the context menu entry starts the program
  ; once per file, which the app puts back together.
  CreateShortcut "$SENDTO\ShareZone.lnk" "$INSTDIR\sharezone.exe" "--share"
  WriteRegStr HKCU "${VERB}" "" "Share with ShareZone"
  WriteRegStr HKCU "${VERB}" "Icon" "$INSTDIR\sharezone.exe,0"
  WriteRegStr HKCU "${VERB}\command" "" '"$INSTDIR\sharezone.exe" --share "%1"'

  WriteRegStr HKCU "${UNINST}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNINST}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST}" "Publisher" "${APP}"
  WriteRegStr HKCU "${UNINST}" "DisplayIcon" "$INSTDIR\sharezone.exe,0"
  WriteRegStr HKCU "${UNINST}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST}" "NoRepair" 1
  SectionGetSize 0 $0
  WriteRegDWORD HKCU "${UNINST}" "EstimatedSize" $0
SectionEnd

; The user's ShareZone data (%LOCALAPPDATA%\ShareZone) and received files stay.
Section "Uninstall"
  Call un.StopApp
  Delete "$INSTDIR\sharezone.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\ShareZone.lnk"
  Delete "$SENDTO\ShareZone.lnk"
  DeleteRegKey HKCU "${VERB}"
  DeleteRegKey HKCU "${AUMID}"
  DeleteRegKey HKCU "${UNINST}"
  DeleteRegValue HKCU "${RUN}" "ShareZone"
SectionEnd
