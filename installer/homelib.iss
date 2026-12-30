; Builds the installer: ISCC /DVersion=1.2.3 homelib.iss
; Installs for the current user, so no administrator rights are needed.

#ifndef Version
  #error Pass /DVersion=1.2.3
#endif

[Setup]
; Identifies the app when updating. Never change it.
AppId={{6F0B8E7C-3B0E-4C55-9C0A-5B7D2E1F4A93}
AppName=HomeLib
AppVersion={#Version}
AppVerName=HomeLib {#Version}
AppPublisher=alfeg
AppPublisherURL=https://github.com/alfeg/homelib-rs
VersionInfoVersion={#Version}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DefaultDirName={autopf}\HomeLib
DisableProgramGroupPage=yes
DisableDirPage=yes
DisableReadyPage=yes
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\homelib.exe
WizardStyle=modern
SolidCompression=yes
OutputDir=..\dist
OutputBaseFilename=HomeLib-{#Version}-windows-x64-Setup

[Languages]
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "..\target\release\homelib.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\HomeLib"; Filename: "{app}\homelib.exe"
Name: "{autodesktop}\HomeLib"; Filename: "{app}\homelib.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\homelib.exe"; Description: "{cm:LaunchProgram,HomeLib}"; Flags: nowait postinstall skipifsilent

[Code]
function InitializeUninstall: Boolean;
begin
  Result := True;
  { The app holds this mutex while it runs, see src/main.rs. }
  while Result and CheckForMutexes('HomeLibRunning') do
    Result := SuppressibleMsgBox('HomeLib сейчас открыт. Закройте его, чтобы продолжить удаление.',
      mbError, MB_RETRYCANCEL, IDCANCEL) = IDRETRY;
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
begin
  if (Step = usPostUninstall)
    and (SuppressibleMsgBox('Удалить также настройки, каталог и скачанный TorrServe?' + #13#10
      + 'Скачанные книги останутся в любом случае.', mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES) then
  begin
    DelTree(ExpandConstant('{userappdata}\homelib-rs'), True, True, True);
    DelTree(ExpandConstant('{localappdata}\homelib-rs'), True, True, True);
  end;
end;
