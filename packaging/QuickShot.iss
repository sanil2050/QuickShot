#define Product "QuickShot"
#define Version "1.1.0"
[Setup]
AppId=QuickShot
AppName={#Product}
AppVersion={#Version}
AppPublisher=Sanil Mishra (sanil2050)
AppPublisherURL=https://github.com/sanil2050/QuickShot
AppSupportURL=https://github.com/sanil2050/QuickShot/issues
AppUpdatesURL=https://github.com/sanil2050/QuickShot/releases
AppCopyright=Copyright (c) 2026 Sanil Mishra (sanil2050)
VersionInfoVersion=1.1.0.0
VersionInfoDescription=QuickShot v1.1 Setup
DefaultDirName={localappdata}\Programs\QuickShot
DefaultGroupName=QuickShot
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DisableProgramGroupPage=yes
WizardStyle=modern
SetupIconFile=..\app\assets\quickshot.ico
UninstallDisplayIcon={app}\QuickShot.exe
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=QuickShot-1.1.0-Setup
Compression=lzma2
SolidCompression=yes
CloseApplications=no
RestartApplications=no
[Tasks]
Name: desktopicon; Description: "Create a desktop shortcut"; Flags: unchecked
[Files]
Source: "..\app\target\release\QuickShot.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\app\browser-extension\*"; Excludes: "*.test.cjs"; DestDir: "{app}\browser-extension"; Flags: ignoreversion
Source: "..\app\site-extension\*"; Excludes: "*.test.cjs"; DestDir: "{app}\site-extension"; Flags: ignoreversion
Source: "..\app\blender-addon\quickshot_scene.py"; DestDir: "{app}\blender-addon"; Flags: ignoreversion
Source: "..\app\src\brain\AGENTNET-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\docs\*.md"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
[Icons]
Name: "{group}\QuickShot"; Filename: "{app}\QuickShot.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\QuickShot"; Filename: "{app}\QuickShot.exe"; WorkingDir: "{app}"; Tasks: desktopicon
[Run]
Filename: "{app}\QuickShot.exe"; Description: "Launch QuickShot"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent
