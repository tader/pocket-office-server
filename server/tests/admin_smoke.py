"""Authenticated admin, CSRF, CRUD and read-only calendar import with mock Switchboard."""
import urllib.parse
import os,json,pathlib,tempfile,secrets,socket,subprocess,time,threading,urllib.request,urllib.error,unittest,datetime
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
ROOT=pathlib.Path(__file__).resolve().parents[1]
class Mock(BaseHTTPRequestHandler):
 mode='normal';calls=[]
 def log_message(self,*args):pass
 def do_GET(self):
  self.send_response(200);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(json.dumps([{'id':'fixture','name':'Fixture Calendar'}]).encode())
 def do_POST(self):
  v=json.loads(self.rfile.read(int(self.headers['Content-Length'])));self.calls.append(v)
  if self.mode=='error':self.send_response(502);self.end_headers();return
  date=datetime.date.today().isoformat()
  events=[] if self.mode=='empty' else [{'id':'event-1','summary':'Fixture calendar event','start':{'dateTime':date+'T09:00:00Z'},'end':{'dateTime':date+'T10:00:00Z'}}]
  body={'items':events}
  parsed_list=urllib.parse.urlsplit(v['url'])
  if parsed_list.path.endswith('/calendarList'):
   body={'items':[{'id':'calendar-2' if 'pageToken' in parsed_list.query else 'calendar-1','summary':'Fixture calendar','primary':True}]}
   if 'pageToken' not in parsed_list.query:body['nextPageToken']='opaque+token'
  if parsed_list.path=='/v1.0/me/calendars':body={'value':[{'id':'outlook-calendar','name':'Outlook fixture','isDefaultCalendar':True}]}

  if self.mode.startswith('outlook'):
   parsed=urllib.parse.urlsplit(v['url']);query=urllib.parse.parse_qs(parsed.query)
   # Model the strict Switchboard boundary which exposed the production bug.
   if "calendars(" in parsed.path or (self.mode=='outlook-error' and '$skiptoken' in query):
    self.send_response(403);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(b'{"error":"Request exceeds this connection permission boundary"}');return
   page=2 if '$skiptoken' in query else 1
   body={'value':[{'id':'outlook-'+str(page),'subject':'Fixture Outlook event','start':{'dateTime':date+'T09:00:00','timeZone':'UTC'},'end':{'dateTime':date+'T10:00:00','timeZone':'UTC'}}]}
   if page==1:
    calendar='other' if self.mode=='outlook-wrong-calendar' else "fixture+/='id"
    path="/v1.0/me/calendars('"+calendar.replace("'","''")+"')/calendarView"
    body['@odata.nextLink']='https://graph.microsoft.com'+urllib.parse.quote(path,safe="/()'")+'?$skiptoken=opaque%2B%2F%3D%2520&$top=250'
  self.send_response(200);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(json.dumps({'status':200,'body':json.dumps(body)}).encode())
class AdminTest(unittest.TestCase):
 @classmethod
 def setUpClass(cls):
  cls.tmp=tempfile.TemporaryDirectory();cls.key=secrets.token_hex(32);cls.device=secrets.token_hex(32);cls.mock=ThreadingHTTPServer(('127.0.0.1',0),Mock);threading.Thread(target=cls.mock.serve_forever,daemon=True).start()
  with socket.socket()as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
  cls.url=f'http://127.0.0.1:{port}';sources=pathlib.Path(cls.tmp.name)/'sources.json';sources.write_text('[]')
  env=dict(os.environ,POCKET_DB=cls.tmp.name+'/db.sqlite',POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_DEVICE_TOKEN=cls.device,POCKET_ADMIN_PROXY_KEY=cls.key,POCKET_ADMIN_USERS='example-user',POCKET_PUBLIC_URL=cls.url,POCKET_CHAT_SOURCES=str(sources),SWITCHBOARD_URL=f'http://127.0.0.1:{cls.mock.server_port}',SWITCHBOARD_TOKEN='fixture-token')
  cls.process=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  for _ in range(100):
   try:urllib.request.urlopen(cls.url+'/health',timeout=.5).close();break
   except OSError:time.sleep(.05)
 @classmethod
 def tearDownClass(cls):cls.process.terminate();cls.process.wait();cls.mock.shutdown();cls.tmp.cleanup()
 def call(self,path,body=None,auth=True,headers=None):
  h={'Content-Type':'application/json'}
  if auth:h.update({'Remote-User':'example-user','X-Gemini-Proxy-Key':self.key,'Origin':self.url,'X-Gemini-Request':'1'})
  if headers:h.update(headers)
  req=urllib.request.Request(self.url+path,data=None if body is None else json.dumps(body).encode(),headers=h)
  try:
   with urllib.request.urlopen(req,timeout=10) as r:
    data=r.read().decode();return r.status,json.loads(data)if r.headers.get('content-type','').startswith('application/json')else data,r.headers
  except urllib.error.HTTPError as e:return e.code,e.read().decode(),e.headers
 def test_auth(self):
  for path in ['/','/ui.js','/admin/state','/admin/settings']:self.assertEqual(self.call(path,auth=False)[0],401)
  self.assertEqual(self.call('/admin/state',auth=False,headers={'Remote-User':'example-user'})[0],401)
  self.assertEqual(self.call('/admin/state',headers={'Remote-User':'someone-else'})[0],401)
  self.assertEqual(self.call('/admin/state',auth=False,headers={'Authorization':'Bearer '+self.device})[0],401)
  self.assertIn("script-src 'self'",self.call('/')[2]['Content-Security-Policy'])
 def test_csrf(self):
  self.assertEqual(self.call('/admin/settings',{},headers={'Origin':'https://other.invalid'})[0],403)
  self.assertEqual(self.call('/admin/settings',{},headers={'X-Gemini-Request':''})[0],403)
 def test_crud(self):
  record={'id':'web-feedback','kind':'feedback','revision':0,'opId':'web-create','payload':{'text':'Test <script>alert(1)</script>','context':{'app':'Agenda'},'image':'fixture-image','status':'open'}}
  self.assertEqual(self.call('/admin/entities',record)[1]['receipts'][0]['status'],'accepted')
  summary=next(v for v in self.call('/admin/state')[1]['entities']if v['id']=='web-feedback');self.assertNotIn('image',summary['payload']);self.assertTrue(summary['hasImage'])
  detail=self.call('/admin/entity/web-feedback')[1];self.assertEqual(detail['payload']['image'],'fixture-image')
  record.update(revision=1,opId='web-edit');record['payload']['status']='done';self.assertEqual(self.call('/admin/entities',record)[1]['receipts'][0]['revision'],2)
  record.update(opId='stale-edit');self.assertEqual(self.call('/admin/entities',record)[1]['receipts'][0]['status'],'conflict')
 def test_document_versions(self):
  id='versioned-doc'
  def write(rev,payload,deleted=False,op=None):
   record={'id':id,'kind':'word','revision':rev,'opId':op or 'version-'+str(rev),'payload':payload,'deleted':deleted}
   return self.call('/admin/entities',record)[1]
  a={'title':'Original','body':{'text':'First 🚀\nLine two','styles':[{'type':'style','start':0,'end':5,'style':1}]}}
  b={'title':'Renamed','body':{'text':'Second','styles':[]}}
  self.assertEqual(write(0,a)['receipts'][0]['revision'],1)
  self.assertEqual(write(0,a)['receipts'][0]['revision'],1) # idempotent
  self.assertEqual(write(1,b)['receipts'][0]['revision'],2)
  self.assertEqual(write(2,b,True)['receipts'][0]['revision'],3)
  path='/admin/document/'+id
  self.assertEqual(self.call(path+'/versions',auth=False)[0],401)
  versions=self.call(path+'/versions')[1]
  self.assertEqual([v['revision'] for v in versions['versions']],[3,2,1])
  self.assertTrue(all(v['createdAt'] for v in versions['versions']))
  self.assertEqual(self.call(path+'/versions?before=2')[1]['versions'][0]['revision'],1)
  self.assertEqual(self.call(path+'/versions/1')[1]['payload'],a)
  op={'version':1,'revision':3,'opId':'restore-version'}
  self.assertEqual(self.call(path+'/restore',op,headers={'Origin':'https://other.invalid'})[0],403)
  self.assertEqual(self.call(path+'/restore',op)[1]['receipts'][0]['revision'],4)
  self.assertEqual(self.call(path+'/restore',op)[1]['receipts'][0]['revision'],4)
  restored=self.call('/admin/entity/'+id)[1]
  self.assertEqual(restored['payload'],a);self.assertFalse(restored['deleted'])
  self.assertEqual(self.call(path+'/restore',{'version':2,'revision':3,'opId':'restore-stale'})[1]['receipts'][0]['status'],'conflict')
  self.assertEqual(self.call(path+'/restore',{'version':3,'revision':4,'opId':'restore-deletion'})[0],400)
  self.assertEqual(self.call('/admin/document/web-feedback/versions/1')[0],400)
  self.assertEqual(len(self.call(path+'/versions')[1]['versions']),4)
 def test_history_legacy_and_paging(self):
  import sqlite3
  db=sqlite3.connect(self.tmp.name+'/db.sqlite')
  for revision in range(1,106):
   record={'entityId':'legacy','kind':'sheet','payload':{'title':'Legacy','body':{'cells':{'A1':str(revision)}}},'revision':revision,'deleted':False}
   db.execute('INSERT INTO changes(entity,record) VALUES(?,?)',('legacy',json.dumps(record)))
  db.commit();db.close()
  first=self.call('/admin/document/legacy/versions')[1]
  self.assertEqual(len(first['versions']),100);self.assertTrue(first['hasMore'])
  self.assertIsNone(first['versions'][0]['createdAt'])
  second=self.call('/admin/document/legacy/versions?before=6')[1]
  self.assertEqual(len(second['versions']),5);self.assertFalse(second['hasMore'])
 def test_images(self):
  import base64,uuid
  fid='image-note';iid=str(uuid.uuid4());path='/admin/feedback/'+fid+'/images/'+iid
  data=base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLbtAAAAABJRU5ErkJggg==')
  req=urllib.request.Request(self.url+path+'?name=test.png',data=data,headers={'Content-Type':'image/png','Remote-User':'example-user','X-Gemini-Proxy-Key':self.key,'Origin':self.url,'X-Gemini-Request':'1'})
  with urllib.request.urlopen(req)as r:attachment=json.load(r)
  for _ in range(2):
   with urllib.request.urlopen(req)as r:self.assertEqual(json.load(r)['id'],iid)
  record={'id':fid,'kind':'feedback','revision':0,'opId':'image-create','payload':{'text':'Images','status':'open','attachments':[attachment]}}
  self.assertEqual(self.call('/admin/entities',record)[1]['receipts'][0]['status'],'accepted')
  record.update(revision=1,opId='legacy-update');record['payload'].pop('attachments');record['payload']['text']='Legacy edit'
  self.assertEqual(self.call('/admin/entities',record)[1]['receipts'][0]['status'],'accepted')
  self.assertEqual(self.call('/admin/entity/'+fid)[1]['payload']['attachments'],[attachment])
  self.assertEqual(self.call(path,auth=False)[0],401)
  request=urllib.request.Request(self.url+path,headers={'Remote-User':'example-user','X-Gemini-Proxy-Key':self.key})
  with urllib.request.urlopen(request)as r:self.assertEqual(r.read(),data)
 def test_calendar_discovery(self):
  old=Mock.mode;Mock.mode='normal'
  try:
   google=self.call('/admin/connections/fixture/calendars?provider=google')
   self.assertEqual(google[0],200);self.assertEqual(len(google[1]['calendars']),2)
   outlook=self.call('/admin/connections/fixture/calendars?provider=outlook')
   self.assertEqual(outlook[1]['calendars'][0]['id'],'outlook-calendar')
   self.assertEqual(self.call('/admin/connections/fixture/calendars?provider=google',auth=False)[0],401)
  finally:Mock.mode=old
 def test_settings(self):
  self.assertNotIn('fixture-token',json.dumps(self.call('/admin/settings')[1]))
  self.assertEqual(self.call('/admin/connections')[0],200)
  self.assertEqual(self.call('/admin/device-token',{})[1]['token'],self.device)
 def test_calendar(self):
  cfg={'label':'Fixture','provider':'google','connection':'fixture','calendarId':'primary','timezone':'Europe/Amsterdam','enabled':False}
  id=self.call('/admin/calendars',{'config':cfg})[1]['id'];Mock.mode='normal'
  self.assertEqual(self.call('/admin/calendars/'+id+'/run',{})[1]['changed'],1)
  self.assertEqual(self.call('/admin/calendars/'+id+'/run',{})[1]['changed'],0)
  records=[e for e in self.call('/admin/state')[1]['entities']if e['kind']=='agenda-item'and not e['deleted']];self.assertEqual(len(records),1)
  event=records[0];self.assertTrue(event['payload']['external']['readOnly'])
  self.assertEqual(self.call('/admin/entities',{**event,'opId':'forbidden-edit'})[0],400)
  Mock.mode='error';self.assertEqual(self.call('/admin/calendars/'+id+'/run',{})[0],400)
  self.assertTrue(any(not e['deleted']and e['id']==event['id']for e in self.call('/admin/state')[1]['entities']))
  Mock.mode='empty';self.assertEqual(self.call('/admin/calendars/'+id+'/run',{})[1]['changed'],1)
  self.assertTrue(all(v['method']=='GET'for v in Mock.calls))
  self.assertEqual(self.call('/admin/calendars/'+id+'/delete',{})[0],200)
  self.assertEqual(len(self.call('/admin/calendars')[1]['calendars']),0)
 def test_outlook_pagination(self):
  cfg={'label':'Outlook fixture','provider':'outlook','connection':'fixture','calendarId':"fixture+/='id",'timezone':'Europe/Amsterdam','enabled':False}
  id=self.call('/admin/calendars',{'config':cfg})[1]['id'];Mock.mode='outlook'
  try:
   Mock.calls=[];result=self.call('/admin/calendars/'+id+'/run',{})
   self.assertEqual(result[0],200,result[1]);self.assertEqual(result[1]['changed'],2)
   self.assertEqual(len(Mock.calls),2)
   self.assertEqual(urllib.parse.urlsplit(Mock.calls[1]['url']).query,'$skiptoken=opaque%2B%2F%3D%2520&$top=250')
   self.assertEqual(urllib.parse.urlsplit(Mock.calls[0]['url']).path,urllib.parse.urlsplit(Mock.calls[1]['url']).path)
   self.assertEqual(self.call('/admin/calendars/'+id+'/run',{})[1]['changed'],0)
   def imported():return [e for e in self.call('/admin/state')[1]['entities']if not e['deleted']and e['payload'].get('external',{}).get('sourceId')==id]
   self.assertEqual(len(imported()),2)
   for mode in ['outlook-error','outlook-wrong-calendar']:
    Mock.mode=mode;Mock.calls=[];self.assertEqual(self.call('/admin/calendars/'+id+'/run',{})[0],400);self.assertEqual(len(imported()),2)
    if mode=='outlook-wrong-calendar':self.assertEqual(len(Mock.calls),1)
  finally:
   Mock.mode='normal';self.call('/admin/calendars/'+id+'/delete',{})
 def test_chat_config(self):
  source={'id':'fixture-chat','label':'Hermes/Werk','kind':'agent','connection':'fixture','readOperation':'history','sendOperation':'send'}
  self.assertEqual(self.call('/admin/chat-sources',{'sources':[source]})[0],200)
  self.assertEqual(self.call('/admin/chat-sources')[1]['sources'][0]['label'],'Hermes/Werk')
  self.assertEqual(self.call('/admin/chat-sources',{'sources':[source,source]})[0],400)
if __name__=='__main__':unittest.main()
