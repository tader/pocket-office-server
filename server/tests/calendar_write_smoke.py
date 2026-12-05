"""Offline calendar writeback over actual authenticated sync/admin HTTP."""
import copy,datetime,json,os,pathlib,socket,sqlite3,subprocess,tempfile,threading,time,urllib.request,urllib.error,uuid
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
ROOT=pathlib.Path(__file__).resolve().parents[1]
class Hub:
 events={};writes=[];reads=[];auth=False;writable=True;write_ops=True;block_descriptor=False;entered=threading.Event();release=threading.Event()
class Mock(BaseHTTPRequestHandler):
 def log_message(self,*args):pass
 def reply(self,v,status=200):
  self.send_response(status);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(json.dumps(v).encode())
 def do_GET(self):
  if self.path.startswith('/api/contracts/v1/connections?'):return self.reply({'connections':[{'id':'fixture','name':'Calendar service','operations':['calendar.events.list']} ]if 'calendar' in self.path else []})
  if self.path=='/api/connections/fixture/contracts/v1' and Hub.block_descriptor:
   Hub.entered.set();assert Hub.release.wait(10),'Fixture descriptor was not released';return self.reply({'operations':[]})
  if self.path=='/api/connections/fixture/contracts/v1':return self.reply({'operations':[{'name':'calendar.events.'+op,'readOnly':False}for op in ['create','update','delete']]if Hub.write_ops else []})
  self.reply({'error':{'code':'not_found'}},404)
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers.get('Content-Length','0')))or'{}')
  assert self.path=='/api/connections/fixture/contracts/v1/call',self.path
  assert self.headers['Authorization']=='Bearer fixture-token'
  op=body['operation'];args=body['arguments'];assert args.get('calendarId','cal')=='cal'
  if op=='calendar.calendars.list':
   Hub.reads.append(op)
   if Hub.auth:return self.reply({'error':{'code':'authentication_required'}},409)
   return self.reply({'items':[{'id':'cal','name':'Fixture','canWrite':Hub.writable,'timeZone':'UTC'}],'coverage':{'complete':True}})
  if op=='calendar.events.get':
   Hub.reads.append(op)
   if args['id']not in Hub.events:return self.reply({'error':{'code':'not_found'}},404)
   return self.reply(Hub.events[args['id']])
  assert 'idempotencyKey' in body;Hub.writes.append(copy.deepcopy(body))
  if args.get('event',{}).get('title')=='uncertain':return self.reply({'error':{'code':'source_unavailable'}},502)
  if op=='calendar.events.create':
   id='upstream-'+str(len(Hub.writes));event=dict(args['event'],id=id,calendarId='cal',version='v1');Hub.events[id]=event
   return self.reply({'status':'accepted','resourceId':id,'version':'v1'})
  assert args['id']in Hub.events;old=Hub.events[args['id']]
  if args['version']!=old['version']:return self.reply({'status':'rejected','code':'conflict'})
  if op=='calendar.events.update':
   old.update(args['changes']);old['version']='v'+str(int(old['version'][1:])+1)
   return self.reply({'status':'accepted','resourceId':old['id'],'version':old['version']})
  assert op=='calendar.events.delete',op;del Hub.events[args['id']];self.reply({'status':'accepted','resourceId':args['id']})
mock=ThreadingHTTPServer(('127.0.0.1',0),Mock);threading.Thread(target=mock.serve_forever,daemon=True).start()
with tempfile.TemporaryDirectory()as tmp:
 with socket.socket()as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 url=f'http://127.0.0.1:{port}';db=tmp+'/db.sqlite';sources=pathlib.Path(tmp)/'sources.json';sources.write_text('[]')
 env=dict(os.environ,POCKET_DB=db,POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_DEVICE_TOKEN='x'*32,POCKET_CHAT_SOURCES=str(sources),POCKET_ADMIN_PROXY_KEY='p'*32,POCKET_ADMIN_USERS='example-user',POCKET_PUBLIC_URL=url,SWITCHBOARD_URL=f'http://127.0.0.1:{mock.server_port}',SWITCHBOARD_TOKEN='fixture-token')
 def call(path,body=None):
  h={'Content-Type':'application/json','Authorization':'Bearer '+'x'*32}
  if path.startswith('/admin/'):h.update({'Remote-User':'example-user','X-Gemini-Proxy-Key':'p'*32,'X-Gemini-Request':'1','Origin':url})
  req=urllib.request.Request(url+path,data=None if body is None else json.dumps(body).encode(),headers=h)
  try:
   with urllib.request.urlopen(req,timeout=5)as r:return r.status,json.load(r)
  except urllib.error.HTTPError as e:return e.code,e.read().decode()
 def start():
  p=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE)
  for _ in range(100):
   try:call('/health');return p
   except OSError:time.sleep(.05)
  raise RuntimeError('Server startup failed')
 def sync(ops):return call('/v1/sync',{'operations':ops})
 def command(payload):return {'opId':str(uuid.uuid4()),'entityId':str(uuid.uuid4()),'kind':'calendar-command','baseRevision':0,'payload':payload}
 def record(id):return next(v for v in call('/admin/state')[1]['entities']if v['id']==id)
 def until(predicate,timeout=18):
  end=time.monotonic()+timeout
  while time.monotonic()<end:
   v=predicate()
   if v:return v
   time.sleep(.05)
  raise AssertionError('Condition timed out')
 def status(id,state):return until(lambda:record(id)['payload']['status']==state)
 client=str(uuid.uuid4())
 def active(value):return call('/v1/live/activity',{'clientId':client,'active':value})
 def idle():
  active(False)
  with sqlite3.connect(db)as d:d.execute('UPDATE live_clients SET active_until=0,poll_until=0')
 p=start()
 try:
  cfg={'provider':'contract','contract':True,'connection':'fixture','calendarId':'cal','label':'Fixture calendar','timezone':'UTC','enabled':False,'allowWrite':False}
  source=call('/admin/calendars',{'config':cfg})[1]['id']
  event={'title':'Private command fixture','start':{'dateTime':'2026-11-04T09:00:00Z','timeZone':'UTC'},'end':{'dateTime':'2026-11-04T10:00:00Z','timeZone':'UTC'}}
  cmd=command({'sourceId':source,'action':'create','event':event})
  denied=copy.deepcopy(cmd);denied['entityId']=str(uuid.uuid4());denied['opId']=str(uuid.uuid4());unrelated={'opId':str(uuid.uuid4()),'entityId':str(uuid.uuid4()),'kind':'word','baseRevision':0,'payload':{'title':'Unrelated document','body':{'text':'Kept'}}};denial=sync([denied,unrelated]);assert denial[0]==200;assert len(denial[1]['receipts'])==2;assert record(unrelated['entityId'])['payload']['body']['text']=='Kept';assert denial[1]['receipts'][0]['record']['payload']['status']=='rejected';assert record(denied['entityId'])['payload']['status']=='rejected'
  cfg['allowWrite']=True;assert call('/admin/calendars',{'id':source,'config':cfg})[0]==200
  assert sync([dict(cmd,payload=dict(cmd['payload'],status='confirmed'))])[0]==409
  bad=copy.deepcopy(cmd);bad['payload']['event']['end']['dateTime']='2026-11-04T08:00:00Z';assert sync([bad])[0]==409
  result=sync([cmd]);assert result[0]==200,result;assert result[1]['receipts'][0]['status']=='accepted'
  assert sync([cmd])[1]['receipts']==result[1]['receipts']
  assert sync([dict(cmd,opId=str(uuid.uuid4()),baseRevision=1)])[0]==409
  time.sleep(2.2);assert not Hub.writes;assert not Hub.reads
  assert sync([dict(cmd,entityId='calendar-source:'+source,kind='calendar-source')])[0]==409
  active(True);status(cmd['entityId'],'confirmed');assert len(Hub.writes)==1
  assert Hub.writes[0]['idempotencyKey']==cmd['entityId']
  def projection():return next(v for v in call('/admin/state')[1]['entities']if v['kind']=='agenda-item'and not v['deleted'])
  item=projection();assert item['payload']['external']['eventId']=='upstream-1';assert item['payload']['external']['version']=='v1'
  mark={'opId':str(uuid.uuid4()),'entityId':'agenda-mark:'+item['id'],'kind':'agenda-mark','baseRevision':0,'payload':{'eventId':item['id'],'done':True}};assert sync([mark])[0]==200
  target={'sourceId':source,'target':item['id'],'version':'old','action':'update','changes':{'title':'Stale'}}
  stale=command(target);assert sync([stale])[0]==200;status(stale['entityId'],'conflict');assert len(Hub.writes)==1
  assert record(stale['entityId'])['payload']['outcome']['remote']['version']=='v1'
  edit=command(dict(target,version='v1',changes={'title':'Updated fixture'},resolves=stale['entityId']));assert sync([edit])[0]==200;status(edit['entityId'],'confirmed');assert len(Hub.writes)==2
  again=command(dict(target,version='v2',changes={'title':'Duplicate resolution'},resolves=stale['entityId']));assert sync([again])[0]==200;assert record(again['entityId'])['payload']['status']=='rejected';assert len(Hub.writes)==2
  assert Hub.writes[-1]['arguments']['version']=='v1';assert projection()['id']==item['id'];assert projection()['payload']['title']=='Updated fixture'
  assert record(mark['entityId'])['payload']['done'] is True
  delete=command({'sourceId':source,'target':item['id'],'version':'v2','action':'delete'});assert sync([delete])[0]==200;status(delete['entityId'],'confirmed');assert record(item['id'])['deleted'] is True;assert len(Hub.writes)==3
  uncertain=command({'sourceId':source,'action':'create','event':dict(event,title='uncertain')});assert sync([uncertain])[0]==200;status(uncertain['entityId'],'uncertain');assert len(Hub.writes)==4
  assert sync([uncertain])[1]['receipts'][0]['status']=='accepted';assert len(Hub.writes)==4
  # Pending commands can lose permission; they must never be dispatched afterward.
  idle();revoked=command({'sourceId':source,'action':'create','event':event});assert sync([revoked])[0]==200
  cfg['allowWrite']=False;assert call('/admin/calendars',{'id':source,'config':cfg})[0]==200
  active(True);status(revoked['entityId'],'rejected');assert len(Hub.writes)==4
  cfg['allowWrite']=True;call('/admin/calendars',{'id':source,'config':cfg})
  # The previous simulated transport failure has a real cooldown; advance its fixture deadline.
  with sqlite3.connect(db)as d:d.execute('UPDATE upstream_sources SET next_retry=0')
  Hub.writable=False;readonly=command({'sourceId':source,'action':'create','event':event});assert sync([readonly])[0]==200;status(readonly['entityId'],'rejected');assert len(Hub.writes)==4;Hub.writable=True
  Hub.write_ops=False;no_operation=command({'sourceId':source,'action':'create','event':event});assert sync([no_operation])[0]==200;status(no_operation['entityId'],'rejected');assert len(Hub.writes)==4;Hub.write_ops=True
  idle();crash=command({'sourceId':source,'action':'create','event':event});assert sync([crash])[0]==200
  with sqlite3.connect(db)as d:d.execute("UPDATE calendar_commands SET state='sending' WHERE id=?",(crash['entityId'],))
  p.terminate();p.wait();p=start();status(crash['entityId'],'uncertain');assert record(uncertain['entityId'])['payload']['status']=='uncertain'
  active(True);time.sleep(2.2);assert len(Hub.writes)==4
  # Source auth stops preflight polling, and a successful manual read resumes it.
  Hub.auth=True;auth=command({'sourceId':source,'action':'create','event':event});assert sync([auth])[0]==200
  until(lambda:any(s['status']=='auth_required'for s in call('/v1/live/state')[1]['sources']))
  reads=len(Hub.reads);time.sleep(2.2);assert len(Hub.reads)==reads;assert record(auth['entityId'])['payload']['status']=='pending'
  Hub.auth=False;assert call('/admin/connections/fixture/contract-calendars')[0]==200
  with sqlite3.connect(db)as d:d.execute('UPDATE calendar_commands SET next_retry=0 WHERE id=?',(auth['entityId'],))
  status(auth['entityId'],'confirmed');assert len(Hub.writes)==5
  Hub.block_descriptor=True;stale_read=command({'sourceId':source,'action':'create','event':event});assert sync([stale_read])[0]==200;assert Hub.entered.wait(10)
  cfg['allowWrite']=False;assert call('/admin/calendars',{'id':source,'config':cfg})[0]==200;Hub.release.set();status(stale_read['entityId'],'rejected');assert record(stale_read['entityId'])['payload']['outcome']['code']=='write_permission_revoked';assert len(Hub.writes)==5;Hub.block_descriptor=False
  cfg['allowWrite']=True;assert call('/admin/calendars',{'id':source,'config':cfg})[0]==200
  feed=call('/v1/live/changes?cursor=0')[1];assert 'Private command fixture'not in json.dumps(feed)
  if os.environ.get('RUN_BROWSER')=='1':
   subprocess.run(['node',str(ROOT/'tests/calendar_write_browser.cjs')],env=dict(os.environ,TEST_URL=url,PROXY_KEY='p'*32,SOURCE_ID=source,SHOT_DIR=str(ROOT.parent/'output/qa')),check=True,timeout=120)
  if os.environ.get('RUN_DEVICE')=='1':
   adb=['adb','-s',os.environ.get('ANDROID_SERIAL','0123456789ABCDEF')];device_port=port
   subprocess.run(adb+['reverse','tcp:'+str(device_port),'tcp:'+str(port)],check=True,stdout=subprocess.DEVNULL)
   before=len(Hub.writes)
   try:
    result=subprocess.run(adb+['shell','am','instrument','-w','-e','calendarUrl',f'http://127.0.0.1:{device_port}','-e','calendarToken','x'*32,'-e','calendarSource',source,'nl.tader.pocketoffice.test/nl.tader.suite.ChromeKeyRunner'],capture_output=True,text=True,check=True,timeout=180);print(result.stdout,flush=True)
    shots=ROOT.parent/'output/android-qa';shots.mkdir(exist_ok=True)
    for name in ['create','conflict','confirmed']:
     capture=subprocess.run(adb+['exec-out','run-as','nl.tader.pocketoffice','cat',f'files/qa-calendar-{name}.png'],capture_output=True)
     if capture.returncode==0:(shots/f'calendar-{name}.png').write_bytes(capture.stdout)
    with (shots/'calendar-network-latest.png').open('wb')as f:subprocess.run(adb+['exec-out','screencap','-p'],stdout=f,check=True)
    assert 'INSTRUMENTATION_CODE: -1'in result.stdout
    assert len(Hub.writes)==before+4,(before,len(Hub.writes))
   finally:subprocess.run(adb+['reverse','--remove','tcp:'+str(device_port)],stdout=subprocess.DEVNULL)
  if os.environ.get('RUN_NATIVE')=='1':
   from native_calendar_checks import run
   run(tmp,url,db,source,call,Hub.writes)
  print('PASS: durable calendar commands, opt-in permissions, idle gate, create/update/delete confirmation, stable projection/marks, stale-version conflicts, immutable identities, uncertain/restart no resend, auth pause/recovery; offline only')
 except Exception:
  with sqlite3.connect(db)as d:
   print('COMMANDS',list(d.execute('SELECT id,state,next_retry,receipt FROM calendar_commands')));print('SOURCES',list(d.execute('SELECT connection,status,next_retry FROM upstream_sources')));print('CONTROL',list(d.execute('SELECT status,next_retry FROM upstream_control')))
  raise
 finally:p.terminate();p.wait();mock.shutdown()
