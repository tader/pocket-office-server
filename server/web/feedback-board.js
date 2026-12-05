'use strict';
let feedbackFormOperation=null,feedbackDragging=false;
window.feedbackInteractionActive=()=>feedbackDragging||feedbackPlanBusy||!!feedbackPlanRetry||!!document.activeElement?.matches('.feedback-grip,.feedback-boundary-handle');
let feedbackShowArchived=false;
let feedbackSearch='',feedbackPlanBusy=false,feedbackPlanRetry=null,feedbackPlanError='',feedbackFocus=null;
const feedbackModel=FeedbackModel;
async function saveFeedbackPlan(plan,retry=null,baseRevision=state.feedbackPlan.revision){
 if(feedbackPlanBusy)return;
 const operation=retry||{revision:baseRevision,opId:crypto.randomUUID(),plan};
 if(!retry&&JSON.stringify(plan)===JSON.stringify(state.feedbackPlan.plan))return;
 return submitFeedbackPlanning({path:'feedback/plan',body:operation});
}
async function submitFeedbackPlanning(request){
 if(feedbackPlanBusy)return;
 feedbackPlanBusy=true;feedbackPlanError='';feedbackPlanRetry=request;render();
 try{await api(request.path,request.body);feedbackPlanRetry=null;await load();notice('Planning bewaard')}
 catch(e){feedbackPlanError=e.message;notice(e.message,true)}
 finally{feedbackPlanBusy=false;if(page==='feedback')render();if(feedbackFocus){document.querySelector('[data-note-id="'+CSS.escape(feedbackFocus)+'"] .feedback-grip')?.focus();feedbackFocus=null}}
}
function feedbackBoard(){
 const root=$('#content'),tools=el('div',undefined,'toolbar feedback-toolbar'),search=el('input');search.placeholder='Zoek feedback of app…';search.setAttribute('aria-label','Zoek feedback of app');search.value=feedbackSearch;search.className='select-line';
 const createSprint=button('Sprint maken',()=>createFeedbackSprint());createSprint.disabled=feedbackPlanBusy||!!feedbackPlanRetry||!state.feedbackPlan;tools.append(search,button('Feedback indienen (Ctrl+Alt+F)',()=>composeFeedback(),'primary'),createSprint);
 const archivedLabel=el('label'),archivedToggle=el('input');archivedToggle.type='checkbox';archivedToggle.checked=feedbackShowArchived;archivedToggle.onchange=()=>{feedbackShowArchived=archivedToggle.checked;render()};archivedLabel.append(archivedToggle,document.createTextNode(' Archief tonen'));tools.append(archivedLabel);root.append(tools);
 root.append(el('p','Bovenaan heeft voorrang. Sleep aan ⠿ om te verplaatsen; Alt+↑/↓ rangschikt een rij. Klik op ⠿ voor een bestemming. Sleep de sprintgrens om de verdeling met de volgende secties aan te passen.','muted feedback-help'));
 if(feedbackPlanRetry&&!feedbackPlanBusy){const warning=el('div',undefined,'hint');warning.setAttribute('role','alert');warning.append(el('p',feedbackPlanError||'Er staat nog een niet-bevestigde planningswijziging klaar.'),button('Dezelfde wijziging opnieuw proberen',()=>submitFeedbackPlanning(feedbackPlanRetry)),button('Actuele planning laden',async()=>{if(!await confirmAction('Lokale planningskeuze laten vervallen?','Dit laadt de actuele serverplanning. Je niet-bevestigde verplaatsing wordt niet opnieuw verstuurd.','Planning laden'))return;feedbackPlanRetry=null;feedbackPlanError='';await load()}));root.append(warning)}
 const board=el('div',undefined,'feedback-board');board.setAttribute('aria-busy',String(feedbackPlanBusy));root.append(board);
 if(!state.feedbackPlan){board.append(el('p','Planning wordt geladen…'));return}
 const snapshot=state.feedbackPlan,plan=snapshot.plan,revision=snapshot.revision,records=new Map(live('feedback').map(r=>[r.id,r])),allSections=[...feedbackModel.sections(plan),...(feedbackShowArchived?plan.sprints.filter(s=>s.archived):[])],rank=new Map();let priority=0;for(const s of allSections.filter(s=>s.id!=='inbox'&&!s.archived))for(const id of s.items)rank.set(id,++priority);
 const visible=r=>r&&((r.payload.text||'')+' '+(r.payload.context?.app||'')).toLocaleLowerCase().includes(feedbackSearch.toLocaleLowerCase());
 function draw(){
  board.replaceChildren();
  for(const section of allSections){
   const sprint=plan.sprints.find(s=>s.id===section.id),box=el('section',undefined,'feedback-section'+(sprint?' feedback-sprint':''));box.dataset.section=section.id;box.setAttribute('aria-label',section.name);
   const header=el('div',undefined,'feedback-section-header'),heading=el('h2',section.name),shown=section.items.filter(id=>visible(records.get(id),sprint?.archived));if(!sprint?.archived){header.dataset.dropSection=section.id;if(section.items.length)header.dataset.dropBefore=section.items[0]}header.append(heading,el('span',shown.length+' / '+section.items.length+' items','muted feedback-count'));
   if(sprint){const actions=el('div',undefined,'actions');actions.append(button('Sprint uitvoeren',()=>openSprintRun(sprint,revision),'primary'),button('Voor agent',()=>feedbackSprintExport(sprint)));
    if(sprint.archived){heading.textContent+=' · Gearchiveerd';actions.append(button('Heropenen',()=>changeFeedbackSprint(sprint,false,revision)))}
    else{const archive=button('Archiveren',()=>changeFeedbackSprint(sprint,true,revision));archive.disabled=sprint.items.some(id=>records.get(id)?.payload.status!=='done');archive.title=archive.disabled?'Rond eerst alle feedbackitems af':'Bewaar deze voltooide sprint in het archief';actions.append(button('Hernoemen',()=>editFeedbackSprint(sprint,snapshot)),archive,button('Sprint verwijderen',async()=>{if(await confirmAction('Sprint verwijderen?','De items schuiven in dezelfde volgorde naar de volgende sprint of Backlog. Feedback blijft bewaard.','Verwijderen'))await saveFeedbackPlan(feedbackModel.removeSprint(plan,sprint.id),null,revision)}))}header.append(actions)}
   box.append(header);const wrap=el('div',undefined,'feedback-table-wrap'),table=el('table',undefined,'feedback-table');table.setAttribute('aria-label',section.name+' feedback');
   const head=el('thead'),headRow=el('tr');for(const [label,cls]of [['↕','grip-col'],['Prio','rank-col'],['Feedback','summary-col'],['App','app-col'],['Status','status-col'],['Acties','action-col']]){const th=el('th',label,cls);if(cls==='grip-col')th.setAttribute('aria-label','Verplaatsen');headRow.append(th)};head.append(headRow);table.append(head);const body=el('tbody');if(!sprint?.archived)body.dataset.dropSection=section.id;
   for(const id of shown){const record=records.get(id),p=record.payload,row=el('tr');row.dataset.noteId=id;if(!sprint?.archived)row.dataset.dropSection=section.id;
    const gripCell=el('td',undefined,'grip-col'),grip=el('button','⠿','feedback-grip');grip.type='button';grip.setAttribute('aria-label','Verplaats feedback '+id.slice(0,8));grip.title='Slepen of klikken voor bestemming · Alt+↑/↓';if(!sprint?.archived)gripCell.append(grip);grip.onclick=()=>{if(!grip.suppressClick)moveFeedbackDialog(record,section.id,snapshot)};
    grip.onkeydown=e=>{if(e.altKey&&['ArrowUp','ArrowDown'].includes(e.key)){e.preventDefault();const visibleIds=section.items.filter(item=>visible(records.get(item))),index=visibleIds.indexOf(id),next=index+(e.key==='ArrowUp'?-1:1);if(next<0||next>=visibleIds.length)return;feedbackFocus=id;const before=e.key==='ArrowUp'?visibleIds[next]:section.items[section.items.indexOf(visibleIds[next])+1]||null;saveFeedbackPlan(feedbackModel.move(plan,id,section.id,before),null,revision)}};
    const summary=el('td',undefined,'summary-col'),title=el('button',p.text||'Zonder tekst','feedback-summary');title.type='button';title.onclick=()=>feedbackEditor(record);title.title=p.text||'';summary.append(title);
    const attachments=(p.attachments?.length||0)+(p.image||record.hasImage?1:0);if(attachments)summary.append(el('span','▧ '+attachments,'feedback-attachments'));
    const status=el('td',(p.status||'open')==='done'?'Afgehandeld':'Open','status-col');if(p.status==='done')row.classList.add('feedback-done');const actions=el('td',undefined,'action-col');actions.append(button('Bekijken / bewerken',()=>feedbackEditor(record)));
    row.append(gripCell,el('td',rank.get(id)||'—','rank-col'),summary,el('td',p.context?.app||'Onbekend','app-col'),status,actions);body.append(row);
    if(!sprint?.archived)feedbackPointer(grip,{label:(p.text||'Feedback').split('\n')[0],target(x,y){const hit=feedbackDropTarget(x,y);if(!hit)return null;return {...hit,plan:feedbackModel.move(plan,id,hit.section,hit.before),label:'Verplaatsen naar '+feedbackModel.section(plan,hit.section).name}},commit:next=>{feedbackFocus=id;return saveFeedbackPlan(next,null,revision)}});
   }
   if(!shown.length){const row=el('tr',undefined,'feedback-empty-row'),cell=el('td',section.items.length?'Geen items binnen dit filter.':(sprint?.archived?'Geen items.':'Sleep feedback hierheen.'));cell.colSpan=6;row.append(cell);if(!sprint?.archived)row.dataset.dropSection=section.id;body.append(row)}
   table.append(body);wrap.append(table);box.append(wrap);
   const end=el('div',undefined,'feedback-drop-end');if(!sprint?.archived)end.dataset.dropSection=section.id;end.setAttribute('aria-hidden','true');box.append(end);
   if(sprint&&!sprint.archived){const b=feedbackModel.boundary(plan,sprint.id),footer=el('div',undefined,'feedback-boundary'),handle=el('button','↕ Sprintgrens · '+sprint.items.length+' items','feedback-boundary-handle');handle.type='button';handle.setAttribute('aria-label','Sprintgrens '+sprint.name);handle.title='Sleep naar een rij in deze of een volgende sectie, of klik om het aantal in te vullen';handle.onclick=()=>{if(!handle.suppressClick)resizeFeedbackSprint(sprint,snapshot)};
    footer.append(handle,el('span','↔ '+b.next.name,'muted'));box.append(footer);footer.dataset.boundary=sprint.id;
    feedbackPointer(handle,{label:sprint.name,target(x,y){const hit=feedbackDropTarget(x,y);if(!hit||!b.sections.some(s=>s.id===hit.section))return null;const combined=b.items,count=hit.before===null?b.sections.slice(0,b.sections.findIndex(s=>s.id===hit.section)+1).reduce((n,s)=>n+s.items.length,0):combined.indexOf(hit.before);return {section:hit.section,before:hit.before,plan:feedbackModel.resize(plan,sprint.id,count),label:sprint.name+' · '+count+' items'}},commit:next=>saveFeedbackPlan(next,null,revision)});
   }
   board.append(box);
  }
  if(feedbackPlanBusy||feedbackPlanRetry){for(const b of board.querySelectorAll('button'))b.disabled=true}
 }
 search.oninput=()=>{feedbackSearch=search.value;draw()};draw();
}
function feedbackDropTarget(x,y){const hit=document.elementFromPoint(x,y)?.closest('[data-note-id], [data-drop-section]');if(!hit)return null;const section=hit.dataset.dropSection;if(!section)return null;let before=hit.dataset.dropBefore||hit.dataset.noteId||null;if(hit.dataset.noteId&&y>hit.getBoundingClientRect().top+hit.getBoundingClientRect().height/2){const ids=feedbackModel.section(state.feedbackPlan.plan,section).items;before=ids[ids.indexOf(before)+1]||null}return {section,before}}
function feedbackPointer(handle,operation){
 handle.style.touchAction='none';
 handle.onpointerdown=e=>{
  if(e.button!==0||feedbackPlanBusy||feedbackPlanRetry)return;feedbackDragging=true;const start={x:e.clientX,y:e.clientY};let dragging=false,ended=false,ghost=null,target=null,lastX=e.clientX,lastY=e.clientY,frame=0;
  handle.setPointerCapture(e.pointerId);
  function clearMark(){document.querySelectorAll('.feedback-drop-before,.feedback-drop-bottom,.feedback-drop-active').forEach(n=>n.classList.remove('feedback-drop-before','feedback-drop-bottom','feedback-drop-active'))}
  function update(){
   target=operation.target(lastX,lastY);ghost.textContent=target?.label||operation.label;ghost.style.left=Math.max(4,Math.min(lastX+16,innerWidth-220))+'px';ghost.style.top=Math.min(lastY+12,innerHeight-50)+'px';clearMark();
   if(target){const section=document.querySelector('[data-section="'+CSS.escape(target.section)+'"]');section?.classList.add('feedback-drop-active');if(target.before)section?.querySelector('[data-note-id="'+CSS.escape(target.before)+'"]')?.classList.add('feedback-drop-before');else section?.querySelector('.feedback-drop-end')?.classList.add('feedback-drop-bottom')}
  }
  function finish(cancel){
   if(ended)return;ended=true;if(frame)cancelAnimationFrame(frame);clearMark();ghost?.remove();feedbackDragging=false;document.body.classList.remove('feedback-dragging');handle.onpointermove=handle.onpointerup=handle.onpointercancel=handle.onlostpointercapture=null;document.removeEventListener('keydown',escape,true);document.removeEventListener('lostpointercapture',lost,true);
   if(handle.hasPointerCapture(e.pointerId))handle.releasePointerCapture(e.pointerId);
   if(dragging){handle.suppressClick=true;setTimeout(()=>handle.suppressClick=false,300)}if(!cancel&&target)operation.commit(target.plan)
  }
  function lost(ev){if(ev.pointerId===e.pointerId)finish(true)}
  function escape(ev){if(ev.key==='Escape'){ev.preventDefault();ev.stopImmediatePropagation();finish(true)}}
  function scroll(){if(ended||!dragging)return;const delta=lastY<70?-14:lastY>innerHeight-70?14:0;if(delta){window.scrollBy(0,delta);update()}frame=requestAnimationFrame(scroll)}
  document.addEventListener('keydown',escape,true);document.addEventListener('lostpointercapture',lost,true);
  handle.onpointermove=ev=>{lastX=ev.clientX;lastY=ev.clientY;if(!dragging&&Math.hypot(lastX-start.x,lastY-start.y)<6)return;if(!dragging){dragging=true;feedbackDragging=true;document.body.classList.add('feedback-dragging');ghost=el('div',operation.label,'feedback-drag-preview');ghost.setAttribute('role','status');document.body.append(ghost);frame=requestAnimationFrame(scroll)}ev.preventDefault();update()};
  handle.onpointerup=()=>finish(false);handle.onpointercancel=handle.onlostpointercapture=()=>finish(true);
 };
}

function createFeedbackSprint(){const base=state.feedbackPlan;if(!base)return;const plan=feedbackModel.clone(base.plan),name=feedbackModel.nextSprintName(plan);plan.sprints.push({id:crypto.randomUUID(),name,number:name,items:[]});return saveFeedbackPlan(plan,null,base.revision)}
function editFeedbackSprint(sprint,base=state.feedbackPlan){feedbackFormOperation=null;editor('Sprint hernoemen',root=>{const name=field(root,'Sprintnaam',sprint.name);name.required=true;name.maxLength=100;root.append(el('p','Een unieke naam maakt “werk aan sprint X” eenduidig.','muted'));return()=>name.value.trim()},async name=>{const plan=feedbackModel.clone(base.plan);plan.sprints.find(s=>s.id===sprint.id).name=name;await saveFeedbackPlanOrThrow(plan,base.revision)})}
async function saveFeedbackPlanOrThrow(plan,baseRevision){if(feedbackPlanBusy||feedbackPlanRetry)throw Error('Rond eerst de vorige planningswijziging af');let operation=feedbackFormOperation;if(!operation||operation.revision!==baseRevision||JSON.stringify(operation.plan)!==JSON.stringify(plan))operation={revision:baseRevision,opId:crypto.randomUUID(),plan};feedbackFormOperation=operation;const result=await api('feedback/plan',operation);feedbackFormOperation=null;state.feedbackPlan=result;}

function moveFeedbackDialog(record,from,base=state.feedbackPlan){feedbackFormOperation=null;editor('Feedback verplaatsen',root=>{const destination=select(root,'Bestemming',feedbackModel.sections(base.plan).map(s=>[s.id,s.name]),from),position=field(root,'Positie (1 = bovenaan)',1,'number');position.min=1;position.step=1;root.append(el('p',(record.payload.text||'').split('\n')[0],'muted'));return()=>({destination:destination.value,position:Number(position.value)})},async value=>{const plan=base.plan,list=feedbackModel.section(plan,value.destination).items.filter(id=>id!==record.id);if(!Number.isInteger(value.position)||value.position<1||value.position>list.length+1)throw Error('Kies een positie tussen 1 en '+(list.length+1));feedbackFocus=record.id;await saveFeedbackPlanOrThrow(feedbackModel.move(plan,record.id,value.destination,list[value.position-1]||null),base.revision)})}
function resizeFeedbackSprint(sprint,base=state.feedbackPlan){feedbackFormOperation=null;const b=feedbackModel.boundary(base.plan,sprint.id),total=b.items.length;editor('Sprintgrens aanpassen',root=>{const count=field(root,'Aantal items in '+sprint.name,sprint.items.length,'number');count.min=0;count.max=total;count.step=1;root.append(el('p','0–'+total+' items, inclusief gefilterde/afgehandelde items. Meer neemt items uit de volgende secties over; minder schuift de laatste items naar '+b.next.name+' terug. Hun volgorde blijft gelijk.','hint'));return()=>Number(count.value)},async count=>{await saveFeedbackPlanOrThrow(feedbackModel.resize(base.plan,sprint.id,count),base.revision)})}
async function changeFeedbackSprint(sprint,archive,revision){
 if(!await confirmAction(archive?'Sprint archiveren?':'Sprint heropenen?',archive?'Alle items blijven bewaard. De sprint verdwijnt uit de actieve planning.':'De sprint keert terug in de actieve planning.',archive?'Archiveren':'Heropenen'))return;
 await submitFeedbackPlanning({path:'feedback/sprints/'+encodeURIComponent(sprint.id)+(archive?'/archive':'/restore'),body:{revision,opId:crypto.randomUUID()}});
}
async function feedbackSprintExport(sprint){
 const url=new URL('/v1/feedback/sprints/'+encodeURIComponent(sprint.id),location.origin).href;
 const instruction='Werk aan sprint '+JSON.stringify(sprint.name)+' (ID '+sprint.id+'). Haal het actuele sprintmanifest op via '+url+' en werk de open items in prioriteitsvolgorde af.';
 await navigator.clipboard.writeText(instruction);notice('Opdracht gekopieerd');
}
