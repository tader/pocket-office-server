"""HTTP contract tests against an isolated, ephemeral server; no provider writes."""
import json, os, pathlib, secrets, socket, subprocess, tempfile, time, unittest, urllib.request, urllib.error
class ServerTest(unittest.TestCase):
 @classmethod
 def setUpClass(cls):
  cls.tmp=tempfile.TemporaryDirectory();cls.token=secrets.token_hex(32)
  with socket.socket() as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
  cls.url=f'http://127.0.0.1:{port}'
  env={**os.environ,'POCKET_DEVICE_TOKEN':cls.token,'POCKET_DB':cls.tmp.name+'/db.sqlite','POCKET_LISTEN':f'127.0.0.1:{port}','SWITCHBOARD_URL':'','SWITCHBOARD_TOKEN':''}
  binary=pathlib.Path(__file__).resolve().parents[1]/'target/debug/pocket-server'
  cls.p=subprocess.Popen([str(binary)],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  for _ in range(100):
   try:
    urllib.request.urlopen(cls.url+'/health',timeout=.2).close();break
   except OSError:time.sleep(.05)
  else:cls.p.terminate();raise RuntimeError('Server not ready')
 @classmethod
 def tearDownClass(cls):cls.p.terminate();cls.p.wait(timeout=5);cls.tmp.cleanup()
 def call(self,path,body=None,auth=True):
  headers={'Content-Type':'application/json'}
  if auth:headers['Authorization']='Bearer '+self.token
  req=urllib.request.Request(self.url+path,data=None if body is None else json.dumps(body).encode(),headers=headers)
  try:
   with urllib.request.urlopen(req,timeout=5) as r:return r.status,json.load(r)
  except urllib.error.HTTPError as e:return e.code,e.read().decode()
 def test_auth(self):self.assertEqual(self.call('/v1/sync',{},False)[0],401)
 def test_retries_and_conflict(self):
  op={'opId':'http-a','entityId':'http-doc','kind':'word','baseRevision':0,'payload':{'text':'first'}}
  self.assertEqual(self.call('/v1/sync',{'operations':[op]})[1]['receipts'][0]['revision'],1)
  self.assertEqual(self.call('/v1/sync',{'operations':[op]})[1]['receipts'][0]['revision'],1)
  op={**op,'opId':'http-offline','payload':{'text':'other'}}
  self.assertEqual(self.call('/v1/sync',{'operations':[op]})[1]['receipts'][0]['status'],'conflict')
  self.assertTrue(any(c['entityId']=='http-doc' for c in self.call('/v1/conflicts')[1]))
 def test_pagination(self):
  for start,end in [(0,100),(100,105)]:
   ops=[{'opId':f'p-{n}','entityId':f'page-{n}','kind':'sheet','baseRevision':0,'payload':{}} for n in range(start,end)]
   self.assertEqual(self.call('/v1/sync',{'operations':ops})[0],200)
  _,page=self.call('/v1/sync',{'cursor':0});self.assertTrue(page['hasMore']);self.assertEqual(len(page['changes']),100)
  _,next_page=self.call('/v1/sync',{'cursor':page['cursor']});self.assertTrue(next_page['changes'])
 def test_unconfigured_switchboard(self):self.assertEqual(self.call('/v1/connections')[0],503)
 def test_feedback_roundtrip(self):
  op={'opId':'feedback-create','entityId':'feedback-uuid','kind':'feedback','baseRevision':0,'payload':{'text':'Keyboard feedback','context':{'app':'Agenda','popup':'event-editor'},'image':'fixture-base64','status':'open'}}
  status,result=self.call('/v1/sync',{'operations':[op]});self.assertEqual(status,200)
  self.assertEqual(result['receipts'][0]['revision'],1)
  self.assertEqual(self.call('/v1/sync',{'operations':[op]})[1]['receipts'][0]['revision'],1)
  changes=self.call('/v1/sync',{})[1]['changes'];record=next(c for c in changes if c['entityId']=='feedback-uuid');self.assertEqual(record['payload'],op['payload'])
  deleted={**op,'opId':'feedback-delete','baseRevision':1,'deleted':True};self.assertEqual(self.call('/v1/sync',{'operations':[deleted]})[1]['receipts'][0]['revision'],2)
 def test_future_cursor(self):self.assertEqual(self.call('/v1/sync',{'cursor':999999})[0],409)
if __name__=='__main__':unittest.main()
