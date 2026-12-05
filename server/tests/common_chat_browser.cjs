const {chromium}=require('/tmp/gemini-web-test/node_modules/playwright');
const assert=require('node:assert/strict');
(async()=>{
 const browser=await chromium.launch({channel:'chrome',headless:true});
 try{
  const context=await browser.newContext({viewport:{width:1440,height:960},extraHTTPHeaders:{'Remote-User':'example-user','X-Gemini-Proxy-Key':process.env.PROXY_KEY}});
  const page=await context.newPage();const errors=[];page.on('pageerror',e=>errors.push(e.message));
  await page.goto(process.env.TEST_URL);await page.getByRole('button',{name:'Synchronisatie',exact:true}).click();
  await page.getByRole('button',{name:'Chatbron toevoegen',exact:true}).click();
  await page.getByRole('heading',{name:'Chatbron instellen',exact:true}).waitFor();
  assert.equal(await page.getByRole('textbox',{name:/operation-ID/}).count(),0);
  await page.getByRole('textbox',{name:'Naam',exact:true}).fill('Messaging fixture');
  await page.getByRole('combobox',{name:'Messaging-verbinding',exact:true}).selectOption('common');
  assert.equal(await page.getByRole('checkbox',{name:'Berichten versturen toestaan',exact:true}).isChecked(),false);
  await page.getByRole('checkbox',{name:'Bron actief',exact:true}).uncheck();
  if(process.env.SHOT_DIR)await page.screenshot({path:process.env.SHOT_DIR+'/chat-contract-editor.png',fullPage:true});
  await page.getByRole('button',{name:'Bewaren (Ctrl+Enter)',exact:true}).click();
  const row=page.locator('article').filter({has:page.getByRole('heading',{name:'Messaging fixture',exact:true})});await row.waitFor();
  await row.getByRole('button',{name:'Instellen',exact:true}).click();
  assert.equal(await page.getByRole('combobox',{name:'Messaging-verbinding',exact:true}).isDisabled(),true);
  assert.equal(await page.getByRole('checkbox',{name:'Bron actief',exact:true}).isChecked(),false);
  await page.keyboard.press('Escape');assert.deepEqual(errors,[]);
  console.log('PASS: common Messaging browser discovery, simple source editor, explicit send permission, persisted configuration and immutable connection');
 }finally{await browser.close()}
})().catch(e=>{console.error(e);process.exit(1)});
