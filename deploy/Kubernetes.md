# Perch · K8s 工作室

从「管理 → 网站与应用 → K8s 工作室」进入，也可点击面板顶部的 **K8s**，或访问 [本机工作室](http://127.0.0.1:8787/k8s)。面板在服务端通过 kube-rs 访问一个已有的 Kubernetes 集群。管理集群无需 Docker、kubectl 或浏览器插件。主机概览和本机 Docker 保持独立。

## 先用演示模式体验

在 Linux 上运行 `./perch-panel --demo`，从本分支源码运行则用 `cargo run --locked -- --demo`。仅在本机访问。演示模式不读取集群配置。

1. 进入 `default`，勾选「只看需关注的工作负载和 Pod」并筛选。找到未就绪的 `worker`，点击容器名查看当前日志，点击「上一次」查看该容器上一次运行的日志。
2. 在 Deployment 列表预览重启 `worker`，核对上下文和命名空间后确认。模拟器会替换 Pod 并恢复就绪。
3. 将 `web` 从 2 个副本调整到 3 个，确认后检查 Pod 数量。切换到 `monitoring` 查看另一组资源。`sandbox` 用于体验空列表。

## 接入一个真实集群

请使用独立、可信的集群身份。所有面板会话使用相同身份。面板不会自动加载用户目录中的配置，也不接收浏览器上传的凭据。选择下列一种方式并重启面板。

### 服务器上使用 kubeconfig

将可信的 kubeconfig 文件保存在运行面板的用户能读取的私有目录中，限制文件和引用的密钥权限。选择包含目标集群、身份和默认命名空间的 `current-context`。例如，在前台交互式启动面板时运行

```sh
PERCH_KUBECONFIG="$HOME/.config/perch-panel/kubeconfig" ./perch-panel
```

使用随附的 systemd 用户服务时，在 `~/.config/perch-panel/settings` 中添加 `PERCH_KUBECONFIG=/实际绝对路径/kubeconfig`，然后执行 `systemctl --user restart perch-panel.service`。服务安装和登录密钥见[使用说明](使用说明.md)。配置在首次访问工作室时加载并复用。修改凭据或上下文后，请重启面板。

仅支持可验证证书的 HTTPS 服务器。可使用令牌或客户端证书。当前构建不使用 exec、auth-provider 认证插件或 HTTP 代理。请勿将集群管理员配置、令牌或私钥放入仓库、网址或聊天。参考 [Kubernetes 的 kubeconfig 说明](https://kubernetes.io/docs/concepts/configuration/organize-cluster-access-kubeconfig/)。

### 在集群内使用服务账号

如果面板已运行在 Pod 内，设置环境变量 `PERCH_K8S_IN_CLUSTER=1`，保留 Kubernetes 注入的连接信息、服务账号令牌和 CA 证书，并移除 `PERCH_KUBECONFIG`。容器内的主机指标受运行环境限制。面板仍只监听回环地址，可在同一 Pod 内配置受控的反向代理。

「管理 → 接管检查」只展示是否指定了连接方式以及已有的配置加载结果，不读取凭据文件、不向集群发请求。进入工作室后才能核对 API 连通性与各类权限。

## 按命名空间授权

可从 [perch-reader.yaml](perch-reader.yaml) 的只读 Role 开始。在目标命名空间中创建 Role，并通过 RoleBinding 绑定给面板的专用身份。示例只包含角色，未创建账号或绑定。没有列出命名空间的权限时，可手动输入名称。看不到某类资源时，其他已授权的列表仍可使用。

| 功能 | API 组 | 资源 | 动词 |
| --- | --- | --- | --- |
| 查看工作负载、预览操作 | apps | deployments | list、get |
| 查看实例和服务 | 核心 | pods、services | list |
| 读取容器日志 | 核心 | pods/log | get |
| 可选，调整副本数 | apps | deployments/scale | patch |
| 可选，触发重启 | apps | deployments | patch |
| 可选，列出所有命名空间 | 核心，集群级 | namespaces | list |

按需移除日志权限。写权限另行授予。建议用 `resourceNames` 限定可修改的 Deployment。对 `deployments` 的 patch 权限还能更改镜像等工作负载配置，范围超过重启本身。只需调整副本时，单独授权 `deployments/scale` 即可。请参考 [Kubernetes RBAC](https://kubernetes.io/docs/reference/access-authn-authz/rbac/) 和 [RBAC 安全建议](https://kubernetes.io/docs/concepts/security/rbac-good-practices/)。

## 操作和排错

- 工作室一次显示一个命名空间。各类列表最多加载前 200 项，截断时标明。可在已加载的资源中搜索名称、镜像、节点和状态。只看需关注的资源时隐藏 Service，显示未就绪、等待同步、更新中或出现异常的工作负载和 Pod。Pod 就绪状态与容器运行状态分开显示。日志按容器读取最近 100 行，传输内容最多 64 KiB。有重启记录时，可通过「上一次」读取同一 Pod 中前一个容器实例的日志。已被回收的日志可能无法取回。日志可能包含敏感数据。
- 扩缩容的目标范围为 0–100。缩容到零会停止所有副本。自动扩缩容控制器可能再次修改数量。重启通过更新 Pod 模板注解触发，按 Deployment 原有[更新策略](https://kubernetes.io/docs/concepts/workloads/controllers/deployment/)执行。已暂停或零副本的 Deployment 不提供重启。
- 预览不提交写入。确认仅限生成预览的登录会话，单次有效，最长保留 5 分钟。退出、撤销会话或更换密钥后需重新预览。提交携带预览时的 [resourceVersion](https://kubernetes.io/docs/reference/using-api/api-concepts/#updates-to-existing-resources)。如果期间资源有变化，请刷新并重新核对。
- 点击「操作记录」查看请求提交结果。面板在内存中保留最近 100 条各模块操作，重启后清空。提交成功表示 API 已接收变更。点击刷新，核对就绪数和新 Pod 的状态。集群请求超时时应先复核结果再决定是否重试。服务是否对外可访问仍需独立检查。
- 目前管理已有 Deployment，Pod 和 Service 提供只读查看。工作室不安装集群、不创建应用、不执行终端命令、不删除资源。
