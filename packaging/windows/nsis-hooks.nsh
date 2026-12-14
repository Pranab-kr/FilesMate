; Remove only the classic verbs owned by this installation.
!macro FilesMateRemoveVerb KIND ACTION
  ReadRegStr $0 HKCU "Software\Classes\${KIND}\shell\FilesMate.${ACTION}\command" ""
  ${If} $0 == '$\"$INSTDIR\filesmate-desktop.exe$\" --${ACTION} $\"%1$\"'
    DeleteRegKey HKCU "Software\Classes\${KIND}\shell\FilesMate.${ACTION}"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  Push $0
  !insertmacro FilesMateRemoveVerb "*" "organize"
  !insertmacro FilesMateRemoveVerb "*" "smart-rename"
  !insertmacro FilesMateRemoveVerb "*" "ask"
  !insertmacro FilesMateRemoveVerb "Directory" "organize"
  !insertmacro FilesMateRemoveVerb "Directory" "smart-rename"
  !insertmacro FilesMateRemoveVerb "Directory" "ask"
  Pop $0
!macroend
