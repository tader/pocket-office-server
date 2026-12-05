"""Actual server + offline Switchboard fixture. No provider connections or writes.

Run after cargo build --manifest-path server/Cargo.toml. Requires localhost bind.
ACTIVE_CHAT_FULL_LEASE=1 also waits for the real 25-second crash lease to expire.
"""
import concurrent.futures
import collections
import json
import os
import pathlib
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = pathlib.Path(__file__).resolve().parents[1]


class Hub:
    lock = threading.Lock()
    stopped = False
    subscriptions = {}
    reads = collections.Counter()
    inflight = collections.Counter()
    maximum = collections.Counter()
    times = collections.defaultdict(list)
    modes = {}


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, data, status=200):
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        try:
            self.wfile.write(json.dumps(data).encode())
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self):
        assert self.headers.get('Authorization') == 'Bearer offline-fixture'
        if self.path.startswith('/api/contracts/v1/connections?'):
            rows = []
            if self.path.endswith('category=messaging'):
                for name in ['common', 'native', 'unknown', 'healthy', 'error', 'expiry']:
                    row = {'id': name, 'operations': ['messaging.messages.list', 'messaging.conversations.get']}
                    if name != 'unknown':
                        row['changes'] = {'native': name == 'native', 'reconciliation': True}
                    rows.append(row)
            return self.reply({'connections': rows})
        sub = self.path.split('/')[-2]
        if sub not in Hub.subscriptions:
            return self.reply({'error': {'code': 'not_found'}}, 404)
        if self.path.endswith('/status'):
            return self.reply({'sources': [
                {'connectionId': c, 'reconciliation': {'status': 'auth_required' if any(key[0] == c and mode == 'auth' and Hub.reads[key] for key, mode in Hub.modes.items()) else 'ready', 'nextAllowed': int(time.time()*1000)+900000},
                 'native': {'status': 'unsupported'}} for c in Hub.subscriptions[sub]]})
        assert self.path.endswith('/events'), self.path
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        try:
            while not Hub.stopped and sub in Hub.subscriptions:
                self.wfile.write(b'event: heartbeat\ndata: {"cursor":0}\n\n')
                self.wfile.flush()
                time.sleep(.1)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_DELETE(self):
        Hub.subscriptions.pop(self.path.split('/')[-1], None)
        self.reply({'deleted': True})

    def do_POST(self):
        assert self.headers.get('Authorization') == 'Bearer offline-fixture'
        body = json.loads(self.rfile.read(int(self.headers.get('Content-Length', 0))) or '{}')
        if self.path == '/api/contracts/v1/subscriptions':
            sub = str(uuid.uuid4())
            Hub.subscriptions[sub] = body['connections']
            return self.reply({'id': sub, 'cursor': 0}, 201)
        if self.path.endswith('/activity'):
            return self.reply({'saved': True})
        assert self.path.endswith('/contracts/v1/call'), self.path
        connection = self.path.split('/')[3]
        operation, args = body['operation'], body['arguments']
        # Read-only assertion: a send/create/update/delete operation fails the test.
        assert operation in ['messaging.conversations.get', 'messaging.messages.list'], operation
        if operation == 'messaging.conversations.get':
            return self.reply({'id': args['id'], 'title': 'Offline target', 'kind': 'channel', 'unread': None})
        assert set(args) <= {'conversationId', 'threadId'}, args
        key = (connection, args['conversationId'], args.get('threadId'))
        with Hub.lock:
            Hub.reads[key] += 1
            Hub.inflight[key] += 1
            Hub.maximum[key] = max(Hub.maximum[key], Hub.inflight[key])
            Hub.times[key].append(time.monotonic())
        try:
            time.sleep(.15)
            mode = Hub.modes.get(key, 'ok')
            if mode == 'auth':
                return self.reply({'error': {'code': 'authentication_required'}}, 409)
            if mode == 'rate':
                return self.reply({'error': {'code': 'rate_limited', 'retryAfterMs': 120000}}, 429)
            return self.reply({'items': [{'id': 'message', 'conversationId': 'wrong' if mode == 'invalid' else args['conversationId'],
                'text': 'PRIVATE OFFLINE MESSAGE', 'contentState': 'available', 'contentType': 'text',
                'authorId': 'fixture', 'isOwn': False, 'createdAt': '2026-11-04T12:00:00Z',
                **({'threadId': args['threadId']} if 'threadId' in args else {})}], 'coverage': {'complete': False}})
        finally:
            with Hub.lock:
                Hub.inflight[key] -= 1


def until(test, timeout=15):
    deadline = time.monotonic() + timeout
    while True:
        if test():
            return
        if time.monotonic() >= deadline:
            raise AssertionError('Timed out; reads=' + repr(Hub.reads))
        time.sleep(.05)


def main():
    mock = ThreadingHTTPServer(('127.0.0.1', 0), Mock)
    mock.daemon_threads = True
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory() as tmp:
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        url = f'http://127.0.0.1:{port}'
        token = 'x' * 32
        sources = [{'id': c, 'connection': c, 'kind': 'human', 'label': 'Unlabelled fixture', 'contract': True, 'enabled': True, 'allowSend': False}
                   for c in ['common', 'native', 'unknown', 'healthy', 'error', 'expiry']]
        sources.append(dict(sources[0], id='alias'))
        source_file = pathlib.Path(tmp) / 'sources.json'
        source_file.write_text(json.dumps(sources))
        env = dict(os.environ, POCKET_DB=tmp+'/db.sqlite', POCKET_LISTEN=f'127.0.0.1:{port}', POCKET_DEVICE_TOKEN=token,
                   POCKET_CHAT_SOURCES=str(source_file), SWITCHBOARD_URL=f'http://127.0.0.1:{mock.server_port}', SWITCHBOARD_TOKEN='offline-fixture')
        process = subprocess.Popen([str(ROOT/'target/debug/pocket-server')], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

        def api(path, body=None, authorized=True):
            headers = {'Content-Type': 'application/json'}
            if authorized:
                headers['Authorization'] = 'Bearer '+token
            request = urllib.request.Request(url+path, headers=headers, data=None if body is None else json.dumps(body).encode())
            try:
                with urllib.request.urlopen(request, timeout=6) as response:
                    return response.status, json.load(response)
            except urllib.error.HTTPError as e:
                return e.code, e.read().decode()

        def conversation(source, target):
            code, result = api('/v1/chat/conversations', {'sourceId': source, 'target': target})
            assert code == 200, (code, result)
            return result['id']

        def interest(client, sequence, conv=None, thread=None):
            body = {'clientId': client, 'sequence': sequence}
            if conv is not None:
                body['conversationId'] = conv
            if thread is not None:
                body['threadId'] = thread
            assert api('/v1/chat/active', body)[0] == 200

        try:
            for _ in range(100):
                try:
                    if api('/health')[0] == 200:
                        break
                except OSError:
                    time.sleep(.05)
            else:
                raise AssertionError('Server failed startup')
            assert api('/v1/chat/active', {}, authorized=False)[0] == 401
            assert api('/v1/chat/active', {'clientId': 'invalid', 'sequence': 1})[0] == 400
            c1, c2 = str(uuid.uuid4()), str(uuid.uuid4())
            one = conversation('common', 'exact')
            alias = conversation('alias', 'exact')
            interest(c1, 1, one)
            time.sleep(.2)
            assert not Hub.reads, 'Interest alone must not renew foreground activity'
            live = str(uuid.uuid4())
            api('/v1/live/activity', {'clientId': live, 'active': True})
            until(lambda: Hub.reads[('common', 'exact', None)] == 1)
            interest(c2, 1, alias)
            with concurrent.futures.ThreadPoolExecutor(8) as pool:
                responses = list(pool.map(lambda _: api('/v1/chat/conversations/'+one+'/messages'), range(8)))
            assert all(code == 200 and body['messages'][0]['text'] == 'PRIVATE OFFLINE MESSAGE' for code, body in responses)
            assert Hub.reads[('common', 'exact', None)] == 1
            interest(c1, 2)
            interest(c2, 2, alias)
            until(lambda: Hub.reads[('common', 'exact', None)] == 2)
            assert Hub.times[('common', 'exact', None)][1] - Hub.times[('common', 'exact', None)][0] >= 10
            assert Hub.maximum[('common', 'exact', None)] == 1
            before_tail = api('/v1/live/state')[1]['activity']['pollUntil']
            interest(c2, 3)
            interest(c2, 2, alias)  # delayed renewal cannot resurrect the old tab
            native_client, unknown_client = str(uuid.uuid4()), str(uuid.uuid4())
            interest(native_client, 1, conversation('native', 'exact'))
            interest(unknown_client, 1, conversation('unknown', 'exact'))
            count = sum(Hub.reads.values())
            time.sleep(10.3)
            assert sum(Hub.reads.values()) == count, 'Inactive/native/unknown sources must not fast-poll'
            state = api('/v1/live/state')[1]
            assert state['activity']['pollUntil'] == before_tail and state['activity']['polling']
            feed = json.dumps(api('/v1/live/changes?cursor=0')[1])
            assert 'PRIVATE OFFLINE MESSAGE' not in feed and 'exact' not in feed

            for conn, mode in [('common', 'auth'), ('healthy', 'rate'), ('error', 'invalid')]:
                conv = conversation(conn, mode)
                key = (conn, mode, None)
                Hub.modes[key] = mode
                client = str(uuid.uuid4())
                interest(client, 1, conv)
                until(lambda: Hub.reads[key] == 1)
                until(lambda: Hub.inflight[key] == 0)
                for seq in range(2, 8):
                    interest(client, seq, conv)
                    assert api('/v1/chat/conversations/'+conv+'/messages')[0] != 200
                assert Hub.reads[key] == 1, (mode, Hub.reads)
            state = api('/v1/live/state')[1]
            assert any(s['connectionId'] == 'common' and s['status'] == 'auth_required' for s in state['sources'])
            assert any(s['connectionId'] == 'healthy' and s['nextAllowed'] > int(time.time()*1000)+110000 for s in state['sources'])
            thread_client = str(uuid.uuid4())
            interest(thread_client, 1, conversation('expiry', 'threaded'), 'opaque/thread')
            until(lambda: Hub.reads[('expiry', 'threaded', 'opaque/thread')] == 1)
            interest(thread_client, 2)
            if os.environ.get('ACTIVE_CHAT_FULL_LEASE') == '1':
                interest(thread_client, 3, conversation('expiry', 'crash'))
                until(lambda: Hub.reads[('expiry', 'crash', None)] == 1)
                time.sleep(26)
                count = Hub.reads[('expiry', 'crash', None)]
                time.sleep(10.3)
                assert Hub.reads[('expiry', 'crash', None)] == count <= 3
            assert max(Hub.maximum.values()) == 1
            print('PASS: real HTTP interest auth/exact binding; capability gating; two-client alias coalescing; shared GET/poll cache; 10s cost/no overlap; inactive stop/tail; stale renewal; auth/rate/error budgets; exact thread; body-free metadata. Offline only.')
        finally:
            process.terminate()
            process.wait(timeout=5)
            Hub.stopped = True
            mock.shutdown()


if __name__ == '__main__':
    main()
