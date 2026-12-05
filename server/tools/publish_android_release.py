#!/usr/bin/env python3
"""Publish a verified, signed Pocket Office APK through the server release API.

Credentials are read only from environment variables, never command-line arguments.
Run through an authenticated local tunnel or an approved HTTPS administration endpoint.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import urllib.parse
import urllib.request
import uuid


def build_tool(name):
    found = shutil.which(name)
    if found:
        return found
    sdk = os.environ.get('ANDROID_HOME') or os.environ.get('ANDROID_SDK_ROOT')
    if sdk:
        candidates = sorted((Path(sdk) / 'build-tools').glob('*/' + name), key=lambda p: tuple(int(n) for n in re.findall(r'\d+', p.parent.name)))
        if candidates:
            return str(candidates[-1])
    raise ValueError('Install Android build-tools or set ANDROID_HOME')


def inspect_apk(path, package, version_code, version_name, signer):
    if not path.is_file() or not 4 <= path.stat().st_size <= 150 * 1024 * 1024:
        raise ValueError('APK size is invalid')
    badging = subprocess.check_output([build_tool('aapt2'), 'dump', 'badging', str(path)], text=True)
    match = re.search(r"package: name='([^']+)' versionCode='([^']+)' versionName='([^']+)'", badging)
    if not match or match.groups() != (package, str(version_code), version_name):
        raise ValueError('APK package or version does not match the requested release')
    certificates = subprocess.check_output([build_tool('apksigner'), 'verify', '--print-certs', str(path)], text=True)
    hashes = re.findall(r'^(?:Signer #\d+|V[123](?:\.\d+)? Signer):? certificate SHA-256 digest: ([a-fA-F0-9]{64})$', certificates, re.MULTILINE)
    if not hashes or {value.lower() for value in hashes} != {signer.lower()}:
        raise ValueError('APK signing certificate does not match the expected installed identity')
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    return {'versionCode': version_code, 'versionName': version_name, 'sha256': digest, 'size': path.stat().st_size}


def publish(server, origin, release_id, apk, receipt):
    parsed = urllib.parse.urlsplit(server)
    if parsed.scheme != 'https' and not (parsed.scheme == 'http' and parsed.hostname in ('localhost', '127.0.0.1', '::1')):
        raise ValueError('Use HTTPS or a local authenticated tunnel')
    if parsed.username or parsed.password or parsed.query or parsed.fragment or parsed.path not in ('', '/'):
        raise ValueError('Server must be an origin without credentials or URL parameters')
    uuid.UUID(release_id)
    key = os.environ.get('POCKET_ADMIN_PROXY_KEY', '')
    user = os.environ.get('POCKET_ADMIN_USER', '')
    if not key or not user:
        raise ValueError('Set POCKET_ADMIN_PROXY_KEY and POCKET_ADMIN_USER in the environment')
    query = urllib.parse.urlencode({k: receipt[k] for k in ('versionCode', 'versionName', 'sha256')})
    request = urllib.request.Request(server.rstrip('/') + '/admin/releases/' + release_id + '?' + query, data=apk.read_bytes(), method='POST', headers={
        'Content-Type': 'application/vnd.android.package-archive', 'Origin': origin,
        'Remote-User': user, 'X-Gemini-Proxy-Key': key, 'X-Gemini-Request': '1'})
    # Never follow a sign-in redirect with an APK or administrative headers.
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *args, **kwargs):
            return None
    opener = urllib.request.build_opener(NoRedirect())
    with opener.open(request, timeout=120) as response:
        result = json.loads(response.read(65536))
    if any(result.get(k) != receipt[k] for k in ('versionCode', 'versionName', 'sha256', 'size')):
        raise ValueError('Server receipt does not match the uploaded APK')
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--apk', type=Path, required=True)
    parser.add_argument('--version-code', type=int, required=True)
    parser.add_argument('--version-name', required=True)
    parser.add_argument('--expected-signer', required=True)
    parser.add_argument('--package', default='nl.tader.pocketoffice')
    parser.add_argument('--release-id', default=str(uuid.uuid4()), help='Reuse this UUID to retry the same release safely')
    parser.add_argument('--server', help='Approved HTTPS endpoint or local tunnel origin')
    parser.add_argument('--origin', help='Production public origin when using a local tunnel')
    parser.add_argument('--dry-run', action='store_true')
    args = parser.parse_args()
    if not 1 < args.version_code <= 2100000000 or not re.fullmatch('[a-fA-F0-9]{64}', args.expected_signer):
        parser.error('Invalid version code or signing-certificate fingerprint')
    receipt = inspect_apk(args.apk, args.package, args.version_code, args.version_name, args.expected_signer.lower())
    if args.dry_run:
        print(json.dumps(receipt))
        return
    if not args.server:
        parser.error('--server is required unless --dry-run is selected')
    print(json.dumps(publish(args.server, args.origin or args.server.rstrip('/'), args.release_id, args.apk, receipt)))


if __name__ == '__main__':
    main()
