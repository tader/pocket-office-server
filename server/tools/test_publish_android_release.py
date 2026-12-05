import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch, MagicMock

spec = importlib.util.spec_from_file_location('publisher', Path(__file__).with_name('publish_android_release.py'))
publisher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publisher)

class PublisherTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.apk = Path(self.temp.name) / 'app.apk'
        self.apk.write_bytes(b'PKfixture')
        self.receipt = {'versionCode': 2, 'versionName': '0.2.0', 'sha256': 'a'*64, 'size': 9}

    def test_unsigned_wrong_package_and_wrong_signer_are_rejected(self):
        outputs = ["package: name='other' versionCode='2' versionName='0.2.0'", "package: name='nl.tader.pocketoffice' versionCode='2' versionName='0.2.0'"]
        with patch.object(publisher, 'build_tool', side_effect=lambda n:n):
            with patch.object(publisher.subprocess, 'check_output', return_value=outputs[0]):
                with self.assertRaises(ValueError): publisher.inspect_apk(self.apk, 'nl.tader.pocketoffice', 2, '0.2.0', 'a'*64)
            for signature in ['', 'Signer #1 certificate SHA-256 digest: '+'b'*64]:
                with patch.object(publisher.subprocess, 'check_output', side_effect=[outputs[1],signature]):
                    with self.assertRaises(ValueError): publisher.inspect_apk(self.apk, 'nl.tader.pocketoffice', 2, '0.2.0', 'a'*64)

    def test_supported_build_tools_certificate_formats(self):
        badging="package: name='nl.tader.pocketoffice' versionCode='2' versionName='0.2.0'"
        for prefix in ['Signer #1', 'V3.0 Signer:']:
            with patch.object(publisher,'build_tool',side_effect=lambda n:n), patch.object(publisher.subprocess,'check_output',side_effect=[badging,prefix+' certificate SHA-256 digest: '+'a'*64]):
                self.assertEqual(2,publisher.inspect_apk(self.apk,'nl.tader.pocketoffice',2,'0.2.0','a'*64)['versionCode'])

    def test_unsafe_origins_rejected_before_credentials_are_used(self):
        for server in ['http://example.invalid','https://user:pass@example.invalid','https://example.invalid/path','https://example.invalid?token=secret']:
            with self.assertRaises(ValueError): publisher.publish(server, server, '12345678-1234-1234-1234-123456789abc',self.apk,self.receipt)

    def test_request_carries_apk_and_receipt_is_verified(self):
        response=MagicMock();response.__enter__.return_value.read.return_value=json.dumps(self.receipt).encode()
        opener=MagicMock();opener.open.return_value=response
        with patch.dict(os.environ,{'POCKET_ADMIN_PROXY_KEY':'test-key','POCKET_ADMIN_USER':'test-user'}), patch.object(publisher.urllib.request,'build_opener',return_value=opener):
            self.assertEqual(self.receipt,publisher.publish('http://127.0.0.1:8080','https://office.example','12345678-1234-1234-1234-123456789abc',self.apk,self.receipt))
            request=opener.open.call_args.args[0]
            self.assertEqual(self.apk.read_bytes(),request.data)
            self.assertEqual('POST',request.method)
            self.assertIn('versionCode=2',request.full_url)
            response.__enter__.return_value.read.return_value=b'{}'
            with self.assertRaises(ValueError):publisher.publish('https://office.example','https://office.example','12345678-1234-1234-1234-123456789abc',self.apk,self.receipt)

if __name__ == '__main__': unittest.main()
