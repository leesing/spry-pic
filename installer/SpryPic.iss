; SpryPic（轻捷）安装包脚本（Inno Setup 6）
;
; 在仓库根目录用 installer/build.ps1 一键编译，或者手动：
;   cargo build --release
;   ISCC.exe installer\SpryPic.iss
;
; 产物：dist\installer\SpryPic-Setup-<版本>.exe
;
; 说明：
; - 默认装到 {autopf}\SpryPic（管理员）或 {localappdata}\Programs\SpryPic（免管理员，
;   安装时向导里可选）。
; - 快捷方式和「程序和功能」里都带标语（Comment / AppComments）。
; - 界面语言用 Inno 自带的英文：本机没装 ChineseSimplified.isl。要中文界面的话，
;   把该文件放进 Inno 的 Languages 目录，然后在 [Languages] 里加一行。
; - 卸载时顺手删掉程序目录里的配置/会话/输出（这些是我们自己的文件，放在安装目录里）。

#ifndef AppVersion
  #define AppVersion "0.8.0"
#endif
#define AppName "SpryPic"
#define AppExe "SpryPic.exe"
#define AppSlogan "本地批量压图，轻快不上传"

[Setup]
AppId={{70897224-F3C0-40E2-BC76-958EDC4B18C4}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Leesing
AppPublisherURL=https://github.com/Leesing/spry-pic
AppComments={#AppSlogan}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\dist\installer
OutputBaseFilename=SpryPic-Setup-{#AppVersion}
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "附加任务："; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; Comment 就是快捷方式的「备注」（鼠标停上去能看到）
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "{#AppSlogan}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "{#AppSlogan}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "立即运行 {#AppName}（{#AppSlogan}）"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; 程序自己写在安装目录里的东西（配置候选位置会落到这里）
Type: files; Name: "{app}\settings.ini"
Type: files; Name: "{app}\session.txt"
Type: filesandordirs; Name: "{app}\fonts"
Type: filesandordirs; Name: "{app}\输出"
