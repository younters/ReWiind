; Current-user install. The app owns the separate profile in Roaming AppData.
Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID zlib
AllowSkipFiles off
Name "ReWiind"
OutFile "ReWiind-${VERSION}-windows-x86_64-setup.exe"
BrandingText "ReWiind ${VERSION}"

!include "MUI2.nsh"
!include "x64.nsh"
!include "files.nsh"
!define HOME "https://github.com/younters/ReWiind"
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ReWiind"
!define LINK "$SMPROGRAMS\ReWiind.lnk"
!define MUI_ICON "ReWiind.ico"
!define MUI_UNICON "ReWiind.ico"
!define MUI_WELCOMEFINISHPAGE_BITMAP "setup.bmp"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "ReWiind"
VIAddVersionKey "CompanyName" "younters"
VIAddVersionKey "FileDescription" "ReWiind Setup"
VIAddVersionKey "LegalCopyright" "Copyright (c) 2026 younters"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!define MUI_WELCOMEPAGE_TITLE "Install ReWiind"
!define MUI_WELCOMEPAGE_TEXT "Setup will install ReWiind ${VERSION} and its game compiler for your Windows account. You can open ReWiind from the Start menu.$\r$\n$\r$\nClose ReWiind before you continue. Your games, saves and settings will stay where they are."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "ReWiind is ready"
!define MUI_FINISHPAGE_TEXT "To add a game, drop a disc image or a folder of games onto the library."
!define MUI_FINISHPAGE_RUN "$INSTDIR\ReWiind.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open ReWiind"
!insertmacro MUI_PAGE_FINISH
!define MUI_UNCONFIRMPAGE_TEXT_TOP "Remove ReWiind and its compiler from this account? Your games, saves, settings and backups will stay on this computer."
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Var Stage
Var Installed

!macro Stop text
    MessageBox MB_OK|MB_ICONSTOP "${text}" /SD IDOK
    SetErrorLevel 2
    Abort
!macroend

; Serialize setup and uninstall. Never terminate a running game for an update.
!macro Init
    SetShellVarContext current
    SetRegView 64
    System::Call 'kernel32::CreateMutexW(p0,i0,w "Local\ReWiindSetup")p.r0 ?e'
    Pop $1
    ${If} $1 = 183
        !insertmacro Stop "Another ReWiind setup is running. Close it and try again."
    ${EndIf}
!macroend

Function .onInit
    !insertmacro Init
    ${IfNot} ${RunningX64}
        !insertmacro Stop "ReWiind needs a version of Windows that runs x64 applications."
    ${EndIf}
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\ReWiind"
FunctionEnd

Function un.onInit
    !insertmacro Init
    ; Windows can give the temporary uninstaller a redirected spelling of
    ; its parent folder. Only remove this account's registered installation.
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\ReWiind"
    ReadRegStr $0 HKCU "${KEY}" "InstallLocation"
    ReadRegStr $1 HKCU "${KEY}" "DisplayVersion"
    ${If} $0 != $INSTDIR
    ${OrIf} $1 != "${VERSION}"
        !insertmacro Stop "Use Installed apps in Windows Settings to remove ReWiind from the account that installed it."
    ${EndIf}
FunctionEnd

!macro CheckClosed
    ${If} ${FileExists} "$INSTDIR\ReWiind.exe"
        ClearErrors
        FileOpen $0 "$INSTDIR\ReWiind.exe" a
        ${If} ${Errors}
            !insertmacro Stop "Close ReWiind and any running game, then try again."
        ${EndIf}
        FileClose $0
    ${EndIf}
!macroend

!macro CheckConflict path
    ${If} ${FileExists} "$INSTDIR\${path}"
        !insertmacro Stop "Setup found existing files in $INSTDIR. Move them before installing."
    ${EndIf}
!macroend

!macro Prepare dir
    CreateDirectory "$Stage\old\${dir}"
    CreateDirectory "$INSTDIR\${dir}"
!macroend

; Keep each original until the entire update has succeeded. Never move or
; recursively delete a directory that might contain the player's own files.
!macro Replace path
    ${If} ${FileExists} "$INSTDIR\${path}"
        IfFileExists "$INSTDIR\${path}\*.*" rollback
        Rename "$INSTDIR\${path}" "$Stage\old\${path}"
        IfErrors rollback
    ${EndIf}
    Rename "$Stage\new\${path}" "$INSTDIR\${path}"
    IfErrors rollback
!macroend

!macro Undo path
    ${IfNot} ${FileExists} "$Stage\new\${path}"
        Rename "$INSTDIR\${path}" "$Stage\new\${path}"
    ${EndIf}
    ${If} ${FileExists} "$Stage\old\${path}"
        Rename "$Stage\old\${path}" "$INSTDIR\${path}"
    ${EndIf}
!macroend

!macro Remove path
    ${If} ${FileExists} "$INSTDIR\${path}"
        Delete "$INSTDIR\${path}"
    ${EndIf}
!macroend

!macro RemoveEmpty dir
    RMDir "$INSTDIR\${dir}"
!macroend

Section "ReWiind"
    ReadRegStr $Installed HKCU "${KEY}" "InstallLocation"
    ${If} $Installed == ""
        !insertmacro Files CheckConflict
        !insertmacro CheckConflict "Uninstall.exe"
        ${If} ${FileExists} "${LINK}"
            !insertmacro Stop "A Start menu shortcut already uses the name ReWiind. Move it before installing."
        ${EndIf}
    ${ElseIf} $Installed != $INSTDIR
        !insertmacro Stop "ReWiind is installed in another folder. Remove it from Installed apps before continuing."
    ${EndIf}
    !insertmacro CheckClosed

    ; Stage beside the destination so every rename stays on the same volume.
    ClearErrors
    CreateDirectory "$LOCALAPPDATA\Programs"
    GetTempFileName $Stage "$LOCALAPPDATA\Programs"
    IfErrors failed
    Delete "$Stage"
    SetOutPath "$Stage\new"
    IfErrors failed
    File /r "payload\*"
    WriteUninstaller "$Stage\new\Uninstall.exe"
    IfErrors failed
    !insertmacro Directories Prepare
    SetOutPath "$INSTDIR"
    CreateDirectory "$SMPROGRAMS"
    IfErrors failed
    !insertmacro Files Replace
    !insertmacro Replace "Uninstall.exe"
    CreateShortcut "${LINK}" "$INSTDIR\ReWiind.exe"
    IfErrors rollback
    WriteRegStr HKCU "${KEY}" "InstallLocation" "$INSTDIR"
    IfErrors registrationFailed
    WriteRegStr HKCU "${KEY}" "DisplayName" "ReWiind"
    WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\ReWiind.exe"
    WriteRegStr HKCU "${KEY}" "Publisher" "younters"
    WriteRegStr HKCU "${KEY}" "URLInfoAbout" "${HOME}"
    WriteRegStr HKCU "${KEY}" "URLUpdateInfo" "${HOME}/releases"
    WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
    WriteRegDWORD HKCU "${KEY}" "EstimatedSize" ${SIZE_KIB}
    WriteRegDWORD HKCU "${KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
    WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
    IfErrors registrationFailed
    RMDir /r "$Stage"
    Goto done
registrationFailed:
    ; Leave the previous uninstall entry and shortcut intact on an upgrade.
    ${If} $Installed == ""
        Delete "${LINK}"
        DeleteRegKey HKCU "${KEY}"
    ${EndIf}
rollback:
    ClearErrors
    !insertmacro Files Undo
    !insertmacro Undo "Uninstall.exe"
    ${If} ${Errors}
        StrCpy $0 "$Stage\old"
        StrCpy $Stage ""
        !insertmacro Stop "Setup couldn't put every file back. The remaining originals are in $0."
    ${EndIf}
failed:
    !insertmacro Stop "Setup could not install ReWiind. Check your free space and close any running game before trying again."
done:
SectionEnd

Function .onInstFailed
    ${If} $Stage != ""
        SetOutPath "$TEMP"
        RMDir /r "$Stage"
    ${EndIf}
FunctionEnd

Section "Uninstall"
    !insertmacro CheckClosed
    SetOutPath "$TEMP"
    ClearErrors
    !insertmacro Files Remove
    ${If} ${Errors}
        !insertmacro Stop "Some files are in use. Close ReWiind and try uninstalling again."
    ${EndIf}
    !insertmacro Directories RemoveEmpty
    Delete "${LINK}"
    DeleteRegKey HKCU "${KEY}"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
SectionEnd
