#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{7E8E6D6E-4E2A-4D71-9E2E-8B5D9C3C1A10}
AppName=Cutleaf
AppVersion={#AppVersion}
AppPublisher=Cutleaf Contributors
AppPublisherURL=https://github.com/sirzech30/cutleaf
DefaultDirName={autopf}\Cutleaf
DefaultGroupName=Cutleaf
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\cutleaf.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\Cutleaf"; Filename: "{app}\cutleaf.exe"
Name: "{autodesktop}\Cutleaf"; Filename: "{app}\cutleaf.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\cutleaf.exe"; Description: "{cm:LaunchProgram,Cutleaf}"; Flags: nowait postinstall skipifsilent
