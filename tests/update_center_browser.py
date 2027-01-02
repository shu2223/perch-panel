"""Exercise 0.25 -> 0.26 from Chrome with a legacy, non-systemd supervisor.

Pass the previous and new native executable paths. All state is disposable.
"""
import sys
import tempfile
from contextlib import ExitStack
from pathlib import Path
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from playwright.sync_api import sync_playwright
from update_center import Supervised, b64, local_platform, page, publish, until, version


def run(root, new, stack, pw):
    key = Ed25519PrivateKey.generate()
    target = version(new)
    center = Supervised(root, "center")
    center.env["PERCH_FLEET_RELEASES"] = str(root / "feed")
    center.env["PERCH_UPDATE_PUBLIC_KEY"] = b64(key.public_key().public_bytes_raw())
    publish(root / "feed", key, target, "browser", {local_platform(): new.read_bytes()})
    stack.callback(center.stop)
    center.id = center.cli("--fleet-init")
    center.start()
    until(center.login)
    browser = pw.chromium.launch(channel="chrome")
    view = browser.new_page()

    def login():
        view.goto(center.origin + "/login")
        view.locator('[name="token"]').fill(center.token)
        view.locator("form button").first.click()
        view.goto(center.origin + "/fleet/updates")

    login()
    view.get_by_text("检查更新", exact=True).first.click()
    view.locator("form:has(button[value=center]) input[name=confirm]").check()
    view.locator("button[value=center]").click()
    until(lambda: page(center)[0] == 303 and center.login(), 90)
    until(lambda: "更新成功 · 已通过启动检查" in page(center)[1])
    login()
    for width in (390, 1360):
        view.set_viewport_size({"width": width, "height": 820})
        content = view.locator("main").inner_text()
        assert "兼容启动" in content and "内层监督程序 " + target in content
        assert "版本一致" not in content
        assert view.evaluate("document.documentElement.scrollWidth <= innerWidth + 1")
        print("PASS Chrome", width, "signed upgrade and compatibility warning")
    browser.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack, sync_playwright() as pw:
        run(Path(tmp), Path(sys.argv[2]).resolve(), stack, pw)
