"""Browser regression for isolated loopback management center and real Agent."""
import contextlib
import json
import pathlib
import tempfile
from urllib.parse import parse_qs

from playwright.sync_api import sync_playwright
from fleet import Node, until


def check_ssh_form(page):
    # Simulate the SSH endpoint only. The real handshake is exercised separately on Linux.
    requests = []
    rsa_only = False
    def reply(route):
        data = parse_qs(route.request.post_data or "")
        requests.append(data)
        response = {"scan": {"keys": [
                        {"algorithm": "ssh-ed25519", "bits": 256, "fingerprint": "SHA256:first"},
                        {"algorithm": "ssh-rsa", "bits": 3072, "fingerprint": "SHA256:example"}]},
                    "install": {"job": "job1"},
                    "status": {"state": "failed", "message": "SSH 登录失败", "paired": False}}
        if rsa_only:
            response["scan"]["keys"].pop(0)
        route.fulfill(json=response[data["op"][0]])

    page.route("**/fleet/add", reply)
    assert "新服务器自己" in page.locator("main").inner_text()
    page.locator("#ssh input[name=host]").fill("192.0.2.7")
    page.locator("#pwd input").fill("test-only")
    page.locator("#start").click()
    page.locator("#fingerprint").wait_for()
    assert set(requests[0]) == {"op", "host", "port"}
    assert page.locator("#fingerprint").inner_text() == "SHA256:first"
    page.locator("#host-key").select_option(index=1)
    assert page.locator("#fingerprint").inner_text() == "SHA256:example"
    assert "ssh_host_rsa_key.pub" in page.locator("#verify").text_content()
    page.locator("#ssh input[name=port]").fill("2222")
    assert not page.locator("#verify").is_visible()
    assert page.locator("#pwd input").input_value() == ""
    page.locator("#start").click()
    page.locator("#fingerprint").wait_for()
    assert set(requests.pop()) == {"op", "host", "port"}
    page.locator("#host-key").select_option(index=1)
    page.locator("#pwd input").fill("test-only")
    assert page.locator("#verify").is_visible()
    page.locator("#start").click()
    page.get_by_text("SSH 登录失败", exact=False).wait_for()
    assert requests[1]["secret"] == ["test-only"] and requests[1]["level"] == ["read"]
    assert requests[1]["fingerprint"] == ["SHA256:example"]
    assert set(requests[2]) == {"op", "job"}
    assert page.locator("#pwd input").input_value() == "" and page.locator("#start").is_enabled()

    requests.clear()
    rsa_only = True
    page.locator("#ssh select").select_option("key")
    page.locator("#key textarea").fill("test-only-private-key")
    page.locator("#start").click()
    page.locator("#fingerprint").wait_for()
    assert set(requests[0]) == {"op", "host", "port"}
    assert page.locator("#host-key option").count() == 1
    assert "3072" in page.locator("#host-key").inner_text()
    assert page.locator("#fingerprint").inner_text() == "SHA256:example"
    page.locator("#start").click()
    page.get_by_text("SSH 登录失败", exact=False).wait_for()
    assert requests[1]["auth"] == ["key"] and requests[1]["secret"] == ["test-only-private-key"]
    assert requests[1]["fingerprint"] == ["SHA256:example"]
    assert page.locator("#key textarea").input_value() == ""
    page.unroute("**/fleet/add", reply)


def check(root, stack):
    a, b = Node(root, "center"), Node(root, "agent")
    for n in (a, b):
        stack.callback(n.stop)
    a.id = a.cli("--fleet-init")
    a.start()
    until(a.login)
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome")
        page = browser.new_page()
        page.set_default_timeout(15000)
        page.goto(a.origin)
        page.locator('[name="token"]').fill(a.token)
        page.locator("form button").first.click()
        assert page.locator("h1").inner_text().startswith("主机概览")
        assert page.locator('aside a[href="/fleet"]').count() == 1
        page.locator('aside a[href="/fleet"]').click()
        assert "模拟数据" not in page.locator("body").inner_text()
        assert page.locator("a.node-line").count() == 1
        page.get_by_text("添加主机", exact=True).click()
        assert page.locator("#pwd").is_visible() and not page.locator("#key").is_visible()
        check_ssh_form(page)
        page.locator("#ssh select").select_option("key")
        assert page.locator("#key").is_visible() and not page.locator("#pwd").is_visible()
        page.locator("#manual").click()
        assert not page.locator("#ssh").is_visible()
        page.locator("#enroll input[name=name]").fill("test-command")
        page.locator("#start").click()
        page.locator("#copy").wait_for()
        assert len(page.locator("#command").input_value()) < 4096
        page.locator("#cancel").click()
        page.locator("#copy").wait_for(state="hidden")
        for width in (390, 1440):
            page.set_viewport_size({"width":width, "height":900})
            page.locator("#auto").click()
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        page.goto(a.origin + "/fleet")
        page.get_by_text("接入与管理", exact=True).click()
        page.get_by_text("手动配对 · 兼容旧版", exact=True).click()
        assert page.locator('#invite option').all_text_contents() == ["只读权限", "标准权限", "完全权限"]
        assert "整机控制权" in page.locator("main").inner_text()
        page.locator('#invite input[name=name]').fill("tokyo")
        page.locator('#invite select').select_option("standard")
        page.locator('#invite button').click()
        ticket = json.loads(page.locator("textarea").input_value())
        b.id = b.cli("--fleet-join", json.dumps(ticket))
        b.start()
        until(lambda: a.peer(b.id).get("pending"))
        page.goto(a.origin)
        assert page.url == a.origin + "/"
        page.goto(a.origin + "/fleet/servers")
        pending = page.locator("#pending")
        assert b.id in pending.inner_text()
        pending.locator('input[type=checkbox]').check()
        pending.get_by_text("批准接入", exact=True).click()
        until(lambda: a.peer(b.id).get("online"))
        page.goto(a.origin)
        assert page.url.endswith("/fleet")
        assert page.locator("a.node-line").count() == 2
        print("invitation, pending, approval and automatic home OK")
        page.locator("a.node-line").filter(has_text="管理中心").click()
        page.locator("aside").get_by_text("主机概览", exact=True).click()
        assert "主机概览" in page.locator("main h1").inner_text()
        page.goto(a.origin)
        page.locator("a.node-line").filter(has_text="tokyo").click()
        prefix = page.url.rstrip("/")
        assert "/nodes/" in prefix and "tokyo" in page.locator(".host-identity").inner_text()
        assert "主机概览" in page.locator("main h1").inner_text()
        page.locator('aside a[href$="/system"]').click()
        assert "登录与安全" not in page.locator("main").inner_text()
        assert page.url == prefix + "/system"
        page.goto(prefix + "/?pause=0&span=60")
        assert page.locator('meta[http-equiv="refresh"]').count() == 1
        page.locator('aside a[href$="/system/checks"]').click()
        page.locator("main").get_by_text("消息通知", exact=True).click()
        page.locator('[name="cpu"]').fill("87")
        page.locator('button[value="preview"]').click()
        page.get_by_text("确认发送到此主机", exact=True).click()
        page.locator('button[value="apply"]').click()
        page.get_by_text("确认发送到此主机", exact=True).click()
        page.goto(prefix + "/notifications")
        assert page.locator('[name="cpu"]').input_value() == "87"
        page.goto(a.origin + "/notifications")
        assert page.locator('[name="cpu"]').input_value() != "87"
        page.goto(prefix + "/docker/new/nginx")
        assert page.locator("main form[method=post]").first.get_attribute("action") == prefix[len(a.origin):] + "/docker/new/nginx"
        print("remote dashboard, scoped forms and local isolation OK")
        page.goto(a.origin + "/fleet/jobs")
        batch = page.locator("#batch")
        assert batch.count() == 1
        batch.locator('[name="ids"]').check()
        batch.get_by_text("设置分组和标签", exact=True).click()
        batch.locator('[name="group"]').fill("asia")
        batch.locator('[name="confirm"]').check()
        batch.locator('button[value="label"]').click()
        assert a.peer(b.id)["group"] == "asia"
        page.goto(a.origin + "/fleet/jobs")
        batch.locator('[name="ids"]').check()
        batch.locator('[name="confirm"]').check()
        batch.locator('button[value="batch"]').click()
        assert "HTTP 200" in page.locator("main").inner_text()
        page.goto(a.origin + "/fleet/jobs")
        page.get_by_text("复查原任务", exact=True).first.click()
        assert "原任务响应码 200" in page.locator("main").inner_text()
        page.goto(a.origin + "/fleet/settings")
        retention = page.locator("#retention")
        retention.locator('[name="days"]').fill("3")
        retention.locator('[name="confirm"]').check()
        retention.locator("button").click()
        assert a.api("storage")["days"] == 3
        print("batch, labels, storage limits OK")
        for url in ("/fleet", "/fleet/servers", "/fleet/jobs", "/fleet/alerts", "/fleet/settings", "/fleet/updates",
                    prefix[len(a.origin):] + "/system/checks", prefix[len(a.origin):] + "/"):
            assert page.goto(a.origin + url).status == 200, url
            for width in (1440, 390, 320):
                page.set_viewport_size({"width": width, "height": 860})
                assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), (url, width)
        print("live desktop and mobile layout OK")
        page.set_viewport_size({"width": 1440, "height": 900})
        page.goto(a.origin + "/fleet/servers")
        policy = page.locator("form").filter(has=page.locator('button[value="policy"]'))
        policy.locator("select").select_option("read")
        policy.locator('[name="confirm"]').check()
        policy.locator('button[value="policy"]').click()
        assert a.peer(b.id)["level"] == "read"
        page.goto(prefix + "/docker/new/nginx")
        assert "只读权限" in page.locator("main").inner_text()
        assert page.locator("main form[method=post]").count() == 0
        page.goto(prefix + "/system/checks")
        page.get_by_text("在目标机切换权限或修复旧版安装").click()
        assert "agent-access.py" in page.locator("main").inner_text()
        for width in (1440, 390, 320):
            page.set_viewport_size({"width": width, "height": 860})
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        page.set_viewport_size({"width": 1440, "height": 900})
        assert page.goto(prefix + "/files").status >= 400
        assert page.goto(prefix + "/system/access").status >= 400
        b.stop()
        until(lambda: not a.peer(b.id)["online"])
        page.goto(a.origin)
        assert page.url.endswith("/fleet")
        assert page.locator("a.node-line").filter(has_text="tokyo").locator(".blocks").count() == 0
        page.goto(prefix + "/")
        assert "已离线" in page.locator("main").inner_text()
        b.start()
        until(lambda: a.peer(b.id)["online"])
        page.goto(prefix + "/system")
        assert "系统信息" in page.locator("main").inner_text()
        print("read restriction, offline status and reconnection OK")
        page.goto(a.origin + "/fleet/servers")
        assert policy.locator('button[value="revoke"]').count() == 0
        for name in ("wrong", "tokyo"):
            page.get_by_text("撤销接入 · tokyo", exact=True).click()
            revoke = page.locator('form:has(button[value="revoke"])')
            revoke.locator('input[name="name"]').fill(name)
            revoke.locator('input[name="confirm"]').check()
            revoke.locator("button").click()
            if name == "wrong":
                assert "确认信息与当前主机不符" in page.locator("main").inner_text()
                assert a.peer(b.id)["online"]
                page.goto(a.origin + "/fleet/servers")
        until(lambda: b.id in a.info()["unauthorized"])
        page.goto(a.origin + "/fleet/servers")
        assert "当前无接入授权" in page.locator("main").inner_text()
        assert any(e["entry"].get("stage") == "revoke" and e["entry"]["source"] == "web"
                   for e in a.api("audit"))
        print("separate revoke confirmation, web audit and denied reconnect OK")
        browser.close()


def handoff(root, stack):
    a, b = Node(root, "source"), Node(root, "candidate")
    for n in (a, b):
        stack.callback(n.stop)
    a.id = a.cli("--fleet-init")
    a.start()
    until(a.login)
    a.add(b, "candidate")
    until(lambda: a.peer(b.id).get("candidate"))
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome")
        page = browser.new_page()
        page.goto(a.origin)
        page.locator('[name="token"]').fill(a.token)
        page.locator("form button").first.click()
        page.goto(a.origin + "/fleet/settings")
        standby = page.locator("form").filter(has=page.locator('button[value="standby"]'))
        standby.locator('input[name="confirm"]').check()
        standby.locator('button[value="standby"]').click()
        until(lambda: a.peer(b.id).get("synchronized"))
        page.goto(a.origin + "/fleet/settings")
        promote = page.locator("form").filter(has=page.locator('button[value="migrate"]'))
        promote.locator('input[name="confirm"]').check()
        promote.locator('button[value="migrate"]').click()
        until(b.login)
        until(lambda: b.peer(a.id).get("online"))
        page.goto(b.origin)
        page.locator('[name="token"]').fill(b.token)
        page.locator("form button").first.click()
        assert page.url == b.origin + "/fleet"
        assert b.info()["leader"] == b.id
        print("browser standby, voluntary handoff and re-login OK")
        browser.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        check(pathlib.Path(tmp), stack)
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        handoff(pathlib.Path(tmp), stack)
