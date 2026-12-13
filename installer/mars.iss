; MARS installer (Inno Setup 6)
; Build: iscc installer\mars.iss   (expects dist\mars.exe to exist)
; Version comes from the MARS_VERSION environment variable, falls back to 0.1.0.

#define AppVersion GetEnv("MARS_VERSION")
#if AppVersion == ""
  #undef AppVersion
  #define AppVersion "0.1.0"
#endif

#define AppName "MARS"
#define AppExe "mars.exe"
#define AppUrl "https://github.com/ahmadhss9/Mars"

[Setup]
; Fixed GUID - never change it, upgrades and uninstall rely on it.
AppId={{C7249339-32E0-4348-A161-E091EF942E24}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=MARS contributors
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}
AppUpdatesURL={#AppUrl}/releases
VersionInfoVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\MARS
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.18362
OutputDir=..\dist
OutputBaseFilename=MARS-Setup-{#AppVersion}
SetupIconFile=..\assets\icon\mars.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
LicenseFile=..\LICENSE
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
CloseApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"

[Tasks]
Name: "startup"; Description: "Start {#AppName} when I sign in to Windows"; GroupDescription: "Startup:"; Flags: unchecked
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\dist\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion

Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; AppUserModelID: "ahmadhss9.MARS"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; AppUserModelID: "ahmadhss9.MARS"; Tasks: desktopicon

[Registry]
; Autostart entry. Uninstall removes it only if it points to this installation.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "MARS"; ValueData: """{app}\{#AppExe}"" --startup"; Tasks: startup

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[Code]
// Settings and data are kept unless the user explicitly opts in to delete them.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  StartupCommand: string;
  InstalledCommand: string;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    InstalledCommand := '"' + ExpandConstant('{app}\{#AppExe}') + '"';
    if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'MARS', StartupCommand) then
    begin
      if (CompareText(StartupCommand, InstalledCommand) = 0) or
         (CompareText(StartupCommand, InstalledCommand + ' --startup') = 0) then
        RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'MARS');
    end;
    if (not UninstallSilent) and (MsgBox('Also delete MARS settings and data?', mbConfirmation,
      MB_YESNO or MB_DEFBUTTON2) = IDYES) then
    begin
      DelTree(ExpandConstant('{userappdata}\MARS'), True, True, True);
      DelTree(ExpandConstant('{localappdata}\MARS'), True, True, True);
    end;
  end;
end;
