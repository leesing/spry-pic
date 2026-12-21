; SpryPic CPUI 版安装包脚本（Inno Setup 6）
;
; 手动构建（在仓库根目录）：
;   cd sprypic-cpui && cargo build --release && cd ..
;   "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" "/DAppVersion=0.7.0" installer\SpryPic-CPUI.iss
;
; 产物：dist\installer\SpryPic-CPUI-Setup-<版本>.exe
;
; 说明：
; - 与 egui 版（SpryPic.iss，AppId 不同）可并存安装，目录为 {autopf}\SpryPic CPUI。
; - 界面语言跟随系统：内置英文 + 简体中文（ChineseSimplified.isl 随仓库放在 installer 目录）。

#ifndef AppVersion
  #define AppVersion "0.7.0"
#endif
#define AppName "SpryPic CPUI"
#define AppExe "sprypic-cpui.exe"
#define AppSlogan "本地批量压图，加水印，轻快不上传"

[Setup]
AppId={{9E6B2F4A-7C1D-4A83-B5E2-2D8F1C3A6B74}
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
OutputBaseFilename=SpryPic-CPUI-Setup-{#AppVersion}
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
Source: "..\sprypic-cpui\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\sprypic-cpui\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "{cm:AppComment}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "{cm:AppComment}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:Launch}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\settings.ini"
Type: files; Name: "{app}\session.txt"
Type: filesandordirs; Name: "{app}\fonts"
Type: filesandordirs; Name: "{app}\输出"
