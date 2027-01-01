#define Binary AddBackslash(SourcePath) + "..\target\release\steamy-injector.exe"
#define Version GetFileVersionString(Binary)

; The smoke test uses its own HKCU keys, folders, shortcut and mutex.
#ifdef TestId
  #define Id TestId
  #define RunKey "Software\" + Id
  #define DataDir TestRoot + "\Roaming\Steamy Injector"
  #define DefaultDir TestRoot + "\Programs\Steamy Injector"
  #define UninstallDir TestRoot + "\Setup"
  #define Shortcut TestRoot + "\Steamy Injector"
  #define Mutex Id
#else
  #define Id "SteamyInjector.Desktop"
  #define RunKey "Software\Microsoft\Windows\CurrentVersion\Run"
  #define DataDir "{userappdata}\Steamy Injector"
  #define DefaultDir "{localappdata}\Programs\Steamy Injector"
  #define UninstallDir "{localappdata}\Steamy Injector Setup"
  #define Shortcut "{userprograms}\Steamy Injector"
  #define Mutex "Local\SteamyInjector.SingleInstance"
#endif

[Setup]
AppId={#Id}
AppName=Steamy Injector
AppVersion={#Version}
VersionInfoVersion={#GetVersionNumbersString(Binary)}
SetupIconFile=..\assets\steamy-injector.ico
SetupArchitecture=x64
PrivilegesRequired=lowest
AppMutex={#Mutex}
SetupMutex=Local\{#Id}.Setup
DefaultDirName={code:InitialDirectory}
DisableDirPage=no
AppendDefaultDirName=no
UsePreviousAppDir=yes
DisableProgramGroupPage=yes
; The payload is always one exe and one shortcut. Retire the old exe on
; moves and never replay a deletion in a folder the user may have reused.
UninstallFilesDir={#UninstallDir}
UninstallLogMode=overwrite
UninstallDisplayIcon={app}\steamy-injector.exe
OutputDir=..\target\installer
OutputBaseFilename=steamy-injector-{#Version}-x64-setup
Compression=lzma2
SolidCompression=yes

[Messages]
SelectDirBrowseLabel=To update a standalone copy, select the folder containing steamy-injector.exe. Your Steamy Injector settings will be kept.
SetupAppRunningError=Choose Quit in the Steamy Injector tray menu, then click OK to continue setup.
UninstallAppRunningError=Choose Quit in the Steamy Injector tray menu, then click OK to continue uninstalling.

[Dirs]
Name: "{app}"; Flags: uninsalwaysuninstall
Name: "{#UninstallDir}"; Flags: uninsalwaysuninstall

[Files]
Source: "{#Binary}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{#Shortcut}"; Filename: "{app}\steamy-injector.exe"

[Run]
Filename: "{app}\steamy-injector.exe"; Description: "Start Steamy Injector"; Flags: postinstall nowait skipifsilent

[Code]
const
  LoginKey = '{#RunKey}';
  ReparsePoint = $400;

var
  PreviousExe: String;

function VersionSize(Name: String; var Unused: Cardinal): Cardinal;
  external 'GetFileVersionInfoSizeW@version.dll stdcall';
function ReadVersion(Name: String; Handle, Size: Cardinal; Buffer: String): Boolean;
  external 'GetFileVersionInfoW@version.dll stdcall';

// Recognize the product string embedded by build.rs, without running the file.
function IsSteamyInjector(Name: String): Boolean;
var
  Size, Unused: Cardinal;
  Buffer: String;
begin
  Result := False;
  if not PathIsRooted(Name) or not PathSame(ExtractFileName(Name), 'steamy-injector.exe') or
     not FileExists(Name) then exit;
  Size := VersionSize(Name, Unused);
  if (Size = 0) or (Size > 1048576) then exit;
  SetLength(Buffer, (Size + 1) div 2);
  Result := ReadVersion(Name, 0, Size, Buffer) and
    (Pos('Steamy Injector' + #0, Buffer) > 0);
end;

function LoginExe: String;
var
  Value: String;
begin
  Result := '';
  if RegQueryStringValue(HKCU, LoginKey, 'Steamy Injector', Value) then
    Result := RemoveQuotes(Value);
end;

function InitialDirectory(Param: String): String;
var
  Name: String;
begin
  Result := ExpandConstant('{#DefaultDir}');
  Name := LoginExe;
  if IsSteamyInjector(Name) then
    Result := ExtractFileDir(Name);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Target: String;
begin
  Result := '';
  PreviousExe := GetPreviousData('InstalledExe', '');
  Target := ExpandConstant('{app}\steamy-injector.exe');
  if FileExists(Target) and not IsSteamyInjector(Target) then
    Result := 'This folder contains an unrecognized steamy-injector.exe. Select a different folder.';
end;

procedure RegisterPreviousData(PreviousDataKey: Integer);
begin
  SetPreviousData(PreviousDataKey, 'InstalledExe', ExpandConstant('{app}\steamy-injector.exe'));
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Target, Login: String;
  Installed: TFileStream;
begin
  if CurStep <> ssPostInstall then exit;
  Target := ExpandConstant('{app}\steamy-injector.exe');
  Login := LoginExe;
  if (Login <> '') and not PathSame(Login, Target) and
     (PathSame(Login, PreviousExe) or ((PreviousExe = '') and IsSteamyInjector(Login))) then
    if not RegWriteStringValue(HKCU, LoginKey, 'Steamy Injector', '"' + Target + '"') then
      SuppressibleMsgBox('Could not update Run Steamy Injector at login. Re-enable it in the tray menu.', mbError, MB_OK, IDOK);

  // Only retire an installer-managed copy, after the replacement succeeded.
  // Keep the new executable open in case both paths alias the same file.
  if (PreviousExe <> '') and not PathSame(PreviousExe, Target) and IsSteamyInjector(PreviousExe) then begin
    Installed := TFileStream.Create(Target, fmOpenRead or fmShareDenyNone);
    try
      if DeleteFile(PreviousExe) then
        RemoveDir(ExtractFileDir(PreviousExe))
      else
        SuppressibleMsgBox('Could not remove the previous copy at ' + PreviousExe, mbError, MB_OK, IDOK);
    finally
      Installed.Free;
    end;
  end;
end;

// Config::save_to creates config.json.<decimal process id>.tmp.
function IsConfigTemp(Name: String): Boolean;
var
  Digits: String;
  I: Integer;
begin
  Result := False;
  if not PathStartsWith(Name, 'config.json.', True) or
     not PathEndsWith(Name, '.tmp', True) then exit;
  Digits := Copy(Name, 13, Length(Name) - 16);
  if (Length(Digits) < 1) or (Length(Digits) > 10) then exit;
  // Rust writes the canonical decimal representation of a nonzero u32 PID.
  if (Digits[1] = '0') or ((Length(Digits) = 10) and (Digits > '4294967295')) then exit;
  for I := 1 to Length(Digits) do
    if (Digits[I] < '0') or (Digits[I] > '9') then exit;
  Result := True;
end;

procedure RemoveData(Dir: String);
var
  Entry: TFindRec;
  Name: String;
begin
  if not FindFirst(Dir, Entry) then exit;
  FindClose(Entry);
  if (Entry.Attributes and ReparsePoint) <> 0 then begin
    SuppressibleMsgBox('Skipped linked Steamy Injector data folder ' + Dir, mbError, MB_OK, IDOK);
    exit;
  end;
  if FindFirst(Dir + '\*', Entry) then begin
    try
      repeat
        Name := Entry.Name;
        if ((Entry.Attributes and (FILE_ATTRIBUTE_DIRECTORY or ReparsePoint)) = 0) and
           (PathSame(Name, 'config.json') or PathSame(Name, 'steamy-injector.log') or IsConfigTemp(Name)) then
          if not DeleteFile(Dir + '\' + Name) then
            SuppressibleMsgBox('Could not delete ' + Dir + '\' + Name, mbError, MB_OK, IDOK);
      until not FindNext(Entry);
    finally
      FindClose(Entry);
    end;
  end;
  RemoveDir(Dir); // Only succeeds if empty.
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Dir: String;
  Purge: Boolean;
begin
  if CurUninstallStep <> usUninstall then exit;
  if PathSame(LoginExe, ExpandConstant('{app}\steamy-injector.exe')) then
    if not RegDeleteValue(HKCU, LoginKey, 'Steamy Injector') then
      SuppressibleMsgBox('Could not remove the Steamy Injector login entry.', mbError, MB_OK, IDOK);
  Dir := ExpandConstant('{#DataDir}');
  if not DirExists(Dir) then exit;
  Purge := ExpandConstant('{param:PURGE|0}') = '1';
  if not Purge and not UninstallSilent then
    Purge := SuppressibleMsgBox('Also permanently delete your Steamy Injector settings, debug log and temporary settings files in ' +
      Dir + '?' + #13#10#13#10 + 'Choose No to keep them for a future install. Your skins and scripts will stay in place.',
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
  if Purge then RemoveData(Dir);
end;
