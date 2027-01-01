(()=>{
if(window.top!==window||window.__wist)return;
const ms=navigator.mediaSession,H={};
// Кнопки управления вынесены в отдельный sibling WebView нативного окна WIST.
const P=window.MediaSession&&MediaSession.prototype;
if(P&&P.setActionHandler){const o=P.setActionHandler;P.setActionHandler=function(a,h){if(h)H[a]=h;else delete H[a];return o.call(this,a,h)}}
let vol=null;
const T=new Set(),R=new Set(),G=new Map();
// все элементы, которые хоть раз играли: Spotify держит <audio> вне DOM, querySelectorAll его не видит
const media=()=>[...new Set([...T,...document.querySelectorAll('audio,video')])];
const elVol=()=>vol===null?null:(R.size>0?1:vol);
const gainVal=()=>vol===null?1:((R.size>0||media().length===0)?vol:1);
const applyGain=()=>{for(const g of G.values())try{g.gain.value=gainVal()}catch(e){}};
const hook=m=>{
 if(T.has(m))return;
 T.add(m);if(T.size>40)T.delete(T.values().next().value);
 // События медиа обновляют состояние сразу; таймер остаётся только страховкой для Media Session.
 ['play','pause','ended','loadedmetadata','emptied'].forEach(ev=>m.addEventListener(ev,()=>setTimeout(tick,0),{passive:true}));
 // сайт сам дёргает громкость (свой ползунок) — возвращаем нашу сразу, не ждём таймер
 m.addEventListener('volumechange',()=>{const v=elVol();if(v!==null&&Math.abs(m.volume-v)>.005)try{m.volume=v}catch(e){}});
 const v=elVol();if(v!==null)try{m.volume=v}catch(e){}
};
if(window.HTMLMediaElement){const op=HTMLMediaElement.prototype.play;HTMLMediaElement.prototype.play=function(){hook(this);return op.apply(this,arguments)}}
// плееры на Web Audio: всё, что идёт в destination, пропускаем через наш общий регулятор
const AC=window.AudioContext||window.webkitAudioContext;
if(AC&&AC.prototype.createMediaElementSource){const oms=AC.prototype.createMediaElementSource;AC.prototype.createMediaElementSource=function(el){R.add(el);hook(el);return oms.call(this,el)}}
if(window.AudioNode&&window.AudioDestinationNode){
 const oc=AudioNode.prototype.connect;
 AudioNode.prototype.connect=function(d){
  if(d instanceof AudioDestinationNode&&!this.__wm){
   let g=G.get(d.context);
   if(!g){g=d.context.createGain();g.__wm=1;oc.call(g,d);G.set(d.context,g);applyGain()}
   const a=[...arguments];a[0]=g;oc.apply(this,a);return d}
  return oc.apply(this,arguments)};
}
const $=s=>document.querySelector(s);
const tx=e=>e?(e.textContent||'').trim():'';
const SEL={
 play:['[data-testid="control-button-playpause"]','.player-controls__btn_play'],
 next:['[data-testid="control-button-skip-forward"]','.player-controls__btn_next'],
 prev:['[data-testid="control-button-skip-back"]','.player-controls__btn_prev']};
const RX={play:/^(play|pause|воспроизвести|пауза|играть)/i,next:/(next|след|вперёд|вперед)/i,prev:/(prev|назад|предыд)/i};
const click=k=>{
 for(const s of SEL[k]||[]){const b=$(s);if(b){b.click();return true}}
 for(const b of document.querySelectorAll('button,[role=button]')){
  const l=b.getAttribute('aria-label')||b.title||'';
  if(l&&RX[k].test(l)){b.click();return true}}
 return false};
const playing=()=>{const l=media();return l.length?l.some(m=>!m.paused&&!m.ended&&m.readyState>2):!!(ms&&ms.playbackState==='playing')};
const info=()=>{
 const m=ms&&ms.metadata;
 if(m&&m.title)return{t:m.title,a:m.artist||''};
 const t=tx($('[data-testid="context-item-info-title"]'));
 if(t)return{t,a:tx($('[data-testid="context-item-info-artist"]'))};
 return{t:'',a:''}};
let last='';
const tick=()=>{
 if(vol!==null){const ev=elVol();for(const m of media())if(Math.abs(m.volume-ev)>.005)try{m.volume=ev}catch(e){}applyGain()}
 const i=info(),s=JSON.stringify({p:playing(),t:i.t,a:i.a,vs:vol!==null});
 if(s!==last){last=s;window.ipc&&window.ipc.postMessage('mini-state:'+s)}};
const act=a=>{if(H[a]){try{H[a]({action:a});return true}catch(e){}}return false};
window.__wist={
 vol(v){vol=Math.max(0,Math.min(1,+v||0));tick()},
 cmd(k){
  if(k==='toggle'){
   // пауза/играть каскадом: обработчик сайта -> кнопка на странице -> сам элемент; дальше — только если состояние не сменилось
   const was=playing();
   const direct=()=>{const l=media();if(was)l.forEach(m=>{if(!m.paused)m.pause()});else{const m=l.find(x=>x.paused&&x.currentSrc)||l[0];if(m)m.play().catch(()=>{})}};
   const steps=[()=>act(was?'pause':'play'),()=>click('play'),direct];
   let i=0;
   const run=()=>{
    if(i>=steps.length)return;
    if(steps[i++]()===false){run();return}
    setTimeout(()=>{if(playing()===was)run();else tick()},500)};
   run();
  }else{
   const a=k==='next'?'nexttrack':'previoustrack';
   if(!act(a))click(k);
   setTimeout(tick,150)}}};
setInterval(tick,5000);
addEventListener('keydown',e=>{if(e.key==='Escape'&&window.ipc)window.ipc.postMessage('mini-hide')},true);
})();
