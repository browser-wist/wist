(function(O,U,P){
if(location.origin!==O)return;
var vis=function(e){var r=e.getBoundingClientRect();if(!r.width||!r.height)return false;var s=getComputedStyle(e);return s.visibility!=='hidden'&&s.display!=='none'};
var set=function(el,v){var d=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value');d.set.call(el,v);el.dispatchEvent(new Event('input',{bubbles:true}));el.dispatchEvent(new Event('change',{bubbles:true}))};
var pw=[].slice.call(document.querySelectorAll('input[type=password]')).filter(vis)[0];
var scope=pw&&pw.form?pw.form:document;
var us=[].slice.call(scope.querySelectorAll('input')).filter(function(i){var t=(i.type||'text').toLowerCase();return vis(i)&&(t==='text'||t==='email'||t==='tel')});
var user=null;
if(pw){for(var i=0;i<us.length;i++){if(us[i].compareDocumentPosition(pw)&4)user=us[i];}}
else{user=us.filter(function(i){return /user|login|email|mail|phone|name/i.test((i.name||'')+(i.id||'')+(i.autocomplete||''))})[0]||us[0]||null}
if(user&&U)set(user,U);
if(pw)set(pw,P);
})