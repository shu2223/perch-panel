"""Run against the local --demo binary. Requires Playwright, Chrome, Pillow and zxing-cpp."""
import base64
import os
import random
from io import BytesIO
from pathlib import Path
import socket
import subprocess
import sys
import tomllib
from urllib.parse import urlsplit
from zipfile import ZipFile

import zxingcpp
from PIL import Image
from playwright.sync_api import sync_playwright


def check(browser, base, width, host):
    page = browser.new_page(viewport={"width": width, "height": 900})
    page.set_default_timeout(12000)
    page.goto(base + f"/nodes/{host}/")
    page.get_by_role("link", name="VPN 节点").click()
    assert page.url == base + f"/nodes/{host}/system/network/vpn/p31"

    def layout(step):
        assert page.evaluate("document.documentElement.scrollWidth <= window.innerWidth"), step
        if os.getenv("PERCH_CAPTURE_DEMO"):
            page.screenshot(path=f".scratch/vpn-{step}-{width}.png", full_page=True)

    split = width > 1000
    if split:
        page.locator('input[value="split"]').check()
        page.locator('[name="routes"]').fill('8.8.8.0/24')
        page.locator('[name="dns"]').fill('9.9.9.9')
    layout("setup")
    page.get_by_role("button", name="一键部署节点").click()
    page.get_by_role("button", name="显示 P3.1 二维码").click()
    layout("import")
    pixels = page.locator("svg.vpn-qr").screenshot()
    uri = page.locator('textarea[aria-label="AeroP 3.1 导入链接"]').input_value()
    image = Image.open(BytesIO(pixels)).convert("L")
    codes = zxingcpp.read_barcodes(image, formats=zxingcpp.BarcodeFormat.QRCode)
    assert len(codes) == 1 and codes[0].text == uri
    parts = urlsplit(uri)
    assert parts.scheme == "aerop" and parts.netloc == "3.1"
    data = base64.urlsafe_b64decode(parts.path[1:] + "==")
    with page.expect_download() as event:
        page.get_by_role("button", name="下载客户端配置 ZIP").click()
    assert event.value.path().read_bytes() == data
    with ZipFile(BytesIO(data)) as package:
        assert sorted(package.namelist()) == ["ca.der", "cert.der", "p3.toml", "secret.key"]
        cfg = tomllib.loads(package.read("p3.toml").decode())
        assert cfg["peer"] == "192.0.2.25:42000" and not cfg["server"]
        assert cfg["mode"] == ("split" if split else "full")
        assert cfg["dns"] == (["9.9.9.9"] if split else ["1.1.1.1"])
        assert cfg["routes"] == (["8.8.8.0/24"] if split else [])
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
    if split:
        # Use a large client policy that cannot fit in a single QR code.
        rng = random.Random(31)
        routes = [
            ".".join(str(rng.randrange(21, 99)) for _ in range(4)) + "/32"
            for _ in range(128)
        ]
        page.locator('input[value="split"]').check()
        page.locator('[name="routes"]').fill(" ".join(routes))
        page.get_by_role("button", name="一键部署节点").click()
        page.get_by_role("button", name="显示 P3.1 二维码").click()
        page.get_by_text("配置超过单个二维码容量").wait_for()
        assert not page.locator("svg.vpn-qr").count()
        with page.expect_download() as fallback:
            page.get_by_role("button", name="下载客户端配置 ZIP").click()
        with ZipFile(fallback.value.path()) as package:
            assert tomllib.loads(package.read("p3.toml").decode())["routes"] == routes
        print("PASS oversized QR fallback, all 128 routes in ZIP")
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
