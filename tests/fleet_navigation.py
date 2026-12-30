"""Browser checks for the local Windows demo. Requires Playwright and Chrome."""
import argparse
from pathlib import Path
from playwright.sync_api import sync_playwright
from windows_demo import preview, verify

HOST_PAGES = ["/", "/systems", "/system", "/system/panel", "/system/access", "/system/checks",
              "/system/services", "/system/logs", "/system/processes", "/system/network", "/notifications",
              "/docker/new", "/sites", "/docker", "/k8s", "/docker?tab=compose", "/docker/jobs",
              "/files", "/backups", "/docker/backups", "/system/storage", "/system/maintenance",
              "/search", "/search?q=1892"]
FLEET_PAGES = ["/fleet", "/fleet/servers", "/fleet/jobs", "/fleet/settings", "/fleet/alerts", "/fleet/offline"]


def check(port):
    base = f"http://127.0.0.1:{port}"
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome", headless=True)
        context = browser.new_context(viewport={"width": 1440, "height": 900})
        page = context.new_page()
        page.set_default_timeout(5000)
        errors = []
        page.on("pageerror", lambda e: errors.append(str(e)))

        def visit(url):
            response = page.goto(base + url)
            assert response.status == 200, (url, response.status)
            assert page.locator("main").count() == 1
            assert "常用入口" not in page.locator("body").inner_text()

        visit("/")
        assert page.locator("h1").inner_text().startswith("主机概览")
        assert page.locator(".host-identity .role-tag").inner_text() == "管理中心"
        assert "标准权限" in page.locator("header .access-link").inner_text()
        page.locator("header .access-link").click()
        for level in ("完全权限", "只读权限", "标准权限"):
            form = page.locator("form.access-option").filter(has_text=level)
            form.get_by_role("checkbox").check()
            form.get_by_role("button").click()
            assert level in page.locator("header .access-link").inner_text()
        visit("/")
        assert page.locator("aside.rail a").count() == 8
        page.locator(".scenario").click()
        assert page.url == base + "/fleet"
        visit("/")
        assert page.url == base + "/fleet"
        assert page.locator("a.node-line").count() == 4
        page.locator(".fleet-section a.item").filter(has_text="系统服务失败").click()
        assert page.url.endswith("/nodes/sg/system/services/system/demo-web.service")
        assert "无法连接上游" in page.locator(".incident").inner_text()
        page.get_by_role("button", name="忽略本次提醒").click()
        assert "本次已忽略" in page.locator(".incident").inner_text()
        visit("/fleet/alerts")
        assert "系统服务失败" not in page.locator("main").inner_text()
        visit("/nodes/sg/system/services/system/demo-web.service")
        page.get_by_role("button", name="恢复本次提醒").click()
        assert "本次已忽略" not in page.locator(".incident").inner_text()
        page.locator('main a[href$="/demo-web.service/restart"]').first.click()
        page.locator('main button[name="confirm"]').click()
        assert "HTTP 200" in page.locator("main").inner_text()
        page.locator("aside .fleet-back").click()
        assert page.locator(".fleet-stats a").last.locator("b").inner_text() == "0"
        assert page.locator("a.node-line").count() == 4
        page.locator(".offline-node").click()
        page.get_by_text("重新检查", exact=True).click()
        assert "复查结果" in page.locator("main").inner_text()
        page.get_by_text("返回群集概览").click()
        page.locator("a.node-line").filter(has_text="东京").click()
        assert "ubuntu-jp-01" in page.locator("button.host-identity").inner_text()
        page.locator(".global-search input").fill("1892")
        page.locator(".global-search button").click()
        page.locator('a[href*="/system/processes/1892"]').first.click()
        assert "/nodes/jp/system/processes/1892" in page.url
        page.locator(".return-link").click()
        assert page.url.endswith("/nodes/jp/search?q=1892")
        page.locator("button.host-identity").click()
        page.locator("#host-picker a").filter(has_text="洛杉矶").click()
        assert page.url.endswith("/nodes/us/")
        page.set_viewport_size({"width": 390, "height": 844})
        page.locator(".open-tree").click()
        page.locator("#panel-tree a").filter(has_text="应用管理").click()
        assert page.url.endswith("/nodes/us/docker")
        page.get_by_role("link", name="应用商店", exact=True).first.click()
        assert page.url.endswith("/nodes/us/docker/new")
        # An operation in another tab must never change the target in this one.
        other = page.context.new_page()
        other.goto(base + "/nodes/jp/files")
        assert page.url.endswith("/nodes/us/docker/new")
        response = other.request.post(base + "/nodes/jp/files/change",
                                      headers={"Origin": base}, max_redirects=0,
                                      form={"action": "folder", "path": "", "target": "tokyo-only-test"})
        assert response.status == 303 and response.headers["location"].startswith("/nodes/jp/files")
        other.reload()
        assert "tokyo-only-test" in other.locator("main").inner_text()
        for root in ("/nodes/sg", "/nodes/us"):
            other.goto(base + root + "/files")
            assert "tokyo-only-test" not in other.locator("main").inner_text()
        other.close()
        page.locator(".scenario").click()
        assert page.url == base + "/"

        # Prove that the old directory destinations are still reachable by ordinary links.
        reached = set()
        for url in ["/", "/docker", "/backups", "/system", "/system/checks"]:
            visit(url)
            reached.update(page.locator("aside a,main a").evaluate_all(
                "links => links.map(a => a.getAttribute('href'))"))
        missing = set(HOST_PAGES[:-2]) - reached
        assert not missing, missing

        checked = 0
        for theme in ("dark", "light"):
            if theme == "light":
                page.get_by_role("button", name="切换浅色").click()
            for width in (1440, 390):
                page.set_viewport_size({"width": width, "height": 900})
                for path in HOST_PAGES + FLEET_PAGES + ["/center/access", "/system/services/history",
                                                         "/nodes/jp/", "/nodes/jp/system/checks", "/nodes/sg/system/panel"]:
                    visit(path)
                    assert (page.locator("html.light").count() == 1) == (theme == "light")
                    if page.evaluate("document.documentElement.scrollWidth > innerWidth"):
                        errors.append((path, width, theme, "horizontal overflow"))
                    if page.locator(".open-tree").is_visible() != (width < 901):
                        errors.append((path, width, "menu layout"))
                    checked += 1
        # Host-specific hyperlinks and forms must keep their target in new tabs.
        for path in HOST_PAGES:
            visit("/nodes/jp" + path)
            wrong = page.locator("main a, main form, aside a").evaluate_all("""items => items
                .map(el=>el.getAttribute('href') || el.getAttribute('action') || '')
                .filter(u=>u.startsWith('/') && !u.startsWith('/nodes/jp/') && u!='/fleet')""")
            assert not wrong, (path, wrong)
        browser.close()
        assert not errors, errors
        print("PASS", checked, "viewport/theme checks, scoped links, navigation, alerts, search and return")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    with preview(verify(parser.parse_args().folder)) as local_port:
        check(local_port)
