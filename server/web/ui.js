'use strict';
const $=s=>document.querySelector(s), el=(tag,text,cls)=>{const n=document.createElement(tag);if(text!==undefined)n.textContent=text;if(cls)n.className=cls;return n};
let state={entities:[]},page='documents',calendars=[],sources=[],emailAccounts={revision:0,accounts:[]},settings={},activeForm=null,week=new Date();
const labels={documents:'Documenten',agenda:'Agenda',feedback:'Feedback',sync:'Synchronisatie',settings:'Instellingen'};
const pageFromHash=()=>Object.hasOwn(labels,location.hash.slice(1))?location.hash.slice(1):'documents';
page=pageFromHash();
let editorSaving=false;
async function api(path,body){const r=await fetch('/admin/'+path,{credentials:'same-origin',headers:body?{'Content-Type':'application/json','X-Gemini-Request':'1'}:{},method:body?'POST':'GET',body:body?JSON.stringify(body):undefined});if(!r.ok)throw Error(await r.text());return r.json()}
function notice(text,error=false){const n=$('#notice');n.hidden=!text;n.textContent=text;n.className=error?'error':'';const dialog=[...document.querySelectorAll('dialog[open]')].at(-1);if(dialog&&error){let message=dialog.querySelector('[data-notice]');if(!message){message=el('p',undefined,'dialog-error');message.dataset.notice='1';message.setAttribute('role','alert');dialog.prepend(message)}message.textContent=text}}
function button(text,run,cls){const b=el('button',text,cls);b.type='button';b.onclick=async()=>{b.disabled=true;try{await run()}catch(e){notice(e.message,true)}finally{b.disabled=false;editorSaving=false}};return b}
function field(parent,label,value='',type='text'){const wrap=el('div');const id=crypto.randomUUID();const l=el('label',label);l.htmlFor=id;wrap.append(l);const input=type==='textarea'?el('textarea'):el('input');if(type!=='textarea')input.type=type;input.id=id;if(type==='checkbox')input.checked=!!value;else input.value=value??'';wrap.append(input);parent.append(wrap);return input}
function select(parent,label,choices,value){const wrap=el('div'),l=el('label',label),input=el('select');for(const [id,name]of choices){const o=el('option',name);o.value=id;input.append(o)}input.value=value??choices[0]?.[0];l.append(input);wrap.append(l);parent.append(wrap);return input}
function editor(title,build,save){$('#editor-form').onpaste=null;$('#editor-title').textContent=title;$('#fields').replaceChildren();$('#form-error').textContent='';const read=build($('#fields'));activeForm=async()=>save(read());$('#editor').showModal();setTimeout(()=>$('#fields').querySelector('input,textarea,select')?.focus(),0)}
$('#editor-form').onsubmit=async e=>{e.preventDefault();if(editorSaving)return;editorSaving=true;const b=e.submitter||$('#editor-form button[type=submit]');b.disabled=true;try{await activeForm();$('#editor').close();await load()}catch(e){$('#form-error').textContent=e.message}finally{b.disabled=false;editorSaving=false}};
$('#cancel').onclick=$('#close-dialog').onclick=()=>{if(!editorSaving)$('#editor').close()};$('#editor').addEventListener('cancel',e=>{if(editorSaving)e.preventDefault()});

async function load(options={}){const requestedPage=page;try{const next=await api('state');if(options.background&&(page!==requestedPage||(next.feedbackPlan?.revision??0)<(state.feedbackPlan?.revision??0)||window.feedbackInteractionActive?.()||document.querySelector('dialog[open]')||['INPUT','TEXTAREA','SELECT'].includes(document.activeElement?.tagName))){liveDirty=true;return false}state=next;$('#account').textContent=state.user+' · Authelia';if(page==='sync'){const [a,b,m]=await Promise.all([api('calendars'),api('chat-sources'),api('email-accounts').catch(e=>({revision:emailAccounts.revision,accounts:[],discoveryError:e.message}))]);calendars=a.calendars;sources=b.sources;emailAccounts=m}if(page==='settings')settings=await api('settings');render();return true}catch(e){notice(e.message,true);return false}}

for(const b of document.querySelectorAll('[data-page]'))b.onclick=()=>{if(location.hash==='#'+b.dataset.page){notice('');load()}else location.hash=b.dataset.page};
window.addEventListener('hashchange',()=>{page=pageFromHash();notice('');load()});$('#reload').onclick=load;
function live(kind){return state.entities.filter(e=>!e.deleted&&(!kind||e.kind===kind))}
function actions(parent,buttons){const row=el('div',undefined,'actions');row.append(...buttons);parent.append(row)}
async function persist(record,payload,deleted=false){const r=await api('entities',{id:record.id,kind:record.kind,revision:record.revision,payload,deleted,opId:crypto.randomUUID()});if(r.receipts.some(r=>r.status==='conflict'))throw Error('Dit item is elders gewijzigd. Beide versies zijn bewaard. Vernieuw en vergelijk ze voordat je opnieuw bewaart.');notice('Bewaard')}
async function remove(record){if(!confirm('Dit item verwijderen?'))return;await persist(record,record.payload,true);await load()}
function newRecord(kind){return{id:crypto.randomUUID(),kind,revision:0,payload:kind==='word'?{title:'',body:{text:'',styles:[]}}:kind==='sheet'?{title:'',body:{cells:{}}}:{}}}
function render(){ $('#heading').textContent=labels[page];for(const b of document.querySelectorAll('[data-page]'))b.classList.toggle('active',b.dataset.page===page);$('#content').replaceChildren();({documents:documents,agenda:agenda,feedback:feedback,sync:sync,settings:preferences})[page]()}
function documents(){
 const root=$('#content');root.append(el('p','Bekijk de opmaak van gesynchroniseerde bestanden, vergelijk versies en herstel een eerdere versie. Bewerken doe je op de Gemini.','hint'));
 const tools=el('div',undefined,'toolbar'),search=el('input');search.placeholder='Zoek een document…';search.className='select-line';search.setAttribute('aria-label','Zoek documenten');
 const deleted=field(tools,'Ook verwijderde bestanden',false,'checkbox');tools.prepend(search);root.append(tools);const cards=el('div',undefined,'cards');root.append(cards);
 function list(){cards.replaceChildren();const records=state.entities.filter(e=>['word','sheet'].includes(e.kind)&&(deleted.checked||!e.deleted)&&(e.payload.title||'').toLowerCase().includes(search.value.toLowerCase()));
 for(const record of records){const p=record.payload,body=p.body||p,c=el('article',undefined,'card');c.append(el('span',(record.kind==='word'?'Word':'Sheet')+' · v'+record.revision+(record.deleted?' · verwijderd':''),'badge'),el('h3',p.title||'Zonder titel'),el('p',record.kind==='word'?(body.text||'Leeg document').slice(0,220):Object.keys(body.cells||{}).length+' ingevulde cellen','muted'));actions(c,[button('Preview en versies',()=>documentViewer(record))]);cards.append(c)}
 if(!records.length)cards.append(el('div','Geen documenten gevonden. Bestanden verschijnen hier na synchronisatie met de Gemini.','empty'))}
 search.oninput=deleted.onchange=list;list();
}
function dateISO(d){const n=new Date(d);n.setMinutes(n.getMinutes()-n.getTimezoneOffset());return n.toISOString().slice(0,10)}
const commandLabels={pending:'Wacht op synchronisatie',sending:'Wordt verstuurd',accepted:'Geaccepteerd · wacht op bevestiging',confirmed:'Bevestigd',uncertain:'Uitkomst onzeker · controleer de oorspronkelijke agenda',conflict:'Conflict · bekijk beide versies',rejected:'Niet uitgevoerd'};
function calendarEventKey(r){return r.command?.payload.sourceId||r.payload.external?.sourceId||live("agenda-membership").find(m=>m.payload.eventId===r.id)?.payload.documentId||"agenda-document:primary"}
function calendarColor(key){const custom=live('calendar-appearance').find(r=>r.payload.calendarKey===key)?.payload.color;if(/^#[0-9a-f]{6}$/i.test(custom||''))return custom;let hash=0;for(const c of key||'')hash=(Math.imul(hash,31)+c.charCodeAt(0))|0;return ['#0072B2','#D55E00','#009E73','#CC79A7','#7B61A8','#B58900','#56B4E9','#996633'][(hash&0x7fffffff)%8]}
function calendarColorControl(root,key){const color=field(root,'Kalenderkleur',calendarColor(key),'color');async function save(value){const old=live('calendar-appearance').find(r=>r.payload.calendarKey===key);await api('entities',{id:'calendar-appearance:'+key,kind:'calendar-appearance',revision:old?.revision||0,opId:crypto.randomUUID(),payload:{calendarKey:key,color:value}});await load()}color.onchange=()=>save(color.value).catch(e=>notice(e.message,true));root.append(button('Automatische kleur',()=>save('')))}
function calendarSources(){return live('calendar-source').map(r=>r.payload)}
function calendarSource(id){return calendarSources().find(s=>s.sourceId===id)}
function clockParts(instant,zone){const parts=new Intl.DateTimeFormat('en-GB',{timeZone:zone,year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',second:'2-digit',hourCycle:'h23'}).formatToParts(new Date(instant));return Object.fromEntries(parts.map(p=>[p.type,p.value]))}
function wallInstants(date,time,zone){
 const wall=Date.parse(date+'T'+time+':00Z');if(!Number.isFinite(wall))throw Error('Vul een geldige datum en tijd in');const candidates=new Set();
 for(const shift of [-36,0,36]){const probe=wall+shift*3600000,p=clockParts(probe,zone),offset=Date.parse(`${p.year}-${p.month}-${p.day}T${p.hour}:${p.minute}:${p.second}Z`)-probe,candidate=wall-offset,q=clockParts(candidate,zone);if(`${q.year}-${q.month}-${q.day}`===date&&`${q.hour}:${q.minute}`===time)candidates.add(candidate)}
 return [...candidates].sort((a,b)=>a-b);
}
function calendarTimes(date,time,duration,zone,fold='earlier',existing=null){
 if(!time){const end=new Date(date+'T00:00:00Z');let days=1;if(existing?.start?.date&&existing?.end?.date)days=Math.max(1,(Date.parse(existing.end.date)-Date.parse(existing.start.date))/86400000);end.setUTCDate(end.getUTCDate()+days);return{start:{date},end:{date:end.toISOString().slice(0,10)}}}
 if(!Number.isFinite(duration)||duration<=0)throw Error('De duur moet groter zijn dan nul');
 const options=wallInstants(date,time,zone);if(!options.length)throw Error('Dit tijdstip bestaat niet door de overgang naar zomertijd. Kies een ander tijdstip.');
 const start=fold==='later'?options.at(-1):options[0];return{start:{dateTime:new Date(start).toISOString(),timeZone:zone},end:{dateTime:new Date(start+duration*60000).toISOString(),timeZone:zone}};
}
function calendarPayload(event,source){
 const zone=calendarSource(source)?.timezone||'Europe/Amsterdam';let date=event.start?.date,time='',duration=0;
 if(event.start?.dateTime){const p=clockParts(Date.parse(event.start.dateTime),zone);date=`${p.year}-${p.month}-${p.day}`;time=`${p.hour}:${p.minute}`;duration=Math.max(0,(Date.parse(event.end?.dateTime)-Date.parse(event.start.dateTime))/60000)}
 return{title:event.title||'',date,time,duration,task:false,done:false,external:{sourceId:source,eventId:event.id,calendarId:event.calendarId,version:event.version,start:event.start,end:event.end,description:event.description,location:event.location,readOnly:true}};
}
function resolvedCalendarCommands(){return new Set(live('calendar-command').filter(c=>c.payload.status==='confirmed').map(c=>c.payload.resolves).filter(Boolean))}
function calendarRows(){
 const rows=live('agenda-item').map(r=>structuredClone(r));
 for(const cmd of live('calendar-command')){const p=cmd.payload;if(resolvedCalendarCommands().has(cmd.id))continue;if(!['pending','sending','accepted','uncertain','conflict'].includes(p.status))continue;
  if(p.action==='create'){const r={id:'pending:'+cmd.id,kind:'agenda-item',payload:calendarPayload(p.event,p.sourceId),command:cmd};const projected=rows.findIndex(r=>r.payload.external?.sourceId===p.sourceId&&r.payload.external?.eventId===p.outcome?.resourceId);if(projected>=0)rows.splice(projected,1);rows.push(r)}
  else{const r=rows.find(r=>r.id===p.target);if(!r)continue;r.command=cmd;if(p.action==='update'){const event={title:r.payload.title,start:r.payload.external.start,end:r.payload.external.end,...p.changes};r.payload={...r.payload,...calendarPayload(event,p.sourceId),done:r.payload.done};}}
 }
 return rows;
}
async function queueCalendarCommand(payload,identity={id:crypto.randomUUID(),opId:crypto.randomUUID()}){
 const result=await api('entities',{...identity,kind:'calendar-command',revision:0,payload});if(result.receipts.some(r=>r.status!=='accepted'))throw Error('De opdracht kon niet worden opgeslagen');notice('Agenda-opdracht opgeslagen');
}
function revealCommand(cmd){const d=document.getElementById('calendar-command-'+cmd.id);if(d){d.open=true;d.scrollIntoView({block:'center'});d.querySelector('summary').focus()}}
function calendarCommandPanel(root){const commands=live('calendar-command').filter(c=>c.payload.status!=='confirmed'&&!resolvedCalendarCommands().has(c.id));if(!commands.length)return;
 const panel=el('section',undefined,'panel');panel.append(el('h2','Agenda-opdrachten'));
 for(const cmd of commands){const p=cmd.payload,d=el('details');d.id='calendar-command-'+cmd.id;const label=p.event?.title||p.changes?.title||live('agenda-item').find(r=>r.id===p.target)?.payload.title||p.action;d.append(el('summary',label+' · '+(commandLabels[p.status]||p.status)),el('p',calendarSource(p.sourceId)?.label||p.sourceId,'muted'));
  if(p.outcome?.code)d.append(el('p','Melding: '+p.outcome.code));
  if(p.status==='uncertain')d.append(el('p','De dienst kan deze wijziging al hebben uitgevoerd. Controleer de oorspronkelijke agenda. Deze opdracht wordt niet automatisch opnieuw verstuurd.','hint'));
  if(['conflict','rejected'].includes(p.status))d.append(button('Opnieuw bewerken',()=>{if(!calendarSource(p.sourceId)?.canWrite)throw Error('Schakel eerst schrijfrechten voor deze kalender in.');const base=live('agenda-item').find(r=>r.id===p.target);if(p.action==='create'){eventEditor(newRecord('agenda-item'),{...p.event,sourceId:p.sourceId,resolves:cmd.id});return}if(!base)throw Error('De oorspronkelijke afspraak is verwijderd. Maak zo nodig een nieuwe afspraak.');const record=structuredClone(base);if(p.outcome?.remote)record.payload=calendarPayload(p.outcome.remote,p.sourceId);eventEditor(record,{...(p.action==='update'?p.changes:{}),resolves:cmd.id})}));
  d.append(el('pre',JSON.stringify({opdracht:{action:p.action,version:p.version,event:p.event,changes:p.changes},uitkomst:p.outcome},null,2),'context'));panel.append(d);
 }
 root.append(panel);
}
function agenda(){const root=$('#content'),tools=el('div',undefined,'toolbar'),date=el('input');date.type='date';date.value=dateISO(week);date.onchange=()=>{week=new Date(date.value+'T12:00:00');render()};tools.append(button('← Week',()=>{week.setDate(week.getDate()-7);render()}),date,button('Week →',()=>{week.setDate(week.getDate()+7);render()}),button('Vandaag',()=>{week=new Date();render()}),button('Nieuwe afspraak',()=>eventEditor(newRecord('agenda-item')),'primary'));root.append(tools);const start=new Date(week);start.setDate(start.getDate()-(start.getDay()+6)%7);const grid=el('div',undefined,'agenda');const rows=calendarRows();for(let i=0;i<7;i++){const d=new Date(start);d.setDate(d.getDate()+i);const day=el('section',undefined,'day');day.append(el('h3',d.toLocaleDateString('nl-NL',{weekday:'short',day:'numeric',month:'short'})));for(const r of rows.filter(r=>r.payload.date===dateISO(d)).sort((a,b)=>(a.payload.time||'').localeCompare(b.payload.time||''))){const p=r.payload,b=button((p.time?p.time+' ':'')+(p.task?'☐ ':'')+(p.title||'Zonder titel')+(r.command?' · '+(r.command.payload.action==='delete'?'Verwijderen · ':'')+commandLabels[r.command.payload.status]:''),()=>r.command?revealCommand(r.command):eventEditor(r),'event'+(completed(r)?' done':''));const key=calendarEventKey(r);if(key){b.style.borderLeft='5px solid '+calendarColor(key);b.textContent=(calendarSource(key)?.label||live('agenda-document').find(d=>d.id===key)?.payload.title||'Offline')+' · '+b.textContent}if(r.command)b.classList.add('pending-event');day.append(b)}grid.append(day)}root.append(grid,el('p','Gekoppelde agenda’s worden via de server bijgewerkt. Schrijven vereist een aparte toestemming per kalender. Doorstrepen blijft een persoonlijke markering.','muted'));calendarCommandPanel(root)}
function completed(record){const mark=live('agenda-mark').find(r=>r.payload.eventId===record.id);return mark?!!mark.payload.done:!!record.payload.done}
function eventEditor(record,seed=null){
 const original=structuredClone(record.payload),external=!!original.external,source=calendarSource(original.external?.sourceId),writable=external&&source?.canWrite===true&&!!original.external.version;
 let p=structuredClone(original);if(seed){const remote={...p.external,title:p.title,start:p.external?.start,end:p.external?.end,...seed};if(remote.start&&remote.end)p={...p,...calendarPayload(remote,source?.sourceId||seed.sourceId)};if(seed.title!==undefined)p.title=seed.title;}
 if(external)p.done=completed(record);const identity={id:crypto.randomUUID(),opId:crypto.randomUUID()},markIdentity=crypto.randomUUID();
 editor(external?'Gekoppelde afspraak':'Afspraak',root=>{
  if(external)root.append(el('p',writable?'Wijzigingen worden als aparte opdracht verstuurd. De originele afspraak blijft bewaard tot bevestiging.':'Deze kalender is alleen-lezen. Doorstrepen blijft mogelijk.','hint'));
  const choices=[['local','Alleen deze server'],...calendarSources().filter(s=>s.canWrite).map(s=>[s.sourceId,s.label||s.sourceId])];
  const target=!external&&!record.revision?select(root,'Bewaren in',choices,seed?.sourceId||'local'):null;
  const title=field(root,'Omschrijving',p.title||'');title.required=true;const date=field(root,'Datum',p.date||dateISO(week),'date'),time=field(root,'Tijd (leeg voor hele dag)',p.time||'','time'),duration=field(root,'Duur in minuten',p.duration??60,'number'),task=field(root,'Taak',p.task,'checkbox'),done=field(root,'Afgehandeld',p.done,'checkbox');
  const description=field(root,'Beschrijving',p.external?.description||p.description||seed?.description||'','textarea'),location=field(root,'Locatie',p.external?.location||p.location||seed?.location||'');
  const fold=select(root,'Dubbele tijd bij wintertijd',[['earlier','Eerste voorkomen'],['later','Tweede voorkomen']],'earlier');const foldWrap=fold.parentElement;if(original.external?.start?.dateTime&&p.date&&p.time){const options=wallInstants(p.date,p.time,source?.timezone||'Europe/Amsterdam');if(options.length>1&&Date.parse(original.external.start.dateTime)===options.at(-1))fold.value='later';}
  function update(){const remote=external||target?.value!=='local'&&!!target;task.disabled=!!remote;done.disabled=!!remote&&!external;const zone=source?.timezone||calendarSource(target?.value)?.timezone||'Europe/Amsterdam';try{foldWrap.hidden=!remote||!time.value||wallInstants(date.value,time.value,zone).length<2}catch{foldWrap.hidden=true}}
  if(target)target.onchange=update;date.addEventListener('change',update);time.addEventListener('change',update);update();
  if(external&&!writable){for(const i of [title,date,time,duration,description,location,fold])i.disabled=true;task.disabled=true;}
  if(external&&writable)root.append(button('Bij aanbieder verwijderen',async()=>{if(!confirm('Deze afspraak bij de oorspronkelijke aanbieder verwijderen?'))return;await queueCalendarCommand({sourceId:source.sourceId,action:'delete',target:record.id,version:original.external.version},identity);$('#editor').close();await load()},'danger'));
  if(!external&&record.revision)root.append(button('Verwijderen',async()=>{await remove(record);$('#editor').close()},'danger'));
  return()=>({title:title.value,date:date.value,time:time.value,duration:Number(duration.value),task:task.checked,done:done.checked,description:description.value,location:location.value,target:target?.value||'local',fold:fold.value});
 },async v=>{
  if(external){
   if(writable){const changes={};if(v.title!==original.title)changes.title=v.title;
    if(v.date!==original.date||v.time!==original.time||v.duration!==original.duration)Object.assign(changes,calendarTimes(v.date,v.time,v.duration,source.timezone||'Europe/Amsterdam',v.fold,original.external));
    if(v.description!==(original.external.description||''))changes.description=v.description;if(v.location!==(original.external.location||''))changes.location=v.location;
    if(Object.keys(changes).length)await queueCalendarCommand({sourceId:source.sourceId,action:'update',target:record.id,version:original.external.version,changes,...(seed?.resolves?{resolves:seed.resolves}:{})},identity);
   }
   if(v.done!==completed(record)){const id='agenda-mark:'+record.id,existing=live('agenda-mark').find(r=>r.id===id);const result=await api('entities',{id,kind:'agenda-mark',revision:existing?.revision||0,payload:{eventId:record.id,done:v.done},opId:markIdentity});if(result.receipts.some(r=>r.status!=='accepted'))throw Error('De markering is elders gewijzigd; vernieuw en probeer opnieuw');}
  }else if(v.target!=='local'){
   if(v.task)throw Error('Taken blijven lokaal. Maak voor deze kalender een afspraak.');const s=calendarSource(v.target);if(!s?.canWrite)throw Error('Schrijven is niet toegestaan voor deze kalender');await queueCalendarCommand({sourceId:s.sourceId,action:'create',...(seed?.resolves?{resolves:seed.resolves}:{}),event:{title:v.title,...calendarTimes(v.date,v.time,v.duration,s.timezone||'Europe/Amsterdam',v.fold),description:v.description,location:v.location}},identity);
  }else await persist(record,{...original,title:v.title,date:v.date,time:v.time,duration:v.duration,task:v.task,done:v.done,...(v.description||original.description!==undefined?{description:v.description}:{}),...(v.location||original.location!==undefined?{location:v.location}:{})});
 });
}

function feedback(){feedbackBoard()}
async function feedbackEditor(r){r=await api('entity/'+encodeURIComponent(r.id));const p=structuredClone(r.payload);let images;editor('Feedback',root=>{const text=field(root,'Notitie',p.text||'','textarea');text.required=true;images=imageEditor(root,r);const status=select(root,'Status',[['open','Open'],['done','Afgehandeld']],p.status||'open');const details=el('details'),summary=el('summary','Oorspronkelijke context');details.append(summary,el('pre',JSON.stringify(p.context||{},null,2),'context'));root.append(details);if(p.image){const img=el('img');img.alt='Vastgelegd scherm vóór het feedbackvenster';img.className='screenshot';img.src='data:image/png;base64,'+p.image;root.append(img)}return()=>({...p,text:text.value,status:status.value})},async p=>{p.attachments=await images();await persist(r,p)})}
function sync(){const root=$('#content'),panel=el('section',undefined,'panel');panel.append(el('h2','Agenda’s'),el('p','Import via Switchboard: 30 dagen terug tot 365 dagen vooruit, maximaal elke 15 minuten tijdens activiteit of de korte nalooptijd. Terugschrijven vereist een aparte toestemming per kalender.','muted'),button('Agenda toevoegen',()=>calendarEditor(null),'primary'));root.append(panel);for(const doc of live('agenda-document')){const c=el('article',undefined,'panel');c.append(el('h3',doc.payload.title||'Offline kalender'));calendarColorControl(c,doc.id);root.append(c)}for(const entry of calendars){const c=el('article',undefined,'panel'),cfg=entry.config;c.append(el('h3',cfg.label||cfg.calendarId),el('span',(cfg.enabled?'Automatisch · ':'Uitgeschakeld · ')+(cfg.contract?'Gekoppelde agenda':cfg.provider==='google'?'Google Calendar':'Outlook Calendar'),'badge'),el('p','Kalender: '+cfg.calendarId+' · '+(cfg.timezone||'Europe/Amsterdam'),'muted'));const s=el('p',entry.lastError|| (entry.running?'Import loopt…':entry.lastRun?'Laatste poging: '+new Date(entry.lastRun).toLocaleString('nl-NL'):'Nog niet uitgevoerd'),'calendar-status'+(entry.lastError?' bad':''));c.append(s);calendarColorControl(c,entry.id);actions(c,[button('Instellen',()=>calendarEditor(entry)),button('Nu importeren',async()=>{const r=await api('calendars/'+entry.id+'/run',{});notice(r.changed+' wijzigingen verwerkt');await load()}),button('Verbinding verwijderen',async()=>{if(!confirm('Deze verbinding en haar geïmporteerde afspraken op de server verwijderen? Er wordt niets bij Google/Outlook verwijderd.'))return;await api('calendars/'+entry.id+'/delete',{});await load()},'danger')]);root.append(c)}emailPanel(root);const chats=el('section',undefined,'panel');chats.append(el('h2','Chats en agents'),el('p','Kies een Messaging-verbinding uit Switchboard. Gesprekken van verschillende diensten verschijnen samen in Chat. Bestaande agents behouden hun eigen configuratie.','hint'),button('Chatbron toevoegen',()=>chatEditor(null),'primary'),button('Hermesbron toevoegen',()=>hermesChatEditor(null)),button('Agent / geavanceerde bron toevoegen',()=>legacyChatEditor(null)));for(const s of sources){const row=el('article',undefined,'card');row.append(el('h3',s.label),el('span',(s.kind==='agent'?'Agent':'Mensen')+' · '+s.connection,'muted'));actions(row,[button('Instellen',()=>chatEditor(s)),button('Verwijderen',async()=>{if(!confirm('Chatbron verwijderen?'))return;await api('chat-sources',{sources:sources.filter(x=>x.id!==s.id)});await load()},'danger')]);chats.append(row)}root.append(chats);if(state.conflicts?.length){const p=el('section',undefined,'panel');p.append(el('h2','Bewaarde syncconflicten'),el('p','Vergelijk beide versies voordat je kiest. Nieuwere wijzigingen worden opnieuw gecontroleerd.','muted'));for(const conflict of state.conflicts){const d=el('article',undefined,'card');d.append(el('h3',conflict.local?.payload?.title||conflict.entityId),button('Vergelijken en oplossen',()=>reviewConflict(conflict)));p.append(d)}root.append(p)}}
async function reviewConflict(conflict){
 const current=await api('entity/'+encodeURIComponent(conflict.entityId)),local={...conflict.local,revision:conflict.local.baseRevision};
 const dialog=$('#document-reader'),root=$('#document-content');root.replaceChildren();$('#document-title').textContent='Conflict · '+(local.payload.title||'Item');viewedDocument={id:current.id,conflict:conflict.id};
 root.append(el('p','Links staat de bewaarde lokale wijziging; rechts de actuele serverinhoud. Beide blijven in de historie bewaard.','hint'));
 const pair=el('div',undefined,'conflict-pair');for(const [label,r]of [['Lokaal bewaard',local],['Actueel op server',current]]){const pane=el('section');pane.append(el('h3',label));if(r.deleted)pane.append(el('p','Verwijderd'));if(['word','sheet'].includes(r.kind))pane.append(richPreview(r));else pane.append(el('pre',JSON.stringify(r.payload,null,2),'context'));pair.append(pane)}root.append(pair,difference(local,current));
 const opId=crypto.randomUUID();async function choose(action){if(!await confirmAction('Deze conflictkeuze toepassen?','De server controleert of de vergeleken revisie nog actueel is.','Toepassen'))return;await api('conflicts/'+encodeURIComponent(conflict.id)+'/resolve',{action,revision:current.revision,opId});dialog.close();await load();notice('Conflict opgelost')}
 const row=el('div',undefined,'toolbar');row.append(button('Serverversie behouden',()=>choose('server')),button('Lokale versie gebruiken',()=>choose('local')));if(!local.deleted)row.append(button('Lokale versie als kopie bewaren',()=>choose('copy')));root.prepend(row);dialog.showModal();
}
async function connectionChoices(category){const data=await api(category?'contracts/connections?category='+encodeURIComponent(category):'connections');const a=Array.isArray(data)?data:data.connections||data.items||[];return a.map(c=>[c.id||c.ref,c.name||c.label||c.id])}
function emailName(a){return a.displayName||a.name||a.id}
function emailPanel(root){
 const panel=el('section',undefined,'panel email-accounts'),tools=el('div',undefined,'toolbar email-toolbar');
 tools.append(el('h2','E-mailaccounts'),button('Account toevoegen',emailAdd),button('Vernieuwen',()=>load()));
 if(emailAccounts.switchboardUrl){const link=el('a','Open Switchboard');link.href=emailAccounts.switchboardUrl;link.target='_blank';link.rel='noopener noreferrer';tools.append(link)}
 panel.append(tools,el('p','Voeg een e-mailverbinding uit Switchboard toe. Zonder eigen accountnaam volgt de Gemini automatisch de naam in Switchboard.','muted'));
 if(emailAccounts.discoveryError)panel.append(el('p','E-mailverbindingen ophalen mislukt: '+emailAccounts.discoveryError+' · bestaande accounts blijven bewaard.','calendar-status bad'));
 const rows=emailAccounts.accounts.filter(a=>a.configured).sort((a,b)=>(a.position??1e9)-(b.position??1e9)||emailName(a).localeCompare(emailName(b),'nl'));
 if(!rows.length)panel.append(el('div','Nog geen e-mailaccounts toegevoegd.','empty'));
 for(const a of rows){const c=el('article',undefined,'card');c.dataset.emailAccount=a.id;c.append(el('h3',emailName(a)),el('span',(!a.available?'Niet beschikbaar':a.enabled?'Synchroniseert':'Uitgeschakeld')+(a.provider?' · '+a.provider:''),'badge'+(a.available?'':' bad')),el('p','Switchboard: '+(a.name||'Verbinding niet gevonden'),'muted'));
  if(!a.available)c.append(el('p',emailAccounts.discoveryError?'Controleer de Switchboard-verbinding en vernieuw de lijst.':a.connectionExists?'De verbinding bestaat, maar e-mailtoegang ontbreekt. Controleer de rechten en aanmelding in Switchboard en vernieuw de lijst.':'De verbinding is niet beschikbaar. Kies Vernieuwen of verwijder dit account.','hint'));
  const toggle=field(c,'Synchroniseren naar de Gemini',a.enabled,'checkbox');toggle.disabled=!a.available&&!a.enabled;toggle.onchange=async()=>{toggle.disabled=true;try{await saveEmailAccount(a,{enabled:toggle.checked},crypto.randomUUID())}catch(e){toggle.checked=a.enabled;notice(e.message,true)}finally{toggle.disabled=!a.available&&!a.enabled}};
  actions(c,[button('Naam en volgorde',()=>emailEditor(a)),button('Verwijderen',()=>removeEmailAccount(a),'danger')]);panel.append(c)}
 root.append(panel)
}
async function saveEmailAccount(a,changes,opId){const next={id:a.id,enabled:a.enabled,displayName:a.displayName||'',position:a.position??null,...changes};const r=await api('email-accounts',{opId,revision:emailAccounts.revision,accounts:[next]});await load();return r}
async function removeEmailAccount(a){if(!await confirmAction('E-mailaccount verwijderen?',emailName(a)+' wordt uit de synchronisatie verwijderd. De mailbox, concepten en Uitgaand blijven bewaard.','Verwijderen'))return;await api('email-accounts',{opId:crypto.randomUUID(),revision:emailAccounts.revision,remove:[a.id]});await load()}
function emailAdd(){
 const candidates=emailAccounts.accounts.filter(a=>a.available&&!a.configured);
 if(!candidates.length)throw Error(emailAccounts.discoveryError?'Verbindingen konden niet worden opgehaald. Controleer Switchboard en kies Vernieuwen.':'Geen nieuwe e-mailverbindingen beschikbaar. Controleer de verbinding, rechten en aanmelding in Switchboard en kies Vernieuwen.');
 const opId=crypto.randomUUID();let account;
 editor('E-mailaccount toevoegen',root=>{account=select(root,'Switchboard-verbinding',candidates.map(a=>[a.id,a.name||a.id]));const enabled=field(root,'Synchroniseren naar de Gemini',true,'checkbox');return()=>({enabled:enabled.checked,displayName:''})},v=>saveEmailAccount(candidates.find(a=>a.id===account.value),v,opId))
}
function emailEditor(a){const opId=crypto.randomUUID();editor('E-mailaccount',root=>{root.append(el('p','Switchboard: '+(a.name||'Verbinding niet beschikbaar'),'hint'));const follow=field(root,'Naam uit Switchboard gebruiken',!a.displayName,'checkbox'),name=field(root,'Naam in de Gemini (leeg = verbindingsnaam)',a.displayName||'');name.maxLength=64;name.placeholder=a.name||a.id;name.disabled=follow.checked;follow.onchange=()=>{name.disabled=follow.checked;if(!follow.checked)name.focus()};const position=field(root,'Volgorde (optioneel, 0 = bovenaan)',a.position??'','number');position.min=0;position.max=9999;
  return()=>{const display=follow.checked?'':name.value.trim();if([...display].length>64)throw Error('Naam is te lang (maximaal 64 tekens)');const taken=emailAccounts.accounts.find(x=>x.id!==a.id&&x.displayName&&x.displayName.toLowerCase()===display.toLowerCase());if(display&&taken)throw Error('De naam ‘'+display+'’ is al in gebruik');const pos=position.value===''?null:Number(position.value);if(pos!==null&&!(Number.isInteger(pos)&&pos>=0&&pos<=9999))throw Error('Volgorde moet een geheel getal van 0 tot 9999 zijn');return{displayName:display,position:pos}}},v=>saveEmailAccount(a,v,opId))}
async function calendarEditor(entry){
 const choices=await connectionChoices('calendar');if(!choices.length)throw Error('Geen Calendar-verbindingen beschikbaar. Werk de Switchboard-core en agenda-plugin bij.');
 const cfg=entry?.config||{provider:'contract',timezone:'Europe/Amsterdam',calendarId:'',enabled:false};
 editor('Agendasynchronisatie instellen',root=>{
  const label=field(root,'Naam',cfg.label||''),connection=select(root,'Switchboard-verbinding',choices,cfg.connection),id=field(root,'Kalender-ID',cfg.calendarId),tz=field(root,'Tijdzone',cfg.timezone),enabled=field(root,'Automatisch bijwerken tijdens activiteit',cfg.enabled,'checkbox');
  const allowWrite=field(root,'Wijzigingen bij de aanbieder toestaan',cfg.allowWrite===true,'checkbox');
  const advanced=el('details');advanced.append(el('summary','Geavanceerd'));const idWrap=id.parentElement;idWrap.remove();advanced.append(idWrap);root.append(advanced);
  const pick=select(root,'Kalender',[],''),message=el('p','','muted');root.append(message);let generation=0;
  async function discover(){const version=++generation;pick.disabled=true;message.textContent='Kalenders laden…';try{
   const data=await api('connections/'+encodeURIComponent(connection.value)+'/contract-calendars');if(version!==generation)return;
   pick.replaceChildren();const rows=data.calendars;if(entry&&!rows.some(c=>c.id===cfg.calendarId))rows.unshift({id:cfg.calendarId,name:cfg.label||'Huidige kalender'});
   for(const c of rows){const o=el('option',c.name||c.id);o.value=c.id;pick.append(o)}
   if(entry)pick.value=cfg.calendarId;else{id.value=rows[0]?.id||'';pick.value=id.value;}
   message.textContent=rows.length?'':'Geen kalenders gevonden.';pick.disabled=!!entry||!rows.length;
  }catch(e){if(version===generation)message.textContent=e.message;}}
  pick.onchange=()=>{id.value=pick.value;if(!label.value)label.value=pick.selectedOptions[0]?.textContent||''};connection.onchange=()=>{id.value='';discover()};root.append(button('Kalenders opnieuw laden',discover));discover();
  if(entry){connection.disabled=true;id.disabled=true;}
  return()=>({id:entry?.id||'',config:{...cfg,contract:true,label:label.value,connection:connection.value,calendarId:id.value,timezone:tz.value,enabled:enabled.checked,allowWrite:allowWrite.checked}});
 },v=>api('calendars',v));
}
async function chatEditor(source){
 if(source?.transport==='hermes-rest-v1')return hermesChatEditor(source);
 if(source&&source.contract!==true)return legacyChatEditor(source);
 const choices=await connectionChoices('messaging');
 if(!choices.length)throw Error('Geen Messaging-verbindingen beschikbaar. Koppel een chatdienst in Switchboard en werk de plugin zo nodig bij.');
 const s=source||{id:crypto.randomUUID(),kind:'human',contract:true,enabled:true,allowSend:false};
 if(source&&!choices.some(c=>c[0]===s.connection))choices.unshift([s.connection,'Huidige verbinding · '+s.connection]);
 editor('Chatbron instellen',root=>{
  const label=field(root,'Naam',s.label||''),conn=select(root,'Messaging-verbinding',choices,s.connection),enabled=field(root,'Bron actief',s.enabled!==false,'checkbox'),send=field(root,'Berichten versturen toestaan',s.allowSend===true,'checkbox');
  if(source)conn.disabled=true;
  root.append(el('p','De rechten van de Switchboard-verbinding blijven gelden. Berichten worden alleen verstuurd na een verzendactie in Chat.','hint'));
  return()=>{if(!label.value.trim())throw Error('Vul een naam in');const result={...s,label:label.value.trim(),connection:conn.value,enabled:enabled.checked,allowSend:send.checked};return{sources:source?sources.map(x=>x.id===s.id?result:x):[...sources,result]}};
 },v=>api('chat-sources',v));
}
async function hermesChatEditor(source){
 const all=await api('connections'),choices=(Array.isArray(all)?all:all.connections||[]).filter(c=>/^(?:peer\/[A-Za-z0-9_-]+\/)*hermes-gateway$/.test(c.serviceId||'')).map(c=>[c.id,c.name||c.id]);
 if(source&&!choices.some(c=>c[0]===source.connection))choices.unshift([source.connection,'Huidige verbinding']);
 if(!choices.length)throw Error('Koppel eerst Hermes Agent gateway in Switchboard.');
 const s=source||{id:crypto.randomUUID(),kind:'agent',transport:'hermes-rest-v1',enabled:true,allowSend:false,backendId:crypto.randomUUID()};
 editor('Hermesbron',root=>{
  const label=field(root,'Naam',s.label||''),connection=select(root,'Switchboard-verbinding',choices,s.connection),profile=select(root,'Werkelijk profiel',s.profile?[[s.profile,s.profile]]:[['','Profielen ophalen']],s.profile);
  const enabled=field(root,'Bron actief',s.enabled!==false,'checkbox'),send=field(root,'Nieuwe sessies, agentopdrachten en antwoorden toestaan',s.allowSend===true,'checkbox');
  const advanced=el('details');advanced.append(el('summary','Backendbinding'));const backend=field(advanced,'Backendrevisie',s.backendId);root.append(advanced);
  if(source){connection.disabled=true;profile.disabled=true;backend.readOnly=true;}
  const status=el('p','Profielen worden gecontroleerd via Switchboard.','hint');root.append(status);let revision=0,available=new Set();
  async function discover(){const version=++revision,id=connection.value;status.textContent='Profielen controleren…';try{const result=await api('agents/connections/'+encodeURIComponent(id)+'/profiles');if(version!==revision)return;available=new Set((result.profiles||[]).filter(p=>p.available===true).map(p=>p.id));if(!source){profile.replaceChildren();for(const p of result.profiles||[]){const option=document.createElement('option');option.value=p.id;option.textContent=p.id+(p.available?'':' · niet beschikbaar');option.disabled=!p.available;profile.append(option)}}status.textContent='Alleen de ingestelde, bereikbare profielen worden getoond; dit is geen volledige inventaris. Maak een nieuwe bron bij een andere backend.'}catch(e){if(version===revision){available.clear();status.textContent=e.message}}}
  connection.onchange=()=>{void discover()};root.append(button('Profielen ophalen',discover));void discover();
  return()=>{if(!label.value.trim()||!profile.value||!backend.value.trim())throw Error('Vul naam, profiel en backendrevisie in.');if(!source&&!available.has(profile.value))throw Error('Kies een gecontroleerd beschikbaar profiel.');const result={...s,label:label.value.trim(),connection:connection.value,profile:profile.value,backendId:backend.value.trim(),enabled:enabled.checked,allowSend:send.checked};return{sources:source?sources.map(x=>x.id===s.id?result:x):[...sources,result]}};
 },v=>api('chat-sources',v));
}
async function legacyChatEditor(source){const choices=await connectionChoices();if(!choices.length)throw Error('Maak eerst een verbinding in Switchboard');const s=source||{id:crypto.randomUUID(),kind:'agent',targetArgument:'conversationId',textArgument:'text'};editor('Chatbron instellen',root=>{const label=field(root,'Naam / profiel',s.label||''),kind=select(root,'Type',[['agent','Agent'],['human','Mensen']],s.kind),conn=select(root,'Switchboard-verbinding',choices,s.connection);const operations=el('p','','muted');root.append(button('Beschikbare operaties bekijken',async()=>{const value=await api('connections/'+encodeURIComponent(conn.value)+'/operations');operations.textContent=JSON.stringify(value,null,2)}),operations);const read=field(root,'Geschiedenis lezen: operation-ID',s.readOperation||''),send=field(root,'Bericht sturen: operation-ID',s.sendOperation||''),list=field(root,'Sessies/kanalen ophalen: operation-ID',s.listOperation||''),stop=field(root,'Agent stoppen: operation-ID',s.interruptOperation||'');const advanced=el('details');advanced.append(el('summary','Geavanceerde mapping'));const json=field(advanced,'Overige velden / vaste profielargumenten (JSON)',JSON.stringify(s,null,2),'textarea');root.append(advanced);return()=>{const result=JSON.parse(json.value);Object.assign(result,{id:s.id,label:label.value,kind:kind.value,connection:conn.value,readOperation:read.value,sendOperation:send.value});if(list.value)result.listOperation=list.value;else delete result.listOperation;if(stop.value)result.interruptOperation=stop.value;else delete result.interruptOperation;return{sources:source?sources.map(x=>x.id===s.id?result:x):[...sources,result]}}},v=>api('chat-sources',v))}
function preferences(){const root=$('#content'),panel=el('section',undefined,'panel');panel.append(el('h2','Switchboard'),el('p','Authenticatie bij Gmail, Outlook en chatdiensten beheer je in Switchboard. Alleen deze server gebruikt het Switchboard-token.','muted'));const form=el('form'),url=field(form,'Switchboard URL',settings.switchboardUrl||'http://127.0.0.1:8770','url'),token=field(form,settings.hasToken?'Nieuw token (leeg laten om te behouden)':'Switchboard toegangstoken','','password');token.autocomplete='new-password';form.append(button('Verbinding opslaan',async()=>{await api('settings',{switchboardUrl:url.value,switchboardToken:token.value});token.value='';notice('Switchboard-instellingen bewaard');await load()},'primary'),button('Verbinding testen',async()=>{const c=await connectionChoices();notice(c.length+' zichtbare verbindingen')}));panel.append(form);root.append(panel);const device=el('section',undefined,'panel');device.append(el('h2','Gemini verbinden'),el('p','Vul op de Gemini bij System → Instellingen → Eigen server onderstaande URL en het apparaattoken in. Het token geeft toegang tot je syncgegevens; bewaar het privé.','muted'),el('p',settings.publicUrl,'secret'));const result=el('div');device.append(button('Apparaattoken tonen',async()=>{const value=await api('device-token',{});result.replaceChildren(el('p',value.token,'secret'),button('Token verbergen',()=>result.replaceChildren()))}),result);root.append(device);datasetPanel(root);root.append(el('p','Webbeheer is alleen toegankelijk voor het geautoriseerde Authelia-account. De Android-API gebruikt een afzonderlijk apparaattoken.','muted'))}
document.addEventListener('DOMContentLoaded',load);

// Each browser tab owns a separate foreground lease. SSE itself never renews it.
const liveClientId=crypto.randomUUID();let liveStream=null,liveCursor=null,liveDirty=false,liveRefreshing=false;
function liveActive(){return !document.hidden&&document.hasFocus()}
function pauseLive(){liveStream?.close();liveStream=null}
async function connectLive(){
 if(!liveActive()||liveStream)return;
 try{
  if(liveCursor===null){const snapshot=await api('live/state');liveCursor=snapshot.cursor;liveDirty=true;}
  if(!liveActive()||liveStream)return;
  const stream=new EventSource('/admin/live/events?cursor='+liveCursor);liveStream=stream;
  stream.addEventListener('change',event=>{try{const value=JSON.parse(event.data);liveCursor=value.cursor;liveDirty=true}catch{liveCursor=null;pauseLive()}});
  stream.addEventListener('resync',()=>{liveCursor=null;liveDirty=true;pauseLive();setTimeout(connectLive,2000)});
  stream.onerror=()=>{if(liveStream!==stream)return;pauseLive();liveCursor=null;liveDirty=true;setTimeout(connectLive,2000)};
 }catch{/* The normal page request reports authentication/network errors. */}
}
async function liveHeartbeat(){
 const active=liveActive();if(!active)pauseLive();
 try{await api('live/activity',{clientId:liveClientId,active});if(active)await connectLive()}catch{}
}
document.addEventListener('visibilitychange',liveHeartbeat);window.addEventListener('focus',liveHeartbeat);window.addEventListener('blur',liveHeartbeat);
window.addEventListener('pagehide',()=>{pauseLive();fetch('/admin/live/activity',{method:'POST',credentials:'same-origin',keepalive:true,headers:{'Content-Type':'application/json','X-Gemini-Request':'1'},body:JSON.stringify({clientId:liveClientId,active:false})}).catch(()=>{})});
setInterval(liveHeartbeat,30000);
setInterval(async()=>{
 if(!liveDirty||liveRefreshing||!liveActive()||window.feedbackInteractionActive?.()||document.querySelector('dialog[open]')||['INPUT','TEXTAREA','SELECT'].includes(document.activeElement?.tagName)||page==='settings'||page==='sync')return;
 liveDirty=false;liveRefreshing=true;
 const selectedPage=page,controls=[...document.querySelectorAll('.toolbar input,.toolbar select')].map(n=>({value:n.value,checked:n.checked,type:n.type}));
 try{if(!await load({background:true}))return;if(page===selectedPage)[...document.querySelectorAll('.toolbar input,.toolbar select')].forEach((n,i)=>{if(!controls[i])return;n.value=controls[i].value;if(n.type==='checkbox')n.checked=controls[i].checked;if(!['date','time'].includes(n.type))n.dispatchEvent(new Event(n.tagName==='SELECT'||n.type==='checkbox'?'change':'input'))})}finally{liveRefreshing=false}
},1000);
liveHeartbeat();

async function datasetPanel(root){
 const panel=el('section',undefined,'panel');panel.append(el('h2','Back-up en verhuizing'));root.append(panel);
 try{const identity=await api('dataset');panel.append(el('p','Dataset: '+identity.datasetId,'context'),el('p','Herstelgeneratie: '+identity.generation,'muted'),el('p','Een export bevat documenten, versies, feedback met afbeeldingen, kalenderbindingen en ontvangstbewijzen. Tokens en actieve sessies worden niet meegenomen. Bewaar de export privé.','hint'));
 panel.append(button('Dataset downloaden',async()=>{const archive=await api('dataset/export'),blob=new Blob([JSON.stringify(archive)],{type:'application/json'}),url=URL.createObjectURL(blob),a=el('a');a.href=url;a.download='gemini-dataset-'+new Date().toISOString().slice(0,10)+'.json';a.click();setTimeout(()=>URL.revokeObjectURL(url),1000)}));
 const upload=field(panel,'Back-up controleren (JSON)','','file');upload.accept='application/json,.json';const review=el('div');panel.append(review);upload.onchange=async()=>{review.replaceChildren();try{const file=upload.files[0];if(!file)return;if(file.size>100*1024*1024)throw Error('Back-up groter dan 100 MB; controleer via de beheerder.');const data=JSON.parse(await file.text()),result=await api('dataset/review',data);review.append(el('pre',JSON.stringify(result,null,2),'context'));const different=identity.datasetId!==result.identity.datasetId;review.append(el('p',different?'Deze back-up hoort bij een andere dataset. Alleen op een lege doelserver terugzetten; samenvoegen is niet mogelijk.':'Deze back-up hoort bij deze dataset. Terugzetten maakt een nieuwe herstelgeneratie.','hint'),el('p','Stop de server voor terugzetten. Start daarna het image eenmalig met:','muted'),el('pre','pocket-server --dataset-restore /data/backup.json '+result.identity.datasetId,'context'),el('p','Bij terugzetten worden externe schrijfacties gepauzeerd en wachtende agenda-opdrachten onzeker gemarkeerd. Controleer hun werkelijke uitkomst voordat je schrijven hervat. Stel tokens en chatbronnen opnieuw in op een nieuwe server.','hint'));}catch(e){review.append(el('p',e.message,'error'))}};
 if(identity.externalWritesPaused){panel.append(el('p','Externe schrijfacties zijn gepauzeerd na herstel. Controleer agenda-opdrachten en onzekere chatberichten bij de oorspronkelijke dienst. Kalenders houden hun schrijfrechten uitgeschakeld.','hint'),button('Schrijven hervatten na controle',async()=>{if(!await confirmAction('Externe schrijfacties hervatten?','Controleer eerst onzekere uitkomsten bij de oorspronkelijke dienst. Er worden geen oude agenda-opdrachten opnieuw uitgevoerd.','Hervatten'))return;await api('dataset/resume-writes',identity);await load()}));}
 }catch(e){panel.append(el('p',e.message,'error'))}
}
