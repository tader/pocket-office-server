"""Exercise APK verification and Android installer on the isolated emulator only."""
import hashlib,json,os,pathlib,re,secrets,socket,sqlite3,subprocess,tempfile,time,urllib.request,xml.etree.ElementTree as ET
ROOT=pathlib.Path(__file__).resolve().parents[1];PROJECT=pathlib.Path(os.environ['POCKET_ANDROID_ROOT']).parent
serial=os.environ.get('ANDROID_SERIAL','emulator-5554');assert serial.startswith('emulator-')
def adb(*args):return subprocess.run(['adb','-s',serial,*args],check=True,timeout=120,capture_output=True).stdout
with tempfile.TemporaryDirectory() as tmp:
 with socket.socket() as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 token=secrets.token_hex(32);url=f'http://127.0.0.1:{port}';db=tmp+'/db.sqlite';env=dict(os.environ,POCKET_DEVICE_TOKEN=token,POCKET_DB=db,POCKET_LISTEN=f'127.0.0.1:{port}')
 server=subprocess.Popen([str(ROOT/'target/debug/pocket-server')],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
 try:
  for _ in range(100):
   try:
    with urllib.request.urlopen(urllib.request.Request(url+'/v1/releases/latest',headers={'Authorization':'Bearer '+token}),timeout=2) as response:json.load(response)
    break
   except OSError:time.sleep(.05)
  apk=pathlib.Path('/private/tmp/pocket-fixture-update-v2.apk').read_bytes();digest=hashlib.sha256(apk).hexdigest()
  with sqlite3.connect(db) as conn:conn.execute("INSERT INTO apk_releases(version_code,version_name,sha256,apk,run_id) VALUES(2,'0.2-fixture',?,?,?)",(digest,apk,'fixture'))
  adb('shell','input','keyevent','KEYCODE_HOME');adb('shell','am','force-stop','nl.tader.pocketoffice.fixture');adb('shell','am','force-stop','nl.tader.pocketoffice.fixture.test')
  adb('reverse',f'tcp:{port}',f'tcp:{port}');apk1=PROJECT/'android/suite/build/outputs/apk/debug/suite-debug.apk';test=PROJECT/'android/suite/build/outputs/apk/androidTest/debug/suite-debug-androidTest.apk'
  adb('install','-r','-d',str(apk1));adb('install','-r',str(test));adb('shell','appops','set','nl.tader.pocketoffice.fixture','REQUEST_INSTALL_PACKAGES','allow')
  try:result=adb('shell','am','instrument','-w','-e','sprintUpdateUrl',url,'-e','sprintUpdateToken',token,'nl.tader.pocketoffice.fixture.test/nl.tader.suite.ChromeKeyRunner').decode()
  except subprocess.TimeoutExpired:raise RuntimeError('Emulator instrumentation timed out') from None
  if 'PASS: verified update reached Android installer' not in result:raise RuntimeError(result)
  screenshot=adb('exec-out','run-as','nl.tader.pocketoffice.fixture','cat','files/sprint-update-installer.png')
  if screenshot.startswith(b'\x89PNG'):pathlib.Path('/private/tmp/sprint-update-installer.png').write_bytes(screenshot)
  ui=adb('exec-out','uiautomator','dump','/dev/tty').decode();start=ui.find('<?xml');end=ui.rfind('</hierarchy>');assert start>=0 and end>=0
  tree=ET.fromstring(ui[start:end+len('</hierarchy>')]);button=next(node for node in tree.iter('node') if node.attrib.get('text') in ('Update','Install','Bijwerken','Installeren'))
  coordinates=[int(n) for n in re.findall(r'\d+',button.attrib['bounds'])];assert len(coordinates)==4
  adb('shell','input','tap',str((coordinates[0]+coordinates[2])//2),str((coordinates[1]+coordinates[3])//2))
  for _ in range(30):
   info=adb('shell','dumpsys','package','nl.tader.pocketoffice.fixture').decode();match=re.search(r'versionCode=(\d+)',info)
   if match and match.group(1)=='2':break
   time.sleep(1)
  else:raise AssertionError('Fixture app was not updated')
  adb('shell','input','keyevent','KEYCODE_HOME')
  print('PASS: signed server APK, Android confirmation and installation to emulator version 2')
 finally:
  try:adb('reverse','--remove',f'tcp:{port}')
  except Exception:pass
  server.terminate();server.wait(timeout=10)
