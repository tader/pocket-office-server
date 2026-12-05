"""Isolated Gemini → Rust Office sync; never touches production documents/settings."""
import json,os,pathlib,secrets,socket,sqlite3,subprocess,tempfile,time,urllib.request
ROOT=pathlib.Path(__file__).resolve().parents[1]
adb=['adb','-s',os.environ.get('ANDROID_SERIAL','0123456789ABCDEF')]
with tempfile.TemporaryDirectory()as tmp:
 with socket.socket()as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
 token=secrets.token_hex(32);db=tmp+'/fixture.sqlite';p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=dict(os.environ,POCKET_DB=db,POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_DEVICE_TOKEN=token),stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 try:
  for _ in range(100):
   try:urllib.request.urlopen(f'http://127.0.0.1:{port}/health',timeout=.5).close();break
   except OSError:time.sleep(.05)
  with sqlite3.connect(db)as c:
   for id,kind,payload in [('server-doc','word',{'title':'Server fixture','parent':'','body':{'text':'remote initial','styles':[]}}),('provider-event','agenda-item',{'title':'Provider fixture','date':'2026-11-03','time':'09:00','duration':60,'done':False,'external':{'sourceId':'fixture','readOnly':True}})]:
    c.execute('INSERT INTO entities VALUES(?,?,?,?,0)',(id,kind,json.dumps(payload),1));c.execute('INSERT INTO changes(entity,record) VALUES(?,?)',(id,json.dumps({'entityId':id,'kind':kind,'payload':payload,'revision':1,'deleted':False})))
  subprocess.run(adb+['reverse','tcp:18789',f'tcp:{port}'],check=True,stdout=subprocess.DEVNULL)
  r=subprocess.run(adb+['shell','am','instrument','-w','-e','officeUrl','http://127.0.0.1:18789','-e','officeToken',token,'nl.tader.pocketoffice.test/nl.tader.suite.ChromeKeyRunner'],check=True,capture_output=True,text=True,timeout=180);print(r.stdout);assert 'INSTRUMENTATION_CODE: -1'in r.stdout
  with sqlite3.connect(db)as c:
   assert c.execute("SELECT count(*) FROM entities WHERE kind='agenda-mark' AND deleted=0").fetchone()[0]==1
   assert c.execute("SELECT count(*) FROM entities WHERE kind='word' AND deleted=1").fetchone()[0]==1
  print('PASS: completion annotation and document tombstone reached isolated server')
 finally:
  subprocess.run(adb+['reverse','--remove','tcp:18789'],stdout=subprocess.DEVNULL);p.terminate();p.wait()
