// Synthetic browser regression; no live data or provider calls.
const {chromium}=require(process.env.PLAYWRIGHT_MODULE||'/tmp/gemini-web-test/node_modules/playwright');
const http=require('node:http'),fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const web=path.resolve('server/web');let entities=[{id:'calendar-source:fixture',kind:'calendar-source',payload:{sourceId:'fixture',label:'Work',timezone:'Europe/Amsterdam',canWrite:false},revision:1},{id:'event-fixture',kind:'agenda-item',revision:1,payload:{title:'Synthetic appointment',date:new Date().toLocaleDateString('en-CA'),time:'10:00',external:{sourceId:'fixture'}}}];
const server=http.createServer((req,res)=>{let name=req.url==='/'?'index.html':path.basename(req.url);try{res.setHeader('content-type',name.endsWith('.js')?'application/javascript':name.endsWith('.css')?'text/css':'text/html');res.end(fs.readFileSync(path.join(web,name)))}catch{res.writeHead(404);res.end()}});
(async()=>{await new Promise(r=>server.listen(0,'127.0.0.1',r));const browser=await chromium.launch({channel:'chrome',headless:true});const page=await browser.newPage({viewport:{width:1280,height:900}});const errors=[];page.on('pageerror',e=>errors.push(e.message));await page.route('**/admin/**',async route=>{const req=route.request(),url=new URL(req.url());if(/\.(js|css)$/.test(url.pathname))return route.continue();let value={};switch(url.pathname){case'/admin/state':value={user:'fixture',entities,conflicts:[]};break;case'/admin/calendars':value={calendars:[{id:'fixture',config:{provider:'contract',contract:true,calendarId:'fixture',label:'Work',timezone:'Europe/Amsterdam',enabled:false}}]};break;case'/admin/chat-sources':value={sources:[]};break;case'/admin/email-accounts':value={revision:0,accounts:[]};break;case'/admin/entities':{const body=req.postDataJSON();assert.equal(body.kind,'calendar-appearance');entities=entities.filter(e=>e.id!==body.id).concat({...body,revision:1});value={receipts:[{status:'accepted'}]};break}}await route.fulfill({json:value})});const base='http://127.0.0.1:'+server.address().port;
for(const width of [1280,390]){
 await page.setViewportSize({width,height:900});
 await page.goto(base+'/#sync');
 const color=page.getByLabel('Kalenderkleur');await color.waitFor();
 const box=await color.boundingBox();assert.equal(box.width,64);assert.equal(box.height,36);
 const inner=await color.evaluate(e=>{const s=getComputedStyle(e);return e.clientHeight-parseFloat(s.paddingTop)-parseFloat(s.paddingBottom)});
 assert.ok(inner>=24,'Color swatch must have a visible interior');
 const saved=page.waitForResponse(r=>r.url().endsWith('/admin/entities')&&r.request().method()==='POST');
 await color.fill('#d55e00');await color.dispatchEvent('change');await saved;
 await page.waitForFunction(()=>document.querySelector('input[type=color]')?.value==='#d55e00');
 assert.equal(entities.find(e=>e.kind==='calendar-appearance').payload.color,'#d55e00');
 await page.screenshot({path:'/tmp/agenda-colors-sync-'+width+'.png',fullPage:true});
 await page.getByRole('button',{name:'Agenda',exact:true}).click();
 const event=page.locator('.event').filter({hasText:'Synthetic appointment'});await event.waitFor();
 assert.equal(await event.evaluate(e=>getComputedStyle(e).borderLeftColor),'rgb(213, 94, 0)');
 assert.match(await event.textContent(),/Work/);
 await event.scrollIntoViewIfNeeded();
 await page.screenshot({path:'/tmp/agenda-colors-events-'+width+'.png',fullPage:true});
}
assert.deepEqual(errors,[]);await browser.close();server.close();console.log('PASS: visible calendar swatches and matching event colors at desktop and mobile widths')})().catch(e=>{console.error(e);process.exit(1)});
