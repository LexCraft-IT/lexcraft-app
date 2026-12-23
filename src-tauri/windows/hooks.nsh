; The installer's hooks (tauri.conf.json, bundle.windows.nsis.installerHooks).
;
; An AI application connected to LexCraft keeps the installed node.exe running for as long as it is open, and a calculator
; the installed Python for some minutes. Windows does not let a running program be written over: the update would stop on a
; question, or leave the files of two versions. Tauri's template closes the app's own executable only. So, before a file
; is copied or removed, the two programs the app leaves running are closed: <folder>\node.exe and what runs from
; <folder>\python. No other: a process is known by its program's whole path, never by its name, and not everything in the
; folder is ours to close. The uninstaller runs from there when the installer starts it (`_?=`), and a lawyer may have
; written a folder of his own that holds other programs.

!macro LEXCRAFT_CLOSE_PROCESSES
  ; The app first, as the template does right after this hook (it asks the lawyer, except in an update): its local
  ; server then ends by itself. Nothing is closed when the lawyer says no.
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  Push $5
  Push $6
  Push $7
  Push $8
  Push $9
  Push $R0
  Push $R1

  ; $9: the app's folder in its long form with a last «\», so that «LexCraft altro» is not it. $8: the length of its
  ; python folder's path.
  System::Call 'kernel32::GetLongPathNameW(w "$INSTDIR", w .r9, i ${NSIS_MAX_STRLEN}) i .r0'
  ${If} $0 = 0
    StrCpy $9 "$INSTDIR"
  ${EndIf}
  StrCpy $9 "$9\"
  StrLen $8 "$9python\"
  System::Alloc 16384
  Pop $5

  ; Up to thirty looks, half a second apart. The first six only wait: the server of an app just closed needs a moment.
  ${ForEach} $7 1 30 + 1
    StrCpy $6 0
    ; Then node.exe is moved aside before its processes are closed, which Windows allows while it runs: an AI application
    ; starts its process again within the moment it is gone, and the file would be in use again before it is written.
    ${If} $7 > 6
      Delete "$INSTDIR\node.exe.closing"
      Rename "$INSTDIR\node.exe" "$INSTDIR\node.exe.closing"
    ${EndIf}
    System::Call 'kernel32::K32EnumProcesses(p r5, i 16384, *i .r4) i .r0'
    ${If} $0 = 0
      StrCpy $4 0
    ${EndIf}
    IntOp $4 $4 / 4
    StrCpy $3 0
    ${While} $3 < $4
      IntOp $0 $3 * 4
      IntPtrOp $0 $5 + $0
      System::Call '*$0(i .r2)'
      IntOp $3 $3 + 1
      ; PROCESS_TERMINATE, PROCESS_QUERY_LIMITED_INFORMATION, SYNCHRONIZE. Another user's is refused, and skipped.
      System::Call 'kernel32::OpenProcess(i 0x101001, i 0, i r2) p .r1'
      ${If} $1 P<> 0
        System::Call 'kernel32::QueryFullProcessImageNameW(p r1, i 0, w .R0, *i ${NSIS_MAX_STRLEN}) i .r0'
        ${If} $0 <> 0
          System::Call 'kernel32::GetLongPathNameW(w R0, w .R1, i ${NSIS_MAX_STRLEN}) i .r0'
          ${If} $0 = 0
            StrCpy $R1 $R0
          ${EndIf}
          StrCpy $R0 $R1 $8
          ; Without regard to case, as Windows' own paths.
          ${If} $R1 == "$9node.exe"
          ${OrIf} $R1 == "$9node.exe.closing"
          ${OrIf} $R0 == "$9python\"
            StrCpy $6 1
            ${If} $7 > 6
              System::Call 'kernel32::TerminateProcess(p r1, i 0)'
              System::Call 'kernel32::WaitForSingleObject(p r1, i 5000)'
            ${EndIf}
          ${EndIf}
        ${EndIf}
        System::Call 'kernel32::CloseHandle(p r1)'
      ${EndIf}
    ${EndWhile}
    ${If} $6 = 0
      ; None is running: both go, and with no node.exe none can start until the new one is there.
      Delete "$INSTDIR\node.exe"
      Delete "$INSTDIR\node.exe.closing"
      ${IfNot} ${FileExists} "$INSTDIR\node.exe"
      ${AndIfNot} ${FileExists} "$INSTDIR\node.exe.closing"
        ${Break}
      ${EndIf}
    ${EndIf}
    ${If} $7 <= 6
      Sleep 500
    ${EndIf}
  ${Next}

  ClearErrors
  System::Free $5
  Pop $R1
  Pop $R0
  Pop $9
  Pop $8
  Pop $7
  Pop $6
  Pop $5
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro LEXCRAFT_CLOSE_PROCESSES
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro LEXCRAFT_CLOSE_PROCESSES
!macroend
