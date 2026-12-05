 'use strict';
let webFeedbackDraft=null,feedbackSending=false,feedbackDraftOpening=false;
let feedbackDraftWrites=Promise.resolve();
const feedbackDraftKey=()=> 'feedback-capture-v1:'+location.pathname+':'+(state.user||'session');
function feedbackBlobStore(mode,work){return new Promise((resolve,reject)=>{const open=indexedDB.open('pocket-feedback-drafts',1);open.onupgradeneeded=()=>open.result.createObjectStore('drafts');open.onerror=()=>reject(open.error);open.onsuccess=()=>{const db=open.result,tx=db.transaction('drafts',mode);let result;try{result=work(tx.objectStore('drafts'))}catch(e){db.close();reject(e);return}tx.oncomplete=()=>{resolve(result?.result);db.close()};tx.onerror=tx.onabort=()=>{reject(tx.error||result?.error||Error('Concept niet opgeslagen'));db.close()}}})}
function saveWebFeedbackDraft(){
 if(!webFeedbackDraft)return Promise.resolve();const draft=webFeedbackDraft;
 draft.payload.text=$('#feedback-text').value;draft.selection=[$('#feedback-text').selectionStart,$('#feedback-text').selectionEnd];
 const data={record:draft.record,payload:draft.payload,selection:draft.selection,operation:draft.operation};
 // Text/cursor/operation are synchronous; blobs have a serialized durable write before submission.
 localStorage.setItem(feedbackDraftKey(),JSON.stringify(data));
 const images=structuredClone(draft.images?.snapshot()||draft.savedImages||[]),key=feedbackDraftKey();
 const write=feedbackDraftWrites.catch(()=>{}).then(async()=>{
  // WebKit can reject Blob/File preparation in IndexedDB. Store owned binary
  // buffers, then recreate Blobs on recovery; no sandbox-backed File survives.
  const stored=await Promise.all(images.map(async item=>{if(!item.file)return item;const {file,...rest}=item;return {...rest,draftBinary:1,bytes:await file.arrayBuffer(),mime:file.type}}));
  return feedbackBlobStore('readwrite',store=>store.put(stored,key));
 });
 feedbackDraftWrites=write;return write;
}
async function clearWebFeedbackDraft(){const key=feedbackDraftKey();await feedbackDraftWrites.catch(()=>{});await feedbackBlobStore('readwrite',store=>store.delete(key));localStorage.removeItem(key)}
async function composeFeedback(){
 const d=$('#feedback-compose');if(d.open){$('#feedback-text').focus();return}if(feedbackDraftOpening)return;feedbackDraftOpening=true;
 try{
 if(!webFeedbackDraft){const saved=localStorage.getItem(feedbackDraftKey());if(saved){
  const recovery=el('dialog'),title=el('h2','Niet-ingediend feedbackconcept'),message=el('p','Hervatten dient niets automatisch in. Verwijderen wist alleen dit lokale concept; een eerder verzonden verzoek kan al verwerkt zijn.');
  const choice=await new Promise(resolve=>{recovery.append(title,message,button('Concept hervatten',()=>{recovery.close();resolve('resume')}),button('Concept verwijderen',()=>{recovery.close();resolve('discard')}),button('Sluiten',()=>{recovery.close();resolve('cancel')}));recovery.addEventListener('cancel',()=>resolve('cancel'),{once:true});document.body.append(recovery);recovery.showModal()});recovery.remove();
  if(choice==='cancel')return;if(choice==='discard'){await clearWebFeedbackDraft();return}
  const restored=JSON.parse(saved);const images=await feedbackBlobStore('readonly',store=>store.get(feedbackDraftKey()))||[];restored.savedImages=images.map(item=>{if(item.draftBinary!==1)return item;const {bytes,draftBinary,...rest}=item;return {...rest,file:new Blob([bytes],{type:item.mime})}});webFeedbackDraft=restored;
 }}
 if(!webFeedbackDraft){
  const focus=document.activeElement,dialogs=[...document.querySelectorAll('dialog[open]')];
  const context={app:'Web · '+labels[page],source:'web',capturedAt:new Date().toISOString(),host:{page,pageTitle:labels[page],dialog:dialogs.map(d=>({id:d.id,title:d.querySelector('h2')?.textContent||''})),document:viewedDocument?{...viewedDocument}:null,focus:focus?{tag:focus.tagName,label:focus.getAttribute('aria-label')||focus.labels?.[0]?.textContent||(focus.tagName==='BUTTON'?focus.textContent:'')}:null,viewport:{width:innerWidth,height:innerHeight},language:document.documentElement.lang}};
  webFeedbackDraft={record:newRecord('feedback'),payload:{text:'',status:'open',context,image:''}};
 }
 $('#feedback-text').value=webFeedbackDraft.payload.text||'';
 if(!webFeedbackDraft.images){const wrap=el('div');$('#feedback-form').insertBefore(wrap,$('#feedback-form footer'));webFeedbackDraft.imageWrap=wrap;webFeedbackDraft.images=imageEditor(wrap,webFeedbackDraft.record,()=>saveWebFeedbackDraft(),webFeedbackDraft.savedImages||[])}
 $('#feedback-context').textContent=JSON.stringify(webFeedbackDraft.payload.context,null,2);$('#feedback-error').textContent='';
 for(const control of $('#feedback-form').querySelectorAll('input,textarea,section button'))control.disabled=!!webFeedbackDraft.operation;
 d.showModal();$('#feedback-text').focus();const selection=webFeedbackDraft.selection||[0,0];$('#feedback-text').setSelectionRange(...selection);await saveWebFeedbackDraft();
 }catch(e){$('#feedback-error').textContent=e.message;notice('Feedbackconcept herstellen/bewaren mislukt: '+e.message,true)}finally{feedbackDraftOpening=false}
}
$('#submit-feedback').onclick=composeFeedback;
function persistFeedbackField(){if(!webFeedbackDraft||feedbackSending)return;try{saveWebFeedbackDraft().catch(e=>{$('#feedback-error').textContent='Concept niet duurzaam bewaard: '+e.message})}catch(e){$('#feedback-error').textContent='Concept niet duurzaam bewaard: '+e.message}}
$('#feedback-text').addEventListener('input',persistFeedbackField);$('#feedback-text').addEventListener('select',persistFeedbackField);$('#feedback-text').addEventListener('keyup',persistFeedbackField);
$('#feedback-cancel').onclick=()=>{if(!feedbackSending){persistFeedbackField();$('#feedback-compose').close()}};$('#feedback-compose').addEventListener('cancel',e=>{if(feedbackSending)e.preventDefault();else persistFeedbackField()});
$('#feedback-form').onsubmit=async e=>{
 e.preventDefault();if(feedbackSending||!webFeedbackDraft)return;
 const text=$('#feedback-text').value.trim();if(!text)return;
 feedbackSending=true;$('#feedback-send').disabled=true;const draft=webFeedbackDraft;
 try{
  const replay=!!draft.operation;
  if(!draft.operation){draft.payload.text=text;draft.payload.attachments=await draft.images();draft.operation={id:draft.record.id,kind:'feedback',revision:0,payload:structuredClone(draft.payload),opId:crypto.randomUUID()}}
  // Freeze and persist the exact operation before a possibly ambiguous network attempt.
  for(const control of $('#feedback-form').querySelectorAll('input,textarea,section button'))control.disabled=true;
  await saveWebFeedbackDraft();
  // Retry blobs as well: the server may have expired unreferenced uploads after a lost attempt.
  if(replay)await draft.images();
  const r=await api('entities',draft.operation);if(r.receipts.length!==1||r.receipts[0].opId!==draft.operation.opId||r.receipts[0].status!=='accepted')throw Error('Feedbackantwoord niet geaccepteerd; exact verzoek blijft bewaard.');
  await clearWebFeedbackDraft();draft.imageWrap.remove();webFeedbackDraft=null;$('#feedback-text').value='';$('#feedback-text').disabled=false;$('#feedback-compose').close();notice('Feedback ingediend');if(page==='feedback'&&!$('#editor').open)await load();
 }catch(e){$('#feedback-error').textContent=e.message}
 finally{feedbackSending=false;$('#feedback-send').disabled=false}
};
document.addEventListener('keydown',e=>{
 if(e.ctrlKey&&e.altKey&&e.code==='KeyF'){
  e.preventDefault();e.stopImmediatePropagation();if(!e.repeat)composeFeedback();return;
 }
 if(e.ctrlKey&&e.key==='Enter'){
  const feedback=$('#feedback-compose'),confirmation=$('#confirmation'),editor=$('#editor');
  if(feedback.open){e.preventDefault();e.stopImmediatePropagation();if(!e.repeat&&!feedbackSending)$('#feedback-form').requestSubmit()}
  else if(confirmation.open){e.preventDefault();if(!e.repeat)$('#confirm-yes').click()}
  else if(editor.open){e.preventDefault();if(!e.repeat&&!$('#editor-form button[type=submit]').disabled)$('#editor-form').requestSubmit()}
 }
},true);
function imageEditor(root,record,onChange=()=>{},saved=[]){
 const items=(saved.length?saved:(record.payload.attachments||[])).map(x=>({...x,preview:undefined})),box=el('section'),list=el('div'),input=el('input');input.type='file';input.multiple=true;input.accept='image/png,image/jpeg,image/webp';input.setAttribute('aria-label','Afbeeldingen toevoegen');box.append(el('h3','Afbeeldingen'),el('p','PNG, JPEG of WebP · maximaal 3 MiB per afbeelding, 10 bijlagen. Ook plakken of slepen.','muted'),input,list);root.append(box);
 function draw(){list.replaceChildren();for(const item of items){const row=el('div'),img=el('img');img.className='screenshot';img.alt=item.name;img.src=item.file?(item.preview||(item.preview=URL.createObjectURL(item.file))):'/admin/feedback/'+encodeURIComponent(record.id)+'/images/'+item.id;row.append(el('p',item.name),img,button('Afbeelding verwijderen',()=>{if(item.preview)URL.revokeObjectURL(item.preview);items.splice(items.indexOf(item),1);draw();return onChange()}));list.append(row)}}
 let reading=Promise.resolve(),readError=null;
 function add(files){const selected=[...files];reading=reading.then(async()=>{readError=null;input.disabled=true;try{for(const file of selected){if(!['image/png','image/jpeg','image/webp'].includes(file.type)||file.size>3*1024*1024||items.length>=10)throw Error('Gebruik maximaal 10 PNG/JPEG/WebP-afbeeldingen van elk maximaal 3 MiB.');
 // Safari grants temporary access to files selected from another application's container.
 // Own the bytes before resetting the picker; never submit a sandbox-backed File later.
 const bytes=await new Promise((resolve,reject)=>{const reader=new FileReader();reader.onload=()=>resolve(reader.result);reader.onerror=()=>reject(reader.error||Error("Bestand niet leesbaar"));reader.readAsArrayBuffer(file)});const owned=new Blob([bytes],{type:file.type});items.push({id:crypto.randomUUID(),name:file.name||'Geplakte afbeelding',file:owned});
 }}catch(e){readError=Error('Afbeelding kon niet worden ingelezen. Bewaar de afbeelding uit Notes eerst in Downloads of op het bureaublad en kies die kopie, of kopieer de afbeelding en plak met Cmd+V. '+e.message);notice(readError.message,true)}finally{input.value='';input.disabled=false;if(!readError){const warning=root.closest('dialog')?.querySelector('[data-notice]');if(warning?.textContent.startsWith('Afbeelding kon niet'))warning.remove();notice('')}draw();await onChange()}});}
 input.onchange=()=>add(input.files);box.ondragover=e=>e.preventDefault();box.ondrop=e=>{e.preventDefault();add(e.dataTransfer.files)};

 (root.closest('form')||root).onpaste=e=>{const files=[...e.clipboardData.files].filter(f=>f.type.startsWith('image/'));if(files.length){e.preventDefault();add(files)}};draw();
 const collect=async()=>{await reading;if(readError)throw readError;const result=[];for(const item of items){if(item.file){const r=await fetch('/admin/feedback/'+encodeURIComponent(record.id)+'/images/'+item.id+'?name='+encodeURIComponent(item.name),{method:'POST',headers:{'Content-Type':item.file.type,'X-Gemini-Request':'1'},body:await item.file.arrayBuffer()});if(!r.ok)throw Error(await r.text());item.uploaded=await r.json()}result.push(item.uploaded||{id:item.id,name:item.name,mime:item.mime,size:item.size})}return result};
 collect.snapshot=()=>items.map(({preview,...item})=>({...item}));return collect;
}
