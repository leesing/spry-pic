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
; - 界面语言跟随系统：内置英文 + 简体中文（ChineseSimplified.isl 随仓库放在 installer 目录，
;   取自 Inno Setup 官方仓库 Files/Languages/ChineseSimplified.isl）。
; - 卸载时顺手删掉程序目录里的配置/会话/输出（这些是我们自己的文件，放在安装目录里）。

#ifndef AppVersion
  #define AppVersion "2.0.0"
#endif
#define AppName "SpryPic"
#define AppExe "SpryPic.exe"
#define AppSlogan "本地批量压图，加水印，轻快不上传"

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
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"

[CustomMessages]
english.Launch=Run {#AppName} now
chinesesimplified.Launch=立即运行 {#AppName}
english.AppComment=Fast local batch image compression, no upload
chinesesimplified.AppComment=本地批量压图，轻快不上传
english.AdditionalTasks=Additional tasks:
chinesesimplified.AdditionalTasks=附加任务：
english.DesktopIcon=Create a desktop shortcut
chinesesimplified.DesktopIcon=创建桌面快捷方式

[Tasks]
Name: "desktopicon"; Description: "{cm:DesktopIcon}"; GroupDescription: "{cm:AdditionalTasks}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; Comment 就是快捷方式的「备注」（鼠标停上去能看到）
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "{cm:AppComment}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "{cm:AppComment}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:Launch}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; 程序自己写在安装目录里的东西（配置候选位置会落到这里）
Type: files; Name: "{app}\settings.ini"
Type: files; Name: "{app}\session.txt"
Type: filesandordirs; Name: "{app}\fonts"
Type: filesandordirs; Name: "{app}\输出"
