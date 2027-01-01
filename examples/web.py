"""Puts the web example into one page. See web.html."""

import base64
from pathlib import Path

out = Path("target/web")
program = base64.b64encode((out / "web_bg.wasm").read_bytes()).decode()
script = f"<script>{(out / 'web.js').read_text()}\nconst PROGRAM = '{program}';</script>"
page = Path("examples/web.html").read_text()
(out / "web.html").write_text(page.replace("<!-- PROGRAM -->", script))
