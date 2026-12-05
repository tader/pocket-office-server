const {chromium}=require('/tmp/gemini-web-test/node_modules/playwright');const assert=require('node:assert/strict');
(async()=>{
 const browser=await chromium.launch({channel:'chrome',headless:true});
 try{
  const context=await browser.newContext({viewport:{width:1440,height:960},extraHTTPHeaders:{'Remote-User':'example-user','X-Gemini-Proxy-Key':process.env.PROXY_KEY}});const page=await context.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));page.on('dialog',d=>d.accept());
  const api=path=>page.evaluate(async path=>{const r=await fetch('/admin/'+path);if(!r.ok)throw Error(await r.text());return r.json()},path);
  await page.goto(process.env.TEST_URL);await page.getByRole('button',{name:'Agenda',exact:true}).click();
  // Timezone conversion rejects nonexistent hours and distinguishes the repeated hour.
  const times=await page.evaluate(()=>({gap:wallInstants('2026-03-29','02:30','Europe/Amsterdam'),fold:wallInstants('2026-10-25','02:30','Europe/Amsterdam'),date:calendarTimes('2026-11-04','',0,'Europe/Amsterdam')}));assert.deepEqual(times.gap,[]);assert.equal(times.fold.length,2);assert.equal(times.fold[1]-times.fold[0],3600000);assert.equal(times.date.end.date,'2026-11-05');
  await page.getByRole('button',{name:'Nieuwe afspraak',exact:true}).click();await page.getByRole('combobox',{name:'Bewaren in',exact:true}).selectOption(process.env.SOURCE_ID);
  await page.getByRole('textbox',{name:'Omschrijving',exact:true}).fill('Browser calendar write');const date=await page.evaluate(()=>dateISO(new Date()));await page.getByLabel('Datum',{exact:true}).fill(date);await page.getByLabel('Tijd (leeg voor hele dag)',{exact:true}).fill('11:00');await page.getByRole('spinbutton',{name:'Duur in minuten',exact:true}).fill('45');
  await page.keyboard.press('Control+Enter');
  await page.waitForFunction(()=>state.entities.some(e=>e.kind==='calendar-command'&&e.payload.event?.title==='Browser calendar write'&&e.payload.status==='confirmed'),{},{timeout:20000});
  const event=await page.getByRole('button',{name:'11:00 Browser calendar write',exact:true});await event.click();await page.getByRole('textbox',{name:'Omschrijving',exact:true}).fill('Browser calendar edited');await page.getByRole('checkbox',{name:'Afgehandeld',exact:true}).check();await page.keyboard.press('Control+Enter');
  await page.waitForFunction(()=>state.entities.some(e=>e.kind==='calendar-command'&&e.payload.changes?.title==='Browser calendar edited'&&e.payload.status==='confirmed'),{},{timeout:20000});
  const edited=page.getByRole('button',{name:'11:00 Browser calendar edited',exact:true});await edited.waitFor();assert.match(await edited.getAttribute('class'),/done/);
  const data=await api('state');const item=data.entities.find(e=>e.kind==='agenda-item'&&!e.deleted&&e.payload.title==='Browser calendar edited');assert.ok(item);assert.ok(data.entities.find(e=>e.kind==='agenda-mark'&&e.payload.eventId===item.id&&e.payload.done));
  const update=data.entities.find(e=>e.kind==='calendar-command'&&e.payload.changes?.title==='Browser calendar edited');assert.deepEqual(Object.keys(update.payload.changes),['title']);
  await edited.click();await page.getByRole('button',{name:'Bij aanbieder verwijderen',exact:true}).click();
  await page.waitForFunction(id=>state.entities.some(e=>e.kind==='calendar-command'&&e.payload.target===id&&e.payload.action==='delete'&&e.payload.status==='confirmed'),item.id,{timeout:20000});
  assert.equal(await page.getByRole('button',{name:'11:00 Browser calendar edited',exact:true}).count(),0);
  await page.getByRole('button',{name:'Synchronisatie',exact:true}).click();const card=page.locator('article').filter({has:page.getByRole('heading',{name:'Fixture calendar',exact:true})});await card.getByRole('button',{name:'Instellen',exact:true}).click();assert.equal(await page.getByRole('checkbox',{name:'Wijzigingen bij de aanbieder toestaan',exact:true}).isChecked(),true);await page.keyboard.press('Escape');
  if(process.env.SHOT_DIR){await page.getByRole('button',{name:'Agenda',exact:true}).click();await page.getByRole('heading',{name:'Agenda',exact:true}).waitFor();await page.screenshot({path:process.env.SHOT_DIR+'/calendar-commands-web.png',fullPage:true});}
  assert.deepEqual(errors,[]);console.log('PASS: web Calendar create/edit/delete through durable commands, confirmation, independent completion mark, title-only patch, write opt-in and DST gap/fold handling');
 }finally{await browser.close()}
})().catch(e=>{console.error(e);process.exit(1)});
