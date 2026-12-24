!macro NSIS_HOOK_POSTINSTALL
  IfFileExists "$INSTDIR\wintun.dll" 0 try_resource_wintun
    DetailPrint "Vela: Wintun runtime is installed"
    Goto wintun_done
  try_resource_wintun:
  IfFileExists "$INSTDIR\resources\wintun.dll" 0 wintun_done
    CopyFiles /SILENT "$INSTDIR\resources\wintun.dll" "$INSTDIR\wintun.dll"
    DetailPrint "Vela: installed Wintun runtime"
  wintun_done:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "Vela: user configuration under %APPDATA%\dev.vela.ssh-manager is preserved"
!macroend
