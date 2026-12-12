#ifndef PayloadDir
  #error PayloadDir is required
#endif
#ifndef AppVersion
  #error AppVersion is required
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif
#ifndef AppId
  #define AppId "ClearDesk.Desktop"
#endif
#ifndef ShortcutName
  #define ShortcutName "格屿桌面"
#endif
#ifndef MsiUpgradeCode
  #define MsiUpgradeCode "{EBA398BB-4D82-4ABA-970F-C30C8DDA719A}"
#endif
#ifndef CompressionMode
  #define CompressionMode "lzma2/normal"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "ClearDesk-" + AppVersion + "-windows-x64-setup"
#endif
#ifndef SetupIconFile
  #define SetupIconFile "..\..\crates\app\assets\geyu.ico"
#endif

#define NumericVersion "0.0.1.0"

[Setup]
AppId={#AppId}
AppName=格屿桌面
AppVerName=格屿桌面 {#AppVersion}
AppVersion={#AppVersion}
VersionInfoVersion={#NumericVersion}
VersionInfoTextVersion={#AppVersion}
VersionInfoProductTextVersion={#AppVersion}
AppPublisher=ClearDesk contributors
DefaultDirName={code:GetInstallDirectory}
DefaultGroupName={#ShortcutName}
PrivilegesRequired=admin
UsePreviousPrivileges=no
UsePreviousAppDir=yes
DisableProgramGroupPage=yes
DisableDirPage=no
DirExistsWarning=no
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
MinVersion=10.0.19045
SetupIconFile={#SetupIconFile}
UninstallDisplayIcon={app}\cleardesk.exe
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
#ifdef SignInstaller
SignTool=ClearDesk
SignedUninstaller=yes
#endif
Compression={#CompressionMode}
#if CompressionMode == "zip"
SolidCompression=no
#else
SolidCompression=yes
LZMANumBlockThreads=4
#endif
WizardStyle=modern
SetupMutex=Local\{#AppId}.Setup
CloseApplications=no
RestartApplications=no

[Languages]
Name: "zh_CN"; MessagesFile: "ChineseSimplified.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Dirs]
; Keep user data on uninstall and ensure standard users can write even under Program Files.
Name: "{app}\data"; Flags: uninsneveruninstall; Permissions: users-modify

[InstallDelete]
; Remove obsolete runtime/companion assets from 0.1.x, 0.2.x, Go, and portable builds.
; Never touch {app}\data, {app}\config, or {app}\update-backups.
Type: filesandordirs; Name: "{app}\tool-assets"
Type: files; Name: "{app}\cleardesk-portable"
Type: files; Name: "{app}\cleardesk-go-replacement"
Type: files; Name: "{app}\cleardesk-go-installed"
Type: files; Name: "{app}\WebView2Loader.dll"
Type: files; Name: "{app}\LICENSE-WebView2Loader.txt"
Type: files; Name: "{app}\Launch-ClearDesk.cmd"
Type: files; Name: "{app}\启动澄桌.cmd"
#ifndef TestMode
Type: filesandordirs; Name: "{localappdata}\ClearDesk\runtime\settings-ui"
Type: files; Name: "{commondesktop}\澄桌 ClearDesk.lnk"
Type: files; Name: "{userdesktop}\澄桌 ClearDesk.lnk"
Type: files; Name: "{commondesktop}\ClearDesk Go.lnk"
Type: files; Name: "{userdesktop}\ClearDesk Go.lnk"
Type: filesandordirs; Name: "{commonprograms}\澄桌 ClearDesk"
Type: filesandordirs; Name: "{userprograms}\澄桌 ClearDesk"
Type: filesandordirs; Name: "{commonprograms}\ClearDesk Go"
Type: filesandordirs; Name: "{userprograms}\ClearDesk Go"
#endif

[Files]
; List cleardesk-cli.exe explicitly so ExtractTemporaryFile works during PrepareToInstall.
Source: "{#PayloadDir}\cleardesk-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\*"; Excludes: "cleardesk-cli.exe,cleardesk-portable,Launch-ClearDesk.cmd,启动澄桌.cmd"; DestDir: "{app}"; Flags: ignoreversion
Source: "cleardesk-installed"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\plugin\*"; DestDir: "{localappdata}\ClearDesk\capture\plugin"; Flags: recursesubdirs onlyifdoesntexist uninsneveruninstall

[Icons]
Name: "{group}\{#ShortcutName}"; Filename: "{app}\cleardesk.exe"; Parameters: "--background"; WorkingDir: "{app}"; IconFilename: "{app}\geyu.ico"
Name: "{autodesktop}\{#ShortcutName}"; Filename: "{app}\cleardesk.exe"; Parameters: "--background"; WorkingDir: "{app}"; IconFilename: "{app}\geyu.ico"

[Run]
Filename: "{app}\cleardesk.exe"; Parameters: "--background"; WorkingDir: "{app}"; Flags: runasoriginaluser waituntilterminated; Check: StartAfterInstall

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#AppId}_is1';
  GoUninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\ClearDesk.Go.Native_is1';
  ProductKey = 'Software\{#AppId}';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  MsiUpgradeCode = '{#MsiUpgradeCode}';
  EverythingServiceKey = 'SYSTEM\CurrentControlSet\Services\Everything (ClearDesk)';
  WIN_GENERIC_READ = $80000000;
  WIN_GENERIC_WRITE = $40000000;
  WIN_FILE_SHARE_ALL = $00000007;
  WIN_OPEN_EXISTING = 3;
  WIN_FILE_ATTRIBUTE_NORMAL = $80;
  WIN_INVALID_HANDLE = $FFFFFFFF;

type
  TWinFileTime = record
    LowDateTime: Cardinal;
    HighDateTime: Cardinal;
  end;

var
  PreviousDirectory: String;
  PreviousWasGoStandalone: Boolean;
  WasGoReplacement: Boolean;
  TempCliPath: String;

function NativeCreateFile(FileName: String; Access, Share: Cardinal;
  Security, Creation, Attributes: Cardinal; Template: THandle): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function NativeCloseHandle(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';
function NativeGetLastError: Cardinal;
  external 'GetLastError@kernel32.dll stdcall';
function NativeGetFileTime(Handle: THandle; var Creation, LastAccess, LastWrite: TWinFileTime): Boolean;
  external 'GetFileTime@kernel32.dll stdcall';
function EnumRelatedMsiProducts(UpgradeCode: String; Reserved, Index: Cardinal;
  ProductCode: String): Cardinal;
  external 'MsiEnumRelatedProductsW@msi.dll stdcall';

function NormalizeDirectory(Value: String): String;
begin
  Result := Trim(Value);
  if (Length(Result) >= 2) and (Result[1] = '"') and (Result[Length(Result)] = '"') then
    Result := Copy(Result, 2, Length(Result) - 2);
  if Result <> '' then
    Result := RemoveBackslashUnlessRoot(ExpandFileName(Result));
end;

function ExtractDirFromCommandLine(Command: String): String;
var
  S: String;
  P: Integer;
begin
  Result := '';
  S := Trim(Command);
  if S = '' then Exit;
  if S[1] = '"' then begin
    Delete(S, 1, 1);
    P := Pos('"', S);
    if P > 1 then S := Copy(S, 1, P - 1) else Exit;
  end else begin
    P := Pos(' ', S);
    if P > 1 then S := Copy(S, 1, P - 1);
  end;
  if (S <> '') and FileExists(S) then
    Result := NormalizeDirectory(ExtractFileDir(S));
end;

function FindPreviousDirectory: String;
var
  Candidate, Command: String;
begin
  Result := '';
  PreviousWasGoStandalone := False;

  { 1. Current / 0.2.x admin Inno install }
  if RegQueryStringValue(HKLM64, UninstallKey, 'InstallLocation', Candidate) then begin
    Candidate := NormalizeDirectory(Candidate);
    if (Candidate <> '') and DirExists(Candidate) then begin
      Result := Candidate;
      Exit;
    end;
  end;

  { 2. Legacy 0.1.x per-user Inno install }
  if RegQueryStringValue(HKCU64, UninstallKey, 'InstallLocation', Candidate) then begin
    Candidate := NormalizeDirectory(Candidate);
    if (Candidate <> '') and DirExists(Candidate) then begin
      Result := Candidate;
      Exit;
    end;
  end;

  { 3. Legacy 0.1.x MSI installs (per-user or machine) }
  if RegQueryStringValue(HKCU64, ProductKey, 'InstallLocation', Candidate) or
     RegQueryStringValue(HKLM64, ProductKey, 'InstallLocation', Candidate) then begin
    Candidate := NormalizeDirectory(Candidate);
    if (Candidate <> '') and DirExists(Candidate) then begin
      Result := Candidate;
      Exit;
    end;
  end;

#ifndef TestMode
  { 4. ClearDesk Go standalone Inno install }
  if RegQueryStringValue(HKLM64, GoUninstallKey, 'InstallLocation', Candidate) or
     RegQueryStringValue(HKCU64, GoUninstallKey, 'InstallLocation', Candidate) then begin
    Candidate := NormalizeDirectory(Candidate);
    if (Candidate <> '') and DirExists(Candidate) then begin
      PreviousWasGoStandalone := True;
      Result := Candidate;
      Exit;
    end;
  end;

  { 5. Portable or manual edition registered in HKCU Run }
  if RegQueryStringValue(HKCU, RunKey, 'ClearDesk', Command) then begin
    Candidate := ExtractDirFromCommandLine(Command);
    if (Candidate <> '') and DirExists(Candidate) then begin
      Result := Candidate;
      Exit;
    end;
  end;
  if RegQueryStringValue(HKCU, RunKey, 'ClearDeskGoDev', Command) then begin
    Candidate := ExtractDirFromCommandLine(Command);
    if (Candidate <> '') and DirExists(Candidate) then begin
      PreviousWasGoStandalone := True;
      Result := Candidate;
      Exit;
    end;
  end;
#endif
end;

function GetInstallDirectory(Param: String): String;
begin
  Result := FindPreviousDirectory;
  if Result = '' then Result := ExpandConstant('{localappdata}\Programs\ClearDesk');
end;

function InitializeSetup: Boolean;
begin
  Result := IsAdminInstallMode;
  if not Result then
    MsgBox('此安装包需要 Windows 管理员授权，请允许 UAC 提权后再安装。', mbError, MB_OK);
  PreviousDirectory := FindPreviousDirectory;
  WasGoReplacement := False;
  TempCliPath := '';
  Log('Administrative install mode: ' + IntToStr(Ord(IsAdminInstallMode)));
  Log('Detected previous directory: ' + PreviousDirectory);
end;

function InstanceArguments: String;
var
  Instance: String;
begin
  Instance := ExpandConstant('{param:INSTANCE|}');
  Result := '';
  if Instance <> '' then Result := '--instance "' + Instance + '" ';
end;

function EnsureTempCli: String;
begin
  if (TempCliPath <> '') and FileExists(TempCliPath) then begin
    Result := TempCliPath;
    Exit;
  end;
  try
    ExtractTemporaryFile('cleardesk-cli.exe');
    TempCliPath := ExpandConstant('{tmp}\cleardesk-cli.exe');
    if FileExists(TempCliPath) then begin
      Result := TempCliPath;
      Exit;
    end;
  except
    Log('ExtractTemporaryFile(cleardesk-cli.exe) failed: ' + GetExceptionMessage);
  end;
  Result := '';
end;

function IsFileUnlocked(FileName: String): Boolean;
var
  Handle: THandle;
begin
  if not FileExists(FileName) then begin
    Result := True;
    Exit;
  end;
  Handle := NativeCreateFile(FileName, WIN_GENERIC_WRITE, 0, 0, WIN_OPEN_EXISTING, WIN_FILE_ATTRIBUTE_NORMAL, 0);
  if Handle <> WIN_INVALID_HANDLE then begin
    NativeCloseHandle(Handle);
    Result := True;
    Exit;
  end;
  Result := False;
end;

function WaitForFileReleaseBounded(FileName: String; MaxAttempts: Integer): String;
var
  Handle: THandle;
  Attempt: Integer;
  Error: Cardinal;
begin
  Result := '';
  if not FileExists(FileName) then Exit;
  for Attempt := 1 to MaxAttempts do begin
    Handle := NativeCreateFile(FileName, WIN_GENERIC_WRITE, 0, 0, WIN_OPEN_EXISTING, WIN_FILE_ATTRIBUTE_NORMAL, 0);
    if Handle <> WIN_INVALID_HANDLE then begin
      NativeCloseHandle(Handle);
      Exit;
    end;
    Error := NativeGetLastError;
    if Error <> 32 then begin
      Result := '无法访问程序文件（错误 ' + IntToStr(Error) + '）：' + FileName;
      Exit;
    end;
    Sleep(100);
  end;
  Result := '程序文件仍被占用，请从托盘退出格屿桌面 / ClearDesk 后重试：' + FileName;
end;

function WaitForFileRelease(FileName: String): String;
begin
  Result := WaitForFileReleaseBounded(FileName, 150);
end;

function ExecOriginalUser(FileName, Params, WorkingDir: String; var ExitCode: Integer): Boolean;
begin
  ExitCode := -1;
  try
    Result := ExecAsOriginalUser(FileName, Params, WorkingDir, SW_HIDE, ewWaitUntilTerminated, ExitCode);
  except
    Log('Could not start the bundled CLI as the original user: ' + GetExceptionMessage);
    Result := False;
  end;
end;

procedure KillImageIfLocked(FileName, ImageName: String; ForceKill: Boolean);
var
  ExitCode: Integer;
  Args: String;
begin
  if not FileExists(FileName) or IsFileUnlocked(FileName) then Exit;
  if ForceKill then
    Args := '/F /IM "' + ImageName + '"'
  else
    Args := '/IM "' + ImageName + '"';
  Log('Stopping locked process: taskkill ' + Args);
  Exec(ExpandConstant('{sys}\taskkill.exe'), Args, ExpandConstant('{tmp}'),
    SW_HIDE, ewWaitUntilTerminated, ExitCode);
end;

function ReleaseBatteryCompanion(Directory: String): String;
var
  BatteryPath: String;
  ExitCode: Integer;
begin
  Result := '';
  BatteryPath := AddBackslash(Directory) + 'x-battery.exe';
  if IsFileUnlocked(BatteryPath) then Exit;

  { WM_CLOSE may only hide the old GUI in the tray. Keep a handle to each
    matching process so the fallback cannot terminate a reused PID. }
#ifdef BatteryShutdownCommand
  if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoLogo -NoProfile -NonInteractive -EncodedCommand {#BatteryShutdownCommand}',
    Directory, SW_HIDE, ewWaitUntilTerminated, ExitCode) then
    Log('Could not start X-Battery shutdown helper')
  else
    Log('X-Battery shutdown exit code: ' + IntToStr(ExitCode));
#endif
  Result := WaitForFileReleaseBounded(BatteryPath, 50);
  if Result <> '' then
    Result := '请退出托盘里的 X-Battery，或关闭正在使用此文件的程序后重试：' + BatteryPath + #13#10 + Result;
end;

function StopApplication(Directory: String; AllowCliFromTemp: Boolean): String;
var
  ExitCode: Integer;
  Cli, ExePath, WatchdogPath: String;
begin
  Result := '';
  if (Directory = '') or not DirExists(Directory) then Exit;

  ExePath := AddBackslash(Directory) + 'cleardesk.exe';
  WatchdogPath := AddBackslash(Directory) + 'cleardesk-watchdog.exe';

  { Try the installer CLI first, then the installed CLI for older IPC protocols. }
  if AllowCliFromTemp and not IsFileUnlocked(ExePath) then begin
    Cli := EnsureTempCli;
    if (Cli <> '') and ExecOriginalUser(Cli, InstanceArguments + '--timeout 12000 quit',
      ExtractFileDir(Cli), ExitCode) then
      Log('CLI quit exit code: ' + IntToStr(ExitCode));
    if WaitForFileReleaseBounded(ExePath, 40) <> '' then begin
      Cli := AddBackslash(Directory) + 'cleardesk-cli.exe';
      if FileExists(Cli) and ExecOriginalUser(Cli, InstanceArguments + '--timeout 12000 quit',
        Directory, ExitCode) then
        Log('Installed CLI quit exit code: ' + IntToStr(ExitCode));
    end;
  end;

  { Never force-kill ClearDesk: it must flush config and restore desktop icon positions. }
  Result := WaitForFileReleaseBounded(ExePath, 60);
  if Result <> '' then begin
    Result := '请从托盘退出 ClearDesk，等待桌面恢复后重试。' + #13#10 + Result;
    Exit;
  end;
  if Result = '' then
    Result := WaitForFileRelease(WatchdogPath);
  if Result = '' then
    Result := WaitForFileRelease(AddBackslash(Directory) + 'cleardesk-cli.exe');
  if Result = '' then
    Result := ReleaseBatteryCompanion(Directory);

  { Release locks on obsolete companion binaries from older editions if still running. }
  if Result = '' then begin
    KillImageIfLocked(AddBackslash(Directory) + 'tool-assets\dock\cleardesk-dock.exe', 'cleardesk-dock.exe', True);
    KillImageIfLocked(AddBackslash(Directory) + 'tool-assets\brimdeck\BrimDeck.exe', 'BrimDeck.exe', True);
    if FileExists(AddBackslash(Directory) + 'tool-assets\dock\cleardesk-dock.exe') then
      Result := WaitForFileRelease(AddBackslash(Directory) + 'tool-assets\dock\cleardesk-dock.exe');
    if (Result = '') and FileExists(AddBackslash(Directory) + 'tool-assets\brimdeck\BrimDeck.exe') then
      Result := WaitForFileRelease(AddBackslash(Directory) + 'tool-assets\brimdeck\BrimDeck.exe');
  end;
end;

function RemoveLegacyEverythingService(Directory: String): String;
var
  Executable: String;
  ExitCode: Integer;
begin
  Result := '';
#ifdef TestMode
  Exit;
#endif
  if RegKeyExists(HKLM, EverythingServiceKey) then begin
    Log('Removing leftover Everything (ClearDesk) service via sc.exe');
    Exec(ExpandConstant('{sys}\sc.exe'), 'stop "Everything (ClearDesk)"', ExpandConstant('{tmp}'),
      SW_HIDE, ewWaitUntilTerminated, ExitCode);
    Sleep(800);
    Exec(ExpandConstant('{sys}\sc.exe'), 'delete "Everything (ClearDesk)"', ExpandConstant('{tmp}'),
      SW_HIDE, ewWaitUntilTerminated, ExitCode);
    Sleep(500);
  end;

  Executable := '';
  if Directory <> '' then
    Executable := AddBackslash(Directory) + 'tool-assets\everything\everything.exe';
  if (Executable <> '') and FileExists(Executable) then
    Result := WaitForFileRelease(Executable);
end;

function MigrationLogIsClean(FileName: String): Boolean;
var
  Data: AnsiString;
  Text: String;
begin
  Result := False;
  if not LoadStringFromFile(FileName, Data) then Exit;
  Text := String(Data);
  { MSI writes UTF-16. Strip NUL bytes to inspect its ASCII error markers. }
  StringChangeEx(Text, #0, '', True);
  Result := (Pos('ERROR: Setting File Security failed', Text) = 0) and
    (Pos('DEBUG: Error 2911', Text) = 0) and
    (Pos('Return value 3', Text) = 0);
end;

function RemovePreviousMsi(var NeedsRestart: Boolean): String;
var
  ProductCode, LogFile, Parameters: String;
  Status: Cardinal;
  ExitCode: Integer;
begin
  Result := '';
#ifdef TestMode
  Exit;
#endif
  while True do begin
    SetLength(ProductCode, 39);
    Status := EnumRelatedMsiProducts(MsiUpgradeCode, 0, 0, ProductCode);
    if Status = 259 then Exit;
    if Status <> 0 then begin
      Result := '无法读取旧 MSI 安装登记，错误：' + IntToStr(Status);
      Exit;
    end;
    SetLength(ProductCode, 38);
    LogFile := ExpandConstant('{param:MSILOG|}');
    if LogFile = '' then LogFile := ExpandConstant('{tmp}\cleardesk-msi-migration.log');
    Parameters := '/x "' + ProductCode + '" /qn /norestart /L*V "' + LogFile + '"';
    if ExpandConstant('{param:INSTANCE|}') <> '' then
      Parameters := Parameters + ' APPINSTANCE="' + ExpandConstant('{param:INSTANCE|}') + '"';
    Log('Migrating MSI product: ' + ProductCode);
    if not Exec(ExpandConstant('{sys}\msiexec.exe'), Parameters, ExpandConstant('{tmp}'),
      SW_HIDE, ewWaitUntilTerminated, ExitCode) then begin
      Result := '无法启动旧 MSI 卸载，Windows 错误：' + IntToStr(ExitCode);
      Exit;
    end;
    Log('MSI migration exit code: ' + IntToStr(ExitCode));
    if (ExitCode <> 0) and (ExitCode <> 3010) then begin
      Result := '旧 MSI 迁移失败，返回码 ' + IntToStr(ExitCode) + '。日志：' + LogFile;
      Exit;
    end;
    if not MigrationLogIsClean(LogFile) then begin
      Result := '旧 MSI 迁移日志仍有权限或清理错误，请先处理。日志：' + LogFile;
      Exit;
    end;
    if ExitCode = 3010 then NeedsRestart := True;
  end;
end;

function HasConfigData(Directory: String): Boolean;
begin
  Result := (Directory <> '') and
    (FileExists(AddBackslash(Directory) + 'config.json') or
     FileExists(AddBackslash(Directory) + 'config.bak'));
end;

function CopyDirectoryRecursive(SrcDir, DstDir: String; OverwriteExisting: Boolean): Boolean;
var
  FindRec: TFindRec;
  SrcPath, DstPath: String;
begin
  Result := True;
  if not DirExists(SrcDir) then Exit;
  if not ForceDirectories(DstDir) then begin
    Result := False;
    Exit;
  end;
  if FindFirst(AddBackslash(SrcDir) + '*', FindRec) then begin
    try
      repeat
        if (FindRec.Name <> '.') and (FindRec.Name <> '..') then begin
          SrcPath := AddBackslash(SrcDir) + FindRec.Name;
          DstPath := AddBackslash(DstDir) + FindRec.Name;
          if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) <> 0 then begin
            if not CopyDirectoryRecursive(SrcPath, DstPath, OverwriteExisting) then
              Result := False;
          end else begin
            if OverwriteExisting or not FileExists(DstPath) then begin
              if not FileCopy(SrcPath, DstPath, not OverwriteExisting) then begin
                Log('Failed to copy file during migration: ' + SrcPath + ' -> ' + DstPath);
                Result := False;
              end;
            end;
          end;
        end;
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
end;

function GetFileLastWriteTime(FileName: String; var LastWrite: TWinFileTime): Boolean;
var
  Handle: THandle;
  Creation, LastAccess: TWinFileTime;
begin
  Result := False;
  if not FileExists(FileName) then Exit;
  Handle := NativeCreateFile(FileName, WIN_GENERIC_READ, WIN_FILE_SHARE_ALL, 0, WIN_OPEN_EXISTING, WIN_FILE_ATTRIBUTE_NORMAL, 0);
  if Handle = WIN_INVALID_HANDLE then Exit;
  try
    Result := NativeGetFileTime(Handle, Creation, LastAccess, LastWrite);
  finally
    NativeCloseHandle(Handle);
  end;
end;

function IsFileStrictlyNewer(CandidateFile, ExistingFile: String): Boolean;
var
  A, B: TWinFileTime;
begin
  Result := False;
  if not GetFileLastWriteTime(CandidateFile, A) then Exit;
  if not GetFileLastWriteTime(ExistingFile, B) then begin
    Result := True;
    Exit;
  end;
  if A.HighDateTime > B.HighDateTime then
    Result := True
  else if (A.HighDateTime = B.HighDateTime) and (A.LowDateTime > B.LowDateTime) then
    Result := True;
end;

function ValidateConfigFile(ConfigPath: String): Boolean;
var
  Cli: String;
  ExitCode: Integer;
begin
  Result := False;
  if not FileExists(ConfigPath) then Exit;
  Cli := EnsureTempCli;
  if not FileExists(Cli) then Exit;
  if Exec(Cli, 'config check "' + ConfigPath + '"', ExpandConstant('{tmp}'),
    SW_HIDE, ewWaitUntilTerminated, ExitCode) then begin
    Result := (ExitCode = 0);
    Log('config check "' + ConfigPath + '" exit code: ' + IntToStr(ExitCode));
  end;
end;

procedure BackupCoreDataFiles(DataDir, BackupDir: String);
var
  Name: String;
begin
  if not HasConfigData(DataDir) then Exit;
  if not ForceDirectories(BackupDir) then Exit;
  Name := 'config.json';
  if FileExists(AddBackslash(DataDir) + Name) then
    FileCopy(AddBackslash(DataDir) + Name, AddBackslash(BackupDir) + Name, False);
  Name := 'config.bak';
  if FileExists(AddBackslash(DataDir) + Name) then
    FileCopy(AddBackslash(DataDir) + Name, AddBackslash(BackupDir) + Name, False);
  Name := 'ownership.json';
  if FileExists(AddBackslash(DataDir) + Name) then
    FileCopy(AddBackslash(DataDir) + Name, AddBackslash(BackupDir) + Name, False);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  TargetDir, SafetyDir: String;
begin
  Result := '';
  TargetDir := NormalizeDirectory(ExpandConstant('{app}'));
  WasGoReplacement := FileExists(AddBackslash(TargetDir) + 'cleardesk-go-replacement') or
    FileExists(AddBackslash(TargetDir) + 'cleardesk-go-installed');

  { Keep an extra in-temp backup of core config files before MSI migration or replacement. }
  SafetyDir := ExpandConstant('{tmp}\cleardesk-data-safety');
  BackupCoreDataFiles(AddBackslash(TargetDir) + 'data', SafetyDir);

  Result := StopApplication(TargetDir, True);
  if (Result = '') and (PreviousDirectory <> '') and (CompareText(PreviousDirectory, TargetDir) <> 0) then
    Result := StopApplication(PreviousDirectory, True);
  if Result = '' then
    Result := RemovePreviousMsi(NeedsRestart);
  if Result = '' then
    Result := RemoveLegacyEverythingService(TargetDir);
  if (Result = '') and (PreviousDirectory <> '') and (CompareText(PreviousDirectory, TargetDir) <> 0) then
    Result := RemoveLegacyEverythingService(PreviousDirectory);
end;

function StartAfterInstall: Boolean;
var
  Index: Integer;
begin
  Result := True;
  for Index := 1 to ParamCount do
    if CompareText(ParamStr(Index), '/NOSTART') = 0 then Result := False;
end;

procedure MigrateUserData;
var
  TargetDir, DestData, SafetyDir, GoData, BackupDir, Seed: String;
  Sources: array[0..4] of String;
  I: Integer;
  Src: String;
begin
  TargetDir := NormalizeDirectory(ExpandConstant('{app}'));
  DestData := AddBackslash(TargetDir) + 'data';
  ForceDirectories(DestData);

  { Restore core data files if an ancient MSI uninstall removed them unexpectedly. }
  SafetyDir := ExpandConstant('{tmp}\cleardesk-data-safety');
  if not HasConfigData(DestData) and HasConfigData(SafetyDir) then begin
    Log('Restoring core data files from safety backup into: ' + DestData);
    CopyDirectoryRecursive(SafetyDir, DestData, False);
  end;

  // Case 1: Installed data already exists in app\data — preserve it intact.
  if HasConfigData(DestData) then begin
    Log('Existing installed data preserved at: ' + DestData);
#ifndef TestMode
    // If upgrading from ClearDesk Go replacement edition and AppData\ClearDesk-Go is strictly newer,
    // preserve a backup of app\data first, then bring over the newer Go config.
    GoData := ExpandConstant('{userappdata}\ClearDesk-Go');
    if WasGoReplacement and
       FileExists(AddBackslash(GoData) + 'config.json') and
       IsFileStrictlyNewer(AddBackslash(GoData) + 'config.json', AddBackslash(DestData) + 'config.json') and
       ValidateConfigFile(AddBackslash(GoData) + 'config.json') then begin
      BackupDir := AddBackslash(TargetDir) + 'update-backups\pre-upgrade-data';
      Log('ClearDesk-Go data is newer than installed data; backing up to ' + BackupDir);
      CopyDirectoryRecursive(DestData, BackupDir, True);
      CopyDirectoryRecursive(GoData, DestData, True);
    end;
#endif
    Exit;
  end;

  // Case 2: No config yet in app\data — migrate from portable, previous install, profile, or Go.
  Sources[0] := AddBackslash(TargetDir) + 'config';
  if (PreviousDirectory <> '') and (CompareText(PreviousDirectory, TargetDir) <> 0) then begin
    Sources[1] := AddBackslash(PreviousDirectory) + 'data';
    Sources[2] := AddBackslash(PreviousDirectory) + 'config';
  end else begin
    Sources[1] := '';
    Sources[2] := '';
  end;
#ifndef TestMode
  Sources[3] := ExpandConstant('{userappdata}\ClearDesk');
  Sources[4] := ExpandConstant('{userappdata}\ClearDesk-Go');
#else
  Sources[3] := '';
  Sources[4] := '';
#endif

  for I := 0 to 4 do begin
    Src := Sources[I];
    if (Src <> '') and (CompareText(NormalizeDirectory(Src), NormalizeDirectory(DestData)) <> 0) and
       HasConfigData(Src) then begin
      Log('Migrating existing user data from: ' + Src + ' -> ' + DestData);
      if FileExists(AddBackslash(Src) + 'config.json') then
        ValidateConfigFile(AddBackslash(Src) + 'config.json');
      if not CopyDirectoryRecursive(Src, DestData, False) then
        Log('Warning: some files could not be copied from ' + Src);
      if HasConfigData(DestData) then Exit;
    end;
  end;

  { Case 3: Optional explicit /SEEDCONFIG=<path> parameter }
  Seed := ExpandConstant('{param:SEEDCONFIG|}');
  if (Seed <> '') and not FileExists(AddBackslash(DestData) + 'config.json') then begin
    if not ValidateConfigFile(Seed) then
      RaiseException('迁移配置验证失败，未覆盖目标配置：' + Seed);
    if not FileCopy(Seed, AddBackslash(DestData) + 'config.json', True) then
      RaiseException('无法保存迁移后的布局配置。');
  end;
end;

procedure CleanupLegacyRegistry;
var
  Command, TargetExe: String;
begin
#ifdef TestMode
  Exit;
#endif
  { Remove duplicate legacy per-user Inno 0.1.x uninstall entry so Apps & Features shows one entry. }
  if RegKeyExists(HKCU64, UninstallKey) then
    RegDeleteKeyIncludingSubkeys(HKCU64, UninstallKey);

  { If upgrading in place from standalone ClearDesk Go, remove its duplicate uninstall entry. }
  if PreviousWasGoStandalone then begin
    if RegKeyExists(HKCU64, GoUninstallKey) then
      RegDeleteKeyIncludingSubkeys(HKCU64, GoUninstallKey);
    if RegKeyExists(HKLM64, GoUninstallKey) then
      RegDeleteKeyIncludingSubkeys(HKLM64, GoUninstallKey);
  end;

  { Remove obsolete Go dev autostart value if present. }
  if RegValueExists(HKCU, RunKey, 'ClearDeskGoDev') then
    RegDeleteValue(HKCU, RunKey, 'ClearDeskGoDev');

  { If autostart was already enabled for ClearDesk, point it to the new installed exe cleanly
    (stripping any old --portable argument or outdated directory). }
  if RegQueryStringValue(HKCU, RunKey, 'ClearDesk', Command) then begin
    TargetExe := '"' + ExpandConstant('{app}\cleardesk.exe') + '"';
    if CompareText(Trim(Command), TargetExe) <> 0 then begin
      Log('Updating HKCU Run ClearDesk autostart to: ' + TargetExe);
      RegWriteStringValue(HKCU, RunKey, 'ClearDesk', TargetExe);
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then begin
    MigrateUserData;
    CleanupLegacyRegistry;
  end;
end;

function InitializeUninstall: Boolean;
var
  Error: String;
begin
  Error := StopApplication(ExpandConstant('{app}'), False);
  Result := Error = '';
  if not Result then MsgBox(Error, mbError, MB_OK);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Command, Executable: String;
begin
  if CurUninstallStep = usPostUninstall then begin
#ifndef TestMode
    Executable := ExpandConstant('{app}\cleardesk.exe');
    if RegQueryStringValue(HKCU, RunKey, 'ClearDesk', Command) and
      ((CompareText(Trim(Command), Executable) = 0) or
      (CompareText(Trim(Command), '"' + Executable + '"') = 0)) then
      RegDeleteValue(HKCU, RunKey, 'ClearDesk');
#endif
  end;
end;
