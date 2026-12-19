; Inno Setup 6 script for the Folio per-user installer.
;
; Do not compile this by hand: build-windows.ps1 supplies AppVersion,
; SourceDirectory and OutputDirectory and, for releases, the signing tool.
;
; The installer never needs administrator rights, writes only to the user's
; profile, and the uninstaller removes every shell entry it registered.

#ifndef AppVersion
  #error AppVersion must be defined, for example /DAppVersion=1.0.0
#endif
#ifndef SourceDirectory
  #error SourceDirectory must be defined
#endif
#ifndef OutputDirectory
  #define OutputDirectory "."
#endif

[Setup]
; Never change AppId: it ties upgrades and uninstalls to this product.
AppId={{4390B282-6B62-42B4-A0C7-375C097E2FA9}
AppName=Folio
AppVersion={#AppVersion}
VersionInfoVersion={#AppVersion}
AppPublisher=Folio contributors
DefaultDirName={autopf}\Folio
DefaultGroupName=Folio
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDirectory}
OutputBaseFilename=Folio-{#AppVersion}-windows-x86_64-setup
LicenseFile={#SourceDirectory}\LICENSE
UninstallDisplayIcon={app}\folio.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
#ifdef SignedBuild
SignTool=foliosign
SignedUninstaller=yes
#endif

[Tasks]
Name: "folderactions"; Description: "Add ""Open in Folio"" to the folder context menu"; Flags: unchecked
Name: "folderactions\defaultfolder"; Description: "Open folders in Folio when other programs ask the system to open them (undone when you uninstall)"; Flags: unchecked
Name: "folderactions\filereveal"; Description: "Add ""Show in Folio"" to the file context menu"; Flags: unchecked

[Files]
Source: "{#SourceDirectory}\folio.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDirectory}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDirectory}\integration\*"; DestDir: "{app}\integration"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Folio"; Filename: "{app}\folio.exe"

[Run]
Filename: "powershell.exe"; \
    Parameters: "-NoProfile -ExecutionPolicy RemoteSigned -File ""{app}\integration\register-folio.ps1"" -Action Register -ExecutablePath ""{app}\folio.exe""{code:RegistrationOptions}"; \
    Flags: runhidden waituntilterminated; Tasks: folderactions; StatusMsg: "Adding Folio to the context menu..."
Filename: "{app}\folio.exe"; Description: "Launch Folio"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Runs before files are removed. A failure here must not block uninstalling.
Filename: "powershell.exe"; \
    Parameters: "-NoProfile -ExecutionPolicy RemoteSigned -File ""{app}\integration\register-folio.ps1"" -Action Unregister"; \
    Flags: runhidden waituntilterminated; RunOnceId: "UnregisterFolioShell"

[Code]
function RegistrationOptions(Param: String): String;
begin
  Result := '';
  if WizardIsTaskSelected('folderactions\defaultfolder') then Result := Result + ' -MakeDefaultFolderHandler';
  if WizardIsTaskSelected('folderactions\filereveal') then Result := Result + ' -IncludeFileReveal';
end;
