"""Gemini → Rust server → mock Switchboard, without any real provider traffic.
Requires installed debug app/test APKs and an empty Chat outbox. Does not clear data.
"""
import json, os, pathlib, secrets, socket, subprocess, tempfile, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
ROOT=pathlib.Path(__file__).resolve().parents[1]
ADB=os.environ.get('ADB',str(pathlib.Path.home()/'Library/Android/sdk/platform-tools/adb'))
SERIAL=os.environ.get('ANDROID_SERIAL','0123456789ABCDEF')
DIRECTORY=os.environ.get("CHAT_DIRECTORY_FIXTURE")=="1"
TEST_APP=os.environ.get('POCKET_TEST_APP','nl.tader.pocketoffice.test')
sends=[];directory_pages=[]
class Mock(BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  if DIRECTORY:
   op=body['operation'];args=body['arguments']
   if op=='messaging.conversations.get':value={'id':args['id'],'title':'QA session','kind':'direct','unread':None}
   elif op=='messaging.conversations.list':
    directory_pages.append(args.get('cursor'))
    if not args.get('cursor'):
     value={'items':[{'id':'qa-directory-first','title':'Directory first page','kind':'direct','unread':None}],'nextCursor':'opaque+/=next','coverage':{'complete':False}}
    else:
     assert args['cursor']=='opaque+/=next';value={'items':[{'id':'qa-directory-late','title':'Directory later page','kind':'direct','unread':None}],'coverage':{'complete':False,'reason':'synced cache only'}}
   elif op=='messaging.messages.list':value={'items':[{'id':'qa-incoming','conversationId':args['conversationId'],'text':'Fixture incoming','authorId':'Fixture source','createdAt':'2026-11-04T10:00:00Z','contentState':'available','contentType':'text','isOwn':False}],'coverage':{'complete':False}}
   elif op=='messaging.messages.send':
    sends.append(body)
    if args['text']=='fixture uncertain':self.send_response(502);self.end_headers();return
    value={'status':'accepted','resourceId':'qa-sent'}
   else:raise AssertionError(op)
   self.send_response(200);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(json.dumps(value).encode());return
  if body['operationId']=='history': value={'messages':[{'id':'qa-incoming','text':'Fixture incoming','author':'Fixture agent','created':1}]}
  else:
   sends.append(body)
   if body['arguments']['text']=='fixture uncertain': self.send_response(502);self.end_headers();return
   value={'status':'accepted'}
  self.send_response(200);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(json.dumps({'result':value}).encode())
mock=ThreadingHTTPServer(('127.0.0.1',0),Mock);threading.Thread(target=mock.serve_forever,daemon=True).start()
with tempfile.TemporaryDirectory() as tmp:
 with socket.socket() as sock: sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 sources=pathlib.Path(tmp)/'sources.json';source={'id':'qa-agent','label':'Hermes/QA fixture','kind':'agent','connection':'fixture','readOperation':'history','sendOperation':'send'}
 if DIRECTORY:source={'id':'qa-agent','label':'Directory fixture','kind':'human','connection':'fixture','contract':True,'enabled':True,'allowSend':True}
 sources.write_text(json.dumps([source]))
 token=secrets.token_hex(32)
 env=dict(os.environ,POCKET_DB=tmp+'/fixture.sqlite',POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_DEVICE_TOKEN=token,POCKET_CHAT_SOURCES=str(sources),SWITCHBOARD_URL=f'http://127.0.0.1:{mock.server_port}',SWITCHBOARD_TOKEN='fixture')
 process=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 def adb(*args,**kw): return subprocess.run([ADB,'-s',SERIAL,*args],check=True,**kw)
 try:
  adb('reverse','tcp:18788',f'tcp:{port}',stdout=subprocess.DEVNULL)
  result=adb('shell','am','instrument','-w','-e','chatUrl','http://127.0.0.1:18788','-e','chatToken',token,'-e','chatDirectoryFixture',str(DIRECTORY).lower(),f'{TEST_APP}/nl.tader.suite.ChromeKeyRunner',capture_output=True,text=True,timeout=180)
  print(result.stdout)
  assert 'INSTRUMENTATION_CODE: -1' in result.stdout
  assert len(sends)==2, f'Unexpected number of upstream writes: {len(sends)}'
  assert all(s['arguments']['conversationId']=='qa-session' for s in sends)
  assert len({s['idempotencyKey'] if DIRECTORY else s['arguments']['idempotencyKey'] for s in sends})==2
  if DIRECTORY:assert directory_pages[:2]==[None,'opaque+/=next'],directory_pages
  print('PASS: two exact upstream writes; uncertain write was not repeated'+('; directory later page discovered automatically on Gemini' if DIRECTORY else ''))
 finally:
  adb('reverse','--remove','tcp:18788',stdout=subprocess.DEVNULL);process.terminate();process.wait();mock.shutdown()
