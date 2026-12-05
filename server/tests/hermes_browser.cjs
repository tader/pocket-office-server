const {chromium,webkit}=require('/tmp/gemini-web-test/node_modules/playwright');
const assert=require('node:assert/strict');
(async()=>{
 const browser=process.env.WEB_TEST_BROWSER==='webkit'?await webkit.launch({headless:true}):await chromium.launch({channel:'chrome',headless:true});
 try{
  const context=await browser.newContext({viewport:{width:1440,height:960},extraHTTPHeaders:{'Remote-User':'example-user','X-Gemini-Proxy-Key':process.env.PROXY_KEY}}),page=await context.newPage(),errors=[];
  page.on('pageerror',e=>errors.push(e.message));
  await page.route('**/admin/connections',r=>r.fulfill({json:[{id:'peer-connection',name:'Gateway via peer',serviceId:'peer/peer_A/hermes-gateway'},{id:'other',name:'Unrelated suffix',serviceId:'other/hermes-gateway'}]}));
  await page.route('**/admin/agents/connections/peer-connection/profiles',r=>r.fulfill({json:{profiles:[{id:'pda',available:true},{id:'unavailable',available:false}],exhaustive:false}}));
  await page.goto(process.env.TEST_URL);await page.getByRole('button',{name:'Synchronisatie',exact:true}).click();
  await page.getByRole('button',{name:'Hermesbron toevoegen',exact:true}).click();
  await page.getByRole('heading',{name:'Hermesbron',exact:true}).waitFor();
  const connection=page.getByRole('combobox',{name:'Switchboard-verbinding',exact:true});
  assert.deepEqual(await connection.locator('option').allTextContents(),['Gateway via peer']);
  const profile=page.getByRole('combobox',{name:'Werkelijk profiel',exact:true});await profile.locator('option[value="pda"]').waitFor({state:'attached'});
  assert.equal(await profile.locator('option[value="unavailable"]').getAttribute('disabled'),'');
  await profile.selectOption('pda');await page.getByRole('textbox',{name:'Naam',exact:true}).fill('Agent fixture');
  const send=page.getByRole('checkbox',{name:'Nieuwe sessies, agentopdrachten en antwoorden toestaan',exact:true});assert.equal(await send.isChecked(),false);
  await send.check();await page.getByRole('button',{name:'Bewaren (Ctrl+Enter)',exact:true}).click();
  const row=page.locator('article').filter({has:page.getByRole('heading',{name:'Agent fixture',exact:true})});await row.waitFor();
  await row.getByRole('button',{name:'Instellen',exact:true}).click();
  assert.equal(await page.getByRole('combobox',{name:'Switchboard-verbinding',exact:true}).isDisabled(),true);
  assert.equal(await page.getByRole('combobox',{name:'Werkelijk profiel',exact:true}).isDisabled(),true);
  await page.getByText('Backendbinding',{exact:true}).click();
  assert.equal(await page.getByRole('textbox',{name:'Backendrevisie',exact:true}).isEditable(),false);
  assert.equal(await page.getByRole('checkbox',{name:'Nieuwe sessies, agentopdrachten en antwoorden toestaan',exact:true}).isChecked(),true);
  await page.keyboard.press('Escape');assert.deepEqual(errors,[]);
  console.log('PASS: Hermes peer service discovery, real-profile availability, opt-in write permission, persistent source and immutable backend binding');
 }finally{await browser.close()}
})().catch(e=>{console.error(e);process.exit(1)});
