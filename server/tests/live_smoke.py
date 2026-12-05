"""Real server HTTP/SSE, durable metadata, activity and common Calendar; offline only."""
import datetime,json,os,pathlib,secrets,socket,sqlite3,subprocess,tempfile,threading,time,unittest,urllib.request,urllib.error,uuid
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
ROOT=pathlib.Path(__file__).resolve().parents[1]
class Mock(BaseHTTPRequestHandler):
 mode='normal';calls=[]
 def log_message(self,*args):pass
 def reply(self,value,status=200):
  self.send_response(status);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(json.dumps(value).encode())
 def do_GET(self):
  assert self.path.startswith('/api/contracts/v1/connections?category=calendar'),self.path
  self.reply({'connections':[{'id':'fixture','name':'Any calendar service'}]})
 def do_POST(self):
  assert self.headers['Authorization']=='Bearer fixture-token'
  v=json.loads(self.rfile.read(int(self.headers['Content-Length'])));self.calls.append(v)
  if self.path=='/api/call':
   assert v['method']=='GET'
   date=datetime.date.today().isoformat()
   event={'id':'event','start':{'dateTime':date+'T09:00:00Z'},'end':{'dateTime':date+'T10:00:00Z'}}
   google='googleapis.com'in v['url'];event['summary'if google else'subject']='PRIVATE CALENDAR TITLE'
   return self.reply({'status':200,'body':json.dumps({'items'if google else'value':[event]})})
  assert self.path=='/api/connections/fixture/contracts/v1/call',self.path
  if v['operation']=='calendar.calendars.list':return self.reply({'items':[{'id':'cal','name':'Calendar','timeZone':'Europe/Amsterdam','canWrite':True}],'coverage':{'complete':True}})
  assert v['operation']=='calendar.events.list'
  date=datetime.date.today().isoformat()
  item={'id':'event','calendarId':'cal','version':'v1','title':'PRIVATE CALENDAR TITLE','start':{'dateTime':date+'T09:00:00Z','timeZone':'UTC'},'end':{'dateTime':date+'T10:00:00Z','timeZone':'UTC'}}
  self.reply({'items':[] if self.mode in ['empty','partial']else[item],'coverage':{'complete':self.mode!='partial'}})
class LiveTest(unittest.TestCase):
 @classmethod
 def setUpClass(cls):
  cls.tmp=tempfile.TemporaryDirectory();cls.device=secrets.token_hex(32);cls.proxy=secrets.token_hex(32)
  cls.mock=ThreadingHTTPServer(('127.0.0.1',0),Mock);threading.Thread(target=cls.mock.serve_forever,daemon=True).start()
  with socket.socket()as s:s.bind(('127.0.0.1',0));cls.port=s.getsockname()[1]
  cls.url=f'http://127.0.0.1:{cls.port}';cls.db=cls.tmp.name+'/db.sqlite';sources=pathlib.Path(cls.tmp.name)/'sources.json';sources.write_text('[]')
  cls.env=dict(os.environ,POCKET_DB=cls.db,POCKET_LISTEN=f'127.0.0.1:{cls.port}',POCKET_DEVICE_TOKEN=cls.device,POCKET_ADMIN_PROXY_KEY=cls.proxy,POCKET_ADMIN_USERS='example-user',POCKET_PUBLIC_URL=cls.url,POCKET_CHAT_SOURCES=str(sources),SWITCHBOARD_URL=f'http://127.0.0.1:{cls.mock.server_port}',SWITCHBOARD_TOKEN='fixture-token')
  cls.start()
 @classmethod
 def start(cls):
  cls.p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=cls.env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  for _ in range(100):
   try:urllib.request.urlopen(cls.url+'/health',timeout=.2).close();return
   except OSError:time.sleep(.05)
  raise RuntimeError('Server failed to start')
 @classmethod
 def tearDownClass(cls):cls.p.terminate();cls.p.wait(timeout=5);cls.mock.shutdown();cls.tmp.cleanup()
 def headers(self,path,auth=True):
  h={'Content-Type':'application/json'}
  if auth:
   if path.startswith('/admin/'):h.update({'Remote-User':'example-user','X-Gemini-Proxy-Key':self.proxy,'Origin':self.url,'X-Gemini-Request':'1'})
   else:h['Authorization']='Bearer '+self.device
  return h
 def call(self,path,body=None,auth=True):
  req=urllib.request.Request(self.url+path,data=None if body is None else json.dumps(body).encode(),headers=self.headers(path,auth))
  try:
   with urllib.request.urlopen(req,timeout=5)as r:return r.status,json.load(r)
  except urllib.error.HTTPError as e:return e.code,e.read().decode()
 def test_a_activity_and_auth(self):
  for path in ['/v1/live/state','/v1/live/changes','/v1/live/events','/admin/live/state']:
   self.assertEqual(self.call(path,auth=False)[0],401)
  self.assertEqual(self.call('/v1/live/activity',{'clientId':'bad','active':True})[0],400)
  client=str(uuid.uuid4());before=self.call('/v1/live/state')[1]['activity'];state=self.call('/v1/live/activity',{'clientId':client,'active':False})[1];self.assertEqual(state['pollUntil'],before['pollUntil'])
  state=self.call('/v1/live/activity',{'clientId':client,'active':True})[1];self.assertTrue(state['active']);self.assertLessEqual(state['pollUntil']-state['activeUntil'],900000)
  first=self.call('/v1/live/activity',{'clientId':client,'active':False})[1];time.sleep(.01);second=self.call('/v1/live/activity',{'clientId':client,'active':False})[1];self.assertEqual(first['pollUntil'],second['pollUntil'])
 def test_b_atomic_office_feed_replay_and_passive_sse(self):
  cursor=self.call('/v1/live/state')[1]['cursor'];op={'opId':str(uuid.uuid4()),'entityId':str(uuid.uuid4()),'kind':'word','baseRevision':0,'payload':{'text':'PRIVATE DOCUMENT BODY'}}
  self.assertEqual(self.call('/v1/sync',{'operations':[op]})[0],200);after=self.call('/v1/live/state')[1]['cursor'];self.assertGreater(after,cursor)
  self.call('/v1/sync',{'operations':[op]});self.assertEqual(self.call('/v1/live/state')[1]['cursor'],after)
  page=self.call('/v1/live/changes?cursor='+str(cursor))[1];self.assertTrue(page['changes']);self.assertNotIn('PRIVATE',json.dumps(page))
  before=self.call('/v1/live/state')[1]['activity'];path='/v1/live/events?cursor='+str(cursor)
  with urllib.request.urlopen(urllib.request.Request(self.url+path,headers=self.headers(path)),timeout=5)as r:
   for _ in range(8):
    line=r.readline().decode()
    if line.startswith('data:'):
     value=json.loads(line[5:])
     if 'resource'not in value:continue
     self.assertEqual(value['resource'],'office');break
   else:self.fail('No SSE change')
  self.assertEqual(self.call('/v1/live/state')[1]['activity']['pollUntil'],before['pollUntil'])
  self.assertEqual(self.call('/v1/live/changes?cursor=99999999')[0],409)
 def test_c_generic_calendar_preserves_identity_annotations_and_partial_safety(self):
  self.assertEqual(self.call('/admin/contracts/connections?category=calendar')[1]['connections'][0]['id'],'fixture')
  self.assertEqual(self.call('/admin/connections/fixture/contract-calendars')[1]['calendars'][0]['id'],'cal')
  cfg={'provider':'contract','contract':True,'connection':'fixture','calendarId':'cal','timezone':'Europe/Amsterdam','enabled':False}
  source=self.call('/admin/calendars',{'config':cfg})[1]['id'];Mock.mode='normal'
  self.assertEqual(self.call('/admin/calendars/'+source+'/run',{})[1]['changed'],1)
  entities=self.call('/admin/state')[1]['entities'];event=next(e for e in entities if e['kind']=='agenda-item' and e['payload']['external']['sourceId']==source);identity=event['id'];self.assertEqual(event['payload']['external']['version'],'v1')
  mark={'opId':str(uuid.uuid4()),'entityId':'agenda-mark:'+identity,'kind':'agenda-mark','baseRevision':0,'payload':{'eventId':identity,'done':True}}
  self.assertEqual(self.call('/v1/sync',{'operations':[mark]})[0],200)
  self.assertEqual(self.call('/admin/calendars/'+source+'/run',{})[1]['changed'],0)
  Mock.mode='partial';self.assertEqual(self.call('/admin/calendars/'+source+'/run',{})[0],400)
  current=next(e for e in self.call('/admin/state')[1]['entities']if e['id']==identity);self.assertFalse(current['deleted'])
  Mock.mode='empty';self.assertEqual(self.call('/admin/calendars/'+source+'/run',{})[1]['changed'],1)
  current=self.call('/admin/state')[1]['entities'];self.assertTrue(next(e for e in current if e['id']==identity)['deleted']);self.assertTrue(next(e for e in current if e['id']==mark['entityId'])['payload']['done'])
  self.assertTrue(all('url' not in c for c in Mock.calls));Mock.mode='normal'
 def test_d_legacy_calendar_upgrade_preserves_ids_and_marks(self):
  for provider in ['google','outlook']:
   cfg={'provider':provider,'connection':'fixture','calendarId':'cal','timezone':'Europe/Amsterdam','enabled':False}
   source=self.call('/admin/calendars',{'config':cfg})[1]['id'];Mock.mode='normal'
   self.assertEqual(self.call('/admin/calendars/'+source+'/run',{})[0],200)
   def imported():return[e for e in self.call('/admin/state')[1]['entities']if e['kind']=='agenda-item'and e['payload']['external']['sourceId']==source]
   original=imported();self.assertEqual(len(original),1);identity=original[0]['id']
   mark={'opId':str(uuid.uuid4()),'entityId':'agenda-mark:'+identity,'kind':'agenda-mark','baseRevision':0,'payload':{'eventId':identity,'done':True}}
   self.assertEqual(self.call('/v1/sync',{'operations':[mark]})[0],200)
   cfg.update(contract=True,allowWrite=False)
   self.assertEqual(self.call('/admin/calendars',{'id':source,'config':cfg})[0],200)
   Mock.mode='partial';self.assertEqual(self.call('/admin/calendars/'+source+'/run',{})[0],400)
   self.assertEqual(imported(),original,'Failed first common snapshot must preserve the legacy projection')
   Mock.mode='normal';self.assertEqual(self.call('/admin/calendars/'+source+'/run',{})[0],200)
   upgraded=imported();self.assertEqual(len(upgraded),1);self.assertEqual(upgraded[0]['id'],identity);self.assertFalse(upgraded[0]['deleted']);self.assertEqual(upgraded[0]['payload']['external']['version'],'v1')
   self.assertTrue(next(e for e in self.call('/admin/state')[1]['entities']if e['id']==mark['entityId'])['payload']['done'])
   self.assertEqual(self.call('/admin/calendars/'+source+'/run',{})[1]['changed'],0)
   self.assertEqual(next(v for v in self.call('/admin/calendars')[1]['calendars']if v['id']==source)['config']['allowWrite'],False)
 def test_z_restart_keeps_cursor_but_drops_stale_foreground(self):
  self.call('/v1/live/activity',{'clientId':str(uuid.uuid4()),'active':True});cursor=self.call('/v1/live/state')[1]['cursor'];self.p.terminate();self.p.wait(timeout=5);type(self).start();state=self.call('/v1/live/state')[1];self.assertEqual(state['cursor'],cursor);self.assertFalse(state['activity']['polling'])
if __name__=='__main__':unittest.main()
