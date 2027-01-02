<div align="center">

<img src="src/mark.svg" alt="" width="64">

# Perch

**用一个网页面板管理一台或多台 Ubuntu 服务器。**

查看负载、排查服务故障、部署容器应用、备份文件。第一台 VPS 就能运行，无需安装 Docker。

[![GitHub Release](https://img.shields.io/github/v/release/shu2223/perch-panel?label=Release&color=237c62)](https://github.com/shu2223/perch-panel/releases/latest)
[![Ubuntu](https://img.shields.io/badge/Ubuntu-AMD64%20%7C%20ARM64-e95420)](#快速安装)
[![Rust](https://img.shields.io/badge/Rust-1.95%2B-454545)](Cargo.toml)
[![License](https://img.shields.io/badge/License-PolyForm%20Noncommercial-5468a0)](LICENSE)

[快速安装](#快速安装) · [接入更多服务器](#接入更多服务器) · [使用文档](#使用文档)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/fleet-preview/fleet-dark.png">
  <img src="docs/fleet-preview/fleet-light.png" alt="Perch 群集概览，显示四台演示主机的连接、CPU、内存、系统盘和待处理问题" width="100%">
</picture>

<sub>群集概览 · 模拟数据　|　<a href="docs/fleet-preview/center-light.png">单机概览</a>　|　<a href="docs/fleet-preview/agent-light.png">受管主机</a>　|　<a href="docs/fleet-preview/fleet-mobile.png">手机界面</a></sub>

</div>

## 更新 Perch

从 v0.22.0 开始，新安装的管理中心可以在[更新中心](docs/fleet/更新中心.md)检查稳定版。默认每 6 小时检查一次，安装前等你确认。管理中心重启会暂时中断管理入口。多台 Agent 可选择单台、批量或全部可用主机，逐台核对重连和版本，失败即暂停。

## 快速安装

在 **Ubuntu 24.04 LTS** 的 AMD64 或 ARM64 服务器上，用普通用户通过 SSH 登录。需要 Bash、curl、Python 3 和 systemd 用户会话。无需编译 Rust。

**1. 在服务器上安装管理中心**

```bash
curl -fsSL https://github.com/shu2223/perch-panel/releases/latest/download/install.sh | bash
```

向导下载并校验对应版本的安装包。只管理本机时，接入地址和权限均可按回车采用默认值。计划多机直连时，请填其他主机可达的本机私网或 VPN 地址。核对配置后输入 `INSTALL`。群集默认只读，网页管理员仍保留中心本机的管理权限。

> [!IMPORTANT]
> 管理网页只监听服务器的 `127.0.0.1:8787`。管理中心安装器不会开放防火墙、授予 sudo 或启用 Docker 权限。检测到已有安装时，向导会退出，原有服务和配置保持不变。可先[查看脚本](install.sh)，或使用[离线安装、升级和卸载指南](deploy/快速安装.md)。

**v0.22.1 Agent** 在目标机由管理员确认后安装系统服务。只读权限可查看容器、统计和日志。标准权限可管理 Docker，具有取得整机控制权的能力。完全权限持续以 root 运行。旧版 full 不会静默提权，参阅[Agent 权限和旧版迁移](deploy/快速安装.md#agent-权限和旧版迁移)。

在管理中心可从主机名旁的「管理权限」切换只读、标准或完全权限。完全权限会让面板持续以 root 运行，需服务器管理员授权。首页服务告警可查看日志、忽略本次或归档并清除失败标记。详见[权限切换与故障处理](deploy/快速安装.md#调整管理中心主机权限)。

**2. 在自己的电脑上新开终端，建立访问通道**

将 `USER@HOST` 换成刚才登录服务器用的用户名和地址，保持窗口打开。若转发报错或 SSH 退出，请勿输入密钥。

```bash
ssh -o ExitOnForwardFailure=yes -N -L 127.0.0.1:8787:127.0.0.1:8787 USER@HOST
```

**3. 打开 [http://127.0.0.1:8787](http://127.0.0.1:8787)**

首次安装且登录页要求访问密钥时，在服务器的私密终端执行下面的命令，复制密钥登录。已有账号请直接用用户名和密码，不要展示登录文件。请勿把密钥贴到聊天、截图或 Issue 中。

```bash
cat ~/.local/share/perch-fleet/login
```

v0.23.0 支持在「服务器设置 → 登录与安全」[启用单管理员账号密码](deploy/使用说明.md#登录与安全)。保存后密钥网页登录立即关闭，所有会话退出。旧版无法读取账号格式，启用前请核对回退方案。

登录后先看「主机概览」，再到「服务器设置 → 接管检查」核对可用功能。若安装器提示用户常驻未开启，请[检查退出 SSH 后服务是否继续运行](deploy/快速安装.md#断开-ssh-后仍可运行)。

## 你可以用 Perch 做什么

| 你遇到的情况 | 从哪里开始 |
| --- | --- |
| 服务器突然变慢 | 看 CPU、内存、磁盘和网络趋势，按 PID 追到进程、所属服务或容器，再打开日志。 |
| 网站访问失败 | 检查监听端口、服务状态和证书。对已授权的服务执行重启，再复查 HTTP 响应。 |
| 想部署一个应用 | 可选接入 Docker，预览应用的端口、卷和资源限制，查看部署结果与回退条件。 |
| 要改配置或恢复文件 | 对比文件历史，设置定时备份，先将副本恢复到新目录核对。 |
| 要同时管理多台机器 | 按分组查找主机，核对在线状态与权限，分批操作，逐台查看回执。 |
| 已有 Kubernetes 集群 | 在独立的 [K8s 工作室](deploy/Kubernetes.md) 查看工作负载、节点、日志和用量，按 RBAC 权限管理资源。 |

[完整功能表与使用边界](docs/功能与开发.md) · [截图与导航](docs/分层导航.md) · [验证范围](docs/fleet/整合使用与验收.md)

## 接入更多服务器

第一台服务器同时运行管理中心并管理本机。其他服务器安装 Agent，主动连接中心。只有一台时首页显示主机概览，接入第二台后首页显示群集概览。

```mermaid
flowchart LR
    Browser["个人电脑 · 浏览器"] -->|SSH 转发或独立 HTTPS 入口| Center["第一台 VPS · 管理中心和本机管理"]
    A["第二台 VPS · Agent"] -->|主动连接| Center
    B["第三台 VPS · Agent"] -->|主动连接| Center
    Center -. 可选 .-> K["Kubernetes 集群"]
```

从 v0.24.0 开始，打开 **群集概览 → 添加主机**，选择一种安装方式。

- **全自动安装**。填写新主机 IP、SSH 端口、用户名和密码或无口令私钥，页面会自动读取 SSH 指纹。独立核对后点击「指纹一致，确认安装」，中心会安装 Agent、配对并验证上线。需要 root 或免密 sudo。登录凭据仅用于本次连接。
- **一条命令安装**。在中心生成专属命令，在新服务器的 Bash 终端粘贴执行。命令含 10 分钟内有效的一次性授权，请勿分享。

从 v0.27.0 起，全自动安装会先尝试直连。中心不可达时，若目标 SSH 允许公钥登录和远程 Unix 套接字转发，Perch 会创建受限账号和专用密钥，自动维护私密隧道，无需公开中心端口。撤销接入会停止自动隧道。使用一条命令安装时仍需提前[连通中心](deploy/快速安装.md#连接条件)。

安装需要管理员权限，Agent 默认以只读权限运行。完成后核对主机名、在线状态和系统数据。[安装条件、手动配对与故障恢复](deploy/快速安装.md#增加第二台服务器)

## 使用文档

从「主机概览 → VPN 节点」[一键部署 AeroP 3.1 网关](docs/AeroP31.md)。可选择全局或分流，下载客户端配置或显示配对二维码。v0.28.1 支持在完全管理的 Ubuntu 主机上原生部署，无需 Docker。也可选择 Docker 容器。两种方式都需要 TUN、nftables 内核支持及可用的 TCP、UDP 端口，默认 42000。Aero 客户端扫码导入待对接。

| 目标 | 入口 |
| --- | --- |
| 服务器下载 | [所有安装包与 SHA256SUMS](https://github.com/shu2223/perch-panel/releases/latest) |
| 安装与维护 | [一键安装、升级、卸载、常见问题](deploy/快速安装.md) · [单机安装与日常管理](deploy/使用说明.md) |
| 管理多机 | [权限与监控](docs/fleet/整合使用与验收.md) · [备用中心与故障恢复](docs/fleet/运行与交接.md) · [API 与命令行](docs/fleet/接口契约.md) |
| 参与开发 | [源码运行与测试](docs/功能与开发.md#参与开发) · [产品路线](docs/长期目标.md) · [反馈问题](https://github.com/shu2223/perch-panel/issues) |

## 许可

Copyright (c) 2026 Perch contributors

Perch 采用 [PolyForm Noncommercial 1.0.0](LICENSE)。源码公开，限非商业用途。第三方依赖及应用镜像遵循各自许可。
