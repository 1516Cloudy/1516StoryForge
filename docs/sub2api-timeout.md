# sub2api 与 OpenResty 超时排查

`504 Gateway Time-out` 并带有 `openresty` HTML，说明请求链中的某个代理返回超时。仅凭错误页不能确定是你部署的反向代理、sub2api 的上游代理还是更前面的网关。先调整自己能控制的代理，并在出错时间查看代理 error log 和 sub2api 日志。平台端的等待时长无法阻止代理先返回 504。

## 平台已提供的调整

- 文本默认流式请求，接收 SSE 心跳与内容，不必等整份 JSON 完成后才接收响应。
- 单次文本请求总时限默认 600 秒，可在模型连接中改为 30–1800 秒。
- 对 HTTP 502、503、504 默认额外重试一次，可关闭；已经收到流式输出后不自动重放。
- 分镜压缩重复的角色字段与冗长提示词，仍保留人物 ID、外貌、服装与剧情信息。
- 流输出不完整时不会保存为分镜，任务中显示等待、接收和重试阶段。

这能减少超时，不能保证任何模型或网络永不超时。重试前的上游请求可能仍产生用量，所以重试存在重复计费的可能。

## 1. 修改实际生效的 Nginx / OpenResty 反向代理

在 sub2api 域名中，找到实际代理 `/v1/chat/completions` 的已有 `location`。保留原 `proxy_pass`、TLS、Header 与访问控制，合并以下设置；若已有相同指令，修改值，不要在同一层重复添加：

```nginx
proxy_http_version 1.1;
proxy_buffering off;
proxy_request_buffering off;
proxy_read_timeout 1800s;
proxy_send_timeout 1800s;
gzip off;
```

在该代理实际使用的可执行文件或容器中检查并重载配置：

```bash
nginx -t
nginx -s reload
```

宝塔可以在对应站点的反向代理配置中修改，然后检查配置并重载。容器中的代理需要进入代理容器执行；二进制 OpenResty 的 nginx 可能不在 PATH 中，使用安装时的绝对路径。不要添加一个不匹配 API 路径的新 location。

`proxy_read_timeout` 控制两次读取上游数据之间的间隔，默认 60 秒，并非整次请求的总时长。关闭响应缓冲和 SSE 压缩，才能让心跳及文本及时传到客户端。

来源：[sub2api 官方 Nginx 基线](https://github.com/Wei-Shaw/sub2api/blob/main/deploy/EDGE_SECURITY.md#nginx-baseline)、[Nginx proxy_read_timeout](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_read_timeout)。

## 2. 配置 sub2api：Docker Compose

以下按当前官方 sub2api 的配置说明。若版本较旧，先对照该版本的配置示例确认支持的字段。

在现有 `compose.yaml` 或 `docker-compose.yml` 的 `services.sub2api.environment` 中追加以下四项。若 environment 使用列表，追加：

```yaml
      - GATEWAY_RESPONSE_HEADER_TIMEOUT=600
      - GATEWAY_OPENAI_RESPONSE_HEADER_TIMEOUT=0
      - GATEWAY_STREAM_DATA_INTERVAL_TIMEOUT=300
      - GATEWAY_STREAM_KEEPALIVE_INTERVAL=10
```

若 environment 使用对象，按对象语法追加：

```yaml
      GATEWAY_RESPONSE_HEADER_TIMEOUT: "600"
      GATEWAY_OPENAI_RESPONSE_HEADER_TIMEOUT: "0"
      GATEWAY_STREAM_DATA_INTERVAL_TIMEOUT: "300"
      GATEWAY_STREAM_KEEPALIVE_INTERVAL: "10"
```

不要混用两种 YAML 写法。在 Compose 文件所在目录重建 sub2api 服务，保留已有数据卷：

```bash
docker compose up -d --no-deps --force-recreate sub2api
docker compose logs --tail=100 sub2api
```

服务名若不是 `sub2api`，替换为自己的 service 名称。无需执行 `down -v`。仅修改 `.env` 不一定生效：官方 Compose 未把上述普通文本参数全部透传，所以要在 `environment` 中显式声明。

来源：[官方 Compose](https://github.com/Wei-Shaw/sub2api/blob/main/deploy/docker-compose.yml)、[官方配置示例](https://github.com/Wei-Shaw/sub2api/blob/main/deploy/config.example.yaml)、[Compose 设置环境变量](https://docs.docker.com/compose/how-tos/environment-variables/set-environment-variables/)。

## 3. 配置 sub2api：已有 YAML 配置

若使用配置文件，在已有 `gateway` 下合并，不要覆盖数据库、Redis、密钥等配置：

```yaml
gateway:
  response_header_timeout: 600
  openai_response_header_timeout: 0
  stream_data_interval_timeout: 300
  stream_keepalive_interval: 10
```

容器内常用路径是 `/app/data/config.yaml`，宿主机路径取决于自己的挂载，例如 `./config.yaml:/app/data/config.yaml`。修改实际加载的文件后重启对应服务。环境变量的优先级高于 YAML，已有同名环境变量也需要一并检查。

| 参数 | 含义 |
| --- | --- |
| `response_header_timeout` | 等待上游响应头，默认 600 秒 |
| `openai_response_header_timeout` | OpenAI/Codex 独立的响应头超时；0 表示禁用这一层限制 |
| `stream_data_interval_timeout` | 上游流数据之间的空闲时限；当前源码只接受 0 或 30–300 秒，不要设为 600/900 |
| `stream_keepalive_interval` | 给下游的心跳间隔，10 秒；只帮助连接存活，不会加快模型推理 |

来源：[官方配置及加载/校验源码](https://github.com/Wei-Shaw/sub2api/blob/main/backend/internal/config/config.go)。

## 4. 验证

重载代理并确认 sub2api 成功启动后，在平台重新生成一个短章节。观察任务从等待模型输出转为“正在接收章节分镜”。失败任务可以保留，重试会创建新的任务记录。

若仍在固定约 60、100 或 120 秒收到 504，检查链路中的其他代理/CDN及其日志；若错误页来自自己无法控制的上游，需要服务提供方延长超时或使用更快的模型。平台的 600 秒上限是每次请求时限，存在一次重试时，总等待可能超过 10 分钟。
