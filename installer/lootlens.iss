; Built with: iscc /DVersion=0.4.0 /DExe=..\rust\target\release\lootlens.exe lootlens.iss
#ifndef Version
  #define Version "0.0.0"
#endif
#ifndef Exe
  #define Exe "..\rust\target\release\lootlens.exe"
#endif

[Setup]
AppId={{6B1B6A0E-3C0C-4E0B-9E43-7F1D6C0B9A51}
AppName=LootLens
AppVersion={#Version}
AppPublisher=dhiaa-a
AppPublisherURL=https://github.com/dhiaa-a/lootlens
DefaultDirName={autopf}\LootLens
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
AppMutex=LootLens.Running
OutputDir=out
OutputBaseFilename=LootLens-Setup-{#Version}
SetupIconFile=lootlens.ico
UninstallDisplayIcon={app}\lootlens.exe
UninstallDisplayName=LootLens
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: desktop; Description: "Put LootLens on the desktop"

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "lootlens.exe"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\LootLens"; Filename: "{app}\lootlens.exe"
Name: "{autodesktop}\LootLens"; Filename: "{app}\lootlens.exe"; Tasks: desktop

[Run]
Filename: "{app}\lootlens.exe"; Description: "Start LootLens"; Flags: nowait postinstall skipifsilent

[Code]
procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Data: String;
begin
  Data := ExpandConstant('{%USERPROFILE}\.lootlens');
  if (Step = usPostUninstall) and DirExists(Data) then
    if SuppressibleMsgBox('Also delete your LootLens settings, history and problem reports?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES then
      DelTree(Data, True, True, True);
end;
