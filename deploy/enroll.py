"""Transport for the one-line command. Only the pinned center can supply the installer."""
import base64, hashlib, json, os, socket, ssl, sys

def stop(message, code=24):
    print(message, file=sys.stderr)
    sys.exit(code)

if os.geteuid() != 0:
    stop("需要 root 或 sudo。", 12)
if os.path.lexists("/var/lib/perch-agent/current"):
    stop("已有 Agent，请先检查原服务。", 23)
config = json.loads(base64.b64decode(sys.stdin.readline()))
stage = 26
try:
    host, port = config["address"].rsplit(":", 1)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE  # Exact DER pin checked before sending any secret.
    tunneled = config.get("tunneled", False)
    if tunneled:
        import time
        for attempt in range(35):
            try:
                conn = socket.create_connection(("127.0.0.1", int(port)), 12)
                break
            except ConnectionRefusedError:
                if attempt == 34:
                    raise
                time.sleep(1)
    else:
        conn = socket.create_connection((host.strip("[]"), int(port)), 12)
    with conn as raw, ctx.wrap_socket(raw) as tls:
        if hashlib.sha256(tls.getpeercert(True)).hexdigest() != config["pin"]:
            stop("中心证书不匹配，未发送授权。请检查隧道目标和中心身份。", 27)
        stage = 28
        with tls.makefile("rb") as src:
            def read():
                n = int.from_bytes(src.read(4), "big")
                if not 0 < n <= 1048576:
                    stop("未收到中心响应，请检查连接和一次性授权是否有效。", 28)
                return json.loads(src.read(n))
            read()
            data = json.dumps({"bootstrap":config["code"], "arch":os.uname().machine}).encode()
            tls.sendall(len(data).to_bytes(4,"big")+data)
            package = read()
            stage = 24
            if tunneled:
                # Only this Agent's dial address changes. The center identity,
                # epoch, certificate and the address for all other nodes stay put.
                package["ticket"]["tunnel_port"] = int(port)
            exec(package["installer"])
except (OSError, ValueError, KeyError):
    stop({26:"无法连接中心或建立 TLS，请检查新主机到中心的地址、端口和私密隧道。",
          28:"配对失败，请检查连接和一次性授权是否失效。",
          24:"请检查安装包传输、可用空间和安装环境。"}[stage], stage)
