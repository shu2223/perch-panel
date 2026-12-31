"""Run with a test binary, Playwright and Chrome. Uses only temporary loopback nodes."""
from contextlib import ExitStack, redirect_stdout
from io import StringIO
import json
import runpy
from unittest.mock import patch
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlencode

from playwright.sync_api import sync_playwright
from fleet import Node, until


def check(root, stack):
    center = Node(root, "center")
    agent = Node(root, "agent", "read")
    for node in (center, agent):
        stack.callback(node.stop)
        node.env["PERCH_FLEET_RELEASES"] = str(root / "no-releases")
    center.id = center.cli("--fleet-init")
    center.start()
    until(center.login)
    center.add(agent, "reader", "read")
    original = center.key.read_bytes()
    def check_cli():
        client = Path(__file__).resolve().parents[1] / "tools/fleetctl.py"
        output = StringIO()
        with patch("sys.argv", [str(client), "--port", str(center.web),
                                "--username", "sample", "list"]), \
             patch("getpass.getpass", return_value=password), redirect_stdout(output):
            runpy.run_path(str(client), run_name="__main__")
        assert json.loads(output.getvalue())["leader"] == center.id

    password = "isolated browser sample 1"
    replacement = "鹭"
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome")
        page = browser.new_page(viewport={"width": 390, "height": 844})
        page.set_default_timeout(30000)

        def submit(path, **fields):
            form = page.locator(f'form[action="{path}"]')
            for name, value in fields.items():
                control = form.locator(f'[name="{name}"]')
                if value is True:
                    control.check()
                else:
                    control.fill(value)
            with page.expect_response(lambda r: r.url == center.origin + path
                                      and r.request.method == "POST") as response:
                form.locator("button").click()
            page.wait_for_load_state()
            return response.value.status

        def ready():
            return page.goto(center.origin + "/login").status == 200

        account = "/system/access/account"
        page.goto(center.origin)
        assert submit("/login", token=center.token) == 303
        page.goto(center.origin + "/system/access")
        new_fields = page.locator('input[autocomplete="new-password"]')
        assert new_fields.count() == 2
        assert new_fields.evaluate_all("fields => fields.every(f => !f.hasAttribute('minlength'))")
        assert new_fields.evaluate_all("fields => fields.map(f => f.labels[0].textContent.trim())") == [
            "新密码", "再次输入新密码"]
        for invalid in ("", "   ", "a" * 257):
            assert page.request.post(center.origin + account, headers={"Origin": center.origin},
                                     form=dict(username="sample", current=center.token,
                                               password=invalid, repeat=invalid)).status == 400
            assert center.key.read_bytes() == original
        assert submit(account, username="sample", current="wrong", password=password,
                      repeat=password) == 401
        assert center.key.read_bytes() == original
        page.goto(center.origin + "/system/access")
        assert submit(account, username="sample", current=center.token, password="7",
                      repeat="7") == 303
        assert page.locator('[name="username"]').count() == 1
        assert page.locator('[name="token"]').count() == 0
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        assert submit("/login", username="sample", password="7") == 303
        assert center.post("/api/fleet", '{"op":"list"}')[0] == 303
        assert not center.login()
        data = center.key.read_bytes()
        assert original not in data
        center.stop()
        center.cli("--recover-login", "incorrect", ok=False)
        assert center.key.read_bytes() == data
        center.cli("--recover-login", center.token)
        assert center.key.read_bytes() == original
        center.start()
        until(center.login)
        page.goto(center.origin + "/login")
        assert submit("/login", token=center.token) == 303
        page.goto(center.origin + "/system/access")
        assert submit(account, username="sample", current=center.token, password=password,
                      repeat=password, revoke=True) == 303
        assert password.encode() not in center.key.read_bytes()
        assert json.loads(center.key.read_text().splitlines()[1])["salt"] != json.loads(data.splitlines()[1])["salt"]
        center.stop()
        center.cli("--recover-login", center.token, ok=False)
        (center.dir / "center-access").write_text("read")
        center.start()
        until(lambda: center.post("/login", urlencode(dict(username="sample", password=password)))[0] == 303)
        until(lambda: center.peer(agent.id).get("online"))
        assert center.peer(agent.id)["level"] == "read"
        check_cli()
        assert ready()
        assert submit("/login", username="wrong", password=password) == 401
        assert password not in page.content()
        assert submit("/login", username="sample", password=password) == 303
        page.goto(center.origin + "/system/access")
        assert "只读权限" in page.content()
        assert submit(account, username="second", current="invalid-password", password=replacement,
                      repeat=replacement) == 401
        page.goto(center.origin + "/system/access")
        assert submit(account, username="second", current=password, password=replacement,
                      repeat=replacement) == 303
        assert center.post("/api/fleet", '{"op":"list"}')[0] == 303
        assert submit("/login", username="sample", password=password) == 401
        assert submit("/login", username="second", password=replacement) == 303
        page.goto(center.origin + "/system/access")
        assert "原密钥恢复已撤销" in page.content()
        assert replacement not in page.content()
        assert (center.dir / "center-access").read_text() == "read"
        assert page.request.post(center.origin + "/notifications/rules",
                                 headers={"Origin": center.origin}, form={}).status == 403
        browser.close()
    print("PASS browser migration, recovery, revocation, restart, password change, paired Agent")


if __name__ == "__main__":
    with TemporaryDirectory() as temp, ExitStack() as stack:
        check(Path(temp), stack)
