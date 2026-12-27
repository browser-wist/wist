#define MyAppName "Wist"
#define MyAppVersion "1.1.3"
#define MyAppExeName "wist.exe"

[Setup]
AppId={{8E64D37A-7B71-4F70-9D8B-0F34B3C90A12}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher=Wist
VersionInfoCompany=Wist
VersionInfoDescription=Wist Browser Installer
VersionInfoProductName=Wist
VersionInfoProductVersion={#MyAppVersion}
VersionInfoVersion=1.1.3
DefaultDirName={localappdata}\Programs\Wist
DefaultGroupName=Wist
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=Wist-Setup-{#MyAppVersion}
SetupIconFile=..\icon.ico
UninstallDisplayIcon={app}\icon.ico
WizardStyle=modern dark
WizardImageFile=wist-side.bmp
WizardSmallImageFile=wist-logo.bmp
WizardImageBackColor=$050505
WizardSmallImageBackColor=$050505
Compression=lzma2/ultra64
SolidCompression=yes
CloseApplications=yes
RestartApplications=no
SetupLogging=yes
UseSetupLdr=yes
UsedUserAreasWarning=no
Uninstallable=yes
ShowLanguageDialog=no
DisableWelcomePage=no
DisableDirPage=no
DisableReadyPage=yes
DisableFinishedPage=no

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"

[Messages]
WelcomeLabel1=Установка Wist
WelcomeLabel2=Быстрый и аккуратный браузер. Установим Wist версии {#MyAppVersion} на этот компьютер.
SelectDirLabel3=Выберите папку, в которую будет установлен Wist.
SelectDirBrowseLabel=Путь установки можно изменить. Настройки и данные браузера останутся нетронутыми.
SelectTasksLabel2=Выберите дополнительные задачи для Wist.
FinishedHeadingLabel=Wist готов к работе
FinishedLabel=Wist установлен. Нажмите «Готово», чтобы завершить установку.
ClickNext=Нажмите «Далее», чтобы продолжить, или «Отмена», чтобы выйти из установки.

[Tasks]
Name: "desktopicon"; Description: "Создать ярлык на рабочем столе"; GroupDescription: "Дополнительно:"; Flags: unchecked

[Files]
Source: "..\..\..\wist_build\target\release\wist.exe"; DestDir: "{app}"; DestName: "wist.exe"; Flags: ignoreversion
Source: "..\icon.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "MicrosoftEdgeWebView2Setup.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall

[Icons]
Name: "{userprograms}\Wist"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\icon.ico"
Name: "{userdesktop}\Wist"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\icon.ico"; Tasks: desktopicon

[Run]
Filename: "{tmp}\MicrosoftEdgeWebView2Setup.exe"; Parameters: "/silent /install"; StatusMsg: "Проверка и установка Microsoft WebView2 Runtime..."; Flags: runhidden waituntilterminated; Check: not IsWebView2Installed
Filename: "{app}\{#MyAppExeName}"; Description: "Запустить Wist"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
function IsWebView2Installed: Boolean;
var
  Version: string;
begin
  Result :=
    (RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0')) or
    (RegQueryStringValue(HKCU, 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0'));
end;