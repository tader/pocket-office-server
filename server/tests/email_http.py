"""Email integration: actual server, fake shared-contract peer, no provider calls."""
import os,json,pathlib,socket,subprocess,tempfile,secrets,time,urllib.request,urllib.error,uuid,threading,http.server
ROOT=pathlib.Path(__file__).resolve().parents[1]
operations=['email.mailboxes.list','email.messages.list','email.messages.get','email.messages.send','email.messages.reply','email.messages.update']
calls=[];freeze=threading.Event();discovery_entered=threading.Event();discovery_release=threading.Event();block=threading.Event();entered=threading.Event()
class Peer(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args):pass
 def answer(self,data,status=200):
  raw=json.dumps(data).encode();self.send_response(status);self.send_header('Content-Type','application/json');self.end_headers()
  try:self.wfile.write(raw)
  except BrokenPipeError:pass
 def do_GET(self):
  if self.path=='/api/contracts/v1/connections?category=email':
   if freeze.is_set():freeze.clear();discovery_entered.set();discovery_release.wait(20)
   self.answer({'connections':[{'id':id,'name':id,'operations':operations}for id in ['mail-a','mail-b']]})
  else:self.answer({'connections':[]})
 def do_POST(self):
  v=json.loads(self.rfile.read(int(self.headers['Content-Length'])));calls.append((self.path,v,self.server.server_port));op=v.get('operation');args=v.get('arguments',{})
  if op=='email.mailboxes.list':self.answer({'items':[{'id':'inbox/1','name':'Inbox','kind':'folder','role':'inbox'}],'coverage':{'complete':True}})
  elif op=='email.messages.list':self.answer({'items':[{'id':'m/1','subject':'Mail','from':[{'address':'a@example.invalid'}],'to':[],'text':'hello','collectionIds':['inbox/1'],'isRead':False,'draft':False,'contentState':'available'}],'nextCursor':'next-2','coverage':{'complete':False}})
  elif op=='email.messages.get':self.answer({'id':args['id'],'subject':'Mail','from':[],'to':[],'text':'safe body','collectionIds':[],'isRead':True,'draft':False,'contentState':'available'})
  elif op in operations:
   if args.get('subject')=='crash':entered.set();block.wait(20)
   if args.get('subject')=='uncertain':self.answer({'error':{'code':'provider_unavailable'}},503)
   else:self.answer({'status':'accepted','resourceId':'sent-1'})
  else:self.answer({'error':{'code':'unsupported'}},400)
with tempfile.TemporaryDirectory()as tmp:
 peer=http.server.ThreadingHTTPServer(('127.0.0.1',0),Peer);threading.Thread(target=peer.serve_forever,daemon=True).start()
 with socket.socket()as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
 base=f'http://127.0.0.1:{port}';token=secrets.token_hex(24);proxy_key=secrets.token_hex(32)
 env=dict(os.environ,POCKET_DB=tmp+'/db',POCKET_DEVICE_TOKEN=token,POCKET_LISTEN=f'127.0.0.1:{port}',SWITCHBOARD_URL=f'http://127.0.0.1:{peer.server_port}',SWITCHBOARD_TOKEN='fixture',POCKET_ADMIN_PROXY_KEY=proxy_key,POCKET_PUBLIC_URL=base,POCKET_CHAT_SOURCES='',POCKET_ADMIN_USERS='example-user')
 def start():
  p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  for _ in range(100):
   try:request('/health',auth=False);return p
   except OSError:time.sleep(.05)
  raise AssertionError('Server not ready')
 binding=None
 def request(path,body=None,auth=True):
  if binding and path.startswith('/v1/email/accounts/'):
   path+=('&'if '?'in path else'?')+'binding='+binding
   if body is not None:body=dict(body,binding=body.get('binding',binding))
  h={'Content-Type':'application/json'}
  if auth:h['Authorization']='Bearer '+token
  with urllib.request.urlopen(urllib.request.Request(base+path,headers=h,data=json.dumps(body).encode()if body is not None else None),timeout=30)as r:return json.load(r)
 def error(code,path,body=None,auth=True):
  try:request(path,body,auth);raise AssertionError('Expected HTTP error')
  except urllib.error.HTTPError as e:assert e.code==code,(e.code,e.read())
 headers={'Remote-User':'example-user','X-Gemini-Proxy-Key':proxy_key,'Origin':base,'X-Gemini-Request':'1','Content-Type':'application/json'}
 def admin(path,body=None):
  with urllib.request.urlopen(urllib.request.Request(base+path,headers=headers,data=json.dumps(body).encode()if body is not None else None),timeout=10)as r:return json.load(r)
 def admin_error(code,path,body):
  try:admin(path,body);raise AssertionError('Expected HTTP error')
  except urllib.error.HTTPError as e:assert e.code==code,(e.code,e.read())
 def action(subject='test'):return {'opId':str(uuid.uuid4()),'operation':'email.messages.send','arguments':{'subject':subject,'to':[{'address':'self@example.invalid'}],'text':'body'}}
 p=start()
 try:
  for path in ['/v1/email/accounts','/v1/email/accounts/mail-a/mailboxes','/v1/email/accounts/mail-a/messages','/v1/email/accounts/mail-a/messages/m%2F1','/v1/email/accounts/mail-a/actions/'+str(uuid.uuid4())]:error(401,path,auth=False)
  error(401,'/v1/email/accounts/mail-a/actions',action(),False)
  # New connections are off (opt-in, like calendars) until the web UI enables them.
  assert request('/v1/email/accounts')['connections']==[];assert admin('/admin/email-accounts')['accounts'][0]['enabled'] is False
  saved=admin('/admin/email-accounts',{'opId':str(uuid.uuid4()),'revision':0,'accounts':[{'id':'mail-a','enabled':True,'displayName':' Werk '},{'id':'mail-b','enabled':True}]});assert saved['revision']==1
  accounts=request('/v1/email/accounts');binding=accounts['binding'];assert len(accounts['connections'])==2
  assert {(c['id'],c['displayName'],c['name'])for c in accounts['connections']}=={('mail-a','Werk','mail-a'),('mail-b','mail-b','mail-b')}
  assert request('/v1/email/accounts/mail-a/mailboxes')['items'][0]['id']=='inbox/1'
  messages=request('/v1/email/accounts/mail-a/messages?collectionId=inbox%2F1&cursor=previous');assert messages['nextCursor']=='next-2';assert calls[-1][1]['arguments']['collectionId']=='inbox/1';assert calls[-1][1]['arguments']['cursor']=='previous'
  assert request('/v1/email/accounts/mail-a/messages/m%2F1')['id']=='m/1'
  error(403,'/v1/email/accounts/not-allowed/messages');error(400,'/v1/email/accounts/mail-a/actions',{'opId':str(uuid.uuid4()),'operation':'anything','arguments':{}})
  body=action();before=len(calls);receipt=request('/v1/email/accounts/mail-a/actions',body);assert receipt['status']=='accepted';assert request('/v1/email/accounts/mail-a/actions',body)==receipt;assert len(calls)==before+1
  assert request('/v1/email/accounts/mail-a/actions/'+body['opId'])==receipt;kept=(body,receipt)
  error(400,'/v1/email/accounts/mail-b/actions',body);error(404,'/v1/email/accounts/mail-b/actions/'+body['opId']);changed=json.loads(json.dumps(body));changed['arguments']['text']='changed';error(400,'/v1/email/accounts/mail-a/actions',changed)
  body=action('uncertain');before=len(calls);assert request('/v1/email/accounts/mail-a/actions',body)['status']=='uncertain';assert request('/v1/email/accounts/mail-a/actions',body)['status']=='uncertain';assert len(calls)==before+1
  error(409,'/v1/email/accounts/mail-a/actions',action('blocked-during-backoff'))
  # A process death after reservation cannot cause provider resend after restart.
  body=action('crash');before=len(calls)
  def crash_request():
   try:request('/v1/email/accounts/mail-b/actions',body)
   except Exception:pass
  t=threading.Thread(target=crash_request,daemon=True);t.start();assert entered.wait(10);p.kill();p.wait();block.set();t.join(2);p=start();assert request('/v1/email/accounts/mail-b/actions',body)['status']=='uncertain';assert len(calls)==before+1
  assert request('/v1/email/accounts/mail-a/actions/'+str(uuid.uuid4()))['code']=='not_recorded'
  # Rename keeps binding, receipts and reads; disable hides and refuses; nothing keyed on the name.
  rev=admin('/admin/email-accounts')['revision']
  admin_error(409,'/admin/email-accounts',{'opId':str(uuid.uuid4()),'revision':rev-1,'accounts':[{'id':'mail-b','enabled':False}]})
  admin_error(400,'/admin/email-accounts',{'opId':str(uuid.uuid4()),'revision':rev,'accounts':[{'id':'mail-b','enabled':True,'displayName':'werk'}]})
  admin('/admin/email-accounts',{'opId':str(uuid.uuid4()),'revision':rev,'accounts':[{'id':'mail-b','enabled':True,'displayName':'Privé'}]})
  renamed=request('/v1/email/accounts');assert renamed['binding']==binding;assert [c['displayName']for c in renamed['connections']if c['id']=='mail-b']==['Privé']
  assert request('/v1/email/accounts/mail-b/mailboxes')['items'][0]['id']=='inbox/1'
  admin('/admin/email-accounts',{'opId':str(uuid.uuid4()),'revision':rev+1,'accounts':[{'id':'mail-a','enabled':False,'displayName':'Werk'}]})
  assert [c['id']for c in request('/v1/email/accounts')['connections']]==['mail-b'];before=len(calls)
  assert request('/v1/email/accounts/mail-a/actions/'+kept[0]['opId'])==kept[1];assert request('/v1/email/accounts/mail-a/actions',kept[0])==kept[1]
  error(403,'/v1/email/accounts/mail-a/messages');error(403,'/v1/email/accounts/mail-a/actions',action());assert len(calls)==before
  admin('/admin/email-accounts',{'opId':str(uuid.uuid4()),'revision':rev+2,'accounts':[{'id':'mail-a','enabled':True,'displayName':'Werk'}]})
  print('PASS: email account settings (opt-in default, rename keeps binding/receipts/reads, disable refuses reads/writes, 409 stale revision, unique names)')
  # Discovery authorization cannot be transferred to a replacement Switchboard.
  replacement=http.server.ThreadingHTTPServer(('127.0.0.1',0),Peer);threading.Thread(target=replacement.serve_forever,daemon=True).start();before=len(calls);result=[];freeze.set();old_binding=binding;stale_body=action()
  def stale_write():
   try:request('/v1/email/accounts/mail-a/actions',stale_body);result.append('unexpected-send')
   except urllib.error.HTTPError as e:result.append(e.code)
  t=threading.Thread(target=stale_write,daemon=True);t.start();assert discovery_entered.wait(10)
  payload=json.dumps({'switchboardUrl':f'http://127.0.0.1:{replacement.server_port}','switchboardToken':'replacement'}).encode()
  with urllib.request.urlopen(urllib.request.Request(base+'/admin/settings',headers=headers,data=payload),timeout=10)as r:assert r.status==200
  discovery_release.set();t.join(10);assert result==[409];assert len(calls)==before
  binding=request('/v1/email/accounts')['binding'];assert binding!=old_binding;stale_body['binding']=old_binding;error(409,'/v1/email/accounts/mail-a/actions',stale_body);assert len(calls)==before;replacement.shutdown()
  print('PASS: auth, shared-contract discovery, opaque IDs, account isolation, pagination, durable writes/replay, uncertain outcome, crash after reservation; no real mail sent')
 finally:p.terminate();p.wait();block.set();peer.shutdown()
