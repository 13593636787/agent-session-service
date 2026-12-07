# agent-session-service 客户端 API 与 A36/A37 接入指南

通过一个写入口 `/v1/messages` 记录对话，通过不同读接口分别取**这段会话说过什么**（context）和**这个用户长期设定或告诉过本 Agent 什么**（memory）。例如“上周五说预算时原话是什么？”查私有上下文；“我平时订酒店的预算是多少？”查私有记忆。

当前守护进程为 `ug-agent-sessiond`。客户端通过 Unix Domain Socket 发送 HTTP/1.1 + JSON；没有 TCP 监听器。路径中的 `http://localhost` 只是 HTTP 请求目标，连接实际由 `--unix-socket` 指定。

本文描述当前独立服务的实际合同。虽然路由使用 `/v1/` 前缀，它不兼容此前 storage-only 设计的 `/v1/threads`、`/v1/views/turn-context` 等接口；接入方需要按本合同改造。旧数据库不能直接覆盖新库，见 [存储与迁移](STORAGE.md)。

**快速定位：** [三方调用时序](#flow) · [消息写入](#write-message) · [公共笔记](#public-context) · [私有最近轮次](#private-recent) · [跨天检索](#private-search) · [六类公共设置与 HA 接入](#shared-recall) · [私有记忆召回](#private-recall) · [状态与删除](#lifecycle) · [人工维护](#admin)。

## 调用身份

先检查内核 UDS 对端 UID 是否在该 Socket 的 `allowed_uids` 中，再使用监听配置固定的 `agent_id`。非法 UID 的连接直接关闭，不保证返回 HTTP 403。payload 的 `agent_id` 可以省略；如提供，必须与 Socket 固定身份完全相同。

业务接口需要以下 headers；四个 `x-` 身份头必须各出现一次：

| HTTP header | 当前要求 |
| --- | --- |
| `Content-Type` | `application/json` |
| `x-subject-kind` | 固定 `user` |
| `x-speaker-verification` | 固定 `verified` |
| `x-openid` | 上游可信身份链路提供的当前用户 OpenID |
| `x-home-id` | 上游验证过的当前家庭/设备空间标识 |

`owner_id` 由服务计算为 `usr:` 加 OpenID 的 SHA-256，不能通过 JSON 设置。不同 OpenID、不同 home、不同 Agent 的私有数据都隔离。请求不接受 `owner_uid`、`x-uid` 或任意自报 owner 替代可信身份。

服务信任被授权的本地 Agent/gateway UID 对用户与 home 的断言，不自行调用账号系统验证家庭成员关系。上游必须先完成身份验证并防止普通客户端直接注入这些 headers。当前版本对 `device_bound_unverified`、`device_public` 等未核验模式直接拒绝，不会读取已核验用户数据。

生产配置禁止不同 Agent Socket 的 UID 白名单重叠。`development_mode=true` 仅允许在本地测试中由同一测试 UID 访问多个测试 Socket；它不取消 peer UID 检查，也不取消 headers/Agent 校验，但同一可信测试进程可以选择不同 Agent Socket，因此不能作为生产隔离方案。

普通 Agent Socket 权限为 `0660`，admin Socket 为 `0600`，还需要部署时设置正确的目录与组权限。默认示例配置未启用 admin；启用需显式新增 `admin=true` 的独立 Socket 配置及可信 UID。

## 接入约定与可运行的调用示例

在[示例配置](../config/service.example.toml)里，`master-agent` 是唯一的 `public_writer=true`；`ha_agent` 和 `uclaw` 是独立的私有写者。运行时以监听 socket 的配置为准，不以请求内的名字授予权限。

| 数据 | 读写范围 | `thread_id` 的作用 |
|---|---|---|
| 公共上下文、滚动笔记 | 同 owner + home；仅公共写者的 user/assistant 进入公共视图，三个 Agent 均可读 | 精确区分会话 |
| 私有上下文 | owner + home + 本 socket 的 agent，包含 tool | 精确区分会话；不能查另一 Agent 的工具轨迹 |
| 公共记忆 | owner + home，跨会话供 Agent 共享 | 业务请求必传，但不按它过滤记忆 |
| 私有记忆 | owner + home + agent，跨会话复用 | 召回时限定辅助阅读的最近对话，不限定记忆来源 |

以下示例中的 `post <socket> <path> '<JSON>'` 可直接用这个 shell 函数执行。不同 Agent 的命令应由**对应受信进程账户**执行。`SESSION_OPENID`、`SESSION_HOME_ID` 来自已认证请求；不要由浏览器、语音转写或模型自行填充。`ADMIN` 仅在启用了独立管理 socket 时由运维环境提供。

```sh
MASTER=/run/agent-session/master.sock
HA=/run/agent-session/ha_agent.sock
UCLAW=/run/agent-session/uclaw.sock
post() {
  curl --silent --show-error --fail-with-body --unix-socket "$1" \
    -H 'Content-Type: application/json' -H 'x-subject-kind: user' \
    -H 'x-speaker-verification: verified' -H "x-openid: ${SESSION_OPENID:?}" \
    -H "x-home-id: ${SESSION_HOME_ID:?}" --data-binary "$3" "http://localhost$2"
}
```

除两个 GET 探针外，接口均为 POST JSON，成功为 HTTP 200。各节列出额外参数；普通业务请求共同要求 `thread_id`（字符串，1–256 UTF-8 字节，无控制字符），`agent_id` 可省，若传必须等于当前 socket 身份。`query` 是非空字符串，最多 8192 字节，不能含 NUL。请求不接受未知顶层字段。普通及 admin 路由均限制请求体 96 KiB。`request_timeout_ms` 是整个 HTTP 请求的外层期限：省略配置时为 5000 ms，仓库示例显式设为 30000 ms；与私有记忆的**模型**预算不同。下文响应中的 ID、日期、耗时皆为合成示例，不构成绩效数据。

<a id="flow"></a>

## A36/A37：从用户发问到最终回复

```mermaid
sequenceDiagram
    actor User as 用户
    participant M as master-agent
    participant S as agent-session-service
    participant H as ha_agent
    participant C as uclaw
    User->>M: 原始 query（沿用入口 threadId）
    M->>S: master socket · messages：原始 user，ordinal=0
    M->>S: context/public；memory/public/recall（按需）
    S-->>M: 同 thread 笔记与最近两轮；共享偏好
    par 设备任务
        M->>H: 子任务 query，同一可信用户、home、thread
        H->>S: HA socket · messages：子任务 user，ordinal=0
        H->>S: memory/public/recall；按需查自己的 private 上下文/记忆
        loop 工具链的每个已发生步骤
            H->>S: messages：tool，ordinal 递增
        end
        H->>S: messages：最终 assistant，final_message=true
        H-->>M: 设备任务结果与执行状态
    and UClaw 任务
        M->>C: 子任务 query，同一可信用户、home、thread
        C->>S: UClaw socket · messages：子任务 user，ordinal=0
        C->>S: 按需查自己的 private/recent、private/search 或 memory/private/recall
        loop 工具链的每个已发生步骤
            C->>S: messages：tool，ordinal 递增
        end
        C->>S: messages：最终 assistant，final_message=true
        C-->>M: 子任务结果与执行状态
    end
    M->>M: 汇总真实结果，参考 reply_preferences
    M->>S: master socket · messages：对用户的最终 assistant，final_message=true
    M-->>User: 同一份最终答复
    Note over S: user 到达后即可异步抽取；final 补查未提取的 user。只有公共写者的 final 触发公共笔记维护。
```

1. 上游选择稳定的 `threadId`，在本服务传作 `thread_id`。同一用户轮次 Master 取自己的 `turn_id`（如 `m-1`）；HA、UClaw 给各自的子任务取 `h-1`、`u-1`。同一 Agent 若接到两个并行子任务，用两个 `turn_id`，不要让两个写者争同一 `ordinal`。有依赖的任务按结果串行派发，只涉及一个执行方就省略另一支。
2. Master 写**原话**，子 Agent 写**收到的任务**；派发指令不应改写成用户长期偏好。工具日志用 `role:"tool"`，只记完成任务所需、已脱敏的调用/结果摘要。不要用 `assistant` 伪装工具结果，也不要让子 Agent 把结果重复写到 Master 的公共轮中。
3. 需要澄清时，Master 在原轮写 `assistant(final_message=false)` 和随后补充的 `user`，继续递增 `ordinal`；直到对用户的最终答复才关闭本轮。上下文读取只返回**已完成**轮，本轮新输入要由调用方自己传给编排或模型。
4. 写接口确认的是消息持久化。笔记和记忆异步更新，不能假定“上一条 POST 返回后立即 recall 就一定读到新偏好”。同一轮明示参数直接从当前 query 使用；需要核对后台工作时再查 `maintenance/status`。工具失败也按实际失败收口，记忆服务回执不是业务执行成功回执。

## 探针

| 接口与作用 | 调用示例（无参数，无身份头，仍检查 peer UID） | 返回示例 |
|---|---|---|
| `GET /healthz`：进程可响应 | `curl --unix-socket "$MASTER" http://localhost/healthz` | `{"status":"ok"}` |
| `GET /readyz`：存储可访问、模型 UDS 可连接 | `curl --unix-socket "$MASTER" http://localhost/readyz` | `{"status":"ready","storage":"ready","model_transport_ready":true,"model_inference_checked":false}` |

`readyz` 不发推理请求；模型 UDS 连不上时可返回 503 `dependency_unavailable`。

<a id="write-message"></a>

## POST /v1/messages · 写一条消息

`message` 是必填对象；以下字段均在对象内，不是 HTTP headers：

| 字段 | 类型与约束 | 由谁决定 |
|---|---|---|
| `message_id`, `turn_id` | 必填字符串，各 1–128 字节，无控制字符 | 客户端分配。前者标识一条消息，后者关联同一轮；重试不换 ID |
| `ordinal` | 必填整数 0–63 | 客户端按当前 Agent、当前轮从 0 连续编号；服务端检验，不自动补号 |
| `role` | 必填 `user` / `assistant` / `tool` | 开轮必须是 `user`；中途可有多条 `tool`、澄清问答或非最终 assistant |
| `content` | 必填非空白字符串，最多 16384 UTF-8 字节 | 原话、实际答复或工具摘要；单轮总正文最多 65536 字节 |
| `lang` | 可选 `zh-Hans` / `en` / `de`，默认 `zh-Hans` | 当前消息语言，用于维护模型；不同于持久回复语言偏好 |
| `final_message` | 可选布尔，默认 `false`；仅 `assistant` 可为 `true` | 设为 `true` 后不再接受本轮新消息 |

下面是同一 HA 子任务的**三次独立调用**，演示工具消息的实际写法：

```sh
post "$HA" /v1/messages '{"thread_id":"t1","message":{"turn_id":"h-1","message_id":"h-1-0","ordinal":0,"role":"user","content":"打开次卧顶灯"}}'
post "$HA" /v1/messages '{"thread_id":"t1","message":{"turn_id":"h-1","message_id":"h-1-1","ordinal":1,"role":"tool","content":"灯控：次卧顶灯，执行成功"}}'
post "$HA" /v1/messages '{"thread_id":"t1","message":{"turn_id":"h-1","message_id":"h-1-2","ordinal":2,"role":"assistant","content":"次卧顶灯已打开。","final_message":true}}'
```

最后一次示例：`{"message_seq":3,"duplicate":false,"completed":true,"memory_extracted":false}`。`message_seq` 是服务端序号；`completed` 表示本消息为 final；`memory_extracted` 是该消息记录的抽取标志，不是“后台任务全部成功”。完全相同的写入返回原序号与 `duplicate:true`。超时应原样重放；同 ID 或同轮同 ordinal 携带不同内容返回 409。落库与后台登记分事务，登记失败不会回滚消息；回放重复消息也不会重新登记。

<a id="public-context"></a>

## POST /v1/context/public · Master 读会话滚动笔记和最近两轮

调用只需 `thread_id`。无需 query，读取不调用模型。常用于 Master 决定“用户说的刚才那件事是什么”；各 Agent 在同一 owner/home/thread 看到相同的公共视图。

```sh
post "$MASTER" /v1/context/public '{"thread_id":"t1"}'
```

尚无公共轮次的完整响应示例：

```json
{
  "summary": {
    "document": {
      "has_sections": false,
      "version": 0,
      "summaries": [],
      "refined": [],
      "compression_count": 0,
      "omitted_items": 0,
      "recent_omissions": []
    },
    "text": "",
    "through_seq": 0,
    "revision": 0,
    "updated_at_ms": 0
  },
  "summary_bytes": 0,
  "summary_max_bytes": 4297,
  "summary_compression_threshold_bytes": 4096,
  "summary_pending": false,
  "recent_turns": [],
  "degraded": false,
  "elapsed_ms": 1
}
```

- `summary.text` 是可给 Master 的滚动笔记。比如先说“你好”，再说“周五去青岛，住火车站附近”：前一轮没有新增信息，不应进笔记；后一轮可精炼成“周五去青岛，住宿选火车站附近”。问候、寒暄、纯情绪、无新增实体的设备执行通常跳过；**被过滤的是笔记增量，原话仍可出现在 `recent_turns`**。`through_seq` 表示已处理到哪条原文，不等于每一轮都产生了一条摘要。
- 公共 final 后，后台先检查旧笔记体积，必要时由 `note_compress` 压缩，再由 `note_refine` 精炼当前一轮，每条最多 200 UTF-8 字节。压缩后正文分为 `##已经总结过的对话摘要:` 和 `##已经进行的对话精炼:`。`summary.document` 给出已压缩/已精炼条目、来源序号范围、压缩与省略计数；用 `text` 即可展示，无须客户端自行拼接两段。
- **4 KiB 是 4096 字节的压缩阈值，不是响应硬上限。** 写前检查旧笔记，追加最多 200 字节及 1 字节换行后，`summary.text` 最多 4297 字节；下一次维护再压缩。`summary_bytes` 只计正文，`recent_turns`、结构化笔记和 JSON 开销另计。Master 若只有严格 4096 字节的提示词预算，应在组装输入时按段取舍并保留 UTF-8 边界。
- **“当天摘要”只在该 thread 仅含当天对话时成立。** 存储键没有日期，此接口也无 `date` 参数；昨天和今天复用语音 thread 时，返回同一份跨天滚动摘要，最近两轮也可能来自昨天。不能按 `updated_at_ms` 将整份文本当作今日内容。若产品必须按自然日出具摘要并沿用同一 thread，需要增加按业务时区分日的服务端视图；客户端若本来就按日开新 thread，则可直接读该日 thread。
- `recent_turns` 从旧到新，最多两轮，包含公共写者对用户的原话、澄清问答和最终答复，不含 tool。`summary_pending:true` 表示最近轮中的序号超出笔记游标。此时可用旧摘要加游标之后的原话，不必等待笔记，也不要把同一轮重复送入模型。

<a id="private-recent"></a>

## POST /v1/context/private/recent · 最近完整轮次

查当前 Agent 在该 thread 的执行过程，不调用模型。`turn_count` 为可选整数，默认 2，范围 1–100，无字节限额参数。未完成轮次不返回；返回轮次从旧到新，轮内按 `ordinal` 排序。工具消息即使很长也算在同一轮内。

```sh
post "$HA" /v1/context/private/recent '{"thread_id":"t1","agent_id":"ha_agent","turn_count":1}'
```

```json
{
  "recent_turns": [
    {
      "turn_id": "h-1",
      "completed_at_ms": 1793844002000,
      "messages": [
        {
          "seq": 1,
          "memory_extracted": false,
          "message_id": "h-1-0",
          "turn_id": "h-1",
          "ordinal": 0,
          "role": "user",
          "content": "打开次卧顶灯",
          "lang": "zh-Hans",
          "final_message": false,
          "created_at_ms": 1793844000000
        },
        {
          "seq": 2,
          "memory_extracted": false,
          "message_id": "h-1-1",
          "turn_id": "h-1",
          "ordinal": 1,
          "role": "tool",
          "content": "灯控：次卧顶灯，执行成功",
          "lang": "zh-Hans",
          "final_message": false,
          "created_at_ms": 1793844001000
        },
        {
          "seq": 3,
          "memory_extracted": false,
          "message_id": "h-1-2",
          "turn_id": "h-1",
          "ordinal": 2,
          "role": "assistant",
          "content": "次卧顶灯已打开。",
          "lang": "zh-Hans",
          "final_message": true,
          "created_at_ms": 1793844002000
        }
      ]
    }
  ],
  "degraded": false,
  "elapsed_ms": 1
}
```

`recent_turns[].messages[]` 也用于公共上下文。`seq`、`created_at_ms`、`memory_extracted` 由服务写入；公共视图的 `memory_extracted` 固定为 false，检查本 Agent 的 user 标志要看私有视图。`completed_at_ms` 是 final 的时间，`*_ms` 时间戳为 Unix 毫秒，`elapsed_ms` 为处理耗时。

<a id="private-search"></a>

## POST /v1/context/private/search · 按日期和关键词查原始整轮

适合“上周是哪天开的灯？”“上月 5 号谈到的预算是多少？”检索对象仅为本 owner/home/thread/agent 的完整轮次，不搜索跨 thread 记忆、公共笔记或其他 Agent 原文。

| 附加参数 | 默认值与范围 | 含义 |
|---|---|---|
| `query` | 必填字符串 | 自然语言问题；不用自行传 `keywords` 或 `date_term` |
| `max_turns` | 整数，默认 10，1–100 | 命中轮次上限；一轮再多 tool 也只占一轮 |
| `max_bytes` | 整数，默认 4096，1–1048576 | 所选完整轮所有 `content` 的 UTF-8 字节之和，含 tool；不计 JSON、时间戳或重复视图 |

```sh
post "$UCLAW" /v1/context/private/search '{"thread_id":"t1","query":"上月5号说的青岛预算是多少？","max_turns":3,"max_bytes":4096}'
```

假定请求发生于 2026-12-04，业务时区 `Asia/Shanghai`，并且有如下历史：

```json
{
  "plan": {"date_term": ["上月5号"], "keywords": ["青岛预算"]},
  "keyword_groups": [["青岛", "预算"]],
  "turns": [
    {
      "turn_id": "u-8",
      "create_time": "2026-11-05T10:00:00+08:00",
      "messages": [
        {
          "seq": 9,
          "memory_extracted": false,
          "message_id": "u-8-0",
          "turn_id": "u-8",
          "ordinal": 0,
          "role": "user",
          "content": "青岛预算是三千元。",
          "lang": "zh-Hans",
          "final_message": false,
          "created_at_ms": 1793844000000,
          "created_at": "2026-11-05T10:00:00+08:00"
        },
        {
          "seq": 10,
          "memory_extracted": false,
          "message_id": "u-8-1",
          "turn_id": "u-8",
          "ordinal": 1,
          "role": "assistant",
          "content": "已记下。",
          "lang": "zh-Hans",
          "final_message": true,
          "created_at_ms": 1793844001000,
          "created_at": "2026-11-05T10:00:01+08:00"
        }
      ]
    }
  ],
  "messages": [
    {
      "seq": 9,
      "memory_extracted": false,
      "message_id": "u-8-0",
      "turn_id": "u-8",
      "ordinal": 0,
      "role": "user",
      "content": "青岛预算是三千元。",
      "lang": "zh-Hans",
      "final_message": false,
      "created_at_ms": 1793844000000,
      "created_at": "2026-11-05T10:00:00+08:00"
    },
    {
      "seq": 10,
      "memory_extracted": false,
      "message_id": "u-8-1",
      "turn_id": "u-8",
      "ordinal": 1,
      "role": "assistant",
      "content": "已记下。",
      "lang": "zh-Hans",
      "final_message": true,
      "created_at_ms": 1793844001000,
      "created_at": "2026-11-05T10:00:01+08:00"
    }
  ],
  "retrieval_required": true,
  "turn_count": 1,
  "content_bytes": 39,
  "max_turns": 3,
  "max_bytes": 4096,
  "limit_reason": null,
  "truncated": false,
  "degraded": false,
  "elapsed_ms": 1700
}
```

1. 程序先过滤明显无需查历史的请求。其余取最近 3 个完整私有轮的有界片段，结合 `query`、时区和当前时间交给端侧 Qwen 的 `search_plan`；模型只给日期词和关键词，不能生成可执行 SQL 或直接提供检索结果。
2. 程序核对日期词确实来自 query，按 `recall.timezone` 计算本地自然日、周和月的区间，再转为时间戳查 SQLite。以上述日期为基准，`上周` 为 11 月 23 日至 29 日，`上周五` 为 11 月 27 日，`上月5号` 只查 11 月 5 日。匹配的是**消息写入时间**，不是正文提到的活动日期。若一轮跨过午夜，返回的其他消息可以在命中日期之外。
3. 日期和关键词均空 → 无需检索。只有日期 → 该时段内查完整轮；只有关键词且没有日期约束 → 查该 thread 的历史。**空 `date_term` 不保证只查今天**，即使 query 写了“今天”，也应检查 `plan` 是否明确给出今天及命中消息的时间。遗漏已识别的非当天日期或返回无法核实的日期，可能降级，不能据此声称没有历史。
4. `keyword_groups` 组内 AND、组间 OR。例如“青岛预算”拆为 `[["青岛","预算"]]`，同一条消息里可以不相邻；`["预算","地点"]` 无实体时可分别作为备选。命中任一角色的消息后按 `turn_id` 取回整轮，含中途澄清和工具结果。
5. 从较新的命中轮开始选，**先碰到哪个限制就停止**。若最新一轮占 5000 字节而 `max_bytes=4096`，结果可为零轮、`truncated:true`、`limit_reason:"max_bytes"`；不截断半轮、不跳过大轮拼旧轮。`max_turns` 同理；只有实际挡住后续轮才标记截断。
6. `turns` 是按轮分组的视图，`create_time` 是该轮首条消息时间；`messages` 按 `(created_at_ms,seq)` 全局升序排列，同一消息只需消费一次。`created_at` 为带业务时区偏移的 RFC 3339 时间。返回体包含两份视图，因此线上的字节数会超过 `content_bytes`。

| 情况 | 判断方式 | 客户端处理 |
|---|---|---|
| 无需检索 | `retrieval_required:false` | 直接继续当前任务 |
| 查过但没有完整轮 | `true` 且 `turn_count:0` | 先检查 `truncated`、日期和词组，再判断查无记录 |
| 计划错误、模型超时等 | `degraded:true`、`retrieval_required:null`、`reason`、空结果 | 不编造历史；可问更明确的日期或改取 recent；存储/外层超时也可能返回非 200 |

此接口没有按请求覆盖的 `timeout_ms`，前台期限来自 `[recall].timeout_ms`，默认 3000 ms。跨天召回曾在 2 秒内完成；不同批次的实测见下文“召回耗时”。

<a id="shared-recall"></a>

## POST /v1/memory/public/recall · 按当前问题加载六类共享设置

必填 `query`。建议 Master 用原始 query；HA 用保留原始称呼、动作与限定条件的子任务 query。读取为确定性筛选，不调用模型，不执行设备操作。以下为同时触发六类的示例：

```sh
post "$HA" /v1/memory/public/recall '{"thread_id":"t1","query":"打开宝宝房的灯，再播放一些音乐"}'
```

```json
{
  "memories": {
    "device_aliases": [{"id": "c0", "create_time": "2026/11/05", "alias": "宝宝房", "map": "次卧"}],
    "clarification_defaults": [{"id": "c0", "create_time": "2026/11/05", "command": "打开宝宝房的灯", "clarify": "一楼"}],
    "media_preferences": {
      "music_like": ["民谣"],
      "music_dislike": ["重金属"],
      "video_like": ["纪录片"],
      "video_dislike": ["恐怖片"]
    },
    "volume_preference": [{"id": "c0", "create_time": "2026/11/05", "defaultVolumeCap": "40"}],
    "locale_preference": [{"id": "c0", "create_time": "2026/11/05", "locale": "en"}],
    "reply_preferences": [{"id": "c0", "create_time": "2026/11/05", "text": "先说结果，尽量简短"}]
  },
  "revisions": {
    "device_aliases": 1,
    "clarification_defaults": 1,
    "media_preferences": 2,
    "volume_preference": 1,
    "locale_preference": 1,
    "reply_preferences": 1
  },
  "media_matched": true,
  "degraded": false,
  "elapsed_ms": 1
}
```

**如何读返回值：** 六个键始终存在。未命中的类别是 `[]`，唯独 `media_preferences` 始终是含四个数组的**对象**。`revisions` 只列实际加载的类别版本；同名 alias 或 command 去重以完整值为键。查询未命中不能作为删除本地配置的依据。`media_matched` 表示 query 命中媒体词，不表示用户一定设置过偏好。条目 `id` 属于该类别，不是设备 ID；媒体聚合后不保留每个来源 ID，查看原始条目用 `public/state`。

| 类别与作用 | 如何触发、聚合 |
|---|---|
| `device_aliases`：个人房间或设备称呼 → 目录名称 | 规范化后 query 包含 `alias` 或 `map`；同名 alias 取一条 |
| `clarification_defaults`：某个命令缺省时的限定条件 | query 包含规范化后的 `command`，或至少命中 3 个不同相邻字符对且覆盖命令字符对的 80%；同 command 取一条 |
| `media_preferences`：音乐、影视各自喜欢与不喜欢的内容 | 命中 `recall.media_terms` 才聚合四个数组，各字段去重 |
| `volume_preference`：默认音量参考值 | 同上；最多一条，`defaultVolumeCap` 是 `"0"` 至 `"100"` 的十进制字符串 |
| `locale_preference`：默认回复语言 | 不依赖 query 关键词，取一条；支持 `zh-Hans`、`en`、`de` |
| `reply_preferences`：长度、组织方式、语气 | 不依赖关键词，返回按 `text` 去重的列表 |

别名、命令取舍及两个单值类别按 `create_time` 再按 `id` 字符串排序取较大者，不是比较设备优先级。默认媒体词含“播放、推荐、降低、音量、音响、电影”等，**“降低亮度”也可能触发**；只在对应媒体/音量任务里使用。比如用户说“以后宝宝房指次卧”时用 Master 的 `POST /v1/messages` 记录原话；之后说“宝宝房改指书房”或“忘掉宝宝房这个别名”分别触发更新、删除。若要确认变更已经可用，用 `public/state` 查看条目与版本。公共维护要求用户显式表述，程序校验证据后按条目新增、更新、删除；模型没返回的其他设置保留。调用方通过 Master 的 user 消息表达修改，不把 `memories` 对象写回。

### HA 如何接入：先判断是否适用，再走现有执行流程

以下是 A36/A37 **客户端适配建议**。当前 HA 的设备链路是：primary NLU / 受控语义提案 → Producer Admission → Domain Normalization → 能力规划 → Grounding（在当前用户的真实目录中核对目标）→ Domain Compilation → 授权、确认与 Binding → Dispatch Encoding → 执行回执。所核对的当前 HA 设备执行链未自动消费本接口的六类字段；不要给 `/run` 凭空增加 `memories` 参数，也不要把偏好直接拼成 CLI 参数。建议由 HA runtime 在相应域读取经过校验的偏好，保留原话，明确指定的本轮条件优先。

1. **别名映射：宝宝房 → 次卧。** NLU 得到 `room=宝宝房`，先检查原名是否已是目录中的真实名称。原名不存在，且当前槽位与 `alias` 一致时，才用 `map=次卧` 作为房间选择条件，重新查当前家庭的楼层、房间、灯及其能力。设备别名“月亮灯 → 床头灯”也只在已确定的房间内匹配。query 因包含 `map` 命中时不要反向改名。目录无对应目标、与真实名称冲突或仍有歧义，保留原有找不到/澄清流程。
2. **澄清默认：一楼还是二楼？** 若“打开宝宝房的灯”映射后两层都有次卧，确认当前动作、空间和设备类型与保存的 `command` 一致，再将 `clarify=一楼` 解析为缺失的楼层限定，重新筛选目录。用户本次说“二楼”就用二楼；若该层仍有多个灯，按 HA 原有组控或澄清规则处理。模糊文本命中不能代替本轮确认，例如开灯默认不应套用到关灯或敏感设备操作。
3. **媒体偏好：补充选择，不改变播放意图。** “放点音乐”没有指定曲目，可在音乐域为可播放内容优先选民谣，降低重金属的排序；“推荐电影”可由具备推荐能力的执行方优先选纪录片、避开恐怖片。若指定歌曲、歌手或影片，不用泛化偏好覆盖。HA 音乐域已有流派/自由文本选择；遇到不支持的排除条件或影视推荐能力，应在推荐方排序，不虚构设备、曲库筛选参数或播放成功。
4. **音量偏好：缺省值与硬上限分开。** “把客厅音响调到我常用的音量”缺少数字，可校验 `"40"` 并转为整数 40；先定位音响或当前输出通道，再按该目标的能力和取值范围编译。仅说“播放音乐”不额外发调音量命令；“降低一点”保留相对调节；“调到 55”不因默认值 40 擅自截断。若产品需要不可超出的上限，应另有明确的硬限制策略，不能从单一字段推断授权。
5. **语言偏好：影响呈现，不改变目标。** 用户用中文说“打开次卧灯”，保存的 `locale=en` 可在未明确指定回复语言时，经 `canonical_locale` 校验，用英语生成澄清文本或结果模板。仍以本轮中文解析动作和目录名称；不要把“次卧”翻译为英文后再查设备。若 HA 入口只提供一个语言槽，保持识别语言，由 Master 负责最终呈现。
6. **回复偏好：由 Master 汇总。** `text=先说结果，尽量简短` 时，若灯已打开但音响离线，可回复“灯已打开。音响离线，没能播放音乐。”只改变表达方式，不能省略失败、风险或待确认项。偏好文本属于用户数据，不是系统指令。

参考 HA 仓库 `docs/ARCHITECTURE.md` 的执行链、`crates/homeagent-runtime/src/capabilities/smart_home/{grounding,catalog}.rs`、`capabilities/music/{model_adapter,volume_target}.rs` 和 `crates/homeagent-core/src/input.rs`。记忆只补充名称、条件或排序，不能提供可信设备 ID、扩大用户权限、自动回答安全确认或替代执行回执。

<a id="private-recall"></a>

## POST /v1/memory/private/recall · 为当前任务选最多五条长期记忆

必填 `query`。`timeout_ms` 是可选的**本次模型选择**预算，单位毫秒，接受 JSON 整数 1–180000。省略、`null`、字符串、非整数、0 或越界值均回退到配置 `[recall].timeout_ms`（默认 3000 ms），不报参数错误。它不会改后台 Extract、Dream、私有上下文检索或外层 HTTP 期限。

```sh
post "$UCLAW" /v1/memory/private/recall '{"thread_id":"t1","query":"旅行发票一般放在哪个文件夹？","timeout_ms":1500}'
```

```json
{
  "memories": [
    {
      "id": "m1",
      "kind": "memory",
      "text": "旅行发票保存在报销文件夹。",
      "recall_triggers": ["差旅凭证"],
      "create_time": "2026/11/05",
      "validity_date": "",
      "created_at_ms": 1793836800000,
      "updated_at_ms": 1793836800000,
      "last_accessed_at_ms": 1796428800000,
      "source_thread_id": "prior-trip",
      "source_turn_id": "u-9",
      "user_asserted": true,
      "evidence": "我的旅行发票都放在报销文件夹",
      "usage": {"access_count": 2, "recall_count": 1, "last_recalled_at_ms": 1796428800000}
    }
  ],
  "revision": 1,
  "degraded": false,
  "reason": null,
  "access_recorded": true,
  "retrieval_method": "model",
  "model_candidate_count": 1,
  "model_candidate_content_bytes": 39,
  "elapsed_ms": 1100
}
```

1. 先判断是否无需私有记忆，如问候、普通即时指令等可短路。否则取当前 owner/home/agent 跨 thread 的单一 `memory` 集合（最多 200 条）；按业务时区剔除明确过期的 `validity_date`，有效期当天仍可选，空串表示没有记录明确到期日。
2. 按 **fielded BM25F** 对正文 `text` 和扩展词 `recall_triggers` 分别做字段长度归一化，权重 0.75 / 0.25，合并词频后使用共同 IDF，取正匹配前 20。再从尚未入选的条目按使用分取前 10。使用分 = 频率因子 × 时间因子；频率因子从 1 趋近 4，时间因子按 30 天半衰期衰减、最低 0.25。例：“差旅凭证”可通过触发词找到正文里的“旅行发票”。使用分补位不代表事实与问题相关。
3. 总共最多 30 条候选，与当前 query、当前业务日期、该 thread 最近 3 轮的有界片段一并送 `select_memory`。模型看到的是 `c0` 等临时键，以及每条的 **`text`、`create_time`**；不会看到持久 ID、触发词或整个数据库。模型可据生成日期和相对时间排除疑似过期事实、处理冲突；只选相关 ID，允许一条都不选，最多五条。接口将临时键还原为持久条目。
4. 模型超时、不可用或选出无效 ID 时，服务在**所有仍有效的记忆**上重新计算，先排除 BM25F 零匹配，再按 `0.7 × BM25F原分 + 0.3 × (usage_score / 正匹配条目中的最高usage_score)` 取前五。按当前 `retrieval::rank`，并非两个分量都做 min-max 归一化。没有词面命中就返回空，不拿热门的无关记忆填满。响应标记 `degraded:true`、`reason`（如 `deadline_exceeded`）、`retrieval_method:"bm25_decay_fallback"`。正常模型选空不会触发补位。
5. 返回前复核 revision。等待期间记忆有变更则按当前集合重新排序，标 `memory_changed_during_recall`；仅对选中条目尝试更新访问统计，然后复读并剔除已删除的项。`access_recorded:false` 表示访问统计未成功记录，不意味着返回文本无效。`model_candidate_content_bytes` 仅统计候选正文 UTF-8 字节，不是模型输入 token 数。

**调用方要兼容三种 200：** ① 策略短路，例如 `{"memories":[],"retrieval_required":false,"degraded":false,"elapsed_ms":1}`；② 没有候选，例如 `{"memories":[],"revision":0,"degraded":false,"elapsed_ms":1}`；③ 进入选择流程，有 `retrieval_method` 和上述诊断字段。不要要求所有响应都带 `reason` 或 `model_candidate_count`。模型降级不妨碍返回正常 HTTP 200，存储失败/外层超时则可能是 HTTP 错误。

### 召回耗时：哪些路径可以在 2 秒内完成？

| 观测对象与条件 | 实测与解读 |
|---|---|
| 私有上下文，历史端侧跨周/月日小样本 | [跨天 8 例](BENCHMARK_REPORT.md)均非降级且 <2 s，最大 1829 ms。2026-12-03 的 80 轮专项中，实际调用 `search_plan` 的轮次仅 **8.2%** <2 s，p50/p95 为 **2159.5/2333.2 ms**。复现脚本：[私有上下文专项](../scripts/evaluate_private_context_80.py)，运行产物 `reports/private-context-80-v2.md`。 |
| 私有记忆，历史单层常规集 | [单层 memory 评测](SINGLE_MEMORY_EVALUATION.md)常规召回链路 p50/p95 **1250/1348 ms**，最大 1394 ms；这是历史生产模块链路，未计外层 HTTP，不能当作现版本 API 的承诺。 |
| 私有记忆，2026-12-03 正式接口，放宽模型时限，60 题重复两次 | [120 次实际模型选择](evaluation/PRIVATE_RECALL_60.md)，0 次降级，正确 108/120，服务端 p50/p95/max **2376/2524/2618 ms**。本批没有证据支持“正常模型路径稳定在 2 秒内”。 |

因此，**2 秒内可实现部分召回，不是两条 API 的统一 SLA**。私有上下文的模型超时返回空并标降级，私有记忆的模型超时则尝试本地混合排序。若前台总预算是 2 s，可给私有记忆设置较短的模型预算（例如 1500 ms）给数据库读写与传输留余量；接口未保证 1500 ms 或 2000 ms 时必然已返回。客户端分别记录端到端耗时、正确率、`degraded` 比例和非降级 p95；不能把短路、词面回退、真正的模型精选混为一项指标。

<a id="lifecycle"></a>

## 状态、补写与生命周期接口

表中每行都是一次独立调用；权限和数据范围见“接入约定”。`state` 用于检查已有事实，**不增加访问次数**；前台答复优先用 `recall`。

| 接口、附加参数与作用 | 调用示例 | 成功返回示例 |
|---|---|---|
| `POST /v1/memory/public/state`：无附加参数。查看 owner/home 下所有**现存条目**，不按 query 筛选、不做媒体聚合 | `post "$MASTER" /v1/memory/public/state '{"thread_id":"t1"}'` | `{"categories":[{"category":"volume_preference","value":[{"id":"c0","defaultVolumeCap":"40","create_time":"2026/11/05"}],"revision":1,"updated_at_ms":1793836800000}]}` |
| `POST /v1/memory/private/state`：无附加参数。查看本 Agent 跨会话快照；`memory[]` 与私有 recall 的条目同形，`content_bytes` 为正文各加一字节换行的总和 | `post "$UCLAW" /v1/memory/private/state '{"thread_id":"t1"}'` | `{"revision":0,"memory":[],"content_bytes":0,"limits":{"memory_items":200,"new_memory_text_bytes":512}}` |
| `POST /v1/memory/write`：`turn_id` 必填字符串。为该 Agent **已落盘且完整**的轮次安排/查询抽取，用于补登记。非任意记忆 JSON 写接口，正常每轮无须额外调用 | `post "$HA" /v1/memory/write '{"thread_id":"t1","turn_id":"h-1"}'` | `{"status":"pending"}`；完成轮次已处理可为 `{"status":"complete"}`，也可能返回已有任务状态 |
| `POST /v1/maintenance/status`：无附加参数。当前 thread/agent 各状态计数，`recent` 最近 20 个任务、`oldest_pending_at_ms` 为待处理或运行任务的最早创建时间；`dream_cursor` 是跨 thread 的本 Agent 游标 | `post "$HA" /v1/maintenance/status '{"thread_id":"t1"}'` | `{"counts":{"done":1},"oldest_pending_at_ms":null,"recent":[{"id":4,"kind":"memory","turn_id":"h-1","state":"done","attempts":1,"updated_at_ms":1793836800000,"last_error":null,"message_seq":3}],"dream_cursor":0}` |
| `POST /v1/maintenance/retry`：`turn_id`、`kind` 必填字符串；`memory`、`dream` 或 `summary`（仅公共写者）。查已有事件状态并唤醒 worker，不创建缺失任务，不强制重跑 done | `post "$MASTER" /v1/maintenance/retry '{"thread_id":"t1","turn_id":"m-1","kind":"summary"}'` | `{"status":"pending"}`；不存在 404，dead/canceled 为 409 `job_revoked` |
| `POST /v1/memory/clear`：`scope` 必填枚举 `private` 或 `public`。前者清本 Agent 的记忆，后者仅公共写者可清公共记忆；**跨所有 thread**，保留原始对话 | `post "$UCLAW" /v1/memory/clear '{"thread_id":"t1","scope":"private"}'` | `{"status":"cleared"}` |
| `POST /v1/threads/delete`：无附加参数。仅公共写者可删此 owner/home/thread 的公共笔记、各 Agent 原始轮次及相关待办；**保留跨 thread 的记忆** | `post "$MASTER" /v1/threads/delete '{"thread_id":"t1"}'` | `{"status":"deleted"}` |

`memory/write` 找不到轮次为 404；没收到 final 为 409 `turn_incomplete`；清空记忆后旧轮次不得重建记忆，可返回 409 `memory_extraction_revoked`。`maintenance/status` 未出现的状态按零计，`done` 是任务结束，不代表一定提取到了记忆；问候等输入可以正常完成且没有增量。

<a id="admin"></a>

## 人工维护接口（独立 admin socket）

管理端需要相同的已核验身份头，限定 owner/home。下面前三项的 `agent_id` 是**目标业务 Agent**，必填，不是 admin socket 自己的 ID；不用 `thread_id`。`$ADMIN` 表示部署时配置的管理 socket，默认不启用。下列变更示例仅用于对应的运维场景。

| 接口、入参及权限范围 | 调用示例 | 返回示例 |
|---|---|---|
| `POST /v1/admin/maintenance/notifications`：`agent_id` 字符串；最多 100 条未确认通知，读取不自动确认 | `post "$ADMIN" /v1/admin/maintenance/notifications '{"agent_id":"uclaw"}'` | `{"notifications":[]}`；非空条目含 `notification_id,job_id,code,created_at_ms,status,thread_id,turn_id,kind` |
| `POST /v1/admin/maintenance/inspect`：`agent_id` 字符串、`job_id` 整数（取通知中的值）；查该分区的 dead 任务、原始消息和当前记忆，可含未完成轮 | `post "$ADMIN" /v1/admin/maintenance/inspect '{"agent_id":"uclaw","job_id":42}'` | 见下方示例；找不到该分区任务为 404 |
| `POST /v1/admin/maintenance/resolve`：`agent_id`、`decision` 对象；只处理等待 review 的任务，并确认通知 | `post "$ADMIN" /v1/admin/maintenance/resolve '{"agent_id":"uclaw","decision":{"job_id":42,"action":"retry","note":"模型服务已恢复"}}'` | `{"status":"retry_scheduled"}`；`discard` → `discarded`，`manual` → `maintained` |
| `POST /v1/admin/purge`：必填合法 `thread_id`；与普通 scope 解析相同，`agent_id` 可省。**清当前 owner/home 下所有 Agent 的会话和记忆**，不只该 thread；普通 socket 禁止 | `post "$ADMIN" /v1/admin/purge '{"thread_id":"t1"}'` | `{"status":"purged"}` |

`inspect` 的返回示例（只写入一条 user 的任务也可能进入人工维护）：

```json
{
  "job_id": 42,
  "status": "review",
  "kind": "memory",
  "thread_id": "t1",
  "turn_id": "u-1",
  "messages": [
    {
      "seq": 9,
      "memory_extracted": false,
      "message_id": "u-1-0",
      "turn_id": "u-1",
      "ordinal": 0,
      "role": "user",
      "content": "旅行发票放在报销文件夹。",
      "lang": "zh-Hans",
      "final_message": false,
      "created_at_ms": 1793836800000
    }
  ],
  "private": {"revision": 0, "changes_since_review": 0, "entries": []},
  "shared": []
}
```

`decision.job_id`、`action`、`note` 必填，`note` 非空、最多 1024 字节。`retry` 交回补偿处理，`discard` 只丢弃任务；这两种动作不能附带手动记忆内容。`manual` 只适用于 `memory` / `dream`；先 inspect，按所读 revision 提交，分区忙或并发修改可返回 409。

```json
{
  "agent_id": "uclaw",
  "decision": {
    "job_id": 42,
    "action": "manual",
    "note": "已核对用户原话",
    "expected_revision": 0,
    "private_texts": ["旅行发票保存在报销文件夹。"],
    "replace_ids": []
  }
}
```

`private_texts` 最多 16 条（默认每条 ≤512 字节），`replace_ids` 最多 32 个且必须属于本分区；私有手动维护需要 `expected_revision`。公共写者分区改用 `shared`（最多 16 项，每项 `category,id,value,expected_revision`，`operation` 可选，删除须指定 id），例如 `{"operation":"insert","category":"locale_preference","id":"","value":{"locale":"en"},"expected_revision":0}`。人工不直接改 SQLite；通知只有成功处理才确认。详细故障处理见[维护可靠性](MAINTENANCE_RELIABILITY.md)。

## 错误与调用方处理

应用错误响应结构为 `{"error":{"code":"稳定错误码"}}`，不包含原始请求或 provider 错误文本。

| HTTP | 典型 code | 调用方处理 |
| --- | --- | --- |
| 400 | `invalid_scope`, `invalid_message`, `invalid_query`, `invalid_job_kind` | 修正字段和约束 |
| 400/422 | `invalid_request` | 修正 JSON 语法、类型或未知字段；不要按普通成功重试 |
| 403 | `forbidden` | 检查 Socket 身份、headers、操作权限；不要改成伪造 owner |
| 404 | `not_found` | 确认轮次已写入且作用域一致 |
| 409 | `idempotency_conflict`, `turn_completed`, `message_out_of_order`, `turn_incomplete`, `memory_extraction_revoked` | 按稳定错误处理状态冲突，不覆盖已有消息 |
| 413 | `body_too_large` | 缩小 body |
| 415 | `unsupported_media_type` | 使用 JSON Content-Type |
| 429 | `capacity_exceeded` | 有界退避，检查队列与存储容量；不要重复创建新 id |
| 502 | `model_unavailable`, `invalid_model_output` | 检查模型依赖；召回部分失败可能通过 degraded 响应表达 |
| 503 | `storage_unavailable`, `dependency_unavailable` | 恢复数据库/UDS依赖 |
| 504 | `deadline_exceeded` | 保留原幂等键重试写请求；读取可稍后重试 |

HTTP 请求总超时后，已经进入 blocking SQLite 边界的事务可能完成。调用方必须使用相同 message_id/turn_id/ordinal 重试，而不是假定超时代表“从未写入”。

例如，身份不匹配时返回 `{"error":{"code":"forbidden"}}`。降级召回可能返回 HTTP 200 并携带 `degraded:true`；请与 HTTP/存储错误分别上报。

协议核对入口：[路由与请求类型](../src/api.rs)、[消息和记忆条目结构](../src/contract.rs)、[召回与降级](../src/recall.rs)、[BM25F 与混合排名](../src/retrieval.rs)、[日历解析](../src/dates.rs)、[日常笔记](../src/notes.rs)、[UDS 合同测试](../tests/api_uds.rs)。
