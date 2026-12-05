"""Gemini live IO/lifecycle against real Rust server through a local metadata-only fault proxy."""
import collections,json,os,pathlib,secrets,socket,subprocess,tempfile,threading,time,urllib.request,urllib.error
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
ROOT=pathlib.Path(__file__).resolve().parents[1]
class Proxy(BaseHTTPRequestHandler):
 counts=collections.Counter();mode='none';lock=threading.Lock();origin='';token=''
 def log_message(self,*args):pass
 def reply(self,value,status=200,headers={}):
  self.send_response(status);self.send_header('Content-Type','application/json')
  for k,v in headers.items():self.send_header(k,v)
  self.end_headers();self.wfile.write(json.dumps(value).encode())
 def do_GET(self):self.forward()
 def do_POST(self):self.forward()
 def forward(self):
  path=self.path.split('?')[0]
  body=self.rfile.read(int(self.headers.get('Content-Length',0)))if self.command=='POST'else None
  with Proxy.lock:
   if path=='/fixture/stats':return self.reply({'counts':dict(Proxy.counts)})
   if path=='/fixture/mode':Proxy.mode=json.loads(body)['mode'];return self.reply({'saved':True})
   if path=='/fixture/server-state':
    req=urllib.request.Request(Proxy.origin+'/v1/live/state',headers={'Authorization':'Bearer '+Proxy.token})
    with urllib.request.urlopen(req,timeout=5)as r:return self.reply(json.load(r))
   Proxy.counts[self.command+' '+path]+=1
   if path.startswith('/v1/live/')and Proxy.mode=='auth':Proxy.counts['auth_failures']+=1;return self.reply({'error':'fixture-auth'},401)
   if path=='/v1/live/state'and Proxy.mode=='rate_once':Proxy.mode='none';return self.reply({'error':'fixture-rate'},429,{'Retry-After':'2'})
   if path=='/v1/live/events'and Proxy.mode=='eof':
    self.send_response(200);self.send_header('Content-Type','text/event-stream');self.end_headers();return
   if path=='/v1/live/events'and Proxy.mode=='cursor_once':Proxy.mode='none';Proxy.counts['cursor_failures']+=1;return self.reply({'error':'invalid_cursor'},409)
  headers={k:v for k,v in self.headers.items()if k.lower()in['authorization','content-type','accept','last-event-id']}
  try:
   req=urllib.request.Request(Proxy.origin+self.path,data=body,headers=headers,method=self.command)
   with urllib.request.urlopen(req,timeout=35)as r:
    self.send_response(r.status);self.send_header('Content-Type',r.headers.get('Content-Type','application/json'));self.end_headers()
    if path=='/v1/live/events':
     while line:=r.readline():self.wfile.write(line);self.wfile.flush()
    else:self.wfile.write(r.read())
  except urllib.error.HTTPError as e:
   self.send_response(e.code);self.send_header('Content-Type',e.headers.get('Content-Type','application/json'));self.end_headers();self.wfile.write(e.read())
  except(BrokenPipeError,ConnectionResetError):pass
  except Exception:self.close_connection=True
with tempfile.TemporaryDirectory()as tmp:
 with socket.socket()as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
 token=secrets.token_hex(32);Proxy.token=token;Proxy.origin=f'http://127.0.0.1:{port}';sources=pathlib.Path(tmp)/'sources.json';sources.write_text('[]')
 process=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=dict(os.environ,POCKET_DB=tmp+'/db.sqlite',POCKET_DEVICE_TOKEN=token,POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_CHAT_SOURCES=str(sources)),stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 proxy=ThreadingHTTPServer(('127.0.0.1',0),Proxy);proxy.daemon_threads=True;threading.Thread(target=proxy.serve_forever,daemon=True).start();adb=['adb','-s',os.environ.get('ANDROID_SERIAL','0123456789ABCDEF')];device_port=proxy.server_port
 try:
  for _ in range(100):
   try:urllib.request.urlopen(Proxy.origin+'/health',timeout=.5).close();break
   except OSError:time.sleep(.05)
  subprocess.run(adb+['reverse','tcp:'+str(device_port),'tcp:'+str(device_port)],check=True,stdout=subprocess.DEVNULL)
  result=subprocess.run(adb+['shell','am','instrument','-w','-e','liveUrl',f'http://127.0.0.1:{device_port}','-e','liveToken',token,'nl.tader.pocketoffice.test/nl.tader.suite.ChromeKeyRunner'],capture_output=True,text=True,timeout=180);print(result.stdout,flush=True)
  assert 'INSTRUMENTATION_CODE: -1'in result.stdout
  print('PASS: real Gemini live transport/lifecycle, metadata-only own feed, independent normal IO, cursor recovery, rate/auth pause, foreground/dialog/screen-off, isolated chat migration/source fairness/echo dedupe')
 finally:
  subprocess.run(adb+['reverse','--remove','tcp:'+str(device_port)],stdout=subprocess.DEVNULL);proxy.shutdown();process.terminate();process.wait()
