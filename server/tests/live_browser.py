import os,pathlib,subprocess
from live_smoke import LiveTest
LiveTest.setUpClass()
try:
 root=pathlib.Path(__file__).resolve().parents[1]
 subprocess.run(['node',str(root/'tests/live_browser.cjs')],env=dict(os.environ,TEST_URL=LiveTest.url,PROXY_KEY=LiveTest.proxy,SHOT_DIR=str(root.parent/'output/qa')),check=True,timeout=120)
finally:LiveTest.tearDownClass()
