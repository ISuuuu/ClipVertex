; ClipVertex Windows 安装脚本（NSIS 3）
;
; 由 GitHub Actions 将本脚本与 ClipVertex.exe / README.md / LICENSE 放在
; 同一目录后调用：
;   makensis /DAPPVERSION=0.1.0 installer.nsi
; 所有 /D 定义均有默认值，便于本地手工打包。

Unicode true

!ifndef APPVERSION
  !define APPVERSION "0.1.0"
!endif

!define APPNAME     "ClipVertex"
!define COMPANYNAME "ClipVertex"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}"

Name              "${APPNAME} ${APPVERSION}"
OutFile           "${APPNAME}-Setup-${APPVERSION}.exe"
InstallDir        "$PROGRAMFILES64\${APPNAME}"
InstallDirRegKey  HKLM "${UNINSTALL_KEY}" "InstallDir"
RequestExecutionLevel admin
SetCompressor     /SOLID lzma
ShowInstDetails   show
ShowUninstDetails show

Page directory
Page instfiles

UninstPage uninstConfirm
UninstPage instfiles

Section "主程序" SEC_MAIN
  SetRegView 64
  SetShellVarContext all
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM "${APPNAME}.exe"'

  SetOutPath "$INSTDIR"
  File "ClipVertex.exe"
  File "README.md"
  File "LICENSE"

  CreateDirectory "$SMPROGRAMS\${APPNAME}"
  CreateShortcut  "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk" "$INSTDIR\ClipVertex.exe"
  CreateShortcut  "$DESKTOP\${APPNAME}.lnk" "$INSTDIR\ClipVertex.exe"

  WriteRegStr   HKLM "${UNINSTALL_KEY}" "DisplayName"     "${APPNAME} ${APPVERSION}"
  WriteRegStr   HKLM "${UNINSTALL_KEY}" "DisplayVersion"  "${APPVERSION}"
  WriteRegStr   HKLM "${UNINSTALL_KEY}" "DisplayIcon"     "$INSTDIR\ClipVertex.exe"
  WriteRegStr   HKLM "${UNINSTALL_KEY}" "Publisher"       "${COMPANYNAME}"
  WriteRegStr   HKLM "${UNINSTALL_KEY}" "InstallDir"      "$INSTDIR"
  WriteRegStr   HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify"        1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair"        1
  WriteUninstaller "$INSTDIR\uninstall.exe"
SectionEnd

Section "Uninstall"
  SetRegView 64
  SetShellVarContext all
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM "${APPNAME}.exe"'

  Delete "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk"
  Delete "$DESKTOP\${APPNAME}.lnk"
  RMDir  "$SMPROGRAMS\${APPNAME}"

  Delete "$INSTDIR\ClipVertex.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\uninstall.exe"
  ; 不删除 $INSTDIR\data：用户数据（设置、历史、图片）跨版本保留。
  RMDir  "$INSTDIR"

  DeleteRegKey HKLM "${UNINSTALL_KEY}"
SectionEnd
