"""Two real Rust clients and a real server; fixture DBs only, no provider requests."""
import json,os,pathlib,secrets,socket,sqlite3,subprocess,tempfile,time,urllib.request,urllib.error,unittest
ROOT=pathlib.Path(__file__).resolve().parents[2]
CORE=ROOT.parent/'pocket-office-core'
class Client:
 def __init__(self,db):self.db=str(db);self.process=subprocess.Popen([str(CORE/'native/core/target/debug/examples/sync_cli')],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
 def call(self,op,**kwargs):
  self.process.stdin.write(json.dumps(dict(kwargs,op=op,db=self.db))+'\n');self.process.stdin.flush();v=json.loads(self.process.stdout.readline())
  if not v['ok']:raise RuntimeError(v['error'])
  return v['value']
 def close(self):self.process.stdin.close();self.process.wait(timeout=5);self.process.stdout.close()
class SyncTest(unittest.TestCase):
 def setUp(self):
  self.tmp=tempfile.TemporaryDirectory();self.token=secrets.token_hex(32);self.admin_key=secrets.token_hex(32);self.a=Client(pathlib.Path(self.tmp.name)/'a.sqlite');self.b=Client(pathlib.Path(self.tmp.name)/'b.sqlite')
  with socket.socket()as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
  self.url=f'http://127.0.0.1:{port}';self.db=str(pathlib.Path(self.tmp.name)/'server.sqlite')
  self.server=subprocess.Popen([str(ROOT/'server/target/debug/pocket-server')],env=dict(os.environ,POCKET_DB=self.db,POCKET_DEVICE_TOKEN=self.token,POCKET_LISTEN=f'127.0.0.1:{port}',POCKET_ADMIN_PROXY_KEY=self.admin_key,POCKET_ADMIN_USERS='example-user',POCKET_PUBLIC_URL=self.url),stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  for _ in range(100):
   try:urllib.request.urlopen(self.url+'/health',timeout=.5).close();break
   except OSError:time.sleep(.05)
 def tearDown(self):self.a.close();self.b.close();self.server.terminate();self.server.wait();self.tmp.cleanup()
 def exchange(self,request):
  request=dict(request,kinds=['word','sheet','agenda-item','agenda-mark','agenda-view-set','folder','shortcut'])
  r=urllib.request.Request(self.url+'/v1/sync',data=json.dumps(request).encode(),headers={'Authorization':'Bearer '+self.token,'Content-Type':'application/json'})
  return json.load(urllib.request.urlopen(r,timeout=10))
 def sync(self,client,protected=[]):
  for _ in range(100):
   prepared=client.call('office_prepare',peer=self.url,protected=protected);response=self.exchange(prepared);result=client.call('office_apply',response=response,protected=protected)
   if not result['again']:return result
  raise AssertionError('sync did not settle')
 def save(self,c,id,text,**extra):return c.call('save',id=id,kind='word',title='Document',body={'text':text,'styles':[{'type':'style','style':1,'start':0,'end':1}]},**extra)
 def documents(self,c):return [d for d in c.call('list')if d['kind']=='word']
 def imported(self,id='provider-event',title='Imported'):
  payload={'title':title,'date':'2026-11-03','time':'09:00','duration':60,'done':False,'task':False,'external':{'sourceId':'fixture','eventId':'external-1','readOnly':True}}
  with sqlite3.connect(self.db)as db:
   old=db.execute('SELECT revision FROM entities WHERE id=?',(id,)).fetchone();rev=(old[0]if old else 0)+1
   db.execute('INSERT INTO entities VALUES(?,?,?,?,0) ON CONFLICT(id) DO UPDATE SET payload=excluded.payload,revision=excluded.revision',(id,'agenda-item',json.dumps(payload),rev))
   db.execute('INSERT INTO changes(entity,record) VALUES(?,?)',(id,json.dumps({'entityId':id,'kind':'agenda-item','payload':payload,'revision':rev,'deleted':False})))
 def test_immutable_receipt_and_edit_while_inflight(self):
  self.save(self.a,101,'one');request=self.a.call('office_prepare',peer=self.url);self.exchange(request);self.a.close();self.a=Client(pathlib.Path(self.tmp.name)/'a.sqlite')
  self.save(self.a,101,'two');retry=self.a.call('office_prepare',peer=self.url);self.assertEqual(request['operations'],retry['operations'])
  self.a.call('office_apply',response=self.exchange(retry));self.sync(self.a);self.sync(self.b)
  docs=self.documents(self.b);self.assertEqual(len(docs),1);self.assertEqual(docs[0]['body']['text'],'two');self.assertTrue(docs[0]['body']['styles'])
  self.a.close();self.a=Client(pathlib.Path(self.tmp.name)/'a.sqlite');self.sync(self.a);self.assertEqual(len(self.documents(self.a)),1)
 def test_conflict_and_open_editor(self):
  self.save(self.a,101,'initial');self.sync(self.a);self.sync(self.b);bid=self.documents(self.b)[0]['id']
  self.save(self.a,101,'server edit');self.sync(self.a)
  result=self.sync(self.b,[bid]);self.assertIn(bid,result['deferredDocuments']);self.assertEqual(self.documents(self.b)[0]['body']['text'],'initial')
  self.save(self.b,bid,'offline local edit');self.sync(self.b)
  texts={d['body']['text']for d in self.documents(self.b)};self.assertEqual(texts,{'server edit','offline local edit'})
  self.sync(self.a);self.assertEqual({d['body']['text']for d in self.documents(self.a)},texts)
 def test_editor_race_preserves_both(self):
  self.save(self.a,101,'initial');self.sync(self.a);self.sync(self.b);doc=self.documents(self.b)[0]
  self.save(self.a,101,'new server');self.sync(self.a);self.sync(self.b)
  result=self.save(self.b,doc['id'],'stale open editor',baseline={'title':doc['title'],'body':doc['body']},editor='editor-1')
  self.assertTrue(result['conflict']);self.assertNotEqual(result['id'],doc['id']);self.assertEqual({d['body']['text']for d in self.documents(self.b)},{'new server','stale open editor'})
  # A rapid second save from the same editor is not a spurious conflict.
  result2=self.save(self.b,result['id'],'second local edit',baseline={'title':doc['title'],'body':doc['body']},editor='editor-1');self.assertFalse(result2['conflict'])
 def test_agenda_import_annotation_and_stable_migration(self):
  self.a.call('save',id=201,kind='agenda',title='Personal',body=[{'title':'Task','date':'2026-11-03','task':True,'done':False}]);first=self.a.call('get',id=201)['body'][0]['id'];self.assertEqual(self.a.call('get',id=201)['body'][0]['id'],first)
  self.sync(self.a);self.imported();self.sync(self.a);self.sync(self.b)
  agenda=next(d for d in self.a.call('list')if d['kind']=='agenda');entry=next(e for e in agenda['body']if 'external'in e)
  done=dict(entry,done=True);self.a.call('agenda_put',documentId=agenda['id'],entry=done,baseline=entry);self.sync(self.a);self.imported(title='Provider changed title');self.sync(self.a);self.sync(self.b)
  imported=next(e for d in self.b.call('list')if d['kind']=='agenda'for e in d['body']if 'external'in e);self.assertTrue(imported['done']);self.assertEqual(imported['title'],'Provider changed title')
  with self.assertRaises(RuntimeError):self.a.call('agenda_put',documentId=agenda['id'],entry=dict(imported,title='forbidden'))
  for _ in range(2):self.a.call('office_reset_cursor');self.sync(self.a)
  self.assertEqual(sum(len(d['body'])for d in self.a.call('list')if d['kind']=='agenda'),2)
  doc=next(d for d in self.a.call('list')if d['kind']=='agenda');personal=next(e for e in doc['body']if 'external'not in e)
  self.a.call('agenda_delete',documentId=doc['id'],entry=personal,baseline=personal);self.sync(self.a);self.sync(self.b)
  self.assertEqual(sum(len(d['body'])for d in self.b.call('list')if d['kind']=='agenda'),1)

 def test_sheet_folders_shortcuts_and_deletion(self):
  self.a.call('system_save',key='item:folder',kind='folder',name='Folder')
  self.a.call('save',id=301,kind='sheet',title='Sheet',body={'cells':{'A1':'2','A2':'=A1*3'},'formats':{'A1':{'bold':True}}})
  self.a.call('system_move',key='doc:301',parent='item:folder');self.a.call('system_save',key='item:android',parent='item:folder',kind='launch',name='Settings',target='com.android.settings/.Settings')
  self.sync(self.a);self.sync(self.b)
  items=self.b.call('system_list');folder=next(v for v in items if v['kind']=='folder');sheet=next(v for v in items if v['kind']=='document');self.assertEqual(sheet['parent'],folder['key']);self.assertEqual(sheet['document']['body']['cells']['A2'],'=A1*3');self.assertTrue(sheet['document']['body']['formats']['A1']['bold'])
  self.a.call('system_delete',key='doc:301');self.sync(self.a);self.sync(self.b);self.assertFalse(any(d['kind']=='sheet'for d in self.b.call('list')))
  self.a.call('system_delete',key='app:Word');self.sync(self.a);self.sync(self.b);self.assertFalse(any(v['key']=='app:Word'for v in self.b.call('system_list')))
 def test_pagination_and_filtered_changes(self):
  self.sync(self.a)
  with sqlite3.connect(self.db)as db:
   for n in range(125):
    id='feedback-'+str(n);payload={'text':'fixture','image':'not sent to Office'};db.execute('INSERT INTO entities VALUES(?,?,?,?,0)',(id,'feedback',json.dumps(payload),1));db.execute('INSERT INTO changes(entity,record) VALUES(?,?)',(id,json.dumps({'entityId':id,'kind':'feedback','payload':payload,'revision':1,'deleted':False})))
  for n in range(125):self.imported(id='provider-'+str(n))
  self.sync(self.a)
  self.assertEqual(sum(len(d['body'])for d in self.a.call('list')if d['kind']=='agenda'),125)
  self.a.call('office_reset_cursor');self.sync(self.a)
  self.assertEqual(sum(len(d['body'])for d in self.a.call('list')if d['kind']=='agenda'),125)
 def test_parent_arrives_on_a_later_page(self):
  self.sync(self.a)
  rows=[('child','word',{'title':'Child','parent':'late-folder','body':{'text':'content'}})]+[(f'filler-{n}','feedback',{'text':'ignored'})for n in range(101)]+[('late-folder','folder',{'name':'Late folder','kind':'folder','target':'','parent':''})]
  with sqlite3.connect(self.db)as db:
   for id,kind,payload in rows:
    db.execute('INSERT INTO entities VALUES(?,?,?,?,0)',(id,kind,json.dumps(payload),1));db.execute('INSERT INTO changes(entity,record) VALUES(?,?)',(id,json.dumps({'entityId':id,'kind':kind,'payload':payload,'revision':1,'deleted':False})))
  self.sync(self.a)
  with sqlite3.connect(self.db)as db:self.assertEqual(json.loads(db.execute("SELECT payload FROM entities WHERE id='child'").fetchone()[0])['parent'],'late-folder')
  items=self.a.call('system_list');folder=next(v for v in items if v['kind']=='folder');doc=next(v for v in items if v['kind']=='document');self.assertEqual(doc['parent'],folder['key'])
  self.a.call('system_move',key=doc['key'],parent='');self.sync(self.a)
  with sqlite3.connect(self.db)as db:self.assertEqual(json.loads(db.execute("SELECT payload FROM entities WHERE id='child'").fetchone()[0])['parent'],'')
 def test_legacy_numeric_agenda_ids(self):
  with sqlite3.connect(self.a.db)as db:
   db.execute('CREATE TABLE documents(id INTEGER PRIMARY KEY,kind TEXT NOT NULL,title TEXT NOT NULL,body TEXT NOT NULL)');db.execute('PRAGMA user_version=1')
   db.execute('INSERT INTO documents VALUES(1,?,?,?)',('agenda','Legacy',json.dumps([{'id':42,'title':'Numeric','date':'2026-11-03'},{'id':'','title':'Empty','date':'2026-11-03'},{'title':'Missing','date':'2026-11-03'}])))
  ids=[e['id']for e in self.a.call('get',id=1)['body']];self.assertTrue(all(isinstance(id,str)and len(id)>0 for id in ids));self.sync(self.a);self.sync(self.a);self.assertEqual([e['id']for e in self.a.call('get',id=1)['body']],ids)
 def test_local_creation_after_negative_remote_ids(self):
  self.save(self.a,101,'remote');self.sync(self.a);self.sync(self.b)
  self.assertLess(self.documents(self.b)[0]['id'],0)
  created=self.b.call('save',kind='word',title='New local',body={'text':'one'});self.assertGreater(created['id'],0)
  self.b.call('save',id=created['id'],kind='word',title='New local',body={'text':'two'});self.assertEqual(len(self.documents(self.b)),2)
  self.b.call('delete',id=created['id']);replacement=self.b.call('save',kind='word',title='Replacement',body={'text':'three'});self.assertNotEqual(replacement['id'],created['id'])
 def test_rename_preserves_identity_and_editor_content(self):
  self.save(self.a,101,'original');self.sync(self.a);doc=self.documents(self.a)[0]
  self.a.call('document_rename',id=101,title='New name',expectedTitle=doc['title'])
  self.save(self.a,101,'editor next',baseline={'title':doc['title'],'body':doc['body']},editor='old-editor')
  self.assertEqual(self.documents(self.a)[0]['title'],'New name');self.assertEqual(len(self.documents(self.a)),1)
  self.sync(self.a);self.sync(self.b);self.assertEqual(self.documents(self.b)[0]['title'],'New name');self.assertEqual(self.documents(self.b)[0]['body']['text'],'editor next')
  with self.assertRaises(RuntimeError):self.a.call('document_rename',id=101,title='Stale',expectedTitle='Document')
 def test_deleted_agenda_projection_recovers(self):
  self.sync(self.a);self.imported();self.sync(self.a)
  with sqlite3.connect(self.a.db)as db:db.execute("DELETE FROM documents WHERE kind='agenda'")
  self.sync(self.a);self.assertEqual(sum(len(d['body'])for d in self.a.call('list')if d['kind']=='agenda'),1)
 def test_web_restore_reaches_native_clients(self):
  def admin(path,body=None):
   req=urllib.request.Request(self.url+'/admin/'+path,data=None if body is None else json.dumps(body).encode(),headers={'Content-Type':'application/json','Origin':self.url,'X-Gemini-Request':'1','Remote-User':'example-user','X-Gemini-Proxy-Key':self.admin_key})
   return json.load(urllib.request.urlopen(req,timeout=10))
  self.save(self.a,101,'First formatted');self.sync(self.a);self.sync(self.b)
  bid=self.documents(self.b)[0]['id'];original=self.documents(self.a)[0]['body']
  self.save(self.a,101,'Second formatted');self.sync(self.a);self.sync(self.b)
  with sqlite3.connect(self.db)as db:id=db.execute("SELECT id FROM entities WHERE kind='word'").fetchone()[0]
  path='document/'+id
  result=admin(path+'/restore',{'version':1,'revision':2,'opId':'restore-to-first'})
  self.assertEqual(result['receipts'][0]['revision'],3)
  self.sync(self.a);protected=self.sync(self.b,[bid]);self.assertIn(bid,protected['deferredDocuments'])
  self.assertEqual(self.documents(self.b)[0]['body']['text'],'Second formatted')
  self.sync(self.b);self.assertEqual(self.documents(self.b)[0]['body'],original)
  self.assertEqual(self.documents(self.a)[0]['id'],101);self.assertEqual(self.documents(self.b)[0]['id'],bid)
  self.a.call('system_delete',key='doc:101');self.sync(self.a);self.sync(self.b);self.assertFalse(self.documents(self.b))
  admin(path+'/restore',{'version':1,'revision':4,'opId':'restore-after-delete'})
  self.sync(self.a);self.sync(self.b)
  self.assertEqual(self.documents(self.a)[0]['body'],original);self.assertEqual(self.documents(self.b)[0]['body'],original)
  self.assertEqual(self.documents(self.a)[0]['id'],101);self.assertEqual(self.documents(self.b)[0]['id'],bid)
  self.assertTrue(any(item['key']=='doc:101'for item in self.a.call('system_list')))
  self.assertEqual(len(admin(path+'/versions')['versions']),5)
 def test_server_blocks_provider_edits(self):
  self.sync(self.a);self.imported()
  with self.assertRaises(urllib.error.HTTPError)as ex:self.exchange({'operations':[{'opId':'bad','entityId':'provider-event','kind':'agenda-item','baseRevision':1,'payload':{'title':'forbidden'},'deleted':True}]})
  self.assertEqual(ex.exception.code,409)
 def test_calendar_sets_hold_on_old_server_and_roundtrip_when_capable(self):
  created=self.a.call('office_agenda_set',payload={'title':'Familie','members':['local','missing-source']})
  self.sync(self.a);self.assertEqual(self.b.call('office_agenda_sets'),[])
  for client in [self.a,self.b]:client.call('office_agenda_sets_capability',enabled=True)
  self.sync(self.a);self.sync(self.b);rows=self.b.call('office_agenda_sets');self.assertEqual(rows[0]['id'],created['id']);self.assertEqual(rows[0]['payload']['members'],['local','missing-source'])
  self.b.call('office_agenda_set',id=created['id'],payload={'title':'Mijn selectie','members':[]});self.sync(self.b);self.sync(self.a);self.assertEqual(self.a.call('office_agenda_sets')[0]['payload']['title'],'Mijn selectie')
  self.a.call('office_agenda_set',id=created['id'],payload={'title':'Mijn selectie','members':[]},deleted=True);self.sync(self.a);self.sync(self.b);self.assertEqual(self.b.call('office_agenda_sets'),[])
 def test_restore_and_endpoint_move_preserve_both_clients_content(self):
  def admin(path,body=None):
   h={'Remote-User':'example-user','X-Gemini-Proxy-Key':self.admin_key,'Origin':self.url,'X-Gemini-Request':'1','Content-Type':'application/json'}
   with urllib.request.urlopen(urllib.request.Request(self.url+'/admin/'+path,headers=h,data=None if body is None else json.dumps(body).encode()),timeout=10)as r:return json.load(r)
  def identity():
   with urllib.request.urlopen(urllib.request.Request(self.url+'/v1/capabilities',headers={'Authorization':'Bearer '+self.token}),timeout=5)as r:return json.load(r)['dataset']
  self.save(self.a,101,'initial');self.sync(self.a);self.sync(self.b);bid=self.documents(self.b)[0]['id'];before=identity()
  for client in [self.a,self.b]:client.call('office_dataset',peer=self.url,identity=before)
  backup=pathlib.Path(self.tmp.name)/'snapshot.json';backup.write_text(json.dumps(admin('dataset/export')))
  self.save(self.a,101,'later server text');self.sync(self.a);self.save(self.b,bid,'offline editor text')
  self.server.terminate();self.server.wait();port=self.url.rsplit(':',1)[1];env=dict(os.environ,POCKET_DB=self.db,POCKET_DEVICE_TOKEN=self.token,POCKET_LISTEN='127.0.0.1:'+port,POCKET_ADMIN_PROXY_KEY=self.admin_key,POCKET_ADMIN_USERS='example-user',POCKET_PUBLIC_URL=self.url)
  restored=subprocess.run([str(ROOT/'server/target/debug/pocket-server'),'--dataset-restore',str(backup),before['datasetId']],env=env,capture_output=True,text=True);self.assertEqual(restored.returncode,0,restored.stderr)
  self.server=subprocess.Popen([str(ROOT/'server/target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  for _ in range(100):
   try:after=identity();break
   except OSError:time.sleep(.05)
  self.assertNotEqual(after['generation'],before['generation'])
  for client in [self.a,self.b]:
   self.assertTrue(client.call('office_dataset',peer=self.url,identity=after)['reviewRequired']);client.call('office_rebind',peer=self.url,identity=after);self.sync(client)
  self.sync(self.a);self.sync(self.b);texts={d['body']['text']for d in self.documents(self.a)};self.assertTrue({'initial','later server text','offline editor text'}<=texts)
  self.url=self.url.replace('127.0.0.1','localhost')
  for client in [self.a,self.b]:
   self.assertTrue(client.call('office_dataset',peer=self.url,identity=after)['reviewRequired']);client.call('office_rebind',peer=self.url,identity=after);self.sync(client)
  self.assertEqual({d['body']['text']for d in self.documents(self.b)},texts)
if __name__=='__main__':unittest.main()
