"""Run against the local --demo binary. Requires Playwright Chromium and OpenCV."""
import base64
import os
from pathlib import Path
import socket
import subprocess
import sys
from urllib.parse import urlsplit

import cv2
import numpy as np
from playwright.sync_api import sync_playwright


def check(browser, base, width, host):
    page = browser.new_page(viewport={"width": width, "height": 900})
    page.set_default_timeout(12000)
    page.goto(base + f"/nodes/{host}/")
    page.get_by_role("link", name="VPN 节点").click()
    assert page.url == base + f"/nodes/{host}/system/network/vpn"

    def layout(step):
        assert page.evaluate("document.documentElement.scrollWidth <= window.innerWidth"), step
        if os.getenv("PERCH_CAPTURE_DEMO"):
            page.screenshot(path=f".scratch/vpn-{step}-{width}.png", full_page=True)

    layout("setup")
    page.get_by_role("button", name="一键部署节点").click()
    page.get_by_role("button", name="导入 Shadowrocket").click()
    layout("import")
    pixels = page.locator("svg.vpn-qr").screenshot()
    uri = page.get_by_role("textbox", name="Shadowrocket 导入链接").input_value()
    decoded = cv2.QRCodeDetector().detectAndDecode(
        cv2.imdecode(np.frombuffer(pixels, dtype=np.uint8), cv2.IMREAD_GRAYSCALE)
    )[0]
    assert decoded == uri
    parts = urlsplit(uri)
    assert parts.scheme == "ss" and parts.hostname == "demo.example.org" and parts.port == 8388
    method, password = base64.urlsafe_b64decode(parts.username + "==").split(b":")
    assert method == b"chacha20-ietf-poly1305" and len(password) == 32
    page.get_by_role("link", name="隐藏并返回节点").click()
    layout("status")
    assert uri not in page.content()
    page.get_by_role("button", name="停用节点").click()
    page.get_by_role("button", name="启动节点").click()
    page.get_by_role("button", name="停用节点").click()
    page.get_by_text("移除节点并作废配置").click()
    page.get_by_role("checkbox").check()
    page.get_by_role("button", name="永久移除").click()
    page.get_by_role("button", name="一键部署节点").wait_for()
    page.close()
    print("PASS", width, host, "demo, QR round-trip, stop, start, removal")


if __name__ == "__main__":
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    proc = subprocess.Popen([str(Path(sys.argv[1]).resolve()), "--demo", "--port", str(port)],
                            stdout=subprocess.PIPE)
    try:
        first = proc.stdout.readline().decode()
        base = "http://" + first.split("http://", 1)[1].split()[0].rstrip("/")
        with sync_playwright() as pw:
            browser = pw.chromium.launch(channel="chrome")
            check(browser, base, 390, "jp")
            check(browser, base, 1360, "sg")
            browser.close()
    finally:
        proc.terminate()
        proc.wait(timeout=5)
