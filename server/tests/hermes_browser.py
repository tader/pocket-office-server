import os,json,pathlib,socket,subprocess,tempfile,secrets,time,urllib.request
ROOT=pathlib.Path(__file__).resolve().parents[1]
with tempfile.TemporaryDirectory()as tmp:
 with socket.socket()as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 url=f'http://127.0.0.1:{port}';key=secrets.token_hex(32);device=secrets.token_hex(32);sources=pathlib.Path(tmp)/'sources.json';sources.write_text('[]')
 env=dict(os.environ,POCKET_DEVICE_TOKEN=device,POCKET_DB=tmp+'/db.sqlite',POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_PUBLIC_URL=url,POCKET_ADMIN_PROXY_KEY=key,POCKET_ADMIN_USERS='example-user',POCKET_CHAT_SOURCES=str(sources))
 p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 try:
  for _ in range(100):
   try:urllib.request.urlopen(url+'/health',timeout=.5).close();break
   except OSError:time.sleep(.05)
  body={'cursor':0,'operations':[{'opId':'qa-browser','entityId':'qa-feedback','baseRevision':0,'kind':'feedback','payload':{'text':'Fixture feedback','status':'open','context':{'app':'Agenda','capturedAt':'2026-11-03T10:00:00Z','host':{'overlay':'menu','menuItem':'Ga naar'}},'image':''}}]}
  req=urllib.request.Request(url+'/v1/sync',data=json.dumps(body).encode(),headers={'Content-Type':'application/json','Authorization':'Bearer '+device});urllib.request.urlopen(req).close()
  shots=ROOT.parent/'output/qa';shots.mkdir(parents=True,exist_ok=True)
  subprocess.run(['node',str(ROOT/'tests/hermes_browser.cjs')],env=dict(os.environ,TEST_URL=url,PROXY_KEY=key,SHOT_DIR=str(shots)),check=True,timeout=120)
 finally:p.terminate();p.wait()
