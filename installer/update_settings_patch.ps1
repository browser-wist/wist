$ErrorActionPreference='Stop'
$root='C:\MYPROJECT\wist'; $ui=Join-Path $root 'src\ui.html'; $set=Join-Path $root 'src\settings.html'; $main=Join-Path $root 'src\main.rs'
$stamp=Get-Date -Format yyyyMMdd_HHmmss
Copy-Item $ui "$ui.before-update-ui-$stamp.bak"; Copy-Item $set "$set.before-update-ui-$stamp.bak"; Copy-Item $main "$main.before-update-ui-$stamp.bak"
$s=[IO.File]::ReadAllText($ui,[Text.Encoding]::UTF8)
$pos=$s.LastIndexOf('</style>')
$css=@'
.wist-update-toast{position:fixed;top:64px;right:16px;left:auto;z-index:99999;width:min(340px,calc(100vw - 32px));display:block;padding:14px 15px;background:var(--card);color:var(--tx);border:1px solid var(--bd);border-radius:13px;box-shadow:0 12px 34px #0006;font:12px/1.45 system-ui,sans-serif;animation:wistUpdateIn .2s ease-out}
.wist-update-head{display:flex;align-items:center;gap:10px}.wist-update-head>div{flex:1;min-width:0}.wist-update-head b{display:block;font-size:13px;font-weight:650}.wist-update-head small{display:block;margin-top:3px;color:var(--mid);font-size:11px}.wist-update-icon{width:32px;height:32px;display:grid;place-items:center;flex:none;border-radius:9px;background:var(--ac-bg);color:var(--accent);font-size:19px;font-weight:700}.wist-update-x{width:26px;height:26px;border:0;border-radius:7px;background:transparent;color:var(--mid);font-size:19px;line-height:1;cursor:pointer}.wist-update-x:hover{background:var(--s2);color:var(--hi)}.wist-update-actions{display:flex;justify-content:flex-end;align-items:center;gap:7px;margin-top:12px}.wist-update-actions button,.wist-update-actions a{border:1px solid var(--bd);border-radius:7px;padding:7px 10px;background:var(--s2);color:var(--tx);font:inherit;font-size:11px;text-decoration:none;cursor:pointer}.wist-update-actions .wist-update-open{background:var(--accent);border-color:var(--accent);color:white;font-weight:650}
'@
if($pos -lt 0){throw 'ui style end missing'}; $s=$s.Insert($pos,$css)
$s=$s.Replace('в†“','&#8595;').Replace('Г—','&times;')
# Rewrite only updater JS block in a clean, compact form
$start=$s.IndexOf('// ---------- GitHub update notifications ----------')
$end=$s.IndexOf("send('ready');",$start)
if($start -lt 0 -or $end -lt 0){throw 'updater markers missing'}
$js=@'
// ---------- GitHub update notifications ----------
const WIST_VERSION='__WIST_VERSION__';
const WIST_UPDATE_REPOSITORY='OWNER/REPO';
const WIST_UPDATE_DEMO=__WIST_UPDATE_DEMO__;
let updateToast=null;
function showWistUpdate(info,kind){
 if(updateToast)updateToast.remove();
 const config=kind==='config',error=kind==='error',current=kind==='current',demo=kind===true;
 const title=config||error||current||demo?'Проверка обновлений Wist':'Доступно обновление Wist';
 const sub=config?'Ссылка на GitHub-репозиторий ещё не настроена':error?'Не удалось связаться с GitHub':current?'Установлена актуальная версия Wist':demo?'Тестовое уведомление — ничего не скачивается':'Версия '+info.version+' уже доступна';
 const box=document.createElement('section');box.className='wist-update-toast';
 box.innerHTML='<div class="wist-update-head"><span class="wist-update-icon">&#8595;</span><div><b>'+title+'</b><small>'+sub+'</small></div><button class="wist-update-x" aria-label="Закрыть">&times;</button></div><div class="wist-update-actions"><button class="wist-update-later">Позже</button><a class="wist-update-open" target="_blank" rel="noopener noreferrer">Открыть GitHub</a></div>';
 box.querySelector('.wist-update-x').onclick=()=>box.remove();
 box.querySelector('.wist-update-later').onclick=()=>{if(!demo&&info.version)localStorage.setItem('wist-update-dismissed',info.version);box.remove()};
 const link=box.querySelector('.wist-update-open');link.href=info.url||'https://github.com';
 if(config||error||current||demo){link.textContent=config?'Настроить позже':'Открыть GitHub';if(demo)link.textContent='Посмотреть макет'}
 document.body.appendChild(box);updateToast=box;
}
async function checkWistUpdate(manual=false){
 if(!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(WIST_UPDATE_REPOSITORY)||WIST_UPDATE_REPOSITORY==='OWNER/REPO'){if(manual)showWistUpdate({url:'https://github.com'},'config');return}
 try{
  const response=await fetch('https://api.github.com/repos/'+WIST_UPDATE_REPOSITORY+'/releases/latest',{headers:{'Accept':'application/vnd.github+json'},cache:'no-store'});
  if(!response.ok)throw new Error('GitHub API '+response.status);
  const release=await response.json(),latest=String(release.tag_name||'').replace(/^v/i,''),current=WIST_VERSION.replace(/^v/i,'');
  if(latest.localeCompare(current,undefined,{numeric:true,sensitivity:'base'})>0&&localStorage.getItem('wist-update-dismissed')!==latest)showWistUpdate({version:latest,url:release.html_url||'https://github.com/'+WIST_UPDATE_REPOSITORY+'/releases/latest'},false);
  else if(manual)showWistUpdate({version:current,url:release.html_url||'https://github.com/'+WIST_UPDATE_REPOSITORY+'/releases/latest'},'current');
 }catch(e){console.debug('Wist update check skipped:',e);if(manual)showWistUpdate({url:'https://github.com'},'error')}
}
if(WIST_UPDATE_DEMO)setTimeout(()=>showWistUpdate({version:'1.1.0',url:'https://github.com'},true),1200);
else{setTimeout(checkWistUpdate,8000);setInterval(checkWistUpdate,6*60*60*1000)}
'@
$s=$s.Substring(0,$start)+$js+[Environment]::NewLine+$s.Substring($end)
[IO.File]::WriteAllText($ui,$s,[Text.UTF8Encoding]::new($false))
$t=[IO.File]::ReadAllText($set,[Text.Encoding]::UTF8)
$anchor='''      <div class="card">
        <div class="row col">
          <div><div class="t">Папка данных</div>'''
$insert='''      <div class="card">
        <div class="row">
          <div><div class="t">Обновления</div><div class="d" id="updateCheckStatus">Проверить наличие новой версии Wist.</div></div>
          <button class="btn" id="checkUpdates">Проверить обновления</button>
        </div>
      </div>
      <div class="card">
        <div class="row col">
          <div><div class="t">Папка данных</div>'''
if(!$t.Contains($anchor)){throw 'about section insertion anchor not found'}; $t=$t.Replace($anchor,$insert)
$old="document.getElementById('openData').addEventListener('click', () => send('open-data'));"
$new=$old+[Environment]::NewLine+"document.getElementById('checkUpdates').addEventListener('click',()=>{const b=document.getElementById('checkUpdates'),s=document.getElementById('updateCheckStatus');b.disabled=true;b.textContent='Проверяю…';s.textContent='Запрашиваю проверку обновлений…';send('check-updates');setTimeout(()=>{b.disabled=false;b.textContent='Проверить обновления';s.textContent='Результат проверки появится в окне Wist.'},1800)});"
if(!$t.Contains($old)){throw 'settings js insertion anchor missing'}; $t=$t.Replace($old,$new)
[IO.File]::WriteAllText($set,$t,[Text.UTF8Encoding]::new($false))
$m=[IO.File]::ReadAllText($main,[Text.Encoding]::UTF8)
$anchor='''                            "ready" => {
                                ui_loaded = true;
                            }'''
$repl='''                            "ready" => {
                                ui_loaded = true;
                            }
                            "check-updates" => {
                                let _ = ui.evaluate_script("checkWistUpdate(true)");
                                skip_render = true;
                            }'''
if(!$m.Contains($anchor)){throw 'main IPC ready anchor missing'}; $m=$m.Replace($anchor,$repl)
[IO.File]::WriteAllText($main,$m,[Text.UTF8Encoding]::new($false))
Write-Output 'Settings action and updater layout patched.'
