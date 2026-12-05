"""Exercise sprint UI and both authentication boundaries against a disposable server."""
import json, os, pathlib, secrets, socket, subprocess, tempfile, time, urllib.error, urllib.request, uuid
ROOT=pathlib.Path(__file__).resolve().parents[1]
with tempfile.TemporaryDirectory() as tmp:
 with socket.socket() as sock:
  sock.bind(('127.0.0.1',0)); port=sock.getsockname()[1]
 url=f'http://127.0.0.1:{port}';proxy=secrets.token_hex(32);device=secrets.token_hex(32);worker=secrets.token_hex(32)
 env=dict(os.environ,POCKET_DEVICE_TOKEN=device,POCKET_SPRINT_WORKER_TOKEN=worker,POCKET_DB=tmp+'/db.sqlite',POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_PUBLIC_URL=url,POCKET_ADMIN_PROXY_KEY=proxy,POCKET_ADMIN_USERS='example-user')
 proc=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 def request(path,body=None,auth='admin'):
  headers={'Content-Type':'application/json'}
  if auth=='admin':headers.update({'Remote-User':'example-user','X-Gemini-Proxy-Key':proxy,'X-Gemini-Request':'1','Origin':url})
  elif auth=='device':headers['Authorization']='Bearer '+device
  elif auth=='worker':headers['Authorization']='Bearer '+worker
  with urllib.request.urlopen(urllib.request.Request(url+path,headers=headers,data=None if body is None else json.dumps(body).encode()),timeout=10) as r:return json.load(r)
 try:
  for _ in range(100):
   try:request('/health',auth='none');break
   except OSError:time.sleep(.05)
  for path in ['/admin/feedback/runs','/admin/feedback/sprints/'+str(uuid.uuid4())+'/start']:
   try:request(path,{} if path.endswith('/start') else None,auth='none');raise AssertionError('Unauthenticated access')
   except urllib.error.HTTPError as e:assert e.code==401
  feedback=str(uuid.uuid4());sprint=str(uuid.uuid4())
  request('/v1/sync',{'operations':[{'opId':str(uuid.uuid4()),'entityId':feedback,'kind':'feedback','baseRevision':0,'payload':{'text':'Een voorbeeld voor de sprint','status':'open','context':{'app':'Agenda'}}}]},'device')
  plan=request('/admin/feedback/plan');plan['plan']['backlog'].remove(feedback);plan['plan']['sprints'].append({'id':sprint,'name':'Sprint test','items':[feedback]});request('/admin/feedback/plan',dict(plan,opId=str(uuid.uuid4())))
  browser_test='sprint_items_browser.cjs' if os.environ.get('POCKET_ITEM_BROWSER')=='1' else 'sprint_run_browser.cjs'
  subprocess.run(['node',str(ROOT/'tests'/browser_test)],env=dict(os.environ,TEST_URL=url,PROXY_KEY=proxy,WORKER_TOKEN=worker,SPRINT_ID=sprint,FEEDBACK_ID=feedback),check=True,timeout=90)
 finally:proc.terminate();proc.wait(timeout=10)
