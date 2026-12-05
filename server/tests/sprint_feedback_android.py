"""Keyboard sprint UI on the isolated Android emulator and a disposable server."""
import json, os, pathlib, secrets, socket, subprocess, tempfile, threading, time, urllib.request, uuid
ROOT=pathlib.Path(__file__).resolve().parents[1];PROJECT=pathlib.Path(os.environ['POCKET_ANDROID_ROOT']).parent
SERIAL=os.environ.get('ANDROID_SERIAL','emulator-5554')
assert SERIAL.startswith('emulator-'), 'This fixture must never target a physical device'
def uid():return str(uuid.uuid4())
def adb(*args,**kw):return subprocess.run(['adb','-s',SERIAL,*args],check=True,timeout=120,capture_output=True,**kw)
with tempfile.TemporaryDirectory() as tmp:
 with socket.socket() as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
 token=secrets.token_hex(32);worker=secrets.token_hex(32);url=f'http://127.0.0.1:{port}'
 env=dict(os.environ,POCKET_DEVICE_TOKEN=token,POCKET_SPRINT_WORKER_TOKEN=worker,POCKET_DB=tmp+'/db.sqlite',POCKET_LISTEN=f'127.0.0.1:{port}')
 server=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 def req(path,body=None,role='device'):
  headers={'Authorization':'Bearer '+(worker if role=='worker' else token),'Content-Type':'application/json'}
  with urllib.request.urlopen(urllib.request.Request(url+path,headers=headers,data=None if body is None else json.dumps(body).encode()),timeout=10) as response:return json.load(response)
 try:
  for _ in range(100):
   try:req('/v1/feedback/sprints');break
   except OSError:time.sleep(.05)
  feedback=uid();second=uid();sprint=uid();other_sprint=uid();run=uid();wid=uid()
  req('/v1/sync',{'operations':[{'entityId':key,'opId':uid(),'baseRevision':0,'kind':'feedback','payload':{'text':text,'status':'open','context':{'app':'Fixture'}}} for key,text in [(feedback,'Feedback voor test'),(second,'Nog toe te voegen')]]})
  planning=req('/v1/feedback/plan');planning['plan']['backlog'].remove(feedback);planning['plan']['sprints'].extend([{'id':sprint,'name':'Sprint test','items':[feedback]},{'id':other_sprint,'name':'Sprint klaarzetten','items':[]}])
  planning=req('/v1/feedback/plan',{'opId':uid(),'revision':planning['revision'],'plan':planning['plan']})
  current=req('/v1/feedback/sprints/'+sprint+'/start',{'id':run,'opId':uid(),'planningRevision':planning['revision']})
  req('/v1/sprint-worker/claim',{'workerId':wid},'worker')
  def transition(state,current):return req('/v1/sprint-worker/runs/'+run+'/transition',{'workerId':wid,'request':{'id':run,'sprintId':sprint,'revision':current['revision'],'opId':uid(),'state':state,'payload':current['payload']}},'worker')
  current=transition('planning',current)
  req('/v1/sprint-worker/runs/'+run+'/items/'+feedback+'/comments',{'workerId':wid,'id':uid(),'body':{'text':'Kies een kleur','questions':[{'id':'colour','type':'choice','prompt':'Welke kleur?','options':['Rood','Blauw']}] }},'worker')
  transition('awaiting_answers',current)
  failures=[]
  def provide_plan():
   try:
    end=time.monotonic()+90
    while time.monotonic()<end:
     state=req('/v1/feedback/runs/'+run)
     if state['state']=='planning':
      claim=req('/v1/sprint-worker/claim',{'workerId':wid},'worker');assert claim['claim']['run']['id']==run
      comments=req('/v1/feedback/runs/'+run+'/items/'+feedback+'/comments')['comments'];state['payload']['plan']={'text':'Plan voor test'};state['payload']['planCommentSequence']=comments[-1]['sequence'];transition('awaiting_approval',state);return
     time.sleep(.1)
    raise TimeoutError('Answer did not arrive')
   except Exception as exc:failures.append(exc)
  planner=threading.Thread(target=provide_plan,daemon=True);planner.start()
  adb('reverse',f'tcp:{port}',f'tcp:{port}')
  apk=PROJECT/'android/suite/build/outputs/apk/debug/suite-debug.apk';test=PROJECT/'android/suite/build/outputs/apk/androidTest/debug/suite-debug-androidTest.apk'
  adb('install','-r',str(apk));adb('install','-r',str(test))
  result=adb('shell','am','instrument','-w','-e','sprintFeedbackUrl',url,'-e','sprintFeedbackToken',token,'-e','sprintFeedbackDark',os.environ.get('SPRINT_DARK','false'),'nl.tader.pocketoffice.fixture.test/nl.tader.suite.ChromeKeyRunner').stdout.decode()
  if 'PASS: sprint feedback keyboard and answer flow' not in result:raise RuntimeError(result)
  comments=req('/v1/feedback/runs/'+run+'/items/'+feedback+'/comments')['comments'];assert any(c['body'].get('text')=='Blauw' and 'answerTo' in c['body'] for c in comments)
  planner.join(timeout=5);assert not failures,failures;assert req('/v1/feedback/runs/'+run)['state']=='building'
  assert second in next(s for s in req('/v1/feedback/plan')['plan']['sprints'] if s['id']==other_sprint)['items']
  assert any(r['sprintId']==other_sprint and r['state']=='queued' for r in req('/v1/feedback/runs')['runs'])
  assert req('/v1/sprint-worker/runs/'+run+'/build-context',role='worker')['run']['id']==run
  image=adb('exec-out','run-as','nl.tader.pocketoffice.fixture','cat','files/sprint-feedback-test.png').stdout
  if image.startswith(b'\x89PNG'):pathlib.Path('/private/tmp/sprint-feedback-'+('dark' if os.environ.get('SPRINT_DARK')=='true' else 'android')+'.png').write_bytes(image)
  print('PASS: emulator keyboard added feedback, started a sprint, answered a question and approved a plan')
 finally:
  try:adb('reverse','--remove',f'tcp:{port}')
  except Exception:pass
  server.terminate();server.wait(timeout=10)
