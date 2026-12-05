"""Offline Switchboard SSE -> real server -> projection/own feed and auth/idle stop."""
import collections,datetime,json,os,pathlib,secrets,socket,sqlite3,subprocess,tempfile,threading,time,urllib.request,urllib.error,uuid
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
ROOT=pathlib.Path(__file__).resolve().parents[1]
class Hub:
 condition=threading.Condition();subscriptions={};events=[];head=0;stopped=False;auth=False;rate=False;title='Initial';healthy='Healthy';reads=collections.Counter();requests=0;refreshes=collections.Counter();refresh_result='completed'
 @classmethod
 def emit(cls,connection='a'):
  with cls.condition:
   cls.head+=1;row={'id':str(cls.head),'connectionId':connection,'category':'calendar','type':'invalidated','resourceType':'scope'};cls.events.extend([row,row]);cls.condition.notify_all();return cls.head
class Mock(BaseHTTPRequestHandler):
 def log_message(self,*args):pass
 def reply(self,value,status=200):
  self.send_response(status);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(json.dumps(value).encode())
 def check(self):
  Hub.requests+=1
  if self.headers.get('Authorization')!='Bearer fixture-token':self.reply({'error':{'code':'unauthorized'}},401);return False
  return True
 def do_DELETE(self):
  if not self.check():return
  id=self.path.split('/')[-1]
  with Hub.condition:Hub.subscriptions.pop(id,None);Hub.condition.notify_all()
  self.reply({'deleted':True})
 def do_GET(self):
  if not self.check():return
  if self.path.startswith('/api/contracts/v1/connections?'):
   ids=['a','b'] if 'calendar' in self.path else []
   return self.reply({'connections':[{'id':id,'name':id,'operations':['calendar.events.list','calendar.calendars.list']}for id in ids]})
  parts=self.path.split('/');id=parts[-2];sub=Hub.subscriptions.get(id)
  if not sub:return self.reply({'error':{'code':'subscription_not_found'}},404)
  if parts[-1]=='status':return self.reply({'sources':[{'connectionId':c,'reconciliation':{'status':'auth_required' if c=='a' and Hub.auth else 'unsupported'if c=='a'else'ready','nextAllowed':int(time.time()*1000)+900000},'native':{'status':'unsupported'}}for c in sub]})
  assert parts[-1]=='events',self.path
  self.send_response(200);self.send_header('Content-Type','text/event-stream');self.end_headers();cursor=int(self.headers.get('last-event-id','0'))
  try:
   while not Hub.stopped and id in Hub.subscriptions:
    with Hub.condition:rows=[r for r in Hub.events if int(r['id'])>cursor and r['connectionId']in sub];head=Hub.head
    for row in rows:self.wfile.write(('id: '+row['id']+'\r\nevent: change\r\ndata: '+json.dumps(row)+'\r\n\r\n').encode());self.wfile.flush();cursor=max(cursor,int(row['id']))
    self.wfile.write(('event: heartbeat\ndata: '+json.dumps({'cursor':head})+'\n\n').encode());self.wfile.flush();cursor=max(cursor,head)
    with Hub.condition:Hub.condition.wait(.1)
  except (BrokenPipeError,ConnectionResetError):pass
 def do_POST(self):
  if not self.check():return
  body=json.loads(self.rfile.read(int(self.headers.get('Content-Length','0')))or'{}')
  if self.path=='/api/contracts/v1/subscriptions':
   id=str(uuid.uuid4());Hub.subscriptions[id]=body['connections'];return self.reply({'id':id,'cursor':Hub.head},201)
  if self.path.endswith('/activity'):return self.reply({'saved':True})
  if self.path.endswith('/refresh'):
   Hub.refreshes[body['connectionId']]+=1
   return self.reply({'status':Hub.refresh_result,**({'retryAfterMs':120000}if Hub.refresh_result in ['deferred','failed']else{})})
  assert self.path.endswith('/contracts/v1/call'),self.path
  connection=self.path.split('/')[3];operation=body['operation'];assert operation=='calendar.events.list',operation
  Hub.reads[connection]+=1
  if connection=='a' and Hub.auth:return self.reply({'error':{'code':'authentication_required'}},409)
  if connection=='a' and Hub.rate:return self.reply({'error':{'code':'rate_limited','retryAfterMs':120000}},429)
  date=datetime.date.today().isoformat();self.reply({'items':[{'id':'event-'+connection,'calendarId':'cal','version':'v1','title':Hub.title if connection=='a' else Hub.healthy,'start':{'dateTime':date+'T09:00:00Z','timeZone':'UTC'},'end':{'dateTime':date+'T10:00:00Z','timeZone':'UTC'}}],'coverage':{'complete':True}})
def until(predicate):
 end=time.monotonic()+12
 while True:
  try:
   if predicate():return
  except (OSError,urllib.error.URLError):pass
  if time.monotonic()>end:raise AssertionError('Fixture condition timed out')
  time.sleep(.05)
mock=ThreadingHTTPServer(('127.0.0.1',0),Mock);mock.daemon_threads=True;threading.Thread(target=mock.serve_forever,daemon=True).start()
with tempfile.TemporaryDirectory()as tmp:
 with socket.socket()as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 url=f'http://127.0.0.1:{port}';device=secrets.token_hex(32);proxy=secrets.token_hex(32);sources=pathlib.Path(tmp)/'sources.json';sources.write_text('[]');dbpath=tmp+'/db.sqlite';hub=f'http://127.0.0.1:{mock.server_port}'
 env=dict(os.environ,POCKET_DB=dbpath,POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_DEVICE_TOKEN=device,POCKET_ADMIN_PROXY_KEY=proxy,POCKET_ADMIN_USERS='example-user',POCKET_PUBLIC_URL=url,POCKET_CHAT_SOURCES=str(sources),SWITCHBOARD_URL=hub,SWITCHBOARD_TOKEN='fixture-token')
 process=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE)
 def api(path,body=None):
  headers={'Content-Type':'application/json'}
  if path.startswith('/admin/'):headers.update({'Remote-User':'example-user','X-Gemini-Proxy-Key':proxy,'Origin':url,'X-Gemini-Request':'1'})
  else:headers['Authorization']='Bearer '+device
  try:
   with urllib.request.urlopen(urllib.request.Request(url+path,data=None if body is None else json.dumps(body).encode(),headers=headers),timeout=5)as r:return r.status,json.load(r)
  except urllib.error.HTTPError as e:return e.code,e.read().decode()
 def sql(query,args=()):
  with sqlite3.connect(dbpath)as db:return db.execute(query,args).fetchall()
 def titles():return[e['payload'].get('title')for e in api('/admin/state')[1]['entities']if e['kind']=='agenda-item'and not e['deleted']]
 try:
  until(lambda:process.poll()is None and (api('/health')[0]==200))
  configs={};ids={}
  for conn in ['a','b']:
   cfg={'provider':'contract','contract':True,'connection':conn,'calendarId':'cal','timezone':'Europe/Amsterdam','enabled':True};configs[conn]=cfg;ids[conn]=api('/admin/calendars',{'config':cfg})[1]['id']
  time.sleep(.2);assert Hub.requests==0,'No provider or control work before foreground activity'
  client=str(uuid.uuid4());api('/v1/live/activity',{'clientId':client,'active':True});until(lambda:'Initial'in titles()and'Healthy'in titles());until(lambda:not sql('SELECT * FROM upstream_dirty'))
  assert all(s['status']=='ready'and s['nextAllowed']==0 for s in api('/v1/live/state')[1]['sources']),'Collector scheduling must not block direct reads, including native-only sources'
  lease=api('/v1/live/state')[1]['activity']['pollUntil']
  assert api('/v1/live/refresh',{})[1]['queued']==2
  until(lambda:sum(Hub.refreshes.values())==2)
  until(lambda:not sql('SELECT * FROM live_refresh WHERE pending=1'))
  assert api('/v1/live/refresh',{})[1]['queued']==0,'Repeated refresh must coalesce'
  assert api('/v1/live/state')[1]['activity']['pollUntil']==lease,'Manual refresh must not renew foreground lease'
  assert dict(Hub.refreshes)=={'a':1,'b':1}
  before=Hub.reads['a'];Hub.title='After push';cursor=Hub.emit();until(lambda:'After push'in titles());until(lambda:not sql('SELECT * FROM upstream_dirty'));assert Hub.reads['a']==before+1,(Hub.reads,before)
  assert int(sql('SELECT cursor FROM upstream_live')[0][0])>=cursor
  before=Hub.reads['a'];Hub.auth=True;Hub.emit();until(lambda:any(s['connectionId']=='a'and s['status']=='auth_required'for s in api('/v1/live/state')[1]['sources']))
  failed=Hub.reads['a'];assert failed==before+1
  Hub.healthy='Still healthy';Hub.emit('b');Hub.emit('a');until(lambda:'Still healthy'in titles());time.sleep(1.1);assert Hub.reads['a']==failed,'Auth pause must stop further source reads'
  configs['a']['label']='Recheck while paused';api('/admin/calendars',{'id':ids['a'],'config':configs['a']});time.sleep(1.2);assert Hub.reads['a']==failed,'Config/heartbeats do not bypass provider auth pause'
  Hub.auth=False;Hub.title='Recovered';configs['a']['label']='Recovered source';api('/admin/calendars',{'id':ids['a'],'config':configs['a']});until(lambda:'Recovered'in titles())
  Hub.rate=True;Hub.emit('a');until(lambda:sql("SELECT next_retry FROM upstream_sources WHERE connection='a' AND status='backoff'"));assert sql("SELECT next_retry FROM upstream_sources WHERE connection='a'")[0][0]-time.time()*1000>110000
  limited=Hub.reads['a'];configs['a']['label']='Rate status';api('/admin/calendars',{'id':ids['a'],'config':configs['a']});time.sleep(1.2);assert Hub.reads['a']==limited
  Hub.rate=False
  with sqlite3.connect(dbpath)as db:db.execute('UPDATE live_refresh SET requested=0');db.commit()
  Hub.refresh_result='deferred';before_refresh=dict(Hub.refreshes)
  assert api('/v1/live/refresh',{})[1]['queued']==1,'Paused source must not be manually refreshed'
  until(lambda:Hub.refreshes['b']==before_refresh['b']+1)
  until(lambda:not sql('SELECT * FROM live_refresh WHERE pending=1'))
  assert sql("SELECT status,next_retry FROM upstream_sources WHERE connection='b'")==[('ready',0)],'Deferred collection is a scheduling budget, not a failed resource read'
  with sqlite3.connect(dbpath)as db:db.execute('UPDATE live_refresh SET requested=0');db.commit()
  Hub.refresh_result='failed'
  assert api('/v1/live/refresh',{})[1]['queued']==1
  until(lambda:sql("SELECT next_retry FROM upstream_sources WHERE connection='b' AND status='backoff'"))
  assert sql("SELECT next_retry FROM upstream_sources WHERE connection='b'")[0][0]-time.time()*1000>110000
  assert Hub.refreshes['a']==before_refresh['a']
  assert api('/v1/live/refresh',{})[1]['queued']==0,'Provider failure must stop manual retry'
  with sqlite3.connect(dbpath)as db:db.execute('UPDATE live_clients SET active_until=0,poll_until=0');db.commit()
  until(lambda:not Hub.subscriptions);before=Hub.requests;time.sleep(1.2);assert Hub.requests==before,'Idle SSE must not renew upstream activity'
  # Changing the root credential stops at authentication and cannot spin on activity posts.
  api('/admin/settings',{'switchboardUrl':hub,'switchboardToken':'invalid-root-token'});api('/v1/live/activity',{'clientId':client,'active':True});until(lambda:sql("SELECT binding FROM upstream_control WHERE status='auth_required'"));before=Hub.requests
  api('/v1/live/activity',{'clientId':client,'active':True});time.sleep(1.2);assert Hub.requests==before,'Root auth pause must persist despite heartbeat'
  serialized=json.dumps(sql('SELECT payload FROM live_events'));assert 'After push'not in serialized and 'PRIVATE'not in serialized and device not in serialized
  print('PASS: upstream SSE -> durable cursor/dirty queue -> stable calendar/own feed, duplicate suppression, source auth isolation/recovery, Retry-After, idle and root-auth stop; offline only')
 except Exception:
  print('FIXTURE diagnostics',dict(Hub.reads),sql('SELECT status,next_retry FROM upstream_control'),sql('SELECT connection,status,next_retry FROM upstream_sources'),sql('SELECT * FROM upstream_dirty'),len(Hub.subscriptions),flush=True)
  raise
 finally:
  process.terminate();process.wait(timeout=5);Hub.stopped=True
  with Hub.condition:Hub.condition.notify_all()
  mock.shutdown()
