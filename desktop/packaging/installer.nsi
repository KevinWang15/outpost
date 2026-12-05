Unicode true
RequestExecutionLevel user
!ifdef ALL_IN_ONE
  !define PRODUCT "Outpost All-in-One"
!else
  !define PRODUCT "Outpost"
!endif
Name "${PRODUCT}"
Icon "${ICON}"
UninstallIcon "${ICON}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\${PRODUCT}"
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
!endif
  CreateShortCut "$SMPROGRAMS\${PRODUCT}.lnk" "$INSTDIR\Outpost.exe"
  CreateShortCut "$DESKTOP\${PRODUCT}.lnk" "$INSTDIR\Outpost.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "DisplayIcon" '"$INSTDIR\Outpost.exe",0'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd
Section "Uninstall"
!ifdef ALL_IN_ONE
  ReadRegStr $0 HKCU "Software\Classes\outpost\shell\open\command" ""
  StrCmp $0 '"$INSTDIR\Outpost.exe" "%1"' 0 +2
!endif
  DeleteRegKey HKCU "Software\Classes\outpost"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}"
  Delete "$SMPROGRAMS\${PRODUCT}.lnk"
  Delete "$DESKTOP\${PRODUCT}.lnk"
  Delete "$INSTDIR\Outpost.exe"
  RMDir /r "$INSTDIR\resources"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
