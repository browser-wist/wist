$ErrorActionPreference='Stop'
$set='C:\MYPROJECT\wist\src\settings.html';$main='C:\MYPROJECT\wist\src\main.rs'
Copy-Item $set "$set.before-about-update-$(Get-Date -Format yyyyMMdd_HHmmss).bak"
$t=[IO.File]::ReadAllText($set,[Text.Encoding]::UTF8)
$anchor='      <p class="sub">Лёгкий браузер на Rust.</p>'
$insert=$anchor+[Environment]::NewLine+@'
      <div class="card">
        <div class="row">
          <div><div class="t">Обновления</div><div class="d" id="updateCheckStatus">Проверить наличие новой версии Wist.</div></div>
          <button class="btn" id="checkUpdates">Проверить обновления</button>
        </div>
      </div>
'@
if(!$t.Contains($anchor)){throw 'about subtitle anchor missing'}
if(!$t.Contains('id="checkUpdates"')){$t=$t.Replace($anchor,$insert)}
$old="document.getElementById('openData').addEventListener('click', () => send('open-data'));"
$new=$old+[Environment]::NewLine+"document.getElementById('checkUpdates').addEventListener('click',()=>{const b=document.getElementById('checkUpdates'),s=document.getElementById('updateCheckStatus');b.disabled=true;b.textContent='Checking...';s.textContent='Checking GitHub...';send('check-updates');setTimeout(()=>{b.disabled=false;b.textContent='Check for updates';s.textContent='The result will appear in the Wist window.'},1800)});"
if(!$t.Contains("document.getElementById('checkUpdates').addEventListener")){$t=$t.Replace($old,$new)}
[IO.File]::WriteAllText($set,$t,[Text.UTF8Encoding]::new($false))
$m=[IO.File]::ReadAllText($main,[Text.Encoding]::UTF8)
$anchor2='''                            "ready" => {
                                ui_loaded = true;
                            }'''
$repl2='''                            "ready" => {
                                ui_loaded = true;
                            }
                            "check-updates" => {
                                let _ = ui.evaluate_script("checkWistUpdate(true)");
                                skip_render = true;
                            }'''
if(!$m.Contains('"check-updates"')){if(!$m.Contains($anchor2)){throw 'main ready anchor missing'};$m=$m.Replace($anchor2,$repl2)}
[IO.File]::WriteAllText($main,$m,[Text.UTF8Encoding]::new($false))
Write-Output 'About update button and IPC handler added.'
