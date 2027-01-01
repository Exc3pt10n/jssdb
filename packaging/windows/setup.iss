; Installationsprogramm für Windows (Inno Setup 6), gebaut von build.sh.
; Installiert nur für den angemeldeten Benutzer, ohne Administratorrechte.
; Datenbanken und Projekte liegen in Ordnern der Nutzer. Das Deinstallieren fasst sie nicht an.

#define AppName "JSSDB"
#define Beispiel "{%USERPROFILE}\JSSDB-Beispiel"

[Setup]
AppId={{6B0E3A52-9D0B-4C57-8F0A-2C3C7D1B7E41}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion} ({#AppStand})
AppPublisher=Sebastian Jansen
AppCopyright=Copyright (C) 2026 Sebastian Jansen
AppPublisherURL=https://github.com/Exc3pt10n/jssdb
LicenseFile={#Paket}\LICENSE.txt
DefaultDirName={localappdata}\Programs\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=yes
DisableWelcomePage=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
ChangesEnvironment=yes
OutputDir={#Ausgabe}
OutputBaseFilename=JSSDB-Setup-{#AppVersion}-{#AppCommit}
UninstallDisplayName={#AppName} {#AppVersion} ({#AppStand})
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ShowLanguageDialog=no
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#AppVersion}
#ifdef Signieren
SignTool=signieren
#endif

[Languages]
Name: "german"; MessagesFile: "compiler:Languages\German.isl"

[Messages]
WelcomeLabel2=Installiert wird [name/ver], nur für dein Windows-Konto und ohne Administratorrechte.%n%nJSSDB ist ein Forschungsprototyp. Bewahre von Daten, die du brauchst, immer das Original auf.
FinishedLabel=JSSDB ist installiert. Starte AICA neu, falls es gerade läuft, damit es JSSDB findet.

[Tasks]
Name: "beispiel"; Description: "Beispielprojekt mit erfundenen Daten anlegen (Ordner JSSDB-Beispiel in deinem Benutzerordner)"

#ifdef Signieren
  #define Signiert " sign"
#else
  #define Signiert ""
#endif

[Files]
Source: "{#Paket}\jssdb.exe"; DestDir: "{app}\bin"; Flags: ignoreversion{#Signiert}
Source: "{#Paket}\Anleitung.html"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Paket}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Paket}\Lizenzen-Dritter.txt"; DestDir: "{app}"; Flags: ignoreversion
; Gehört danach dem Nutzer: wird nur neu angelegt, nie ersetzt und nie gelöscht.
Source: "{#Paket}\beispiel\*"; DestDir: "{#Beispiel}"; Tasks: beispiel; Check: BeispielNeu; Flags: onlyifdoesntexist uninsneveruninstall recursesubdirs createallsubdirs

[Dirs]
Name: "{#Beispiel}"; Tasks: beispiel; Flags: uninsneveruninstall

[Icons]
Name: "{group}\Anleitung zu JSSDB"; Filename: "{app}\Anleitung.html"
Name: "{group}\Beispiel im Browser starten"; Filename: "{app}\bin\jssdb.exe"; Parameters: "app starten ""{#Beispiel}"""; WorkingDir: "{#Beispiel}"; Tasks: beispiel
Name: "{group}\JSSDB deinstallieren"; Filename: "{uninstallexe}"

[Run]
Filename: "{app}\Anleitung.html"; Description: "Anleitung öffnen"; Flags: postinstall shellexec skipifsilent

[Code]
const
  Umgebung = 'Environment';

var
  Neu, Geprueft, Startet: Boolean;

{ Einmal entscheiden, bevor die erste Datei kopiert ist: Einem Projekt, das es schon gibt, wird nichts hinzugefügt. }
function BeispielNeu: Boolean;
begin
  if not Geprueft then
  begin
    Neu := not DirExists(ExpandConstant('{#Beispiel}'));
    Geprueft := True;
  end;
  Result := Neu;
end;

function OhneOrdner(Pfad, Ordner: String): String;
var
  Rest, Teil: String;
  P: Integer;
  Erster: Boolean;
begin
  Result := '';
  Rest := Pfad;
  Erster := True;
  repeat
    P := Pos(';', Rest);
    if P = 0 then
      Teil := Rest
    else
      Teil := Copy(Rest, 1, P - 1);
    Rest := Copy(Rest, P + 1, Length(Rest));
    if CompareText(RemoveBackslashUnlessRoot(Trim(Teil)), Ordner) <> 0 then
    begin
      if not Erster then
        Result := Result + ';';
      Result := Result + Teil;
      Erster := False;
    end;
  until P = 0;
end;

{ Der Suchpfad des Benutzers. Alles andere darin bleibt Zeichen für Zeichen, wie es ist. }
function SuchpfadSetzen(Dazu: Boolean): Boolean;
var
  Alt, Pfad, Ordner: String;
begin
  Ordner := ExpandConstant('{app}\bin');
  Alt := '';
  Result := RegQueryStringValue(HKCU, Umgebung, 'Path', Alt) or not RegValueExists(HKCU, Umgebung, 'Path');
  if not Result then
    Exit;
  Pfad := OhneOrdner(Alt, Ordner);
  if Dazu then
  begin
    if CompareText(Pfad, Alt) <> 0 then
      Exit;                               { steht schon darin }
    if Pfad = '' then
      Pfad := Ordner
    else if Pfad[Length(Pfad)] = ';' then
      Pfad := Pfad + Ordner + ';'         { damit beim Deinstallieren das alte Semikolon am Ende bleibt }
    else
      Pfad := Pfad + ';' + Ordner;
  end;
  if Pfad = Alt then
    Exit;
  if Pfad = '' then
    Result := RegDeleteValue(HKCU, Umgebung, 'Path')
  else
    Result := RegWriteExpandStringValue(HKCU, Umgebung, 'Path', Pfad);
end;

{ Startet das Programm auf diesem Rechner überhaupt? Sonst merkt man es erst später, in AICA. }
procedure StartPruefen;
var
  Code: Integer;
  Grund: String;
begin
  if not Exec(ExpandConstant('{app}\bin\jssdb.exe'), 'version', '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Grund := SysErrorMessage(Code)
  else if Code <> 0 then
    Grund := 'Code ' + Format('%x', [Code]);
  Startet := Grund = '';
  Log('jssdb version: ' + Grund);
  if not Startet then
    SuppressibleMsgBox('JSSDB wurde kopiert, startet auf diesem Rechner aber nicht (' + Grund + ').'#13#10#13#10 +
      'So ist es nicht benutzbar. Bitte melde diesen Text und deinstalliere JSSDB wieder.', mbCriticalError, MB_OK, IDOK);
end;

{ Auch wer ohne Fenster installiert, soll es merken. }
function GetCustomSetupExitCode: Integer;
begin
  if Startet then
    Result := 0
  else
    Result := 100;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpFinished) and not Startet then
    WizardForm.FinishedLabel.Caption := 'JSSDB startet auf diesem Rechner nicht und ist so nicht benutzbar.';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then
    BeispielNeu;
  if (CurStep = ssPostInstall) and not SuchpfadSetzen(True) then
    SuppressibleMsgBox('Der Suchpfad (Path) ließ sich nicht ändern. Trage dort bitte selbst ein: ' + ExpandConstant('{app}\bin'),
      mbError, MB_OK, IDOK);
  if CurStep = ssPostInstall then
    StartPruefen;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    SuchpfadSetzen(False);
end;
