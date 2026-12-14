#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif

#ifndef OutputBaseFilename
  #define OutputBaseFilename "ZaloRust-setup"
#endif

#ifndef BinaryPath
  #define BinaryPath "..\..\target\x86_64-pc-windows-msvc\release\ZaloRust.exe"
#endif

[Setup]
AppId={{8D6D47A2-3A14-4C9B-8C4F-9B61E72E9201}
AppName=ZaloRust
AppVersion={#AppVersion}
AppVerName=ZaloRust {#AppVersion}
AppPublisher=PhamTriHien
AppPublisherURL=https://github.com/PhamTriHien/ZaloRust
AppSupportURL=https://github.com/PhamTriHien/ZaloRust/issues
AppUpdatesURL=https://github.com/PhamTriHien/ZaloRust/releases
DefaultDirName={localappdata}\Programs\ZaloRust
DefaultGroupName=ZaloRust
UninstallDisplayIcon={app}\ZaloRust.exe
UninstallDisplayName=ZaloRust
LicenseFile=..\..\LICENSE
OutputDir=..\..\dist
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile=..\..\crates\zalo-app\assets\zalo_rust.ico
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
DisableProgramGroupPage=yes
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#AppVersion}.0
VersionInfoCompany=PhamTriHien
VersionInfoDescription=Zalo Desktop Client (Rust)
VersionInfoCopyright=Copyright (c) 2026 PhamTriHien
VersionInfoProductName=ZaloRust
VersionInfoProductVersion={#AppVersion}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#BinaryPath}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\ZaloRust"; Filename: "{app}\ZaloRust.exe"
Name: "{autodesktop}\ZaloRust"; Filename: "{app}\ZaloRust.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\ZaloRust.exe"; Description: "{cm:LaunchProgram,ZaloRust}"; Flags: nowait postinstall skipifsilent

[Registry]
Root: HKCU; Subkey: "Software\Classes\CLSID\{{A7D94B2E-6F31-4C8B-9E12-5D4A8C3F210B}"; Flags: uninsdeletekey dontcreatekey
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "ZaloRust"; Flags: uninsdeletevalue dontcreatekey

[UninstallRun]
Filename: "{app}\ZaloRust.exe"; Parameters: "--unregister-uri"; Flags: runhidden; RunOnceId: "UnregisterZaloUri"
