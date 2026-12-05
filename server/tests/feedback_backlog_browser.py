"""Real browser tests against a disposable server, including bearer agent API/CLI."""
import base64,os,json,pathlib,socket,subprocess,tempfile,secrets,time,urllib.request,urllib.error,uuid
ROOT=pathlib.Path(__file__).resolve().parents[1]
with tempfile.TemporaryDirectory()as tmp:
 with socket.socket()as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 url=f'http://127.0.0.1:{port}';key=secrets.token_hex(32);token=secrets.token_hex(32);sources=pathlib.Path(tmp)/'sources.json';sources.write_text('[]')
 env=dict(os.environ,POCKET_DEVICE_TOKEN=token,POCKET_DB=tmp+'/db.sqlite',POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_PUBLIC_URL=url,POCKET_ADMIN_PROXY_KEY=key,POCKET_ADMIN_USERS='example-user',POCKET_CHAT_SOURCES=str(sources))
 p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 def request(path,body=None,auth='device',origin=True):
  h={'Content-Type':'application/json'}
  if auth=='device':h['Authorization']='Bearer '+token
  if auth=='admin':
   h.update({'Remote-User':'example-user','X-Gemini-Proxy-Key':key,'X-Gemini-Request':'1'})
   if origin:h['Origin']=url
  with urllib.request.urlopen(urllib.request.Request(url+path,headers=h,data=None if body is None else json.dumps(body).encode()),timeout=10)as r:return json.load(r)
 try:
  for _ in range(100):
   try:request('/health',auth=None);break
   except OSError:time.sleep(.05)
  for path in ['/v1/feedback/sprints','/v1/feedback/sprints/unknown','/v1/feedback/items/note-a','/v1/feedback/images/note-a/image','/admin/feedback/plan']:
   try:request(path,auth=None);raise AssertionError('Unauthenticated access allowed')
   except urllib.error.HTTPError as e:assert e.code==401
  ops=[]
  for n in range(6):
   id='note-'+chr(97+n);ops.append({'opId':str(uuid.uuid4()),'entityId':id,'kind':'feedback','baseRevision':0,'payload':{'text':['Agenda time alignment','Word formatting\nKeep all paragraphs and <script> text','Chat navigation','Completed old feedback','Sheet totals','Calendar sources'][n],'status':'done'if n==3 else'open','context':{'app':['Agenda','Word','Chat','Word','Sheet','Agenda'][n],'capturedAt':'2026-11-04T12:00:00Z'},'image':'original-fixture-image'if n==0 else'','attachments':[]}})
  request('/v1/sync',{'operations':ops})
  image=str(uuid.uuid4());png=base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLbtAAAAABJRU5ErkJggg==');h={'Remote-User':'example-user','X-Gemini-Proxy-Key':key,'X-Gemini-Request':'1','Origin':url,'Content-Type':'image/png'}
  with urllib.request.urlopen(urllib.request.Request(url+'/admin/feedback/note-b/images/'+image+'?name=Reference.png',headers=h,data=png),timeout=10)as r:attachment=json.load(r)
  note=next(o for o in ops if o['entityId']=='note-b');payload=dict(note['payload'],attachments=[attachment]);request('/v1/sync',{'operations':[dict(note,opId=str(uuid.uuid4()),baseRevision=1,payload=payload)]})
  before={r['id']:(r['revision'],r['payload'])for r in request('/admin/state',auth='admin')['entities']if r['kind']=='feedback'}
  shots=ROOT.parent/'output/feedback-backlog-20261104';shots.mkdir(exist_ok=True,parents=True)
  subprocess.run(['node',str(ROOT/'tests/feedback_backlog_browser.cjs')],env=dict(os.environ,TEST_URL=url,PROXY_KEY=key,DEVICE_TOKEN=token,SHOT_DIR=str(shots)),check=True,timeout=180)
  # Browser planning must not change original text/context/image or feedback sync revisions.
  after={r['id']:(r['revision'],r['payload'])for r in request('/admin/state',auth='admin')['entities']if r['kind']=='feedback'}
  assert all(after[id]==v for id,v in before.items())
  listing=request('/v1/feedback/sprints');assert listing['sprints'];sprint=next(s for s in listing['sprints']if s['name']=='Sprint Alpha')
  manifest=request('/v1/feedback/sprints/'+sprint['id']);assert manifest['items'];assert all('context'in v and 'text'in v for v in manifest['items'])
  cli=subprocess.run(['python3',str(ROOT/'tools/feedback_sprint.py'),'Sprint Alpha','--json'],env=dict(os.environ,POCKET_SERVER_URL=url,POCKET_DEVICE_TOKEN=token),capture_output=True,text=True,check=True);assert json.loads(cli.stdout)==manifest
  images=[a for item in manifest['items']for a in item['attachments']];assert images
  with urllib.request.urlopen(urllib.request.Request(url+images[0]['path'],headers={'Authorization':'Bearer '+token}),timeout=10)as r:assert r.read()==png;assert r.headers['Cache-Control']=='no-store'
  assert 'original-fixture-image'not in cli.stdout
  full=request('/v1/feedback/items/note-a');assert full['payload']['image']=='original-fixture-image'
  try:request('/admin/feedback/plan',{'revision':0,'opId':str(uuid.uuid4()),'plan':{'inbox':[],'sprints':[],'backlog':[]}},auth='admin',origin=False);raise AssertionError('CSRF origin missing accepted')
  except urllib.error.HTTPError as e:assert e.code==403
  # Lifecycle routes have the same authentication and CSRF gates as existing APIs.
  qa=str(uuid.uuid4());plan=request('/admin/feedback/plan',auth='admin');plan['plan']['sprints'].append({'id':qa,'name':'CLI archive QA','items':[]});request('/admin/feedback/plan',dict(plan,opId=str(uuid.uuid4())),auth='admin')
  revision=request('/admin/feedback/plan',auth='admin')['revision'];op={'revision':revision,'opId':str(uuid.uuid4())}
  for path,auth,origin,code in [('/v1/feedback/sprints/'+qa+'/archive',None,True,401),('/admin/feedback/sprints/'+qa+'/archive','admin',False,403)]:
   try:request(path,op,auth=auth,origin=origin);raise AssertionError('Lifecycle gate bypassed')
   except urllib.error.HTTPError as e:assert e.code==code
  cli_env=dict(os.environ,POCKET_SERVER_URL=url,POCKET_DEVICE_TOKEN=token)
  def cli_action(*args):return json.loads(subprocess.run(['python3',str(ROOT/'tools/feedback_sprint.py'),qa,*args],env=cli_env,capture_output=True,text=True,check=True).stdout)
  result=cli_action('--archive','--revision',str(revision),'--op-id',op['opId']);assert result['archived'];assert cli_action('--archive','--revision',str(revision),'--op-id',op['opId'])==result
  assert not any(s['id']==qa for s in request('/v1/feedback/sprints')['sprints']);assert any(s['id']==qa for s in request('/v1/feedback/sprints?archived=all')['sprints']);assert request('/v1/feedback/sprints/'+qa)['sprint']['archived']
  assert not cli_action('--restore')['archived']
  print('PASS: protected agent routes, full ordered sprint CLI manifest, legacy image access, unchanged original feedback, CSRF protection')
 finally:p.terminate();p.wait()
