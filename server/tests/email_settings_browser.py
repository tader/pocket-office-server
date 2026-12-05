"""Web UI: E-mailaccounts section against the real server and a fake Switchboard discovery."""
import os,json,pathlib,socket,subprocess,tempfile,secrets,time,urllib.request,threading,http.server
ROOT=pathlib.Path(__file__).resolve().parents[1]
names={'mail-primary':'Primary mailbox','mail-secondary':'Secondary mailbox'}
unavailable=set()
class Peer(http.server.BaseHTTPRequestHandler):
 def log_message(self,*a):pass
 def answer(self,data):
  raw=json.dumps(data).encode();self.send_response(200);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(raw)
 def do_GET(self):
  rows=[{'id':key,'name':name,'operations':['email.messages.list']}for key,name in names.items()if 'category=email' not in self.path or key not in unavailable]
  self.answer({'connections':rows})
 def do_POST(self):
  data=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  if self.path=='/fixture':
   names.update(data.get('names',{}));unavailable.clear();unavailable.update(data.get('unavailable',[]));self.answer({'ok':True})
  else:self.send_error(400)
with tempfile.TemporaryDirectory()as tmp:
 peer=http.server.ThreadingHTTPServer(('127.0.0.1',0),Peer);threading.Thread(target=peer.serve_forever,daemon=True).start()
 with socket.socket()as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 url=f'http://127.0.0.1:{port}';key=secrets.token_hex(32);device=secrets.token_hex(32);sources=pathlib.Path(tmp)/'sources.json';sources.write_text('[]')
 env=dict(os.environ,POCKET_DEVICE_TOKEN=device,POCKET_DB=tmp+'/db.sqlite',POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_PUBLIC_URL=url,POCKET_ADMIN_PROXY_KEY=key,POCKET_ADMIN_USERS='example-user',POCKET_CHAT_SOURCES=str(sources),SWITCHBOARD_URL=f'http://127.0.0.1:{peer.server_port}',SWITCHBOARD_TOKEN='fixture')
 p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 try:
  for _ in range(100):
   try:urllib.request.urlopen(url+'/health',timeout=.5).close();break
   except OSError:time.sleep(.05)
  shots=pathlib.Path(os.environ.get('SHOT_DIR','/tmp/pocket-email-management-qa'));shots.mkdir(parents=True,exist_ok=True)
  subprocess.run(['node',str(ROOT/'tests/email_settings_browser.cjs')],env=dict(os.environ,TEST_URL=url,PROXY_KEY=key,DEVICE_TOKEN=device,SHOT_DIR=str(shots),FIXTURE_URL=f'http://127.0.0.1:{peer.server_port}'),check=True,timeout=120)
 finally:p.terminate();p.wait();peer.shutdown()
