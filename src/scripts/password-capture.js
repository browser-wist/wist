(function(){
if(window.top!==window)return;
var send=function(o){try{window.ipc.postMessage('pw-capture:'+JSON.stringify(o))}catch(e){}};
var vis=function(e){var r=e.getBoundingClientRect();if(!r.width||!r.height)return false;var s=getComputedStyle(e);return s.visibility!=='hidden'&&s.display!=='none'};
var attempt=null,timer=0;
function read(scope){
  var pws=[].slice.call((scope||document).querySelectorAll('input[type=password]')).filter(function(e){return vis(e)&&e.value});
  if(!pws.length)return null;
  var pw=pws[0],root=pw.form||document;
  var us=[].slice.call(root.querySelectorAll('input')).filter(function(i){var t=(i.type||'text').toLowerCase();return vis(i)&&i.value&&(t==='text'||t==='email'||t==='tel')});
  var user='';
  for(var i=0;i<us.length;i++){if(us[i].compareDocumentPosition(pw)&4)user=us[i].value}
  return {u:user,p:pw.value,el:pw};
}
function arm(scope){
  var r=read(scope);if(!r)return;
  attempt=r;clearTimeout(timer);
  timer=setTimeout(function(){
    if(attempt&&(!document.contains(attempt.el)||!vis(attempt.el))){send({u:attempt.u,p:attempt.p,d:0});attempt=null}
  },1800);
}
document.addEventListener('submit',function(e){arm(e.target)},true);
document.addEventListener('keydown',function(e){if(e.key==='Enter'&&e.target&&e.target.tagName==='INPUT')arm(e.target.form||document)},true);
document.addEventListener('click',function(e){if(!document.querySelector('input[type=password]'))return;var b=e.target&&e.target.closest&&e.target.closest('button,input[type=submit],[role=button]');if(b)arm(b.form||document)},true);
window.addEventListener('pagehide',function(){if(attempt){send({u:attempt.u,p:attempt.p,d:1200});attempt=null}});
})();