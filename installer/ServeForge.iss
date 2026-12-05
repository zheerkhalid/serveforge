; ServeForge installer (Inno Setup 6). Installs for the current user; no administrator rights needed.
; Nothing large is bundled: web servers, PHP and databases are downloaded inside the app on request.

#ifndef AppVersion
  #define AppVersion "1.1.0"
#endif
; Where cargo put the build (scripts\package.ps1 passes CARGO_TARGET_DIR when it is set).
#ifndef TargetDir
  #define TargetDir "..\target"
#endif

[Setup]
AppId={{260C8BC7-F37F-4AA1-8FF0-CE10A5964680}
AppName=ServeForge
AppVersion={#AppVersion}
AppVerName=ServeForge {#AppVersion}
AppPublisher=Zheer Khalid
AppPublisherURL=https://zheer.dev
AppSupportURL=https://github.com/zheerkhalid/serveforge
AppUpdatesURL=https://github.com/zheerkhalid/serveforge/releases
DefaultDirName={autopf}\ServeForge
DefaultGroupName=ServeForge
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=ServeForge-Setup
SetupIconFile={#TargetDir}\serveforge.ico
UninstallDisplayIcon={app}\ServeForge.exe
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
LicenseFile=..\LICENSE
VersionInfoVersion={#AppVersion}
VersionInfoCompany=Zheer Khalid (zheer.dev)
VersionInfoDescription=ServeForge Setup

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#TargetDir}\release\ServeForge.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\ServeForge"; Filename: "{app}\ServeForge.exe"
Name: "{group}\Uninstall ServeForge"; Filename: "{uninstallexe}"
Name: "{autodesktop}\ServeForge"; Filename: "{app}\ServeForge.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\ServeForge.exe"; Description: "{cm:LaunchProgram,ServeForge}"; Flags: nowait postinstall skipifsilent shellexec

[UninstallRun]
; Stop the services ServeForge started (only its own processes), then close the window.
Filename: "{app}\ServeForge.exe"; Parameters: "stop all"; Flags: runhidden waituntilterminated; RunOnceId: "StopServeForgeServices"
Filename: "{app}\ServeForge.exe"; Parameters: "--remove-login-entry"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveServeForgeLogin"
Filename: "{cmd}"; Parameters: "/C taskkill /IM ServeForge.exe /F"; Flags: runhidden; RunOnceId: "KillServeForge"

[UninstallDelete]
; The stack folder (%LOCALAPPDATA%\ServeForge: components, sites, databases, mail, backups)
; is deliberately left in place: it holds the user's websites and databases.
