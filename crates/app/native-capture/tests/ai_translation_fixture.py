"""Run native screenshot translation against a loopback-only Responses API fixture."""

import json
import shutil
import subprocess
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread
import sys


def success(text):
    return {"status": "completed", "error": None, "output": [
        {"type": "reasoning", "summary": []},
        {"type": "message", "content": [{"type": "output_text", "text": text}]},
    ]}


replies = iter([
    (200, success("你好")),
    (401, {"error": {"message": "invalid fixture-key", "type": "authentication_error"}}),
    (200, {"status": "incomplete", "error": None,
           "incomplete_details": {"reason": "max_output_tokens"}, "output_text": "partial"}),
    (200, success('["主题所有者"]')),
])
requests = []


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        requests.append(body.get("input"))
        assert self.path == "/v1/responses" and body["model"] == "fixture-model"
        status, response = next(replies)
        encoded = json.dumps(response, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


def main():
    exe, plugin, output = (Path(arg).resolve() for arg in sys.argv[1:])
    output.mkdir()
    shutil.copytree(plugin, output / "plugin")
    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            subprocess.run([exe, "ai", f"http://127.0.0.1:{server.server_port}/v1"],
                           cwd=output, timeout=55, check=True)
        finally:
            server.shutdown()
    assert len(requests) == 4 and json.loads(requests[-1]) == ["Topic owner"], requests


if __name__ == "__main__":
    main()
