"""Mock-only chat contract test: no external service receives messages."""
import json, os, pathlib, socket, subprocess, tempfile, threading, time, urllib.request, urllib.error
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
ROOT = pathlib.Path(__file__).resolve().parents[1]
calls = []
class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        calls.append(body)
        if body['operationId'] == 'list': value = {'sessions':[{'id':'discovered-session','title':'Discovered agent'}]}
        elif body['operationId'] == 'history': value = {'messages': [{'id':'in-1','text':'Fixture response','author':'QA','created':1}]}
        elif body['arguments']['text'] == 'uncertain':
            self.send_response(502); self.end_headers(); return
        else: value = {'status':'accepted'}
        self.send_response(200); self.send_header('Content-Type','application/json'); self.end_headers(); self.wfile.write(json.dumps({'result':value}).encode())
mock = ThreadingHTTPServer(('127.0.0.1',0),Mock)
threading.Thread(target=mock.serve_forever,daemon=True).start()
with tempfile.TemporaryDirectory() as tmp:
    with socket.socket() as sock: sock.bind(('127.0.0.1',0)); port = sock.getsockname()[1]
    sources = pathlib.Path(tmp)/'sources.json'
    sources.write_text(json.dumps([{'id':'hermes-work','label':'Hermes/Werk','kind':'agent','connection':'fixture','sendOperation':'send','readOperation':'history','listOperation':'list','conversationsPointer':'/sessions'},{'id':'signal-private','label':'Signal/Privé','kind':'human','connection':'fixture','sendOperation':'send','readOperation':'history'}]))
    env = dict(os.environ, POCKET_DB=tmp+'/db.sqlite',POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_DEVICE_TOKEN='x'*32,POCKET_CHAT_SOURCES=str(sources),SWITCHBOARD_URL=f'http://127.0.0.1:{mock.server_port}',SWITCHBOARD_TOKEN='fixture')
    process = subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    def request(path, body=None, token='x'*32):
        req = urllib.request.Request(f'http://127.0.0.1:{port}'+path,data=None if body is None else json.dumps(body).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'})
        try:
            with urllib.request.urlopen(req,timeout=5) as r: return r.status,json.load(r)
        except urllib.error.HTTPError as e: return e.code,e.read().decode()
    try:
        for _ in range(100):
            try: request('/health'); break
            except OSError: time.sleep(.05)
        assert request('/v1/chat/sources',token='wrong')[0] == 401
        assert len(request('/v1/chat/sources')[1]['sources']) == 2
        conv = request('/v1/chat/conversations',{'sourceId':'hermes-work','target':'session-exact'})[1]
        assert conv == request('/v1/chat/conversations',{'sourceId':'hermes-work','target':'session-exact'})[1]
        other = request('/v1/chat/conversations',{'sourceId':'signal-private','target':'session-exact'})[1]
        assert conv['id'] != other['id']
        import uuid
        write = {'opId':str(uuid.uuid4()),'conversationId':conv['id'],'text':'fixture'}
        assert request('/v1/chat/messages',write)[1]['status'] == 'accepted'
        assert request('/v1/chat/messages',write)[1]['status'] == 'accepted'
        assert len(calls) == 1
        assert request('/v1/chat/messages',dict(write,conversationId=other['id']))[0] == 400
        uncertain = dict(write,opId=str(uuid.uuid4()),text='uncertain')
        assert request('/v1/chat/messages',uncertain)[1]['status'] == 'uncertain'
        assert request('/v1/chat/messages',uncertain)[1]['status'] == 'uncertain'
        assert len(calls) == 2
        assert calls[0]['arguments']['conversationId'] == 'session-exact'
        assert calls[0]['arguments']['idempotencyKey'] == write['opId']
        assert request('/v1/chat/conversations/'+conv['id']+'/messages')[1]['messages'][0]['text'] == 'Fixture response'
        process.terminate(); process.wait()
        process = subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        for _ in range(100):
            try: request('/health'); break
            except OSError: time.sleep(.05)
        assert request('/v1/chat/messages',uncertain)[1]['status'] == 'uncertain'
        assert len(calls) == 3
        discovered = request('/v1/chat/sources/hermes-work/conversations')[1]['conversations']
        assert any(c['title']=='Discovered agent' for c in discovered)
        discovered_again = request('/v1/chat/sources/hermes-work/conversations')[1]['conversations']
        assert discovered == discovered_again
        print('PASS: mixed sources, exact target, receipts, uncertain sends, restart, history, authentication')
    finally:
        process.terminate(); process.wait(); mock.shutdown()
