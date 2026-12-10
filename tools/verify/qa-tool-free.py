#!/usr/bin/env python3
"""Capture one synthetic request from the supported Codex CLI on loopback."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
import json
import subprocess
import sys


def verify(binary: Path) -> None:
    repo = Path(__file__).resolve().parents[2]
    config = repo / "crates/bubo-core/src/codex"
    requests = []
    fixture_answer = '{"status":"insufficient","citations":[]}'

    class LocalResponses(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            message = {"type": "message", "id": "fixture-message", "role": "assistant",
                       "content": [{"type": "output_text", "text": fixture_answer}]}
            response = {"id": "fixture-response", "model": "gpt-6.2-sol", "output": []}
            for event in [
                {"type": "response.created", "response": response},
                {"type": "response.output_item.done", "item": message},
                {"type": "response.completed", "response": {**response, "status": "completed"}},
            ]:
                self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode())

    with TemporaryDirectory(prefix="bubo-qa-wire-") as temporary:
        root = Path(temporary)
        home = root / "home"
        home.mkdir()
        codex = root / "codex"
        codex.mkdir()
        # Fixture-only transport. The product continues to require a ChatGPT login.
        (codex / "auth.json").write_text(json.dumps({"auth_mode": "apikey", "OPENAI_API_KEY": "inert-local-fixture"}))
        env = {"HOME": str(home), "CODEX_HOME": str(codex), "PATH": "/usr/bin:/bin",
               "QATEST_KEY": "inert-local-fixture", "NO_PROXY": "127.0.0.1"}
        version = subprocess.check_output([binary, "--version"], cwd=root, env=env, text=True).strip()
        assert version == "codex-cli 0.173.0", version

        with ThreadingHTTPServer(("127.0.0.1", 0), LocalResponses) as server:
            Thread(target=server.serve_forever, daemon=True).start()
            args = json.loads((config / "summary-args.json").read_text())
            args[args.index('forced_login_method="chatgpt"')] = 'forced_login_method="api"'
            args[args.index('model_provider="openai"')] = 'model_provider="qa_loopback"'
            overrides = json.loads((config / "qa-config.json").read_text())
            overrides.extend([
                'model_providers.qa_loopback={name="Loopback",'
                f'base_url="http://127.0.0.1:{server.server_port}/",'
                'env_key="QATEST_KEY",wire_api="responses",supports_websockets=false}',
                f'model_catalog_json={json.dumps(str(config / "qa-model.json"))}',
            ])
            options = [argument for override in overrides for argument in ("-c", override)]
            try:
                subprocess.run(
                    [binary, *args[:-1], *options, "-"], input="Synthetic fixture question.",
                    text=True, cwd=root, env=env, timeout=20, capture_output=True, check=True,
                )
            finally:
                server.shutdown()

        assert len(requests) == 1, f"expected one inference, got {len(requests)}"
        request = requests[0]
        assert request["model"] == "gpt-6.2-sol"
        assert request.get("tools", []) == [], "CLI attached tools"
        assert "format" not in request.get("text", {}), "CLI attached a remote output schema"
        assert request["store"] is False
        assert (root / "answer.json").read_text().strip() == fixture_answer
        print("Codex CLI 0.173.0: one loopback request, no tools or remote output schema.")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("Usage: python3 tools/verify/qa-tool-free.py /path/to/codex")
    verify(Path(sys.argv[1]).resolve())
