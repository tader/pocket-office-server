"""Restore through the actual executable, including process locking and authenticated review."""
import json,os,pathlib,secrets,socket,subprocess,tempfile,time,urllib.request
ROOT=pathlib.Path(__file__).resolve().parents[1]
with tempfile.TemporaryDirectory()as tmp:
 with socket.socket()as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
 url=f'http://127.0.0.1:{port}';key=secrets.token_hex(32);token=secrets.token_hex(32);db=tmp+'/dataset.sqlite';snapshot=pathlib.Path(tmp)/'snapshot.json';env=dict(os.environ,POCKET_DB=db,POCKET_DEVICE_TOKEN=token,POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_PUBLIC_URL=url,POCKET_ADMIN_PROXY_KEY=key,POCKET_ADMIN_USERS='example-user')
 def call(path,body=None):
  h={'Authorization':'Bearer '+token,'Remote-User':'example-user','X-Gemini-Proxy-Key':key,'Origin':url,'X-Gemini-Request':'1','Content-Type':'application/json'}
  with urllib.request.urlopen(urllib.request.Request(url+path,headers=h,data=None if body is None else json.dumps(body).encode()),timeout=5)as r:return json.load(r)
 def start():
  p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  for _ in range(100):
   try:call('/health');return p
   except OSError:time.sleep(.05)
  raise RuntimeError('Service did not start')
 p=start()
 try:
  before=call('/v1/capabilities')['dataset'];op={'opId':'snapshot-op','entityId':'snapshot-doc','baseRevision':0,'kind':'word','payload':{'title':'Snapshot fixture','body':{'text':'Contents'}}};receipts=call('/v1/sync',{'operations':[op]})['receipts'];backup=call('/admin/dataset/export');snapshot.write_text(json.dumps(backup));assert call('/admin/dataset/review',backup)['identity']==before
  locked=subprocess.run([str(ROOT/'target/debug/pocket-server'),'--dataset-restore',str(snapshot),before['datasetId']],env=env,capture_output=True,text=True);assert locked.returncode!=0;assert call('/v1/capabilities')['dataset']==before
 finally:p.terminate();p.wait()
 export=pathlib.Path(tmp)/'offline-export.json';exported=subprocess.run([str(ROOT/'target/debug/pocket-server'),'--dataset-export',str(export)],env=env,capture_output=True,text=True);assert exported.returncode==0,exported.stderr;assert json.loads(export.read_text())['identity']==before;assert export.stat().st_mode&0o777==0o600
 restore=subprocess.run([str(ROOT/'target/debug/pocket-server'),'--dataset-restore',str(snapshot),before['datasetId']],env=env,capture_output=True,text=True);assert restore.returncode==0,restore.stderr
 assert len(list(pathlib.Path(tmp).glob('*.before-restore-*.json')))==1
 p=start()
 try:
  after=call('/v1/capabilities')['dataset'];assert after['datasetId']==before['datasetId'];assert after['generation']!=before['generation'];assert after['externalWritesPaused'];assert call('/v1/sync',{'operations':[op]})['receipts']==receipts
  call('/admin/dataset/resume-writes',after);assert not call('/v1/capabilities')['dataset']['externalWritesPaused']
 finally:p.terminate();p.wait()
 print('PASS: authenticated backup/review, live restore refused, stopped restore preserved IDs/receipts, generation changed, external writes paused and explicitly resumed')
