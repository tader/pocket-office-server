'use strict';
let sprintRunView=null,sprintRunLoading=false;
const sprintRunLabels={queued:'In de wachtrij',planning:'Plan wordt gemaakt',awaiting_answers:'Antwoord nodig',awaiting_approval:'Plan wacht op goedkeuring',building:'Uitvoering bezig',publishing:'APK publiceren',done:'Voltooid',failed:'Mislukt'};
const sprintRunPendingKey='pocket-sprint-pending';
function sprintRunPending(){try{return JSON.parse(sessionStorage.getItem(sprintRunPendingKey)||'null')}catch{return null}}
async function openSprintRun(sprint,revision){
 sprintRunView={sprint,revision,run:null,comments:new Map()};$('#sprint-run-title').textContent=sprint.name;$('#sprint-run-content').replaceChildren(el('p','Sprint laden…','muted'));$('#sprint-run').showModal();await refreshSprintRun();
}
$('#sprint-run-close').onclick=()=>$('#sprint-run').close();
// Do not replace forms while a user is writing or selecting an answer.
setInterval(()=>{const root=$('#sprint-run-content'),active=document.activeElement;if($('#sprint-run').open&&sprintRunView&&!sprintRunPending()&&!(root.contains(active)&&active.matches('textarea,input,select')))refreshSprintRun(true)},5000);
async function sprintRunPages(path,key){let all=[],cursor=null;do{const result=await api(path+(cursor===null?'':'?after='+encodeURIComponent(cursor)));all.push(...result[key]);cursor=result.nextCursor}while(cursor!==null&&cursor!==undefined);return all}
async function refreshSprintRun(quiet=false){
 if(sprintRunLoading||!sprintRunView)return;sprintRunLoading=true;const view=sprintRunView;
 try{
  const openItems=new Set([...$('#sprint-run-content').querySelectorAll('details[open]')].map(d=>d.dataset.feedback));
  const [runs,workerSettings]=await Promise.all([sprintRunPages('feedback/runs','runs'),api('feedback/worker-settings')]);const rows=runs.filter(r=>r.sprintId===view.sprint.id);const selected=rows.find(r=>!['done','failed'].includes(r.state))||rows.at(-1);
  const next=selected?await api('feedback/runs/'+encodeURIComponent(selected.id)):null,comments=new Map();let itemRuns=[],releases=[];
  if(next?.payload?.protocol===2){const data=await Promise.all([api('feedback/runs/'+encodeURIComponent(next.id)+'/item-runs'),api('feedback/runs/'+encodeURIComponent(next.id)+'/item-releases')]);itemRuns=data[0].items;releases=data[1].releases;const lists=await Promise.all(itemRuns.map(async item=>[item.id,await sprintRunPages('feedback/item-runs/'+encodeURIComponent(item.id)+'/comments','comments')]));for(const [id,list] of lists)comments.set(id,list)}
  else if(next){const lists=await Promise.all(next.payload.items.map(async item=>{const path='feedback/runs/'+encodeURIComponent(next.id)+'/items/'+encodeURIComponent(item.id)+'/comments';return [item.id,await sprintRunPages(path,'comments')]}));for(const [id,list] of lists)comments.set(id,list)}
  const active=document.activeElement,root=$('#sprint-run-content');if(quiet&&root.contains(active)&&active.matches('textarea,input,select'))return;
  const focusIndex=quiet&&root.contains(active)?[...root.querySelectorAll('button,summary')].indexOf(active):-1;
  const changed=JSON.stringify([view.run,view.itemRuns,view.releases,[...view.comments],view.agentLimit])!==JSON.stringify([next,itemRuns,releases,[...comments],workerSettings.agentLimit]);view.run=next;view.itemRuns=itemRuns;view.releases=releases;view.comments=comments;view.openItems=openItems;view.agentLimit=workerSettings.agentLimit;
  if(sprintRunView===view&&$('#sprint-run').open&&(!quiet||changed)){drawSprintRun(view);if(focusIndex>=0)root.querySelectorAll('button,summary')[focusIndex]?.focus({preventScroll:true})}
 }catch(e){if(!quiet&&sprintRunView===view){const root=$('#sprint-run-content');root.replaceChildren(el('p','Laden mislukt: '+e.message,'dialog-error'),button('Opnieuw laden',()=>refreshSprintRun()));}}
 finally{sprintRunLoading=false}
}
async function sprintRunSubmit(path,body){
 const old=sprintRunPending();if(old&&JSON.stringify(old)!==JSON.stringify({path,body}))throw Error('Rond eerst de eerdere, mogelijk uitgevoerde actie af.');
 sessionStorage.setItem(sprintRunPendingKey,JSON.stringify({path,body}));
 try{await api(path,body);sessionStorage.removeItem(sprintRunPendingKey);$('#sprint-run').querySelector('[data-notice]')?.remove();await refreshSprintRun()}
 catch(e){drawSprintRun(sprintRunView,'Actie niet bevestigd: '+e.message);throw e}
}
const itemLabels={queued:'Wacht op worker',planning:'Plan wordt gemaakt',awaiting_answers:'Antwoord nodig',awaiting_approval:'Plan wacht op goedkeuring',building_ready:'Wacht op uitvoering',building:'Uitvoering bezig',ready_to_integrate:'Wacht op integratie',integrated:'Afgehandeld',failed:'Mislukt'};
function sprintAgentSetting(view,pending){
 const form=el('form',undefined,'sprint-agent-setting'),label=el('label','Gelijktijdige agents'),input=el('select');input.id=crypto.randomUUID();label.htmlFor=input.id;
 for(let n=1;n<=8;n++){const option=el('option',String(n));option.value=String(n);input.append(option)}input.value=String(view.agentLimit);
 const save=el('button','Aantal opslaan');save.type='submit';save.disabled=!!pending;form.append(label,input,save,el('p','Geldt voor alle sprints. Lopende agents maken hun werk eerst af.','muted'));
 form.onsubmit=async e=>{e.preventDefault();save.disabled=true;try{await sprintRunSubmit('feedback/worker-settings',{agentLimit:Number(input.value)})}catch{}finally{save.disabled=false}};return form;
}
function drawItemSprint(view,error=''){
 const root=$('#sprint-run-content'),pending=sprintRunPending();root.replaceChildren();
 const toolbar=el('div',undefined,'sprint-run-toolbar');toolbar.append(el('span','Sprint per feedbackitem','badge'),button('Vernieuwen',()=>refreshSprintRun()));root.append(toolbar);
 root.append(sprintAgentSetting(view,pending));
 if(error)root.append(el('p',error,'dialog-error'));
 if(pending){const warning=el('section',undefined,'sprint-run-warning');warning.setAttribute('role','alert');warning.append(el('p','Een eerdere actie is nog niet bevestigd.'),button('Dezelfde actie opnieuw proberen',()=>sprintRunSubmit(pending.path,pending.body)),button('Actie loslaten',async()=>{if(!await confirmAction('Actie loslaten?','Controleer eerst via Vernieuwen of de actie al is uitgevoerd.','Loslaten'))return;sessionStorage.removeItem(sprintRunPendingKey);await refreshSprintRun()}));root.append(warning)}
 const ready=(view.itemRuns||[]).filter(item=>item.state==='integrated'&&!item.payload.published),active=(view.releases||[]).find(release=>['queued','publishing','attention'].includes(release.state));
 if(active)root.append(el('p',active.state==='queued'?'Release wacht op worker.':active.state==='attention'?'Publicatie onderbroken: controleer de server, APK en het lokale workerlog voordat je opnieuw publiceert.':'Release wordt gepubliceerd.',active.state==='attention'?'dialog-error':'muted'));
 if(ready.length){const publish=button('Geïntegreerde items publiceren',()=>sprintRunSubmit('feedback/runs/'+encodeURIComponent(view.run.id)+'/item-releases',{id:crypto.randomUUID(),opId:crypto.randomUUID()}));publish.disabled=!!pending||!!active;root.append(el('p',ready.length+' afgehandelde item(s) nog niet gepubliceerd.','muted'),publish)}
 if(['done','failed'].includes(view.run?.state)){const restart=button('Nieuwe uitvoering starten',()=>sprintRunSubmit('feedback/sprints/'+encodeURIComponent(view.sprint.id)+'/start-items',{id:crypto.randomUUID(),opId:crypto.randomUUID(),planningRevision:view.revision}),'primary');restart.disabled=!!pending||view.sprint.archived||!view.sprint.items.length;root.append(restart)}
 const records=new Map(live('feedback').map(r=>[r.id,r]));
 for(const item of view.itemRuns||[]){
  const details=el('details',undefined,'sprint-run-item');details.dataset.feedback=item.id;details.open=!!view.openItems?.has(item.id)||['awaiting_answers','awaiting_approval'].includes(item.state);
  const title=(records.get(item.feedbackId)?.payload.text||item.payload.feedback?.text||'Feedback').split('\n')[0];const summary=el('summary');summary.append(el('span',item.priority+'. '+title),el('span',item.integrationUncertain?'Integratie onderbroken':item.workerActive===false?'Worker onderbroken':itemLabels[item.state]||item.state,'badge'));details.append(summary);
  if(item.workerActive===false||item.integrationUncertain){details.open=true;details.append(el('p',item.integrationUncertain?'De integratie is onderbroken; controleer de werkmap en het workerlog voordat je verdergaat.':'De worker is niet meer actief voor dit item. Controleer het lokale workerlog en de werkmap; de uitvoering wordt niet automatisch herhaald.','dialog-error'))}
  if(item.state==='integrated')details.append(el('p',item.payload.published?'Gepubliceerd in APK-versie '+item.payload.releaseVersion:'Afgehandeld · nog niet gepubliceerd','muted'));
  if(item.state==='failed'){const current=records.get(item.feedbackId),changed=current&&current.revision!==item.feedbackRevision;details.append(el('p',changed?'De feedback is gewijzigd. Bekijk de actuele feedback voordat je opnieuw plant; de oude werkmap blijft bewaard.':'Deze poging is mislukt. Je kunt dit item opnieuw laten plannen; de oude werkmap blijft bewaard.','dialog-error'));if(changed)details.append(el('p',current.payload.text,'sprint-run-prose'));const retry=button(changed?'Bijgewerkte feedback opnieuw plannen':'Dit item opnieuw proberen',()=>sprintRunSubmit('feedback/item-runs/'+encodeURIComponent(item.id)+'/retry',{opId:crypto.randomUUID(),revision:item.revision,...(changed?{feedbackRevision:current.revision}:{})}));retry.disabled=!!pending||!current||current.payload.status==='done';details.append(retry)}
  if(item.payload.plan?.text){const plan=el('section',undefined,'sprint-run-plan');plan.append(el('h3','Plan'),el('div',item.payload.plan.text,'sprint-run-prose'));
   if(item.state==='awaiting_approval'){
    const approve=button('Plan goedkeuren',()=>sprintRunSubmit('feedback/item-runs/'+encodeURIComponent(item.id)+'/approve',{opId:crypto.randomUUID(),revision:item.revision,planHash:item.payload.planHash}),'primary');approve.disabled=!!pending;plan.append(approve);
    const change=button('Aanpassing vragen',()=>{form.hidden=!form.hidden;if(!form.hidden)input.focus()});change.disabled=!!pending;plan.append(change);
    const form=el('form',undefined,'sprint-run-reply');form.hidden=true;const label=el('label','Wat wil je aan het plan veranderen?'),input=el('textarea');input.id=crypto.randomUUID();label.htmlFor=input.id;input.required=true;input.rows=3;input.className='sprint-run-input';const send=el('button','Aanpassing versturen','primary');send.type='submit';send.disabled=!!pending;form.append(label,input,send);form.onsubmit=async e=>{e.preventDefault();send.disabled=true;try{await sprintRunSubmit('feedback/item-runs/'+encodeURIComponent(item.id)+'/plan-change',{id:crypto.randomUUID(),revision:item.revision,text:input.value})}catch{}finally{send.disabled=false}};plan.append(form);
   }details.append(plan)
  }
  const list=view.comments.get(item.id)||[],answers=new Set(list.filter(c=>c.body.answerTo).map(c=>c.body.answerTo.commentId+'\0'+c.body.answerTo.questionId));
  if(['planning','building'].includes(item.state)&&list.some(c=>c.body.kind==='progress'))details.open=true;
  for(const comment of list){const card=el('article',undefined,'sprint-run-comment'),heading=el('div',undefined,'sprint-run-comment-heading');heading.append(el('strong',comment.body.kind==='progress'?'Agent · voortgang':comment.author==='agent'?'Agent':'Jij'));if(comment.createdAt){const date=new Date(comment.createdAt);if(!Number.isNaN(date.getTime())){const time=el('time',new Intl.DateTimeFormat('nl-NL',{dateStyle:'short',timeStyle:'short'}).format(date));time.dateTime=comment.createdAt;heading.append(time)}}card.append(heading,el('p',comment.body.text,'sprint-run-prose'));
   for(const question of comment.body.questions||[]){if(answers.has(comment.id+'\0'+question.id))continue;const form=el('form',undefined,'sprint-run-question'),label=el('label',question.prompt),id=crypto.randomUUID();let input;if(question.type==='choice'){input=el('select');const blank=el('option','Kies een antwoord');blank.value='';input.append(blank);for(const value of question.options){const option=el('option',value);option.value=value;input.append(option)}}else{input=el('textarea');input.rows=2;input.className='sprint-run-input'}input.id=id;input.required=true;label.htmlFor=id;const send=el('button','Antwoord versturen','primary');send.type='submit';send.disabled=!!pending;form.append(label,input,send);form.onsubmit=async e=>{e.preventDefault();send.disabled=true;try{await sprintRunSubmit('feedback/item-runs/'+encodeURIComponent(item.id)+'/answers',{id:crypto.randomUUID(),questionCommentId:comment.id,questionId:question.id,value:input.value})}catch{}finally{send.disabled=false}};card.append(form)}details.append(card)
  }root.append(details)
 }
}
function drawSprintRun(view,error=''){
 if(view.run?.payload?.protocol===2){drawItemSprint(view,error);return}
 const root=$('#sprint-run-content'),run=view.run,pending=sprintRunPending();root.replaceChildren();
 const waiting=run&&['planning','building','publishing'].includes(run.state)&&run.workerActive===false,cancelled=run?.state==='failed'&&run.payload.recoveryReason==='manual_restart';
 const toolbar=el('div',undefined,'sprint-run-toolbar');toolbar.append(el('span',run?(cancelled?'Gestopt om opnieuw te starten':waiting?'Wacht op worker':sprintRunLabels[run.state]||run.state):'Nog niet gestart','badge'),button('Vernieuwen',()=>refreshSprintRun()));root.append(toolbar);
 root.append(sprintAgentSetting(view,pending));
 if(error)root.append(el('p',error,'dialog-error'));
 if(pending){const warning=el('section',undefined,'sprint-run-warning');warning.setAttribute('role','alert');warning.append(el('p','Een eerdere actie is nog niet bevestigd. Probeer dezelfde actie opnieuw.'),button('Dezelfde actie opnieuw proberen',()=>sprintRunSubmit(pending.path,pending.body)),button('Actie loslaten',async()=>{if(!await confirmAction('Actie loslaten?','Controleer eerst via Vernieuwen of de actie al is uitgevoerd. Een onbevestigde reactie kan toch zijn opgeslagen.','Loslaten'))return;sessionStorage.removeItem(sprintRunPendingKey);await refreshSprintRun()}));root.append(warning)}
 if(!run){
  const start=button('Sprint starten',()=>sprintRunSubmit('feedback/sprints/'+encodeURIComponent(view.sprint.id)+'/start-items',{id:crypto.randomUUID(),opId:crypto.randomUUID(),planningRevision:view.revision}),'primary');
  start.disabled=!!pending||view.sprint.archived||!view.sprint.items.length;root.append(el('p','De feedback wordt in prioriteitsvolgorde vastgezet. De agent maakt eerst een plan en vraagt zo nodig om toelichting.','muted'),start);return;
 }
 const descriptions={queued:'De sprint wacht op een beschikbare worker.',planning:'De agent onderzoekt de feedback en maakt een plan. De voortgang verschijnt hieronder.',awaiting_answers:'De agent heeft vragen. Beantwoord de open vragen bij de feedback; daarna gaat het plannen verder.',awaiting_approval:'Lees het plan en keur het goed om de uitvoering te starten. Een vraag is alleen nodig als informatie ontbreekt.',building:'De agent werkt aan het goedgekeurde plan en voert controles uit. De voortgang verschijnt hieronder.',publishing:'De build is gecontroleerd; de server en APK worden gepubliceerd.',failed:'De uitvoering is mislukt en niet volledig afgerond. Controleer de reacties en het lokale workerlog voordat je opnieuw start.',done:'De uitvoering is voltooid.'};
 root.append(el('p',cancelled?'Deze eerdere uitvoering is op verzoek gestopt na de workerupdate. Start de sprint opnieuw om een nieuw plan te maken.':waiting?'Er is momenteel geen actieve worker voor deze stap. De worker kan nog starten of het contact kan zijn verbroken; controleer het workerlog als dit aanhoudt.':descriptions[run.state]||'',run.state==='failed'&&!cancelled?'dialog-error':'muted'));
 if(run.state==='failed'&&run.payload.recoveryReason==='worker_lease_expired')root.append(el('p','De worker verloor contact tijdens de uitvoering. De uitkomst kan onzeker zijn; controleer de server en reacties voordat je opnieuw start.','sprint-run-warning'));
 if(run.state==='failed'&&run.payload.recoveryReason==='dataset_restored')root.append(el('p','De uitvoering is onderbroken omdat een gegevensherstel plaatsvond. Controleer de sprint voordat je opnieuw start.','sprint-run-warning'));
 if(run.state==='done'&&Number.isInteger(run.payload.releaseVersionCode))root.append(el('p','APK-versie '+run.payload.releaseVersionCode+' is gepubliceerd. Open op de Gemini Pocket Office en kies ‘App bijwerken’ om te controleren en installeren.','sprint-run-release'));
 if(run.state==='failed'&&run.payload.buildCommit)root.append(el('p','Er is een build gemaakt, maar de publicatie is niet bevestigd. Controleer de server voordat je opnieuw start.','sprint-run-warning'));
 if(run.payload.plan?.text){const section=el('section',undefined,'sprint-run-plan');section.append(el('h3',['planning','awaiting_answers'].includes(run.state)?'Vorige versie van het plan':'Plan'),el('div',run.payload.plan.text,'sprint-run-prose'));if(run.payload.plan.baseCommit)section.append(el('p','Bronversie: '+run.payload.plan.baseCommit.slice(0,12),'muted'));if(run.state==='awaiting_approval'){
  const approve=button('Plan goedkeuren',()=>sprintRunSubmit('feedback/runs/'+encodeURIComponent(run.id)+'/approve',{opId:crypto.randomUUID(),revision:run.revision,planHash:run.payload.planHash}),'primary');approve.disabled=!!pending;section.append(approve);
  const change=button('Aanpassing vragen',()=>{form.hidden=!form.hidden;if(!form.hidden)input.focus()});change.disabled=!!pending;section.append(change);
  const form=el('form',undefined,'sprint-run-reply');form.hidden=true;const label=el('label','Wat wil je aan het plan veranderen?'),input=el('textarea');input.id=crypto.randomUUID();label.htmlFor=input.id;input.className='sprint-run-input';input.rows=3;input.required=true;form.append(label,input);
  const items=run.payload.items||[];let target;if(items.length>1){const itemLabel=el('label','Bij welke feedback hoort je verzoek?');target=el('select');target.required=true;const blank=el('option','Kies een feedbackitem');blank.value='';target.append(blank);const records=new Map(live('feedback').map(r=>[r.id,r]));for(const item of items){const option=el('option',(records.get(item.id)?.payload.text||'Feedback '+item.id).split('\n')[0]);option.value=item.id;target.append(option)}itemLabel.append(target);form.append(itemLabel)}
  const send=el('button','Aanpassing versturen','primary');send.type='submit';send.disabled=!!pending||!items.length;form.append(send);form.onsubmit=async e=>{e.preventDefault();send.disabled=true;try{const id=target?target.value:items[0].id;await sprintRunSubmit('feedback/runs/'+encodeURIComponent(run.id)+'/items/'+encodeURIComponent(id)+'/comments',{id:crypto.randomUUID(),body:{text:input.value}})}catch{}finally{send.disabled=false}};section.append(form);
 }root.append(section)}
 if(['failed','done'].includes(run.state)){
  const start=button('Nieuwe uitvoering starten',()=>sprintRunSubmit('feedback/sprints/'+encodeURIComponent(view.sprint.id)+'/start-items',{id:crypto.randomUUID(),opId:crypto.randomUUID(),planningRevision:view.revision}),'primary');start.disabled=!!pending||view.sprint.archived||!view.sprint.items.length;root.append(start);
 }
 const title=el('h3','Feedback en reacties');root.append(title);
 const records=new Map(live('feedback').map(r=>[r.id,r]));
 for(const item of run.payload.items){
  const details=el('details',undefined,'sprint-run-item'),summary=el('summary',(records.get(item.id)?.payload.text||'Feedback '+item.id).split('\n')[0]);details.dataset.feedback=item.id;details.open=!!view.openItems?.has(item.id);details.append(summary);
  const list=view.comments.get(item.id)||[],answers=new Set(list.filter(c=>c.body.answerTo).map(c=>c.body.answerTo.commentId+'\0'+c.body.answerTo.questionId));
  for(const comment of list){const card=el('article',undefined,'sprint-run-comment'),heading=el('div',undefined,'sprint-run-comment-heading');heading.append(el('strong',comment.body.kind==='progress'?'Agent · voortgang':comment.author==='agent'?'Agent':'Jij'));if(comment.createdAt){const date=new Date(comment.createdAt);if(!Number.isNaN(date.getTime())){const time=el('time',new Intl.DateTimeFormat('nl-NL',{dateStyle:'short',timeStyle:'short'}).format(date));time.dateTime=comment.createdAt;heading.append(time)}}card.append(heading,el('p',comment.body.text,'sprint-run-prose'));
   for(const question of comment.body.questions||[]){const key=comment.id+'\0'+question.id;if(answers.has(key))continue;const form=el('form',undefined,'sprint-run-question'),label=el('label',question.prompt),id=crypto.randomUUID();let input;
    label.htmlFor=id;if(question.type==='choice'){input=el('select');const empty=el('option','Kies een antwoord');empty.value='';input.append(empty);for(const option of question.options){const o=el('option',option);o.value=option;input.append(o)}}else{input=el('textarea');input.rows=2;input.className='sprint-run-input'}input.id=id;input.required=true;
    const submit=el('button','Antwoord versturen','primary');submit.type='submit';submit.disabled=!!pending;form.append(label,input,submit);form.onsubmit=async e=>{e.preventDefault();submit.disabled=true;try{await sprintRunSubmit('feedback/runs/'+encodeURIComponent(run.id)+'/items/'+encodeURIComponent(item.id)+'/answers',{id:crypto.randomUUID(),questionCommentId:comment.id,questionId:question.id,value:input.value})}catch{}finally{submit.disabled=false}};card.append(form);
   }details.append(card)
  }
  const form=el('form',undefined,'sprint-run-reply'),input=el('textarea');input.className='sprint-run-input';input.rows=2;input.required=true;input.setAttribute('aria-label','Reactie op '+summary.textContent);input.placeholder='Voeg toelichting toe…';const send=el('button','Reactie plaatsen');send.type='submit';send.disabled=!!pending;form.append(input,send);form.onsubmit=async e=>{e.preventDefault();send.disabled=true;try{await sprintRunSubmit('feedback/runs/'+encodeURIComponent(run.id)+'/items/'+encodeURIComponent(item.id)+'/comments',{id:crypto.randomUUID(),body:{text:input.value}})}catch{}finally{send.disabled=false}};details.append(form);if(list.some(c=>(c.body.questions||[]).some(q=>!answers.has(c.id+'\0'+q.id)))||(['planning','building','publishing'].includes(run.state)&&list.some(c=>c.body.kind==='progress')))details.open=true;root.append(details);
 }
}
