"""Smoke-test the built image with isolated data and a random credential."""
import json,os,secrets,subprocess,time,urllib.request,urllib.error
name='pocket-test-'+secrets.token_hex(6)
env={**os.environ,'POCKET_DEVICE_TOKEN':secrets.token_hex(32)}
try:
 subprocess.run(['docker','run','--rm','-d','--name',name,'-e','POCKET_DEVICE_TOKEN','-p','127.0.0.1::8788','pocket-server:dev'],env=env,check=True,stdout=subprocess.DEVNULL)
 port=subprocess.check_output(['docker','port',name,'8788'],text=True).strip().split(':')[-1]
 url='http://127.0.0.1:'+port
 for _ in range(100):
  try:
   with urllib.request.urlopen(url+'/health',timeout=.3) as r:assert json.load(r)['status']=='ok'
   break
  except OSError:time.sleep(.1)
 else:raise AssertionError('Container did not become healthy')
 req=urllib.request.Request(url+'/v1/sync',data=b'{}',headers={'Content-Type':'application/json'})
 try:urllib.request.urlopen(req);raise AssertionError('Missing authentication accepted')
 except urllib.error.HTTPError as e:assert e.code==401
 req.add_header('Authorization','Bearer '+env['POCKET_DEVICE_TOKEN'])
 with urllib.request.urlopen(req) as r:assert json.load(r)['cursor']==0
 print('PASS: container health, authentication, writable persistent-data path and sync endpoint')
finally:subprocess.run(['docker','rm','-f',name],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
