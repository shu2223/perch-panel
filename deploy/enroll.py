"""Transport for the one-line command. Only the pinned center can supply the installer."""
import base64, hashlib, json, os, socket, ssl, sys

def stop(message):
    print(message, file=sys.stderr)
    sys.exit(21)

if os.geteuid() != 0:
    stop("需要 root 或 sudo。")
if os.path.lexists("/var/lib/perch-agent/current"):
    stop("已有 Agent，请先检查原服务。")
config = json.loads(base64.b64decode(sys.stdin.readline()))
try:
    host, port = config["address"].rsplit(":", 1)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE  # Exact DER pin checked before sending any secret.
    with socket.create_connection((host.strip("[]"), int(port)), 12) as raw, ctx.wrap_socket(raw) as tls:
        if hashlib.sha256(tls.getpeercert(True)).hexdigest() != config["pin"]:
            stop("中心证书不匹配，未发送授权。")
        with tls.makefile("rb") as src:
            def read():
                n = int.from_bytes(src.read(4), "big")
                if not 0 < n <= 1048576:
                    stop("授权已失效，请重新生成。")
                return json.loads(src.read(n))
            read()
            data = json.dumps({"bootstrap":config["code"], "arch":os.uname().machine}).encode()
            tls.sendall(len(data).to_bytes(4,"big")+data)
            package = read()
            exec(package["installer"])
except (OSError, ValueError, KeyError):
    stop("无法接入，请核对中心地址、网络和安装环境。")
