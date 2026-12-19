; Instalador do Playlist DL para Windows (Inno Setup 6).
; Compilado pelo GitHub Actions: iscc /DAppVersion=x.y.z playlist-dl.iss
; Espera os arquivos do programa em dist\windows (exe, ffmpeg, ffplay,
; yt-dlp e deno), preparados pelo workflow.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{60B04E9C-4968-44A3-A3B5-4B221EEC2AEE}
AppName=Playlist DL
AppVersion={#AppVersion}
AppVerName=Playlist DL {#AppVersion}
AppPublisher=Playlist DL
DefaultDirName={autopf}\Playlist DL
DefaultGroupName=Playlist DL
DisableProgramGroupPage=yes
; Instala só para o usuário atual, sem pedir permissão de administrador.
; Assim o yt-dlp da pasta do programa consegue se atualizar sozinho.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\dist
OutputBaseFilename=PlaylistDL-{#AppVersion}-windows-x64-setup
SetupIconFile=..\playlist-dl.ico
UninstallDisplayIcon={app}\playlist-dl.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "brazilianportuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\..\dist\windows\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\Playlist DL"; Filename: "{app}\playlist-dl.exe"
Name: "{group}\{cm:UninstallProgram,Playlist DL}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Playlist DL"; Filename: "{app}\playlist-dl.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\playlist-dl.exe"; Description: "{cm:LaunchProgram,Playlist DL}"; Flags: nowait postinstall skipifsilent
