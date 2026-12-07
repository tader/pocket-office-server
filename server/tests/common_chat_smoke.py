"""Common Messaging over actual server HTTP; providers are offline fixtures only."""
import json,os,pathlib,socket,sqlite3,subprocess,tempfile,threading,time,urllib.request,urllib.error,uuid
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
ROOT=pathlib.Path(__file__).resolve().parents[1]
class Mock(BaseHTTPRequestHandler):
 calls=[]; mode='normal'
 def log_message(self,*args):pass
 def reply(self,v,status=200):
  self.send_response(status);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(json.dumps(v).encode())
 def do_GET(self):
  if self.path=='/api/connections/common/contracts/v1':return self.reply({'operations':[{'name':'messaging.reactions.update','readOnly':False}]})
  assert self.path=='/api/contracts/v1/connections?category=messaging',self.path
  self.reply({'connections':[{'id':'common','name':'Any messaging service'}]})
 def do_POST(self):
  assert self.path=='/api/connections/common/contracts/v1/call',self.path
  assert self.headers['Authorization']=='Bearer fixture'
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])));self.calls.append(body)
  op=body['operation'];args=body['arguments'];assert 'limit' not in args,args
  row={'id':'channel/exact','title':'Common conversation','kind':'channel','unread':None}
  if op=='messaging.conversations.get':
   if args['id']=='missing':return self.reply({'error':{'code':'not_found'}},404)
   if self.mode=='mismatch':row['id']='wrong'
   return self.reply(row)
  if op=='messaging.conversations.list':
   assert args=={} or args=={'cursor':'opaque+/=cursor'}
   if args:row=dict(row,id='second',title='Second')
   result={'items':[row],'coverage':{'complete':False,'reason':'cached history'}}
   if not args:result['nextCursor']='opaque+/=cursor'
   if self.mode=='bad-page':result['items'].append({'id':'bad'})
   return self.reply(result)
  if op=='messaging.messages.list':
   assert args['conversationId']=='channel/exact'
   if 'threadId' in args:assert args['threadId']=='thread/exact'
   items=[{'id':'m1','conversationId':'channel/exact','text':'Private fixture text','authorId':'someone','authorDisplayName':'Saved contact','createdAt':'2026-11-04T10:00:00Z','contentState':'available','contentType':'text','isOwn':False,'threadId':'thread/exact','reactions':[{'emoji':'👍','count':2,'me':False,'users':[{'id':'u1','displayName':'Ada'}],'usersComplete':False}]},
    {'id':'m2','conversationId':'channel/exact','text':'MUST NOT LEAK','authorId':None,'createdAt':None,'contentState':'restricted','contentType':'media','isOwn':None}]
   if self.mode=='wrong-destination':items[0]['conversationId']='other'
   return self.reply({'items':items,'coverage':{'complete':False,'reason':'bounded cache'},'nextCursor':'older+/=opaque'})
  if op=='messaging.threads.list':return self.reply({'items':[{'id':'thread/exact','conversationId':'channel/exact','title':'A thread','replyCount':2}],'coverage':{'complete':False}})
  if op=='messaging.reactions.update':
   assert body['idempotencyKey'] and args['conversationId']=='channel/exact' and args['messageId']=='m1'
   if args['emoji']=='❓':return self.reply({'status':'uncertain'})
   if args['emoji']=='🛑':return self.reply({'error':{'code':'permission_denied'}},403)
   return self.reply({'status':'accepted'})
  assert op=='messaging.messages.send',op
  assert body['idempotencyKey'];assert 'idempotencyKey' not in args
  assert args['conversationId']=='channel/exact'
  if args['text']=='uncertain':return self.reply({'error':{'code':'source_unavailable'}},502)
  if args['text']=='rejected':return self.reply({'status':'rejected','code':'permission_denied'})
  return self.reply({'status':'accepted','resourceId':'sent-exact','version':'v1'})
mock=ThreadingHTTPServer(('127.0.0.1',0),Mock);threading.Thread(target=mock.serve_forever,daemon=True).start()
with tempfile.TemporaryDirectory()as tmp:
 with socket.socket()as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 url=f'http://127.0.0.1:{port}';db=tmp+'/db.sqlite';source={'id':'common-source','connection':'common','kind':'human','label':'Any service','contract':True,'enabled':True,'allowSend':False}
 sources=pathlib.Path(tmp)/'sources.json';sources.write_text(json.dumps([source]))
 env=dict(os.environ,POCKET_DB=db,POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_DEVICE_TOKEN='x'*32,POCKET_CHAT_SOURCES=str(sources),POCKET_ADMIN_PROXY_KEY='p'*32,POCKET_ADMIN_USERS='example-user',POCKET_PUBLIC_URL=url,SWITCHBOARD_URL=f'http://127.0.0.1:{mock.server_port}',SWITCHBOARD_TOKEN='fixture')
 def request(path,body=None,extra_headers=None):
  headers={'Content-Type':'application/json','Authorization':'Bearer '+'x'*32}
  if path.startswith('/admin/'):headers.update({'Remote-User':'example-user','X-Gemini-Proxy-Key':'p'*32,'X-Gemini-Request':'1','Origin':url})
  if extra_headers:headers.update(extra_headers)
  req=urllib.request.Request(url+path,data=None if body is None else json.dumps(body).encode(),headers=headers)
  try:
   with urllib.request.urlopen(req,timeout=5)as r:return r.status,json.load(r)
  except urllib.error.HTTPError as e:return e.code,e.read().decode()
 def start():
  p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  for _ in range(100):
   try:request('/health');return p
   except OSError:time.sleep(.05)
  raise RuntimeError('Startup failed')
 def create(target='channel/exact'):return request('/v1/chat/conversations',{'sourceId':source['id'],'target':target})
 p=start()
 try:
  assert request('/admin/contracts/connections?category=messaging')[1]['connections'][0]['id']=='common'
  assert request('/v1/chat/sources')[1]['sources'][0]['canSend'] is False
  assert create('missing')[0]==404
  Mock.mode='mismatch';assert create()[0]==400;assert request('/v1/chat/conversations')[1]['conversations']==[]
  cursor=request('/v1/live/state')[1]['cursor']
  Mock.mode='normal';status,conv=create();assert status==200,(status,conv);assert conv['target']=='channel/exact'
  created_cursor=request('/v1/live/state')[1]['cursor'];assert created_cursor>cursor
  assert any(e['resource']=='chat' for e in request('/v1/live/changes?cursor='+str(cursor))[1]['changes'])
  assert create()[1]['id']==conv['id']
  assert request('/v1/live/state')[1]['cursor']==created_cursor,'Idempotent discovery must not create a push loop'
  # Existing local identities survive migration of discovery to the shared contract.
  with sqlite3.connect(db)as d:d.execute('INSERT INTO chat_conversations VALUES(?,?,?,?)',('preexisting',source['id'],'second','Old title'))
  path='/v1/chat/sources/common-source/conversations'
  page=request(path)[1];assert page['conversations'][0]['id']==conv['id'];assert page['coverage']['complete'] is False;assert page['nextCursor']=='opaque+/=cursor'
  page=request(path+'?cursor=opaque%2B%2F%3Dcursor')[1];assert page['conversations'][0]['id']=='preexisting';assert page['conversations'][0]['title']=='Second'
  Mock.mode='bad-page';assert request(path)[0]==400
  assert all(c['target']!='bad' for c in request('/v1/chat/conversations')[1]['conversations'])
  Mock.mode='normal';history='/v1/chat/conversations/'+conv['id']+'/messages'
  messages=request(history+'?threadId=thread%2Fexact&cursor=older')[1]
  assert messages['nextCursor']=='older+/=opaque';assert messages['coverage']['complete'] is False
  assert messages['messages'][0]['author']=='Saved contact'
  assert messages['messages'][0]['authorId']=='someone'
  assert messages['messages'][0]['authorDisplayName']=='Saved contact'
  assert messages['messages'][0]['reactions'][0]['users']==[{'id':'u1','displayName':'Ada'}]
  assert messages['messages'][0]['reactions'][0]['usersComplete'] is False
  assert messages['messages'][0]['created']==1793786400000
  assert messages['messages'][0]['threadId']=='thread/exact';assert messages['messages'][1]['text']=='';assert 'MUST NOT LEAK' not in json.dumps(messages)
  threads=request('/v1/chat/conversations/'+conv['id']+'/threads')[1];assert threads['threads'][0]['id']=='thread/exact';assert threads['coverage']['complete'] is False
  Mock.mode='wrong-destination';assert request(history)[0]==400;Mock.mode='normal'
  write={'opId':str(uuid.uuid4()),'conversationId':conv['id'],'text':'fixture','threadId':'thread/exact','replyToId':'root/exact'}
  before=len(Mock.calls);assert request('/v1/chat/messages',write)[0]==403;assert len(Mock.calls)==before
  capability='/v1/chat/conversations/'+conv['id']+'/reaction-capability'
  assert request(capability)[1]['available'] is False
  source['allowSend']=True;assert request('/admin/chat-sources',{'sources':[source]})[0]==200
  assert request(capability)[1]['available'] is True
  reaction={'opId':str(uuid.uuid4()),'conversationId':conv['id'],'messageId':'m1','emoji':'👍','remove':False}
  assert request('/v1/chat/reactions',reaction)[1]['status']=='accepted'
  before=len(Mock.calls);assert request('/v1/chat/reactions',reaction)[1]['status']=='accepted';assert len(Mock.calls)==before
  assert request('/v1/chat/reactions',dict(reaction,remove=True))[0]==409
  remove=dict(reaction,opId=str(uuid.uuid4()),remove=True);assert request('/v1/chat/reactions',remove)[1]['status']=='accepted'
  uncertain_reaction=dict(reaction,opId=str(uuid.uuid4()),emoji='❓');assert request('/v1/chat/reactions',uncertain_reaction)[1]['status']=='uncertain'
  before=len(Mock.calls);assert request('/v1/chat/reactions',uncertain_reaction)[1]['status']=='uncertain';assert len(Mock.calls)==before
  refused=dict(reaction,opId=str(uuid.uuid4()),emoji='🛑');assert request('/v1/chat/reactions',refused)[1]['status']=='rejected'
  result=request('/v1/chat/messages',write);assert result[1]['status']=='accepted',result;assert result[1]['resourceId']=='sent-exact';assert Mock.calls[-1]['arguments']['threadId']=='thread/exact'
  before=len(Mock.calls);assert request('/v1/chat/messages',write)[1]==result[1];assert len(Mock.calls)==before
  for change in [{'threadId':'another'},{'replyToId':'another'},{'text':'another'}]:assert request('/v1/chat/messages',dict(write,**change))[0]==400
  assert request('/v1/chat/messages',{k:v for k,v in write.items()if k!='threadId'})[0]==400
  rejected=dict(write,opId=str(uuid.uuid4()),text='rejected');assert request('/v1/chat/messages',rejected)[1]['status']=='rejected'
  uncertain=dict(write,opId=str(uuid.uuid4()),text='uncertain');assert request('/v1/chat/messages',uncertain)[1]['status']=='uncertain'
  # Identity and transport cannot be silently reassigned once a conversation exists.
  assert request('/admin/chat-sources',{'sources':[dict(source,contract=False)]})[0]==400
  source['enabled']=False;assert request('/admin/chat-sources',{'sources':[source]})[0]==200
  before=len(Mock.calls)
  denied=request(history);assert denied==(409,'Source is disabled'),denied
  assert len(Mock.calls)==before,'A disabled shared source must not call its provider reader'
  cached=request('/v1/chat/human-conversations')[1]['conversations']
  assert next(c for c in cached if c['id']==conv['id'])['enabled'] is False
  assert len(Mock.calls)==before,'The disabled directory row is cached, not a provider read'
  # The narrow broker's final source and dataset guards still run before that handler.
  scoped={'X-Pocket-Human-Source':source['id'],'X-Pocket-Human-Connection':source['connection']}
  denied=request(history,extra_headers=scoped);assert denied==(403,'chat_human_source_changed'),denied
  identity=request('/v1/capabilities')[1]['dataset']
  stale=dict(scoped,**{'X-Pocket-Dataset':identity['datasetId'],'X-Pocket-Generation':str(uuid.uuid4())})
  denied=request(history,extra_headers=stale);assert denied==(409,'chat_dataset_changed'),denied
  assert len(Mock.calls)==before,'Final source/dataset refusals must perform zero provider calls'
  assert request('/v1/chat/messages',dict(write,opId=str(uuid.uuid4())))[0]==409
  before=len(Mock.calls);assert request('/v1/chat/messages',write)[1]==result[1];assert len(Mock.calls)==before
  p.terminate();p.wait();p=start()
  assert request('/v1/chat/messages',uncertain)[1]['status']=='uncertain'
  assert request('/v1/chat/messages',rejected)[1]['status']=='rejected'
  assert request('/v1/chat/messages',write)[1]==result[1];assert len(Mock.calls)==before
  old=dict(write,opId=str(uuid.uuid4()),text='legacy receipt');old.pop('threadId');old.pop('replyToId')
  with sqlite3.connect(db)as d:d.execute('INSERT INTO chat_writes VALUES(?,?,?,?)',(old['opId'],conv['id'],old['text'],'accepted'))
  assert request('/v1/chat/messages',old)[1]['status']=='accepted';assert len(Mock.calls)==before
  assert request('/v1/chat/messages',dict(old,threadId='different'))[0]==400
  # A crash after reservation remains uncertain without a second provider send.
  crash=dict(write,opId=str(uuid.uuid4()),text='crash')
  with sqlite3.connect(db)as d:
   args=json.dumps({'conversationId':'channel/exact','text':'crash','threadId':'thread/exact','replyToId':'root/exact'},sort_keys=True,separators=(',',':'))
   d.execute('INSERT INTO chat_writes VALUES(?,?,?,?)',(crash['opId'],conv['id'],'crash','uncertain'))
   d.execute('INSERT INTO chat_contract_writes VALUES(?,?,NULL)',(crash['opId'],args))
  assert request('/v1/chat/messages',crash)[1]['status']=='uncertain';assert len(Mock.calls)==before
  feed=request('/v1/live/changes?cursor=0')[1];assert 'Private fixture' not in json.dumps(feed)
  if os.environ.get('RUN_BROWSER')=='1':
   subprocess.run(['node',str(ROOT/'tests/common_chat_browser.cjs')],env=dict(os.environ,TEST_URL=url,PROXY_KEY='p'*32,SHOT_DIR=str(ROOT.parent/'output/qa')),check=True,timeout=90)
  print('PASS: common Messaging discovery, stable IDs, exact destination, pagination/threads/coverage, redaction, opt-in sending, durable accepted/rejected/uncertain receipts, restart, disabled source, transport guard; offline only')
 finally:p.terminate();p.wait();mock.shutdown()
