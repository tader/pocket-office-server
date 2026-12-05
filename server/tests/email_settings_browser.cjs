// Synthetic end-to-end account management; no provider calls or live mailbox data.
const {chromium}=require(process.env.PLAYWRIGHT_MODULE||'/tmp/gemini-web-test/node_modules/playwright');
const assert=require('node:assert/strict');
(async()=>{
 const browser=await chromium.launch({channel:'chrome',headless:true});
 const context=await browser.newContext({viewport:{width:1280,height:900},extraHTTPHeaders:{'Remote-User':'example-user','X-Gemini-Proxy-Key':process.env.PROXY_KEY}});
 const page=await context.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));
 const device=async()=>{const r=await fetch(process.env.TEST_URL+'/v1/email/accounts',{headers:{Authorization:'Bearer '+process.env.DEVICE_TOKEN}});return r.json()};
 const fixture=body=>fetch(process.env.FIXTURE_URL+'/fixture',{method:'POST',body:JSON.stringify(body)});
 const card=id=>page.locator(`[data-email-account="${id}"]`);
 async function add(id){await page.getByRole('button',{name:'Account toevoegen',exact:true}).click();await page.getByLabel('Switchboard-verbinding').selectOption(id);await page.locator('#editor-form button[type=submit]').click();await card(id).waitFor()}
 async function remove(id){await card(id).getByRole('button',{name:'Verwijderen',exact:true}).click();await page.getByRole('dialog',{name:'E-mailaccount verwijderen?'}).getByRole('button',{name:'Verwijderen (Ctrl+Enter)',exact:true}).click();await card(id).waitFor({state:'detached'})}
 await page.goto(process.env.TEST_URL+'/#sync');await page.getByRole('heading',{name:'E-mailaccounts',exact:true}).waitFor();
 assert.equal(await page.locator('[data-email-account]').count(),0);assert.deepEqual((await device()).connections,[]);
 await add('mail-primary');await card('mail-primary').getByText('Synchroniseert',{exact:true}).waitFor();
 const binding=(await device()).binding;
 await card('mail-primary').getByRole('button',{name:'Naam en volgorde'}).click();await page.getByLabel('Naam uit Switchboard gebruiken').uncheck();await page.getByLabel('Naam in de Gemini (leeg = verbindingsnaam)').fill('  Work  ');await page.keyboard.press('Enter');
 await card('mail-primary').getByRole('heading',{name:'Work',exact:true}).waitFor();
 await add('mail-secondary');await card('mail-secondary').getByRole('button',{name:'Naam en volgorde'}).click();await page.getByLabel('Naam uit Switchboard gebruiken').uncheck();await page.getByLabel('Naam in de Gemini (leeg = verbindingsnaam)').fill('work');await page.keyboard.press('Enter');
 await page.locator('#form-error').getByText('al in gebruik').waitFor();await page.keyboard.press('Escape');
 await fixture({names:{'mail-primary':'Renamed primary','mail-secondary':'Renamed secondary'},unavailable:['mail-secondary']});
 await page.locator('.email-accounts').getByRole('button',{name:'Vernieuwen',exact:true}).click();await card('mail-secondary').getByText('Niet beschikbaar',{exact:true}).waitFor();
 await card('mail-secondary').getByRole('heading',{name:'Renamed secondary',exact:true}).waitFor();await card('mail-secondary').getByText('De verbinding bestaat, maar e-mailtoegang ontbreekt.',{exact:false}).waitFor();
 await card('mail-primary').getByRole('button',{name:'Naam en volgorde'}).click();await page.getByLabel('Naam uit Switchboard gebruiken').check();await page.keyboard.press('Enter');
 await card('mail-primary').getByRole('heading',{name:'Renamed primary',exact:true}).waitFor();let d=await device();assert.equal(d.binding,binding);assert.equal(d.connections[0].id,'mail-primary');assert.equal(d.connections[0].displayName,'Renamed primary');
 await page.locator('.email-accounts').screenshot({path:process.env.SHOT_DIR+'/email-wide.png'});
 await page.setViewportSize({width:320,height:900});await page.locator('.email-accounts').screenshot({path:process.env.SHOT_DIR+'/email-narrow.png'});
 assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth),'no horizontal overflow at 320px');
 await page.setViewportSize({width:1280,height:900});
 await remove('mail-secondary');await remove('mail-primary');assert.deepEqual((await device()).connections,[]);
 await add('mail-primary');await card('mail-primary').getByRole('heading',{name:'Renamed primary',exact:true}).waitFor();
 await card('mail-primary').getByLabel('Synchroniseren naar de Gemini').uncheck();assert.deepEqual((await device()).connections,[]);
 assert.deepEqual(errors,[]);await browser.close();console.log('PASS: add, rename, follow Switchboard name, unavailable account metadata, remove stale/active, re-add, disable, stable identity, narrow layout');
})().catch(e=>{console.error(e);process.exit(1)});
