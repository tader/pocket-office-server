/* Pure ordered-list operations shared by the UI and interaction tests. */
(function(root){
 'use strict';
 const clone=p=>JSON.parse(JSON.stringify(p));
 function nextSprintName(p){const names=new Set(p.sprints.map(s=>s.name.toLowerCase()));let max=0n;for(const name of [...names,...p.sprints.map(s=>s.number||'')])if(/^[1-9]\d*$/.test(name)){const n=BigInt(name);if(n>max)max=n}let next=max+1n;if(String(next).length>100)next=1n;while(names.has(String(next)))next++;return String(next)}
 function sections(p){return [...p.sprints.filter(s=>!s.archived).map(s=>({...s})),{id:'backlog',name:'Backlog',items:p.backlog}]}
 function section(p,id){const s=sections(p).find(s=>s.id===id);if(!s)throw Error('Sectie bestaat niet meer');return s}
 function move(p,id,destination,before=null){if(p.sprints.some(s=>s.archived&&s.items.includes(id)))throw Error("Heropen eerst de sprint");const n=clone(p),target=section(n,destination);if(before===id)return n;for(const s of sections(n)){const i=s.items.indexOf(id);if(i>=0)s.items.splice(i,1)}const at=before===null?target.items.length:target.items.indexOf(before);if(at<0)throw Error('Doelitem bestaat niet meer');target.items.splice(at,0,id);return n}
 function boundary(p,id){const active=p.sprints.filter(s=>!s.archived),i=active.findIndex(s=>s.id===id);if(i<0)throw Error('Sprint bestaat niet meer');const sections=[...active.slice(i),{id:'backlog',name:'Backlog',items:p.backlog}];return {current:sections[0],next:sections[1],sections,items:sections.flatMap(s=>s.items)}}
 function resize(p,id,count){const n=clone(p),b=boundary(n,id),all=b.items;if(!Number.isInteger(count)||count<0||count>all.length)throw Error('Ongeldig aantal sprintitems');let oldEnd=b.current.items.length,from=count;b.current.items.splice(0,b.current.items.length,...all.slice(0,count));for(const s of b.sections.slice(1)){oldEnd+=s.items.length;const until=Math.max(from,oldEnd);s.items.splice(0,s.items.length,...all.slice(from,until));from=until}return n}
 function removeSprint(p,id){const n=clone(p),i=n.sprints.findIndex(s=>s.id===id);if(i<0)throw Error('Sprint bestaat niet meer');if(n.sprints[i].archived)throw Error('Heropen eerst de sprint');const [s]=n.sprints.splice(i,1),next=n.sprints.slice(i).find(s=>!s.archived)?.items||n.backlog;next.unshift(...s.items);return n}
 const api={clone,sections,section,move,boundary,resize,removeSprint,nextSprintName};if(typeof module!=='undefined'&&module.exports)module.exports=api;else root.FeedbackModel=api;
})(typeof globalThis==='undefined'?this:globalThis);
