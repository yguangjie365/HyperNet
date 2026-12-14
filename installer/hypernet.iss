; HyperNet Inno Setup 脚本（P3 产品化框架）
; 目标：Windows 10/11 x64。构建方式：
;   iscc installer\hypernet.iss /DAppVersion=0.1.0-v4.80 /DSourceDir=<release目录>
; 说明：本脚本为框架，安装前后的高权限动作（服务注册、DACL、Native Messaging、
;       tun2socks 哈希校验）统一交给 hypernet-core.exe --install 与 scripts/*.ps1，
;       安装程序本身不重复实现，避免两套逻辑漂移。

#define MyAppName "HyperNet"
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\target\release"
#endif

[Setup]
AppName={#MyAppName}
AppVersion={#AppVersion}
AppVerName={#MyAppName} {#AppVersion}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
UninstallDisplayIcon={app}\hypernet-app.exe
OutputDir=..\build\installer
OutputBaseFilename=HyperNet-{#AppVersion}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
; 升级：先停服务、清路由再覆盖文件，由 CurStepChanged 中的 --svc-stop 完成。
DisableDirPage=yes
DisableProgramGroupPage=yes
CloseApplications=yes
RestartApplications=no

[Files]
Source: "{#SourceDir}\hypernet-core.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\hypernet-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\hypernet-bridge.exe"; DestDir: "{app}"; Flags: ignoreversion
; RISK-02：TUN 必需组件去掉 `Check: FileExists(...)`。打包阶段缺文件时
; ISCC 直接报错中止，避免生成"安装成功但 E2 启动失败"的残缺安装包。
; 两个文件由 scripts/fetch-tun2socks.ps1 校验哈希后放入 release 目录。
Source: "{#SourceDir}\tun2socks.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\wintun.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\extension\*"; DestDir: "{app}\extension"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\scripts\register-native-host.ps1"; DestDir: "{app}\scripts"; Flags: ignoreversion
Source: "..\scripts\fetch-tun2socks.ps1"; DestDir: "{app}\scripts"; Flags: ignoreversion
; M-12：原引用 ..\Doc\TUN启用说明.md，但 Doc/ 已被 .gitignore 排除，
; 干净检出上 iscc 会因源文件缺失而编译失败。Doc 为内部资料不随安装包分发。

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\hypernet-app.exe"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\hypernet-app.exe"; Tasks: desktopicon

[Tasks]
Name: desktopicon; Description: "创建桌面快捷方式"; GroupDescription: "附加选项:"

[Run]
; --install 只注册服务，装完状态为 STOPPED（ERROR_SERVICE_NEVER_STARTED=1077）。
; 命名管道在服务启动后才存在，故必须紧跟 --svc-start，否则 UI 连管道报 os error 2。
; --install 完成：服务注册 + install.sid + DACL 收紧 + 授信策略（若策略文件存在）。
; 必须在文件落盘后运行，以便服务可执行路径指向 {app}。
Filename: "{app}\hypernet-core.exe"; Parameters: "--install"; Flags: runhidden waituntilterminated; StatusMsg: "正在注册 HyperNetCore 服务..."
; 启动服务：不加 runhidden，让启动输出可见，失败时用户能看到真实错误。
Filename: "{app}\hypernet-core.exe"; Parameters: "--svc-start"; Flags: waituntilterminated; StatusMsg: "正在启动 HyperNetCore 服务..."
; 同步 Native Messaging host 的 bridge path 与扩展 ID：升级时旧 manifest 可能仍指向已清空的
; target\debug，浏览器会报 "Access to the specified native messaging host is forbidden"；
; 扩展从源码目录换到 {app}\extension 加载后 ID 也会变（未打包 ID 由目录路径决定）。
; -SyncPath 保留旧 ID、追加 -ExtensionDir 推算及浏览器配置回读到的新 ID，双向兼容。
; 用 runhidden 隐藏窗口；未注册过且未发现 ID 时脚本安全 SKIP，不阻断安装。
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\scripts\register-native-host.ps1"" -SyncPath -BridgeExe ""{app}\hypernet-bridge.exe"" -ExtensionDir ""{app}\extension"""; Flags: runhidden waituntilterminated; StatusMsg: "正在同步浏览器桥接与扩展 ID..."

[UninstallRun]
; 卸载顺序：先停服务并卸载，再删文件（Inno 默认先执行 UninstallRun 再删文件）。
Filename: "{app}\hypernet-core.exe"; Parameters: "--svc-stop"; Flags: runhidden waituntilterminated; RunOnceId: "StopCore"
Filename: "{app}\hypernet-core.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "UninstallCore"

[Code]
// 升级/安装前：若旧服务存在，先优雅停止，避免覆盖正在运行的 exe 与路由残留。
procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if CurStep = ssInstall then
  begin
    if FileExists(ExpandConstant('{app}\hypernet-core.exe')) then
    begin
      Exec(ExpandConstant('{app}\hypernet-core.exe'), '--svc-stop', '', SW_HIDE,
           ewWaitUntilTerminated, ResultCode);
    end;
  end;
end;

// 卸载后清理：tun2socks/wintun 为哈希校验部署的可执行文件，随 app 目录一并删除；
// 注册表 Native Messaging host 由 register-native-host.ps1 的 -Unregister 清理，
// 此处不直接写注册表，避免与脚本逻辑分叉。
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    if FileExists(ExpandConstant('{app}\scripts\register-native-host.ps1')) then
    begin
      Exec('powershell.exe',
           '-NoProfile -ExecutionPolicy Bypass -File "' +
           ExpandConstant('{app}\scripts\register-native-host.ps1') + '" -Unregister',
           '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    end;
  end;
end;
