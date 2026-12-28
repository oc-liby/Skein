!macro NSIS_HOOK_POSTINSTALL
  IfFileExists "$INSTDIR\wintun.dll" 0 try_resource_wintun
    DetailPrint "Skein: Wintun runtime is installed"
    Goto wintun_done
  try_resource_wintun:
  IfFileExists "$INSTDIR\resources\wintun.dll" 0 wintun_done
    CopyFiles /SILENT "$INSTDIR\resources\wintun.dll" "$INSTDIR\wintun.dll"
    DetailPrint "Skein: installed Wintun runtime"
  wintun_done:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "Skein: user configuration under %APPDATA%\dev.skein.ssh-manager is preserved"
!macroend
