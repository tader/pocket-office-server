'use strict';
let viewedDocument=null;
function fontFamily(value){return ({serif:'Georgia, serif','sans-serif':'Arial, sans-serif',monospace:'monospace'})[value]||'Georgia, serif'}
function inlineFormat(node,styles){
 let mask=0,under=false,off=false;
 for(const s of styles){switch(s.type||'style'){
 case 'style':mask|=Number(s.style)||0;break;
 case 'underline':under=true;break;case 'underlineOff':off=true;break;
 case 'font':node.style.fontFamily=fontFamily(s.family);break;
 case 'size':node.style.fontSize=Math.max(6,Math.min(72,Number(s.size)||14))+'px';break;
 }}
 if(mask&1)node.style.fontWeight='bold';if(mask&2)node.style.fontStyle='italic';if(under&&!off)node.style.textDecoration='underline';
}
function richPreview(record){
 const wrap=el('div',undefined,'document-preview'),body=record.payload.body||record.payload;
 if(record.kind==='sheet'){
  wrap.classList.add('sheet-preview');wrap.append(el('p','Opgeslagen celinhoud en formules; formules worden hier niet opnieuw berekend.','muted'));
  const table=el('table'),cells=body.cells||{},formats=body.formats||{},keys=[...new Set([...Object.keys(cells),...Object.keys(formats)])].filter(k=>/^[A-Z][1-9]\d*$/.test(k));
  const maxRow=keys.reduce((n,k)=>Math.max(n,Math.min(500,Number(k.slice(1)))),8),maxCol=keys.reduce((n,k)=>Math.max(n,k.charCodeAt(0)-65),5);
  if(keys.some(k=>Number(k.slice(1))>500))wrap.append(el('p','Preview beperkt tot de eerste 500 rijen. De volledige inhoud blijft in de versie bewaard.','hint'));
  const head=el('tr');head.append(el('th',''));for(let c=0;c<=maxCol;c++)head.append(el('th',String.fromCharCode(65+c)));table.append(head);
  for(let r=1;r<=maxRow;r++){const row=el('tr');row.append(el('th',r));for(let c=0;c<=maxCol;c++){
   const key=String.fromCharCode(65+c)+r,td=el('td',String(cells[key]??'')),f=formats[key]||{};
   inlineFormat(td,[{type:'style',style:(f.bold?1:0)|(f.italic?2:0)},...(f.underline?[{type:'underline'}]:[]),{type:'font',family:f.font||'sans-serif'},{type:'size',size:f.size||12}]);
   if(['left','center','right'].includes(f.align))td.style.textAlign=f.align;
   else if(cells[key]!==undefined&&String(cells[key]).trim()!==''&&Number.isFinite(Number(cells[key])))td.style.textAlign='right';
   if(Number.isInteger(f.fill))td.style.backgroundColor='#'+(f.fill>>>0).toString(16).padStart(8,'0').slice(-6);
   if(f.border)td.classList.add('cell-border');row.append(td);
  }table.append(row)}wrap.append(table);return wrap;
 }
 wrap.classList.add('word-preview');
 const text=String(body.text||''),styles=(Array.isArray(body.styles)?body.styles:[]).filter(s=>Number.isInteger(s.start)&&Number.isInteger(s.end)&&s.start>=0&&s.end>s.start&&s.end<=text.length);
 let offset=0;
 for(const line of text.split('\n')){
  const end=offset+line.length,p=el('p'),paragraph=styles.filter(s=>s.start<=offset&&s.end>offset);
  for(const s of paragraph){if(s.type==='alignment')p.style.textAlign=({ALIGN_NORMAL:'left',ALIGN_CENTER:'center',ALIGN_OPPOSITE:'right'})[s.value]||'left';if(s.type==='bullet')p.classList.add('bullet');if(s.type==='border')p.classList.add('paragraph-border');if(s.type==='paragraphStyle'&&['1','2'].includes(String(s.value))){p.setAttribute('role','heading');p.setAttribute('aria-level',s.value)}}
  const active=styles.filter(s=>s.start<end&&s.end>offset),bounds=[...new Set([offset,end,...active.flatMap(s=>[Math.max(offset,s.start),Math.min(end,s.end)])])].sort((a,b)=>a-b);
  for(let i=0;i<bounds.length-1;i++){const a=bounds[i],b=bounds[i+1],span=el('span',text.slice(a,b));inlineFormat(span,active.filter(s=>s.start<=a&&s.end>=b));p.append(span)}
  if(!line)p.append(el('br'));wrap.append(p);offset=end+1;
 }
 return wrap;
}
function diffLines(before,after){
 const a=before.split('\n'),b=after.split('\n');let prefix=0,suffix=0;
 while(prefix<a.length&&prefix<b.length&&a[prefix]===b[prefix])prefix++;
 while(suffix<a.length-prefix&&suffix<b.length-prefix&&a[a.length-1-suffix]===b[b.length-1-suffix])suffix++;
 const x=a.slice(prefix,a.length-suffix),y=b.slice(prefix,b.length-suffix),rows=[];
 for(const line of a.slice(Math.max(0,prefix-3),prefix))rows.push(['same',line]);
 // Bounded LCS keeps large document comparisons responsive.
 if(x.length*y.length<=250000){const dp=Array.from({length:x.length+1},()=>new Uint32Array(y.length+1));for(let i=x.length-1;i>=0;i--)for(let j=y.length-1;j>=0;j--)dp[i][j]=x[i]===y[j]?1+dp[i+1][j+1]:Math.max(dp[i+1][j],dp[i][j+1]);let i=0,j=0;while(i<x.length||j<y.length){if(i<x.length&&j<y.length&&x[i]===y[j]){rows.push(['same',x[i]]);i++;j++}else if(j>=y.length||(i<x.length&&dp[i+1][j]>=dp[i][j+1]))rows.push(['removed',x[i++]]);else rows.push(['added',y[j++]])}}
 else{for(const line of x)rows.push(['removed',line]);for(const line of y)rows.push(['added',line])}
 for(const line of a.slice(a.length-suffix,a.length-suffix+3))rows.push(['same',line]);return rows;
}
function propertyLabel(key,payload){
 const names={title:'Naam',text:'Tekst',style:'Letterstijl',start:'Beginpositie',end:'Eindpositie',type:'Soort opmaak',family:'Lettertype',size:'Lettergrootte',value:'Instelling',bold:'Vet',italic:'Cursief',underline:'Onderstrepen',align:'Uitlijning',font:'Lettertype',fill:'Achtergrondkleur',border:'Rand'};
 const style=key.match(/^(?:body\.)?styles\.(\d+)\.(.*)$/),cell=key.match(/^(?:body\.)?(cells|formats)\.([A-Z]+\d+)(?:\.(.*))?$/);
 if(style)return 'Tekstopmaak '+(Number(style[1])+1)+' · '+(names[style[2]]||style[2]);
 if(cell)return cell[2]+' · '+(cell[1]==='cells'?'Celinhoud':names[cell[3]]||cell[3]||'Opmaak');
 return names[key]||key.replace(/^body\./,'');
}
function propertyValue(key,value){
 if(value===undefined)return '(ontbreekt)';
 let v;try{v=JSON.parse(value)}catch{v=value}
 if(/styles\.\d+\.style$/.test(key)){return (['Normaal','Vet','Cursief','Vet en cursief'])[v]||String(v)}
 if(v===true)return 'Ja';if(v===false)return 'Nee';
 return typeof v==='string'?v:JSON.stringify(v);
}
function difference(oldRecord,newRecord){
 const root=el('section',undefined,'diff'),a=oldRecord.payload,b=newRecord.payload,ab=a.body||a,bb=b.body||b;
 root.append(el('h3','Verschillen: versie '+oldRecord.revision+' → '+newRecord.revision),el('p','− verwijderd · + toegevoegd. Opmaak en overige eigenschappen staan apart.','muted'));
 if(oldRecord.kind==='word'&&ab.text!==bb.text){const pre=el('pre',undefined,'text-diff');for(const [kind,line]of diffLines(String(ab.text||''),String(bb.text||'')))pre.append(el('div',(kind==='added'?'+ ':kind==='removed'?'− ':'  ')+line,kind));root.append(pre)}
 function flatten(v,path='',result={}){if(v&&typeof v==='object'&&Object.keys(v).length){for(const k of Object.keys(v).sort())flatten(v[k],path?path+'.'+k:k,result)}else result[path]=JSON.stringify(v);return result}
 const left=flatten(a),right=flatten(b),rows=el('div',undefined,'property-diff');let changed=0;
 for(const key of [...new Set([...Object.keys(left),...Object.keys(right)])].sort()){
  if(oldRecord.kind==='word'&&(key==='body.text'||key==='text'))continue;
  if(left[key]!==right[key]){changed++;const row=el('div');row.append(el('strong',propertyLabel(key,a)),el('pre','− '+propertyValue(key,left[key]),'removed'),el('pre','+ '+propertyValue(key,right[key]),'added'));rows.append(row)}
 }
 if(oldRecord.deleted!==newRecord.deleted){changed++;rows.append(el('p',newRecord.deleted?'Bestand verwijderd':'Bestand hersteld'))}
 if(changed)root.append(rows);else if(ab.text===bb.text)root.append(el('p','Geen inhoudelijke of opmaakverschillen.'));
 return root;
}
async function documentViewer(record){
 const id=record.id,current=await api('entity/'+encodeURIComponent(id));let allRevisions=false;let history=await api('document/'+encodeURIComponent(id)+'/versions?view=checkpoints'),versions=history.versions;
 const dialog=$('#document-reader'),root=$('#document-content');root.replaceChildren();$('#document-title').textContent=current.payload.title||'Zonder titel';viewedDocument={id,revision:current.revision};
 const controls=el('div',undefined,'toolbar'),selection=select(controls,'Versie',[],''),against=select(controls,'Vergelijken met',[],''),more=button('Oudere versies laden',async()=>{history=await api('document/'+encodeURIComponent(id)+'/versions?'+(allRevisions?'':'view=checkpoints&')+'before='+versions.at(-1).revision);versions.push(...history.versions);options();more.hidden=!history.hasMore}),restore=button('Deze versie herstellen',async()=>{
  const archived=await getVersion(Number(selection.value));
  if(!await confirmAction('Versie '+archived.revision+' herstellen?','Dit maakt een nieuwe versie. De huidige inhoud en alle oudere versies blijven bewaard.','Herstellen'))return;
  const r=await api('document/'+encodeURIComponent(id)+'/restore',{version:archived.revision,revision:current.revision,opId:crypto.randomUUID()});
  if(r.receipts.some(r=>r.status!=='accepted'))throw Error('Het document is ondertussen gewijzigd. Sluit de preview en open opnieuw om te vergelijken.');
  dialog.close();await load();await documentViewer(await api('entity/'+encodeURIComponent(id)));notice('Versie hersteld; de wijziging wordt met de Gemini gesynchroniseerd.');
 },'primary');
 function options(){for(const input of [selection,against]){const selected=input.value;input.replaceChildren();if(input===against){const o=el('option','Niet vergelijken');o.value='';input.append(o)}for(const v of versions){const o=el('option',(v.reason==='current'?'Actueel · ':v.reason==='save'?'Bewaarmoment · ':v.reason==='periodic'?'Automatisch · ':v.reason==='restore'?'Hersteld · ':'')+'v'+v.revision+(v.deleted?' · verwijderd':'')+(v.createdAt?' · '+new Date(v.createdAt).toLocaleString('nl-NL'):' · datum onbekend'));o.value=v.revision;input.append(o)}input.value=selected|| (input===selection?String(current.revision):'')}}
 options();more.hidden=!history.hasMore;const mode=button('Alle revisies',async()=>{allRevisions=!allRevisions;history=await api('document/'+encodeURIComponent(id)+'/versions'+(allRevisions?'':'?view=checkpoints'));versions=history.versions;mode.textContent=allRevisions?'Herstelmomenten':'Alle revisies';options();more.hidden=!history.hasMore;await draw()});controls.append(mode,more,restore);const display=el('div');root.append(el('p','Alle versies blijven bewaard. Herstellen maakt een nieuwe, synchroniseerbare versie. Oudere wijzigingen hebben mogelijk geen tijdstip.','hint'),controls,display);
 const cache=new Map();async function getVersion(rev){if(!cache.has(rev))cache.set(rev,await api('document/'+encodeURIComponent(id)+'/versions/'+rev));return cache.get(rev)}
 let generation=0;async function draw(){const gen=++generation;restore.disabled=true;const v=await getVersion(Number(selection.value)),other=against.value?await getVersion(Number(against.value)):null;if(gen!==generation)return;viewedDocument={id,revision:v.revision};restore.disabled=v.deleted||v.revision===current.revision;display.replaceChildren();if(v.deleted)display.append(el('p','Deze versie markeert de verwijdering. Kies een eerdere versie om te herstellen.','hint'));if(other){display.append(difference(v,other));const previews=el('div',undefined,'compare-previews');for(const item of [v,other]){const panel=el('section');panel.append(el('h3','v'+item.revision+' · '+(item.payload.title||'Zonder titel')),richPreview(item));previews.append(panel)}display.append(previews)}else display.append(richPreview(v))}
 selection.onchange=against.onchange=()=>draw().catch(e=>notice(e.message,true));await draw();dialog.showModal();
}
$('#close-document').onclick=()=>$('#document-reader').close();$('#document-reader').addEventListener('close',()=>{viewedDocument=null});
function confirmAction(title,message,label){return new Promise(resolve=>{const d=$('#confirmation');$('#confirmation-title').textContent=title;$('#confirmation-message').textContent=message;$('#confirm-yes').textContent=label+' (Ctrl+Enter)';d.returnValue='';d.addEventListener('close',()=>resolve(d.returnValue==='yes'),{once:true});d.showModal();$('#confirm-no').focus()})}
$('#confirm-no').onclick=()=>$('#confirmation').close('no');$('#confirm-yes').onclick=()=>$('#confirmation').close('yes');
