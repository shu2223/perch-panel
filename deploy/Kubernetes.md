# Perch · K8s 工作室

从「管理 → 网站与应用 → K8s 工作室」进入，也可点击面板顶部的 **K8s**，或访问 [本机工作室](http://127.0.0.1:8787/k8s)。面板在服务端通过 kube-rs 访问已启用的 Kubernetes 集群。管理集群无需 Docker、kubectl 或浏览器插件。主机概览和本机 Docker 保持独立。

## 先用演示模式体验

在 Linux 上运行 `./perch-panel --demo`，从本分支源码运行则用 `cargo run --locked -- --demo`。仅在本机访问。演示模式不读取集群配置。

1. 进入 `default`，勾选「只看需关注的工作负载和 Pod」并筛选。找到未就绪的 `worker`，点击容器名查看当前日志，点击「上一次」查看该容器上一次运行的日志。
2. 在 Deployment 列表预览重启 `worker`，核对上下文和命名空间后确认。模拟器会替换 Pod 并恢复就绪。
3. 将 `web` 从 2 个副本调整到 3 个，确认后检查 Pod 数量。切换到 `monitoring` 查看另一组资源。`sandbox` 用于体验空列表。

4. 在「集群」选择 perch-lab 并点「切换集群」。打开「节点与用量」，预览暂停 worker-01 的调度，确认后再恢复。回到 perch-demo 核对另一集群未发生变更。
5. 切回 perch-lab 的 sandbox，打开「YAML 部署」，验证并确认示例。再次提交同名清单，把副本数改为 3，核对预览为「更新」。演示指标为模拟读数，不反映电脑真实负载。

## 接入真实集群

请使用独立、可信的集群身份。同一上下文的所有面板会话共用一个集群身份。面板不会自动加载用户目录中的配置，也不接收浏览器上传的凭据。选择下列一种方式并重启面板。

### 服务器上使用 kubeconfig

将可信的 kubeconfig 文件保存在运行面板的用户能读取的私有目录中，限制文件和引用的密钥权限。选择包含目标集群、身份和默认命名空间的 `current-context`。例如，在前台交互式启动面板时运行

```sh
PERCH_KUBECONFIG="$HOME/.config/perch-panel/kubeconfig" ./perch-panel
```

使用随附的 systemd 用户服务时，在 `~/.config/perch-panel/settings` 中添加 `PERCH_KUBECONFIG=/实际绝对路径/kubeconfig`，然后执行 `systemctl --user restart perch-panel.service`。服务安装和登录密钥见[使用说明](使用说明.md)。配置在首次访问工作室时加载并复用。修改凭据或上下文后，请重启面板。

仅支持可验证证书的 HTTPS 服务器。可使用令牌或客户端证书。当前构建不使用 exec、auth-provider 认证插件或 HTTP 代理。请勿将集群管理员配置、令牌或私钥放入仓库、网址或聊天。参考 [Kubernetes 的 kubeconfig 说明](https://kubernetes.io/docs/concepts/configuration/organize-cluster-access-kubeconfig/)。

### 启用多个上下文

默认仅开放 kubeconfig 中的 current-context。可在同一份设置文件中添加下列配置，额外启用已存在的两个上下文。名称必须完全匹配，多个名称用英文逗号分隔。含默认上下文最多 16 个，未启用的名称会被拒绝。配置名重复、找不到指定上下文或证书配置无效时请修正后重启。

```sh
PERCH_K8S_CONTEXTS=staging,production
```

出现两个以上选项时，工作室顶部会显示集群选择框。切换集群会进入对应的默认命名空间。选择保存在当前页面地址中，允许在不同标签页分别操作。确认单绑定预览时的集群、资源、版本和登录会话。选择上下文等于选择对应的身份与权限。请仅开放允许所有面板用户使用的上下文。集群内身份不使用此选项。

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
| 查看节点及调度状态 | 核心，集群级 | nodes | list |
| 暂停或恢复调度 | 核心，集群级 | nodes | get、patch |
| 当前命名空间 Pod 用量 | metrics.k8s.io | pods | list |
| 节点用量 | metrics.k8s.io，集群级 | nodes | list |
| YAML 创建、更新 | apps 或核心 | deployments 或 services | get、create、patch |

按需移除日志权限。写权限另行授予。建议用 `resourceNames` 限定可修改的 Deployment。对 `deployments` 的 patch 权限还能更改镜像等工作负载配置，范围超过重启本身。只需调整副本时，单独授权 `deployments/scale` 即可。请参考 [Kubernetes RBAC](https://kubernetes.io/docs/reference/access-authn-authz/rbac/) 和 [RBAC 安全建议](https://kubernetes.io/docs/concepts/security/rbac-good-practices/)。

## 节点与用量

「节点与用量」分别展示全局节点和当前命名空间的 Pod。可手动刷新或每 30 秒刷新，离开页面即停止。CPU 使用毫核，内存按二进制单位换算。节点百分比的分母是可分配资源。使用 [Metrics API](https://kubernetes.io/docs/tasks/debug/debug-cluster/resource-metrics-pipeline/) v1，遇到 404 时尝试 v1beta1。指标不可用或授权不足时对应模块提示原因，缺失数据不会折算为零。

暂停调度将节点的 spec.unschedulable 设为 true，恢复时改为 false。操作影响整个集群，不会驱逐已有 Pod。参见 [Kubernetes 节点管理](https://kubernetes.io/docs/concepts/architecture/nodes/)。仅在需要时授予节点写权限，nodes 的 patch 权限也能修改其他节点字段。

## YAML 部署

在当前命名空间粘贴单个 apps/v1 Deployment 或 v1 Service，最多 64 KiB。可直接编辑内置示例。namespace 留空时请省略该字段，显式指定时须匹配当前空间。不支持 Secret、集群级对象、多文档、重复键、别名或自定义标签。数字或布尔值用作标签、环境变量等字符串时请加引号。不要输入明文秘密，使用已有 Secret 的引用。

面板会查询同名对象。新对象采用创建请求，已有对象用带资源版本的[服务端应用](https://kubernetes.io/docs/reference/using-api/server-side-apply/)，不强制接管冲突字段。两种请求预览时均发送至集群[试运行](https://kubernetes.io/docs/reference/using-api/api-concepts/#dry-run)，要求严格字段校验。试运行也需要相应写权限。确认创建时若已有同名资源，或更新时版本冲突，请重新核对和预览。

预览只展示摘要，提交前应自行审阅整份清单，尤其注意镜像来源、挂载、服务账号和网络暴露。请仅对可信操作者开放写权限，在集群侧配置合适的准入策略。操作记录不保存 YAML 正文，集群审计规则可能记录请求体。

## 操作和排错

- 工作室一次显示一个命名空间。各类列表最多加载前 200 项，截断时标明。可在已加载的资源中搜索名称、镜像、节点和状态。只看需关注的资源时隐藏 Service，显示未就绪、等待同步、更新中或出现异常的工作负载和 Pod。Pod 就绪状态与容器运行状态分开显示。日志按容器读取最近 100 行，传输内容最多 64 KiB。有重启记录时，可通过「上一次」读取同一 Pod 中前一个容器实例的日志。已被回收的日志可能无法取回。日志可能包含敏感数据。
- 扩缩容的目标范围为 0–100。缩容到零会停止所有副本。自动扩缩容控制器可能再次修改数量。重启通过更新 Pod 模板注解触发，按 Deployment 原有[更新策略](https://kubernetes.io/docs/concepts/workloads/controllers/deployment/)执行。已暂停或零副本的 Deployment 不提供重启。
- 预览不提交写入。确认仅限生成预览的登录会话，单次有效，最长保留 5 分钟。退出、撤销会话或更换密钥后需重新预览。提交携带预览时的 [resourceVersion](https://kubernetes.io/docs/reference/using-api/api-concepts/#updates-to-existing-resources)。如果期间资源有变化，请刷新并重新核对。
- 点击「操作记录」查看请求提交结果。面板在内存中保留最近 100 条各模块操作，重启后清空。提交成功表示 API 已接收变更。点击刷新，核对就绪数和新 Pod 的状态。集群请求超时时应先复核结果再决定是否重试。服务是否对外可访问仍需独立检查。
- 工作室不会安装集群、执行终端命令、驱逐 Pod 或删除资源。
