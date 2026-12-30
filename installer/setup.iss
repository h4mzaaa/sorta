; Sorta - Inno Setup script (Inno Setup 6.3 or later).
;
; Build steps (from the repository root):
;   1. cargo build --release --locked
;      (the release executable is target\release\sorta.exe)
;   2. ISCC installer\setup.iss
;      (the installer is written to dist\Sorta-1.0.0-x64-setup.exe)
;
; What this installer does:
;   * Per-user install under %LOCALAPPDATA%\Programs\Sorta - no administrator
;     rights and no UAC prompt (PrivilegesRequired=lowest).
;   * Shows EULA.txt and requires the user to accept it before installing.
;   * Registers Sorta in Windows Settings > Apps (Installed Apps) through the
;     per-user uninstall entry Inno Setup creates automatically.
;   * Gives the Start menu shortcut the AppUserModelID "com.h4mzaaa.sorta" so
;     Windows can show Sorta's notifications (toasts) under its own name.
;   * CloseApplications=yes lets the Restart Manager close a running Sorta
;     (agent and UI) before files are replaced during an upgrade.
;   * On uninstall, removes the HKCU Run value ("Sorta") that the in-app
;     "Start with Windows" switch may have created, and asks with a Yes/No
;     message box before deleting the user's settings and local profile.
;
; This installer never creates the HKCU Run value itself: Start with Windows
; stays off until the user turns it on inside Sorta.

#define MyAppName "Sorta"
#define MyAppVersion "1.0.0"
#define MyAppPublisher "h4mza"
#define MyAppURL "https://github.com/h4mzaaa/sorta"
#define MyAppExeName "Sorta.exe"
#define MyAppId "com.h4mzaaa.sorta"
; Fixed identifier so upgrades replace the previous per-user install.
#define MyAppGuid "{{8E2D4C1A-6B7F-4F3E-9A51-2C7D8B6E0F14}"

[Setup]
AppId={#MyAppGuid}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher=h4mza
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
VersionInfoVersion=1.0.0.0
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion=1.0.0
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription=Sorta - Folder Auto-Organizer
VersionInfoCopyright=Copyright (c) 2026 h4mza. GPL-3.0-or-later.
; Per-user install: no administrator rights, no UAC prompt.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Sorta
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
DisableStartupPrompt=yes
; Windows 10 / 11 on x64 only.
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; The EULA (the same terms as the welcome screen, version 2.0) is shown on the
; license page; the user must accept it to continue.
LicenseFile=EULA.txt
OutputDir=..\dist
OutputBaseFilename=Sorta-{#MyAppVersion}-x64-setup
SetupLogging=yes
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; No SetupIconFile here on purpose: the icon is generated at build time by
; build.rs (from assets/icons/sorta.ico when present) and embedded in the exe.
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
; Close a running Sorta (agent and UI) before replacing files on upgrade.
CloseApplications=yes
CloseApplicationsFilter=*.exe,*.dll
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "arabic"; MessagesFile: "compiler:Languages\Arabic.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; Cargo writes target\release\sorta.exe; it is installed as Sorta.exe.
Source: "..\target\release\sorta.exe"; DestDir: "{app}"; DestName: "{#MyAppExeName}"; Flags: ignoreversion
Source: "..\EULA.txt"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "..\LICENSE.txt"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "..\PRIVACY.md"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.txt"; DestDir: "{app}\docs"; Flags: ignoreversion

[Icons]
; The shortcut carries the AppUserModelID the notification code uses
; (NOTIFY_APP_ID = "com.h4mzaaa.sorta"), so Windows attributes toasts to Sorta.
Name: "{userprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Comment: "Sorta - Folder Auto-Organizer"; AppUserModelID: "{#MyAppId}"
Name: "{userdesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Comment: "Sorta - Folder Auto-Organizer"; Tasks: desktopicon; AppUserModelID: "{#MyAppId}"

[Registry]
; Let Windows Settings > Notifications show Sorta's own name and icon for its
; AppUserModelID. Removed again on uninstall (uninsdeletekey).
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#MyAppId}"; ValueType: string; ValueName: "DisplayName"; ValueData: "{#MyAppName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#MyAppId}"; ValueType: string; ValueName: "ShowInSettings"; ValueData: "1"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#MyAppId}"; ValueType: string; ValueName: "IconUri"; ValueData: "{app}\{#MyAppExeName}"; Flags: uninsdeletekey

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  RunValueName = 'Sorta';

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataPath: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    { Remove the "Start with Windows" value Sorta may have written to the
      current user's Run key. The value name matches PRODUCT_NAME ("Sorta")
      used by the agent's auto-start code. It is harmless if it is absent. }
    RegDeleteValue(HKCU, RunKey, RunValueName);
  end
  else if CurUninstallStep = usPostUninstall then
  begin
    { Ask before deleting anything in %APPDATA%\Sorta. Default is No. }
    DataPath := ExpandConstant('{userappdata}\{#MyAppName}');
    if DirExists(DataPath) then
    begin
      if MsgBox('Do you also want to delete Sorta''s settings, rules, activity logs and local profile?' + #13#10 + #13#10 +
                'Choose No to keep them for a later reinstall. Your own files in the folders you organized are never touched.',
                mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        DelTree(DataPath, True, True, True);
      end;
    end;
  end;
end;
