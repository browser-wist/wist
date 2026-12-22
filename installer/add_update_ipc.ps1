$ErrorActionPreference='Stop'
$p='C:\MYPROJECT\wist\src\main.rs';$m=[IO.File]::ReadAllText($p,[Text.Encoding]::UTF8)
$needle='                            "fs" => {'
$add='                            "check-updates" => {'+[Environment]::NewLine+'                                let _ = ui.evaluate_script("checkWistUpdate(true)");'+[Environment]::NewLine+'                                skip_render = true;'+[Environment]::NewLine+'                            }'+[Environment]::NewLine+$needle
if(!$m.Contains('"check-updates"')){if(!$m.Contains($needle)){throw 'fs match arm missing'};$m=$m.Replace($needle,$add)}
[IO.File]::WriteAllText($p,$m,[Text.UTF8Encoding]::new($false))
Write-Output 'IPC handler inserted.'
