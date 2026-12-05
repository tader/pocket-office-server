const assert=require('node:assert/strict'),m=require('../web/feedback-model.js');
assert.equal(m.nextSprintName({sprints:[{name:'A',number:'4'},{name:'3',archived:true}]}),'5');
assert.equal(m.nextSprintName({sprints:[{name:'9007199254740992'}]}),'9007199254740993');
const p={inbox:[],sprints:[{id:'s1',name:'One',items:['a','b']},{id:'s2',name:'Two',items:['c']}],backlog:['new','d','e']};
const before=JSON.stringify(p);assert.deepEqual(m.move(p,'new','s1','b').sprints[0].items,['a','new','b']);assert.equal(JSON.stringify(p),before);
assert.deepEqual(m.move(p,'b','s1','a').sprints[0].items,['b','a']);assert.deepEqual(m.move(p,'a','backlog','new').backlog,['a','new','d','e']);
let n=m.resize(p,'s1',3);assert.deepEqual(n.sprints[0].items,['a','b','c']);assert.deepEqual(n.sprints[1].items,[]);n=m.resize(n,'s1',1);assert.deepEqual(n.sprints[1].items,['b','c']);assert.deepEqual(n.backlog,['new','d','e']);
n=m.resize(p,'s2',3);assert.deepEqual(n.sprints[1].items,['c','new','d']);assert.deepEqual(n.backlog,['e']);n=m.resize(n,'s2',0);assert.deepEqual(n.backlog,['c','new','d','e']);
assert.deepEqual(m.removeSprint(p,'s1').sprints[0].items,['a','b','c']);assert.deepEqual(m.removeSprint(p,'s2').backlog,['c','new','d','e']);assert.throws(()=>m.resize(p,'s1',7));const across=m.resize(p,'s1',4);assert.deepEqual(across.sprints[0].items,['a','b','c','new']);assert.deepEqual(across.sprints[1].items,[]);assert.deepEqual(across.backlog,['d','e']);const empty={inbox:[],sprints:[{id:'x',items:[]},{id:'y',items:[]}],backlog:['one','two']};assert.deepEqual(m.resize(empty,'x',1).sprints[0].items,['one']);
assert.deepEqual(m.move(p,'a','s1','a'),p);console.log('PASS: priority, cross-section moves, sprint boundaries both directions, multiple sprints, safe deletion, immutable input');
// Archived work is neither draggable nor consumed by sprint boundaries.
{
 const m=require('../web/feedback-model.js');const archive={id:'old',name:'Old',items:['archived'],archived:true,archivedAt:'2026-11-04T12:00:00Z'};
 const p={inbox:[],sprints:[{id:'first',name:'First',items:['a']},archive,{id:'last',name:'Last',items:['b']}],backlog:['c']};
 assert.deepEqual(m.sections(p).map(s=>s.id),['first','last','backlog']);assert.throws(()=>m.move(p,'archived','backlog'));assert.throws(()=>m.move(p,'a','old'));assert.throws(()=>m.removeSprint(p,'old'));
 assert.deepEqual(m.resize(p,'first',3).sprints[1],archive);assert.deepEqual(m.removeSprint(p,'first').sprints[1].items,['a','b']);
}
