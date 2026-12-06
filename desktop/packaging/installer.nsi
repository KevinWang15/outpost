Unicode true
RequestExecutionLevel user
!ifdef ALL_IN_ONE
  ; Keep the uninstall identity so existing installations upgrade in place.
  !define INSTALL_KEY "Outpost All-in-One"
  !define START_LINK "Outpost\Outpost"
!else
  !define INSTALL_KEY "Outpost"
  !define START_LINK "Outpost"
!endif
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${INSTALL_KEY}"
Name "Outpost"
Icon "${ICON}"
UninstallIcon "${ICON}"
OutFile "${OUT}"
!ifdef ALL_IN_ONE
  InstallDir "$LOCALAPPDATA\Outpost\App"
  InstallDirRegKey HKCU "${UNINSTALL_KEY}" "UninstallString"
!else
  InstallDir "$LOCALAPPDATA\Programs\Outpost"
!endif
Page directory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles
Section
  SetOutPath "$INSTDIR"
  File /r "${APP}\*"
!ifdef ALL_IN_ONE
  ReadRegStr $0 HKCU "Software\Classes\outpost\shell\open\command" ""
  StrCmp $0 "" 0 registered
!endif
  WriteRegStr HKCU "Software\Classes\outpost" "" "URL:Outpost session"
  WriteRegStr HKCU "Software\Classes\outpost" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\outpost\DefaultIcon" "" '"$INSTDIR\Outpost.exe",0'
  WriteRegStr HKCU "Software\Classes\outpost\shell\open\command" "" '"$INSTDIR\Outpost.exe" "%1"'
!ifdef ALL_IN_ONE
  registered:
  CreateDirectory "$SMPROGRAMS\Outpost"
  Delete "$SMPROGRAMS\Outpost All-in-One.lnk"
  Delete "$DESKTOP\Outpost All-in-One.lnk"
!endif
  CreateShortCut "$SMPROGRAMS\${START_LINK}.lnk" "$INSTDIR\Outpost.exe"
!ifdef ALL_IN_ONE
  ; Leave an existing standalone shortcut in place. Both editions have a Start entry.
  IfFileExists "$DESKTOP\Outpost.lnk" desktop_link_done
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "DesktopShortcut" 1
!endif
  CreateShortCut "$DESKTOP\Outpost.lnk" "$INSTDIR\Outpost.exe"
!ifdef ALL_IN_ONE
  desktop_link_done:
!endif
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Outpost"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" '"$INSTDIR\Outpost.exe",0'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd
Section "Uninstall"
!ifdef ALL_IN_ONE
  ReadRegStr $0 HKCU "Software\Classes\outpost\shell\open\command" ""
  StrCmp $0 '"$INSTDIR\Outpost.exe" "%1"' 0 +2
!endif
  DeleteRegKey HKCU "Software\Classes\outpost"
  Delete "$SMPROGRAMS\${START_LINK}.lnk"
!ifdef ALL_IN_ONE
  RMDir "$SMPROGRAMS\Outpost"
  ReadRegDWORD $0 HKCU "${UNINSTALL_KEY}" "DesktopShortcut"
  StrCmp $0 1 0 keep_desktop_link
  ; A standalone installation made later takes ownership of the desktop shortcut.
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Outpost" "UninstallString"
  StrCmp $0 "" 0 keep_desktop_link
!endif
  Delete "$DESKTOP\Outpost.lnk"
!ifdef ALL_IN_ONE
  keep_desktop_link:
!endif
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  Delete "$INSTDIR\Outpost.exe"
  RMDir /r "$INSTDIR\resources"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
