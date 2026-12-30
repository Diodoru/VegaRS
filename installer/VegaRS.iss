; The installer of VegaRS, made by scripts/package.ps1, which gives the version
; and the folder to install. The test of the installer gives it another name.

#ifndef Name
  #define Name "VegaRS"
#endif
#if Name == "VegaRS"
  #define Extension ".vrs"
#else
  #define Extension "." + Name
#endif

[Setup]
; Never change it: Windows would keep the former version beside the new one.
#if Name == "VegaRS"
AppId={{19C3DFB5-3D8E-403F-AF7B-8AD1E2DE902A}
#else
AppId={#Name}
#endif
AppName={#Name}
AppVersion={#Version}
AppVerName={#Name} {#Version}
AppPublisher=VegaRS
VersionInfoVersion={#Version}
; For this user alone, without administrator rights.
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#Name}
DisableDirPage=yes
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; Windows would offer to close VegaRS by itself, with a project that may not be saved.
CloseApplications=no
RestartApplications=no
ChangesAssociations=yes
UninstallDisplayIcon={app}\vegars.exe
WizardStyle=modern dark
WizardImageFile=image.png
WizardSmallImageFile=small.png
SetupIconFile=..\crates\vegars\icon.ico
Compression=lzma2/max
SolidCompression=yes
OutputBaseFilename={#Name}-v{#Version}-installeur

[Languages]
Name: "french"; MessagesFile: "compiler:Languages\French.isl"

[Messages]
ReadyLabel1=VegaRS va être installé pour ce compte Windows.
ReadyLabel2a=Cliquer sur Installer pour continuer. La version déjà installée, s'il y en a une, sera remplacée ; les projets et les réglages sont gardés.
ReadyLabel2b=Cliquer sur Installer pour continuer. La version déjà installée, s'il y en a une, sera remplacée ; les projets et les réglages sont gardés.
FinishedLabelNoIcons=[name] est installé.
FinishedLabel=[name] est installé.%n%nIl est dans le menu Démarrer. Un double-clic sur un projet .vrs l'ouvre aussi.
UninstalledAll=%1 a été désinstallé.%n%nLes projets et les réglages sont gardés. Pour libérer de la place, le dossier AppData\Local\VegaRS, qui ne contient que des fichiers de travail, peut être supprimé.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[InstallDelete]
; Another version of FFmpeg has other names.
Type: files; Name: "{app}\av*.dll"
Type: files; Name: "{app}\sw*.dll"

[Files]
Source: "{#Source}\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#Name}"; Filename: "{app}\vegars.exe"
Name: "{userdesktop}\{#Name}"; Filename: "{app}\vegars.exe"; Tasks: desktopicon

[Registry]
; A double-click on a project opens it.
Root: HKCU; Subkey: "Software\Classes\{#Extension}"; ValueType: string; ValueData: "{#Name}.Project"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Classes\{#Name}.Project"; ValueType: string; ValueData: "Projet VegaRS"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\{#Name}.Project\DefaultIcon"; ValueType: string; ValueData: "{app}\vegars.exe,0"
Root: HKCU; Subkey: "Software\Classes\{#Name}.Project\shell\open\command"; ValueType: string; ValueData: """{app}\vegars.exe"" ""%1"""

[Run]
Filename: "{app}\vegars.exe"; Description: "{cm:LaunchProgram,VegaRS}"; Flags: nowait postinstall skipifsilent

[Code]
{ A program that runs cannot be opened for writing. }
function IsInUse(const Path: String): Boolean;
var
  Stream: TFileStream;
begin
  Result := False;
  if not FileExists(Path) then
    Exit;
  try
    Stream := TFileStream.Create(Path, fmOpenReadWrite or fmShareExclusive);
    Stream.Free;
  except
    Result := True;
  end;
end;

{ Asks to close VegaRS, as long as needed. False if the user gives up. }
function IsFree(): Boolean;
begin
  Result := True;
  while IsInUse(ExpandConstant('{app}\vegars.exe')) do
    if SuppressibleMsgBox('VegaRS est ouvert.' + #13#10 + #13#10 +
                          'Enregistrer le projet et fermer VegaRS, puis cliquer sur Réessayer.',
                          mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then
    begin
      Result := False;
      Exit;
    end;
end;

{ An older version might not open a project saved by the newer one. }
function IsOlderWanted(): Boolean;
var
  Installed, Mine: Int64;
begin
  Result := True;
  if GetPackedVersion(ExpandConstant('{app}\vegars.exe'), Installed) and
     StrToVersion('{#Version}', Mine) and (ComparePackedVersion(Installed, Mine) > 0) then
    Result := SuppressibleMsgBox('Une version plus récente de VegaRS est déjà installée.' + #13#10 + #13#10 +
                                 'La remplacer par la {#Version} ? Elle pourrait ne pas ouvrir un projet enregistré avec la plus récente.',
                                 mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if not IsOlderWanted() then
    Result := 'La version plus récente a été gardée : rien n''a été installé.'
  else if not IsFree() then
    Result := 'VegaRS est encore ouvert : rien n''a été installé.';
end;

function InitializeUninstall(): Boolean;
begin
  Result := IsFree();
end;
