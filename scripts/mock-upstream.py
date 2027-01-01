import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1])
TAG = sys.argv[2]

class Handler(BaseHTTPRequestHandler):
    def _read(self):
        n = int(self.headers.get('Content-Length', '0'))
        return self.rfile.read(n) if n > 0 else b''

    def do_POST(self):
        raw = self._read()
        try:
            body = json.loads(raw) if raw else {}
        except Exception:
            body = {}
        if body.get('stream'):
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.send_header('Cache-Control', 'no-cache')
            self.end_headers()
            for chunk in ['data: {"model":"%s"}\n\n' % body.get('model', ''),
                          'data: {"upstream":"%s","auth":"%s"}\n\n' % (TAG, self.headers.get('Authorization') or self.headers.get('x-api-key')),
                          'data: [DONE]\n\n']:
                self.wfile.write(chunk.encode('utf-8'))
                self.wfile.flush()
            return
        payload = {
            'upstream': TAG,
            'model': 'real-a' if TAG == 'UPSTREAM_A' else 'real-b',
            'received_model': body.get('model', ''),
            'path': self.path,
            'auth': self.headers.get('Authorization') or self.headers.get('x-api-key'),
            'extra': self.headers.get('x-custom'),
        }
        data = json.dumps(payload).encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        payload = {'upstream': TAG, 'path': self.path,
                    'auth': self.headers.get('Authorization') or self.headers.get('x-api-key'),
                    'data': [{'id': 'm1', 'object': 'model'}]}
        data = json.dumps(payload).encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass

ThreadingHTTPServer(('127.0.0.1', PORT), Handler).serve_forever()
