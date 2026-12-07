# Agent Session Service API 接口文档

本文档面向接入 `agent-session-service` 的客户端（`master-agent`、`ha_agent`、`uclaw` 及运维管理端），完整说明所有 HTTP over UDS 接口的协议规范、参数定义、调用与返回示例、核心召回接口的使用方法，以及 A36–A37 融合链路下的标准调用时序。

---

## 目录

1. [接入基础与鉴权规范](#1-接入基础与鉴权规范)
2. [API 接口总表](#2-api-接口总表)
3. [逐接口详细说明](#3-逐接口详细说明)
   - [3.1 健康检查与就绪探针](#31-健康检查与就绪探针)
   - [3.2 对话消息写入接口（重点：`role` 规范）](#32-对话消息写入接口重点role-规范)
   - [3.3 上下文召回接口](#33-上下文召回接口)
   - [3.4 记忆召回与状态查看接口](#34-记忆召回与状态查看接口)
   - [3.5 记忆生命周期与维护接口](#35-记忆生命周期与维护接口)
   - [3.6 管理员接口（Admin Socket 专用）](#36-管理员接口admin-socket-专用)
4. [核心召回接口专项使用指南](#4-核心召回接口专项使用指南)
   - [4.1 公共记忆召回：6 类记忆结构与客户端接入指南](#41-公共记忆召回6-类记忆结构与客户端接入指南)
   - [4.2 公共上下文召回：4 KB 滚动摘要 + 最近对话轮次](#42-公共上下文召回4-kb-滚动摘要--最近对话轮次)
   - [4.3 私有记忆召回：超时控制与降级方案](#43-私有记忆召回超时控制与降级方案)
   - [4.4 私有上下文召回：超时/轮次/字节控制与降级方案](#44-私有上下文召回超时轮次字节控制与降级方案)
5. [A36–A37 融合数据链路与完整调用时序指南](#5-a36a37-融合数据链路与完整调用时序指南)

---

## 1. 接入基础与鉴权规范

### 1.1 传输协议与 Socket 绑定

服务仅通过 **Unix Domain Socket (UDS)** 提供 HTTP/1.1 JSON API，每个 Agent 绑定独立的 Socket 文件，并通过 Linux `SO_PEERCRED` 校验调用方进程 UID：

| 角色 / Agent ID | 默认 Socket 路径（见 `service.example.toml`） | `public_writer` | 权限说明 |
| :--- | :--- | :---: | :--- |
| `master-agent` | `/run/agent-session/master.sock` | `true` | 唯一公开对话/摘要/公共记忆写者，可调用公共清理与删线程接口 |
| `ha_agent` | `/run/agent-session/ha_agent.sock` | `false` | 可读写自身私有对话与私有记忆，只读公共上下文与公共记忆 |
| `uclaw` | `/run/agent-session/uclaw.sock` | `false` | 可读写自身私有对话与私有记忆，只读公共上下文与公共记忆 |
| `admin`（可选） | 配置文件中 `admin = true` 的 Socket | `false` | 仅暴露健康检查与 `/v1/admin/*` 运维接口 |

> **安全约束**：`agent_id` 由连接的 UDS Socket 强绑定。请求体中的 `agent_id` 可省略；若传入，必须与当前 Socket 绑定的 `agent_id` 一致，否则返回 `403 forbidden`（且已废弃旧标识 `"master_agent"`，请统一使用 `"master-agent"`）。

### 1.2 必传请求头（除 `/healthz`、`/readyz` 外所有接口）

| Header | 必填 | 取值要求 | 说明 |
| :--- | :---: | :--- | :--- |
| `Content-Type` | 是 | `application/json` | POST 请求统一使用 JSON |
| `x-subject-kind` | 是 | 固定为 `user` | 仅允许已认证的用户态请求，非 `user` 直接拒绝 |
| `x-speaker-verification` | 是 | 固定为 `verified` | 必须通过身份/声纹校验，未校验请求 fail-closed 拒绝 |
| `x-openid` | 是 | 非空字符串，长度 `1..=512`，无首尾空白 | 用户 OpenID，服务端会做 SHA-256 摘要生成 `owner_id`（`usr:<hex>`） |
| `x-home-id` | 是 | 非空字符串，长度 `1..=512`，无首尾空白 | 家庭空间 ID，与 `owner_id` 共同构成数据隔离边界 |

> 上述 4 个鉴权 Header **每个均只能出现一次**，重复或缺失都会返回 `403 forbidden`。

### 1.3 通用协议约定与错误码

- **严格字段校验**：所有请求结构体均启用 `deny_unknown_fields`，传入未定义字段会直接返回 `400 invalid_request`。
- **请求体大小上限**：单次 HTTP 请求体上限为 **96 KiB**，超出返回 `413 body_too_large`。
- **请求总超时**：由服务端 `request_timeout_ms` 控制（默认 `30000` ms）。
- **错误响应格式**：

```json
{
  "error": {
    "code": "invalid_request"
  }
}
```

| HTTP 状态码 | 典型 `error.code` | 含义与处理建议 |
| :---: | :--- | :--- |
| `400` | `invalid_request` / `invalid_scope` / `invalid_message` / `invalid_message_id` / `invalid_limit` / `invalid_search_limits` / `invalid_query` / `retired_agent_identity` | 参数校验失败，检查字段名、范围与类型 |
| `403` | `forbidden` | 鉴权 Header 缺失/非法、UID 不在白名单、跨 Agent 越权、非 `public_writer` 调用受限接口 |
| `404` | `not_found` | 目标 `turn_id` 或 `job_id` 不存在 |
| `409` | `idempotency_conflict` / `turn_must_start_with_user` / `turn_incomplete` / `memory_extraction_revoked` / `job_revoked` / `revision_conflict` / `partition_busy` | 幂等冲突、首条非 `user`、版本冲突或任务状态不满足 |
| `413` | `body_too_large` | 请求体超过 96 KiB |
| `415` | `unsupported_media_type` | `Content-Type` 非 `application/json` |
| `429` | `capacity_exceeded` | 单轮内容超过 64 KiB 或数据库连接池短暂繁忙（可退避重试） |
| `502` | `model_unavailable` / `invalid_model_output` | 底层模型不可用或输出异常（召回接口通常降级返回 `200` 而非 `502`） |
| `503` | `storage_unavailable` / `dependency_unavailable` | 存储不可用或 `/readyz` 探针检测模型 Socket 不可达 |
| `504` | `deadline_exceeded` | 触发服务端全局 `request_timeout_ms` 超时 |

---

## 2. API 接口总表

| 分类 | Method & Path | 适用 Socket | 简要作用 |
| :--- | :--- | :--- | :--- |
| 健康检查 | `GET /healthz` | 全部 | 存活探针，确认服务进程在线 |
| 健康检查 | `GET /readyz` | 全部 | 就绪探针，检测 SQLite 与模型 UDS 连通性 |
| 数据写入 | `POST /v1/messages` | Agent Socket | 写入单条对话消息（`user` / `tool` / `assistant`），按 `user -> assistant` 维护轮次并触发后台任务 |
| 上下文召回 | `POST /v1/context/public` | Agent Socket | 召回 `master-agent` 维护的公共上下文（4 KB 滚动摘要 + 最近 2 轮公开对话） |
| 上下文召回 | `POST /v1/context/private/recent` | Agent Socket | 召回当前 Agent 自身最近 N 轮完整私有对话（含 `tool` 记录） |
| 上下文召回 | `POST /v1/context/private/search` | Agent Socket | 检索当前 Agent 自身历史私有对话（支持超时控制、轮次/字节限制与 FTS5+BM25 降级） |
| 记忆召回 | `POST /v1/memory/public/recall` | Agent Socket | 召回当前用户+家庭下的 6 类公共长期记忆（无大模型开销，毫秒级确定性返回） |
| 记忆召回 | `POST /v1/memory/private/recall` | Agent Socket | 召回当前 Agent 私有长期记忆（支持超时控制、直绕降级与 BM25+衰减兜底） |
| 状态查看 | `POST /v1/memory/public/state` | Agent Socket | 查看全量公共记忆 6 个分类的原始持久化状态与版本号 |
| 状态查看 | `POST /v1/memory/private/state` | Agent Socket | 查看当前 Agent 全量私有记忆条目、版本号、字节占用与容量上限 |
| 维护管理 | `POST /v1/memory/write` | Agent Socket | 手动为某个已完成 `turn_id` 补触发一次异步记忆提取任务 |
| 维护管理 | `POST /v1/memory/clear` | Agent Socket | 清空公共记忆（仅 `public_writer`）或当前 Agent 私有记忆，并推进屏障 |
| 维护管理 | `POST /v1/threads/delete` | 仅 `public_writer` | 删除指定 `thread_id` 的对话与摘要（保留已提取的跨线程长期记忆） |
| 维护管理 | `POST /v1/maintenance/status` | Agent Socket | 查看当前 `thread_id` 下后台维护队列各状态计数、最近任务与 Dream 游标 |
| 维护管理 | `POST /v1/maintenance/retry` | Agent Socket | 查询/确认指定 `turn_id` 与 `kind` 的维护任务状态（已死/已取消任务返回冲突） |
| 管理员 | `POST /v1/admin/purge` | 仅 Admin Socket | 彻底清除指定用户+家庭下的全部对话、摘要与公共/私有记忆 |
| 管理员 | `POST /v1/admin/maintenance/notifications` | 仅 Admin Socket | 查询指定 Agent 未确认的死信任务告警通知列表（最多 100 条） |
| 管理员 | `POST /v1/admin/maintenance/inspect` | 仅 Admin Socket | 查看某条死信 `job_id` 关联的原始轮次消息与当前记忆快照 |
| 管理员 | `POST /v1/admin/maintenance/resolve` | 仅 Admin Socket | 人工处置死信任务：`retry`（重调度）/ `discard`（放弃）/ `manual`（人工提交记忆变更） |

---

## 3. 逐接口详细说明

以下示例中统一用 `$SOCK` 表示对应 Agent 的 UDS 路径（如 `/run/agent-session/master.sock`），用如下公共 Header 简写：

```bash
HEADERS=(
  -H "Content-Type: application/json"
  -H "x-subject-kind: user"
  -H "x-speaker-verification: verified"
  -H "x-openid: openid-alice-001"
  -H "x-home-id: home-1001"
)
```

---

### 3.1 健康检查与就绪探针

#### 1) `GET /healthz`
- **作用**：存活探针（Liveness），无需鉴权 Header。
- **调用示例**：
```bash
curl --unix-socket "$SOCK" http://localhost/healthz
```
- **返回示例**（`200 OK`）：
```json
{
  "status": "ok"
}
```

#### 2) `GET /readyz`
- **作用**：就绪探针（Readiness），校验 SQLite 可读且 200ms 内可连通底层模型服务 UDS（不触发模型推理）。
- **调用示例**：
```bash
curl --unix-socket "$SOCK" http://localhost/readyz
```
- **返回示例**（`200 OK`）：
```json
{
  "status": "ready",
  "storage": "ready",
  "model_transport_ready": true,
  "model_inference_checked": false
}
```
> 若数据库不可读或模型 Socket 不可达，返回 `503 {"error":{"code":"dependency_unavailable"}}`。

---

### 3.2 对话消息写入接口（重点：`role` 规范）

#### `POST /v1/messages`
- **作用**：持久化单条对话消息；按 `user -> [tool...] -> assistant` 自动维护对话轮次边界，并在落盘成功后异步入队后台记忆提取与摘要精炼任务。
- **持久化与解耦保证**：原始对话消息**永远优先提交落盘**；若后台队列达到上限（默认 1024），服务端会自动淘汰最旧的 `pending` 后台任务或跳过本次入队，**绝不会回滚原始对话或导致服务宕机**。

**请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `thread_id` | `string` | 是 | - | 会话线程 ID，长度 `1..=256`，不可含控制字符 |
| `agent_id` | `string` | 否 | Socket 绑定值 | 若传，必须等于当前 Socket 绑定的 `agent_id` |
| `message.message_id` | `string` | 是 | - | 消息全局唯一幂等 ID，长度 `1..=128`。相同 `(scope, message_id)` 且内容一致重复写入返回 `duplicate: true`；内容不同返回 `409 idempotency_conflict` |
| `message.turn_id` | `string` | 是 | - | 轮次标识，长度 `1..=128`。建议同一轮 `user/tool/assistant` 复用同一 `turn_id` 便于追踪与排查 |
| `message.role` | `string` | 是 | - | **必须明确指明消息角色**：`"user"` / `"tool"` / `"assistant"`（详见下方角色说明） |
| `message.content` | `string` | 是 | - | 消息正文，去空白后不可为空；单条最大 `16384` 字节（16 KiB），同一轮次（自本轮 `user` 起算）总正文最大 `65536` 字节（64 KiB） |
| `message.lang` | `string` | 否 | `"zh-Hans"` | 仅允许 `"zh-Hans"` / `"en"` / `"de"`，用于约束后台模型输出语言 |
| `message.ordinal` | `uint32` | 否 | `0` | 兼容保留字段，服务端自动按 `turn_id` 递增存储，客户端**无需维护** |
| `message.final_message` | `bool` | 否 | `false` | 兼容保留字段（注意若显式传 `true` 则 `role` 必须为 `"assistant"`）。**轮次结束不再依赖该字段，由 `role == "assistant"` 自动判定** |

**`message.role` 三种角色语义与轮次维护规则（必读）**：

| `role` | 轮次位置与边界规则 | 落盘与视图可见性 | 后台异步任务触发 |
| :--- | :--- | :--- | :--- |
| **`user`** | **轮次头**。每写入一条 `user` 即开启新轮次（`completed: false`）。 | 写入 `private_messages` + FTS5 索引；若为 `public_writer`（`master-agent`），同步写入 `public_messages`。 | 立即入队 `memory` 任务（预检并提取用户直述偏好/事实）。 |
| **`tool`** | **轮次中间过程**。自动归属于同 `(owner_id, home_id, thread_id, agent_id)` 下**最近一条 `user`**；若此前尚无 `user`，返回 `409 turn_must_start_with_user`。 | 写入 `private_messages` + FTS5 索引；**不写入 `public_messages`**（公共上下文召回自动屏蔽工具细节），但保留在私有上下文中。 | **不结束轮次**（`completed: false`），不单独入队 `memory` 或 `summary`。 |
| **`assistant`** | **轮次尾**。自动回溯到最近一条 `user` 组成完整 `[user, tool..., assistant]` 轮次，并标记本轮完成（`completed: true`）；若此前尚无 `user`，返回 `409 turn_must_start_with_user`。 | 写入 `private_messages` + FTS5 索引；若为 `public_writer`（`master-agent`），同步写入 `public_messages`。 | 入队 `memory` 任务（以完整 `[user..assistant]` 轮次上下文补提/确认记忆）；若为 `public_writer`，同时入队 `summary` 笔记精炼任务；私有 Agent 累计每 5 次记忆变更自动入队 `dream` 整理任务。 |

- **调用示例（写入 `user` -> `tool` -> `assistant` 完整一轮）**：
```bash
# 1. 写入 user（开启本轮）
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/messages \
  -d '{
    "thread_id": "thread-20261204-01",
    "message": {
      "message_id": "ha-msg-001",
      "turn_id": "ha-turn-001",
      "role": "user",
      "content": "把宝宝房的空调打开调到26度",
      "lang": "zh-Hans"
    }
  }'

# 2. 写入 tool（记录工具调用与结果，归属到上一条 user）
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/messages \
  -d '{
    "thread_id": "thread-20261204-01",
    "message": {
      "message_id": "ha-msg-002",
      "turn_id": "ha-turn-001",
      "role": "tool",
      "content": "ha.climate.set_temperature(entity_id=climate.second_bedroom, temperature=26) => ok",
      "lang": "zh-Hans"
    }
  }'

# 3. 写入 assistant（自动结束本轮，触发后台记忆维护）
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/messages \
  -d '{
    "thread_id": "thread-20261204-01",
    "message": {
      "message_id": "ha-msg-003",
      "turn_id": "ha-turn-001",
      "role": "assistant",
      "content": "已为您打开次卧空调并设置为26度。",
      "lang": "zh-Hans"
    }
  }'
```

- **返回示例**（`200 OK`）：
```json
{
  "message_seq": 103,
  "duplicate": false,
  "completed": true,
  "memory_extracted": false
}
```
  - `message_seq`：全局递增消息序号；
  - `duplicate`：是否命中 `message_id` 幂等重放；
  - `completed`：`role == "assistant"` 时为 `true`，`user` / `tool` 为 `false`；
  - `memory_extracted`：该消息是否已被提取过记忆（首次写入为 `false`）。

---

### 3.3 上下文召回接口

#### 1) `POST /v1/context/public`
- **作用**：读取指定 `thread_id` 下由 `master-agent` 维护的**公共滚动摘要（4 KB 压缩上限）+ 最近 2 轮公开对话**，所有 Agent 均可只读访问，不调用大模型。
- **请求参数**：

| 字段 | 类型 | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `thread_id` | `string` | 是 | 会话线程 ID |
| `agent_id` | `string` | 否 | 若传，须与当前 Socket 匹配 |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/context/public \
  -d '{"thread_id": "thread-20261204-01"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "summary_bytes": 168,
  "summary": {
    "document": {
      "has_sections": true,
      "version": 2,
      "summaries": [],
      "refined": [
        {
          "text": "用户计划周六09:00从苏州北站出发去上海，需要提前预约送站车辆。",
          "anchors": ["苏州北站", "上海"],
          "first_seq": 1,
          "last_seq": 2
        }
      ],
      "compression_count": 0,
      "omitted_items": 0,
      "recent_omissions": []
    },
    "text": "用户计划周六09:00从苏州北站出发去上海，需要提前预约送站车辆。",
    "through_seq": 2,
    "revision": 1,
    "updated_at_ms": 1796380123456
  },
  "summary_pending": false,
  "summary_max_bytes": 4297,
  "summary_compression_threshold_bytes": 4096,
  "recent_turns": [
    {
      "turn_id": "master-turn-001",
      "completed_at_ms": 1796380120000,
      "messages": [
        {
          "seq": 1,
          "memory_extracted": true,
          "message_id": "m-u1",
          "turn_id": "master-turn-001",
          "ordinal": 0,
          "role": "user",
          "content": "我周六上午9点要从苏州北站坐高铁去上海，帮我查下天气。",
          "lang": "zh-Hans",
          "final_message": false,
          "created_at_ms": 1796380115000
        },
        {
          "seq": 2,
          "memory_extracted": true,
          "message_id": "m-a1",
          "turn_id": "master-turn-001",
          "ordinal": 1,
          "role": "assistant",
          "content": "周六上海多云，10~17度，建议带一件外套。",
          "lang": "zh-Hans",
          "final_message": true,
          "created_at_ms": 1796380120000
        }
      ]
    }
  ],
  "degraded": false,
  "elapsed_ms": 2
}
```
> 详细接入说明见 [4.2 公共上下文召回](#42-公共上下文召回4-kb-滚动摘要--最近对话轮次)。

---

#### 2) `POST /v1/context/private/recent`
- **作用**：读取当前 Agent 在指定 `thread_id` 下最近 N 轮已完成的私有对话（包含 `user`、`tool`、`assistant` 完整轨迹），不调用大模型。
- **请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `thread_id` | `string` | 是 | - | 会话线程 ID |
| `agent_id` | `string` | 否 | Socket 绑定值 | 若传，须与当前 Socket 匹配 |
| `turn_count` | `integer` | 否 | `2` | 返回轮次数，范围 `1..=100` |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/context/private/recent \
  -d '{"thread_id": "thread-20261204-01", "turn_count": 3}'
```
- **返回示例**（`200 OK`）：
```json
{
  "recent_turns": [
    {
      "turn_id": "uclaw-turn-001",
      "completed_at_ms": 1796380220000,
      "messages": [
        {
          "seq": 10,
          "memory_extracted": true,
          "message_id": "uc-u1",
          "turn_id": "uclaw-turn-001",
          "ordinal": 0,
          "role": "user",
          "content": "查询上海周六天气",
          "lang": "zh-Hans",
          "final_message": false,
          "created_at_ms": 1796380210000
        },
        {
          "seq": 11,
          "memory_extracted": false,
          "message_id": "uc-t1",
          "turn_id": "uclaw-turn-001",
          "ordinal": 1,
          "role": "tool",
          "content": "weather_api(city=Shanghai, day=Sat) => cloudy 10-17C",
          "lang": "zh-Hans",
          "final_message": false,
          "created_at_ms": 1796380215000
        },
        {
          "seq": 12,
          "memory_extracted": true,
          "message_id": "uc-a1",
          "turn_id": "uclaw-turn-001",
          "ordinal": 2,
          "role": "assistant",
          "content": "上海周六多云，10~17度。",
          "lang": "zh-Hans",
          "final_message": true,
          "created_at_ms": 1796380220000
        }
      ]
    }
  ],
  "degraded": false,
  "elapsed_ms": 1
}
```

---

#### 3) `POST /v1/context/private/search`
- **作用**：检索当前 Agent 在指定 `thread_id` 下的历史私有对话轮次；支持大模型检索规划与超时/直绕后的 SQLite FTS5+BM25 降级检索。
- **请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `thread_id` | `string` | 是 | - | 会话线程 ID |
| `agent_id` | `string` | 否 | Socket 绑定值 | 若传，须与当前 Socket 匹配 |
| `query` | `string` | 是 | - | 检索查询文本，非空且 `<= 4096` 字节 |
| `max_turns` | `integer` | 否 | `10` | 最大返回轮次数，范围 `1..=100` |
| `max_bytes` | `integer` | 否 | `4096` | 最大返回消息正文总字节数，范围 `1..=1048576` |
| `timeout_ms` | `integer` | 否 | `3000` | 模型最大耗时（ms）：`1..=180000` 生效；`<= 0` 直接跳过大模型走降级；缺失或非法值默认 `3000`（3s） |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/context/private/search \
  -d '{
    "thread_id": "thread-20261204-01",
    "query": "昨天说的耶加雪菲咖啡豆冲泡水温是多少？",
    "max_turns": 5,
    "max_bytes": 4096,
    "timeout_ms": 3000
  }'
```
- **返回示例（正常模型路径 / 降级路径统一结构）**（`200 OK`）：
```json
{
  "plan": {
    "date_term": ["昨天"],
    "keywords": ["耶加雪菲咖啡豆", "冲泡水温"]
  },
  "keyword_groups": [["耶加雪菲咖啡豆"], ["冲泡水温"]],
  "turns": [
    {
      "turn_id": "uclaw-turn-008",
      "create_time": "2026-12-03T14:20:10.120+08:00",
      "messages": [
        {
          "seq": 41,
          "memory_extracted": true,
          "message_id": "uc-u8",
          "turn_id": "uclaw-turn-008",
          "ordinal": 0,
          "role": "user",
          "content": "耶加雪菲咖啡豆冲泡水温建议92度",
          "lang": "zh-Hans",
          "final_message": false,
          "created_at_ms": 1796278810120,
          "created_at": "2026-12-03T14:20:10.120+08:00"
        },
        {
          "seq": 42,
          "memory_extracted": true,
          "message_id": "uc-a8",
          "turn_id": "uclaw-turn-008",
          "ordinal": 1,
          "role": "assistant",
          "content": "好的，已记录耶加雪菲手冲建议水温92度。",
          "lang": "zh-Hans",
          "final_message": true,
          "created_at_ms": 1796278812500,
          "created_at": "2026-12-03T14:20:12.500+08:00"
        }
      ]
    }
  ],
  "messages": [
    {
      "seq": 41,
      "memory_extracted": true,
      "message_id": "uc-u8",
      "turn_id": "uclaw-turn-008",
      "ordinal": 0,
      "role": "user",
      "content": "耶加雪菲咖啡豆冲泡水温建议92度",
      "lang": "zh-Hans",
      "final_message": false,
      "created_at_ms": 1796278810120,
      "created_at": "2026-12-03T14:20:10.120+08:00"
    },
    {
      "seq": 42,
      "memory_extracted": true,
      "message_id": "uc-a8",
      "turn_id": "uclaw-turn-008",
      "ordinal": 1,
      "role": "assistant",
      "content": "好的，已记录耶加雪菲手冲建议水温92度。",
      "lang": "zh-Hans",
      "final_message": true,
      "created_at_ms": 1796278812500,
      "created_at": "2026-12-03T14:20:12.500+08:00"
    }
  ],
  "retrieval_required": true,
  "turn_count": 1,
  "content_bytes": 103,
  "max_turns": 5,
  "max_bytes": 4096,
  "limit_reason": null,
  "truncated": false,
  "degraded": false,
  "retrieval_method": "model",
  "elapsed_ms": 312
}
```
> 当发生降级时，`degraded` 为 `true`，`retrieval_method` 为 `"fts5_bm25_fallback"`，并额外返回 `"reason": "deadline_exceeded"`（超时）或 `"reason": "model_bypassed"`（`timeout_ms <= 0`）。详细机制见 [4.4 私有上下文召回](#44-私有上下文召回超时轮次字节控制与降级方案)。

---

### 3.4 记忆召回与状态查看接口

#### 1) `POST /v1/memory/public/recall`
- **作用**：按当前 `query` 确定性召回跨线程、跨 Agent 共享的 6 类公共长期记忆（纯规则过滤与归并，不调用大模型，延迟通常 `< 5ms`）。
- **请求参数**：

| 字段 | 类型 | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `thread_id` | `string` | 是 | 当前会话线程 ID（用于审计与 Scope 校验；公共记忆本身跨线程生效） |
| `agent_id` | `string` | 否 | 若传，须与当前 Socket 匹配 |
| `query` | `string` | 是 | 当前待执行的用户/任务 query，用于匹配设备别名、澄清默认及媒体触发词 |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/memory/public/recall \
  -d '{
    "thread_id": "thread-20261204-01",
    "query": "在宝宝房播放点轻音乐，音量别太大"
  }'
```
- **返回示例**（`200 OK`）：
```json
{
  "memories": {
    "device_aliases": [
      {
        "id": "c0",
        "alias": "宝宝房",
        "map": "次卧",
        "create_time": "2026/12/01"
      }
    ],
    "clarification_defaults": [],
    "media_preferences": {
      "music_like": ["民谣", "轻音乐"],
      "music_dislike": ["重金属"],
      "video_like": ["科幻片"],
      "video_dislike": ["恐怖片"]
    },
    "volume_preference": [
      {
        "id": "c0",
        "defaultVolumeCap": "40",
        "create_time": "2026/12/01"
      }
    ],
    "locale_preference": [
      {
        "id": "c0",
        "locale": "zh-Hans",
        "create_time": "2026/11/28"
      }
    ],
    "reply_preferences": [
      {
        "id": "c0",
        "text": "回复尽量简短直接",
        "create_time": "2026/11/28"
      }
    ]
  },
  "revisions": {
    "device_aliases": 3,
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
> 6 类记忆的具体含义与 `ha_agent` / `master-agent` 接入方式详见 [4.1 公共记忆召回](#41-公共记忆召回6-类记忆结构与客户端接入指南)。

---

#### 2) `POST /v1/memory/private/recall`
- **作用**：召回当前 Agent 跨线程维护的私有长期记忆（最多返回 5 条，自动过滤过期记忆）；支持 `timeout_ms` 超时控制、直绕大模型和 BM25+衰减降级。
- **请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `thread_id` | `string` | 是 | - | 当前会话线程 ID（用于加载最近 3 轮私有上下文辅助模型选型；私有记忆本身跨线程） |
| `agent_id` | `string` | 否 | Socket 绑定值 | 若传，须与当前 Socket 匹配 |
| `query` | `string` | 是 | - | 当前查询文本，非空且 `<= 4096` 字节 |
| `timeout_ms` | `integer` | 否 | `3000` | 模型最大耗时（ms）：`1..=180000` 生效；`<= 0` 直接跳过大模型走降级；缺失或非法值默认 `3000`（3s） |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/memory/private/recall \
  -d '{
    "thread_id": "thread-20261204-01",
    "query": "我平时喜欢喝什么咖啡豆？",
    "timeout_ms": 3000
  }'
```
- **返回示例**（`200 OK`）：
```json
{
  "memories": [
    {
      "usage": {
        "access_count": 3,
        "last_recalled_at_ms": 1796380500123,
        "recall_count": 2
      },
      "id": "mem_9f2a1c4d",
      "text": "用户喜欢浅烘耶加雪菲手冲咖啡豆，冲泡水温偏好92度。",
      "kind": "memory",
      "created_at_ms": 1796200000000,
      "create_time": "2026/12/02",
      "validity_date": "",
      "updated_at_ms": 1796200000000,
      "last_accessed_at_ms": 1796380500123,
      "source_thread_id": "thread-20261202-01",
      "source_turn_id": "uclaw-turn-003",
      "user_asserted": true,
      "evidence": "我平时最喜欢喝浅烘耶加雪菲手冲咖啡豆",
      "recall_triggers": ["咖啡", "咖啡豆", "耶加雪菲", "手冲"]
    }
  ],
  "revision": 7,
  "degraded": false,
  "reason": null,
  "access_recorded": true,
  "retrieval_method": "model",
  "model_candidate_count": 12,
  "model_candidate_content_bytes": 540,
  "elapsed_ms": 285
}
```
> 若查询被轻量策略判定无需召回（如纯寒暄/设备开关指令），返回 `{"memories":[],"retrieval_required":false,"degraded":false,"elapsed_ms":0}`。详细超时与降级说明见 [4.3 私有记忆召回](#43-私有记忆召回超时控制与降级方案)。

---

#### 3) `POST /v1/memory/public/state`
- **作用**：查看当前 `(owner_id, home_id)` 下全量已持久化的公共记忆分类状态（不做 `query` 过滤，适合调试、设置页展示或运维核对）。
- **请求参数**：`{"thread_id": "...", "agent_id": "...(可选)"}`
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/memory/public/state \
  -d '{"thread_id": "thread-20261204-01"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "categories": [
    {
      "category": "device_aliases",
      "value": [
        {"id": "c0", "alias": "宝宝房", "map": "次卧", "create_time": "2026/12/01"}
      ],
      "revision": 3,
      "updated_at_ms": 1796200100000
    }
  ]
}
```

#### 4) `POST /v1/memory/private/state`
- **作用**：查看当前 Agent 全量私有记忆条目、内容版本号、字节占用及系统容量上限（单 Agent 上限 200 条、单条文本上限 512 字节）。
- **请求参数**：`{"thread_id": "...", "agent_id": "...(可选)"}`
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/memory/private/state \
  -d '{"thread_id": "thread-20261204-01"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "revision": 7,
  "memory": [
    {
      "usage": {"access_count": 3, "last_recalled_at_ms": 1796380500123, "recall_count": 2},
      "id": "mem_9f2a1c4d",
      "text": "用户喜欢浅烘耶加雪菲手冲咖啡豆，冲泡水温偏好92度。",
      "kind": "memory",
      "created_at_ms": 1796200000000,
      "create_time": "2026/12/02",
      "validity_date": "",
      "updated_at_ms": 1796200000000,
      "last_accessed_at_ms": 1796380500123,
      "source_thread_id": "thread-20261202-01",
      "source_turn_id": "uclaw-turn-003",
      "user_asserted": true,
      "evidence": "我平时最喜欢喝浅烘耶加雪菲手冲咖啡豆",
      "recall_triggers": ["咖啡", "咖啡豆", "耶加雪菲", "手冲"]
    }
  ],
  "content_bytes": 76,
  "limits": {
    "memory_items": 200,
    "new_memory_text_bytes": 512
  }
}
```

---

### 3.5 记忆生命周期与维护接口

#### 1) `POST /v1/memory/write`
- **作用**：手动为指定已完成的 `turn_id` 触发/补入队一次记忆提取任务（正常情况下 `POST /v1/messages` 会自动入队，无需手动调用；仅在需要补跑时使用）。
- **请求参数**：`thread_id`（必填）、`turn_id`（必填）、`agent_id`（可选）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/memory/write \
  -d '{"thread_id": "thread-20261204-01", "turn_id": "uclaw-turn-001"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "status": "pending"
}
```
> 若该轮已完成记忆提取则返回 `"complete"`；若轮次未结束返回 `409 turn_incomplete`；若已被清空屏障撤销返回 `409 memory_extraction_revoked`。

#### 2) `POST /v1/memory/clear`
- **作用**：清空记忆并推进屏障（阻止旧对话被后台重新提取）。`scope = "public"` 仅允许 `public_writer`（`master-agent`）调用；`scope = "private"` 清空当前 Agent 的私有记忆。
- **请求参数**：`thread_id`（必填）、`scope`（必填：`"public"` 或 `"private"`）、`agent_id`（可选）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/memory/clear \
  -d '{"thread_id": "thread-20261204-01", "scope": "private"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "status": "cleared"
}
```

#### 3) `POST /v1/threads/delete`
- **作用**：**仅 `public_writer`（`master-agent`）可调用**。删除指定 `thread_id` 下的所有对话记录与滚动摘要；**不会删除**已沉淀的跨线程公共/私有长期记忆。
- **请求参数**：`thread_id`（必填）、`agent_id`（可选）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/threads/delete \
  -d '{"thread_id": "thread-20261204-01"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "status": "deleted"
}
```

#### 4) `POST /v1/maintenance/status`
- **作用**：观测当前 `(scope, thread_id)` 的后台维护队列健康状态、最近 20 条任务明细及私有 Dream 游标。
- **请求参数**：`thread_id`（必填）、`agent_id`（可选）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/maintenance/status \
  -d '{"thread_id": "thread-20261204-01"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "counts": {
    "done": 4,
    "pending": 1
  },
  "oldest_pending_at_ms": 1796380500000,
  "recent": [
    {
      "id": 42,
      "kind": "summary",
      "turn_id": "master-turn-003",
      "state": "pending",
      "attempts": 0,
      "updated_at_ms": 1796380500000,
      "last_error": null,
      "message_seq": 18
    }
  ],
  "dream_cursor": 0
}
```

#### 5) `POST /v1/maintenance/retry`
- **作用**：查询/确认指定 `turn_id` + `kind`（`"memory"` / `"summary"` / `"dream"`）的任务状态；若任务已进入 `dead` 或 `canceled` 状态，普通 Agent 不可绕过人工审核强行重启，返回 `409 job_revoked`（需由 Admin Socket 处置）。
- **请求参数**：`thread_id`（必填）、`turn_id`（必填）、`kind`（必填）、`agent_id`（可选）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/maintenance/retry \
  -d '{"thread_id": "thread-20261204-01", "turn_id": "master-turn-003", "kind": "summary"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "status": "pending"
}
```

---

### 3.6 管理员接口（Admin Socket 专用）

以下 4 个接口仅暴露在配置了 `admin = true` 的 Admin UDS Socket 上，普通 Agent Socket 调用会返回 `403 forbidden`。

#### 1) `POST /v1/admin/purge`
- **作用**：按请求头中的 `(x-openid, x-home-id)` 彻底清除该用户在该家庭下的全部对话、摘要、公共记忆与全部 Agent 的私有记忆（用于账号注销/隐私彻底清理）。
- **请求参数**：`thread_id`（必填，占位如 `"purge"`）、`agent_id`（可选）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/admin.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/admin/purge \
  -d '{"thread_id": "purge"}'
```
- **返回示例**（`200 OK`）：`{"status": "purged"}`

#### 2) `POST /v1/admin/maintenance/notifications`
- **作用**：拉取指定 `agent_id` 未确认的死信任务告警列表（最多 100 条）。
- **请求参数**：`{"agent_id": "uclaw"}`
- **返回示例**（`200 OK`）：
```json
{
  "notifications": [
    {
      "notification_id": 1,
      "job_id": 88,
      "code": "invalid_model_output",
      "created_at_ms": 1796380000000,
      "status": "review",
      "thread_id": "thread-20261204-01",
      "turn_id": "uclaw-turn-012",
      "kind": "memory"
    }
  ]
}
```

#### 3) `POST /v1/admin/maintenance/inspect`
- **作用**：查看死信 `job_id` 对应的完整轮次对话及当时公共/私有记忆快照，便于人工定位原因。
- **请求参数**：`{"agent_id": "uclaw", "job_id": 88}`
- **返回示例**（`200 OK`）：
```json
{
  "job_id": 88,
  "status": "review",
  "kind": "memory",
  "thread_id": "thread-20261204-01",
  "turn_id": "uclaw-turn-012",
  "messages": [],
  "private": {"revision": 7, "changes_since_review": 2, "entries": []},
  "shared": []
}
```

#### 4) `POST /v1/admin/maintenance/resolve`
- **作用**：对处于 `review` 状态的死信任务执行人工决策：`retry`（重新排队执行）、`discard`（放弃并取消）、`manual`（人工提交记忆修订并标记完成）。
- **请求参数**：
  - `agent_id`（必填）：目标 Agent ID；
  - `decision.job_id`（必填）：死信任务 ID；
  - `decision.action`（必填）：`"retry"` / `"discard"` / `"manual"`；
  - `decision.note`（必填）：处置备注（`1..=1024` 字节）；
  - `decision.expected_revision`（`manual` 修改私有记忆时必填）：期望版本号；
  - `decision.private_texts` / `decision.replace_ids`（`manual` 且为私有 Agent 时使用）；
  - `decision.shared`（`manual` 且为 `public_writer` 时使用，元素为 `SharedUpdate`）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/admin.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/admin/maintenance/resolve \
  -d '{
    "agent_id": "uclaw",
    "decision": {
      "job_id": 88,
      "action": "retry",
      "note": "模型恢复后重试",
      "expected_revision": null
    }
  }'
```
- **返回示例**（`200 OK`）：`{"status": "retry_scheduled"}`（对应 `discard` 返回 `"discarded"`，`manual` 返回 `"maintained"`）。

---

## 4. 核心召回接口专项使用指南

### 4.1 公共记忆召回：6 类记忆结构与客户端接入指南

`POST /v1/memory/public/recall` 返回的 `memories` 对象固定包含以下 **6 类**结构化公共记忆（由 `master-agent` 公开对话自动提取维护，同家庭同用户下所有 Agent 共享）：

| 类别名 | 数据结构 | 召回触发/过滤规则 | 冲突归并策略 | 主要消费方 |
| :--- | :--- | :--- | :--- | :--- |
| `device_aliases` | `[{"id", "alias", "map", "create_time"}]` | 仅返回 `alias` 或 `map` 命中当前 `query` 的条目 | 同 `alias` 取 `create_time` 最新者 | `ha_agent`（Grounding） |
| `clarification_defaults` | `[{"id", "command", "clarify", "create_time"}]` | 仅返回 `command` 与当前 `query` 匹配的条目 | 同 `command` 取 `create_time` 最新者 | `ha_agent`（Grounding） |
| `media_preferences` | `{"music_like":[], "music_dislike":[], "video_like":[], "video_dislike":[]}` | 仅当 `query` 命中媒体/音量词表（`media_matched == true`）时返回，否则返回空数组 | 4 个数组各自去重合并 | `ha_agent`（Grounding） |
| `volume_preference` | `[{"id", "defaultVolumeCap": "0"~"100", "create_time"}]` | 仅当 `media_matched == true` 时返回，否则返回 `[]` | 取 `create_time` 最新单条 | `ha_agent`（Grounding） |
| `locale_preference` | `[{"id", "locale": "zh-Hans"\|"en"\|"de", "create_time"}]` | 始终下发 | 取 `create_time` 最新单条 | `ha_agent` & `master-agent` |
| `reply_preferences` | `[{"id", "text", "create_time"}]` | 始终下发 | 按 `text` 去重保留全部有效偏好 | `master-agent` |

#### A. `ha_agent` 在 Grounding 阶段的 5 类公共记忆具体接入方案

`ha_agent` 收到 `master-agent` 下发的子任务后，建议先调用 `POST /v1/memory/public/recall`，将返回的 5 类家庭控制记忆直接嵌入 **Entity Grounding（实体对齐）-> Intent Slot Filling（槽位补全）-> Action Guardrail（执行护栏）-> Response Localization（回复语种）** 流水线：

1. **`device_aliases`（设备/房间别名映射）——实体解析前置归一化**
   - **数据结构**：`{"alias": "宝宝房", "map": "次卧"}`
   - **接入方式**：在向 Home Assistant 设备表做实体匹配之前，先将 `device_aliases` 注入 Grounding 词典或执行前替换/同义词扩展。例如用户说“把宝宝房灯关掉”，命中 `宝宝房 -> 次卧` 后，Grounding 直接检索 `次卧` 区域的 `light.*` 实体，避免因设备树中不存在“宝宝房”而匹配失败或误控其他房间。
2. **`clarification_defaults`（澄清默认规则）——模糊指令免反问直达**
   - **数据结构**：`{"command": "开灯", "clarify": "打开客厅主灯"}`
   - **接入方式**：当槽位解析发现存在多个候选设备或缺少必选参数（本来需要反问用户“您想开哪盏灯？”）时，优先检查 `clarification_defaults`：若存在匹配条目，直接采纳 `clarify` 作为默认意图/目标参数完成 Grounding 并执行，显著减少重复追问；若用户当前指令已显式指定具体目标（如“开书房台灯”），则以当前显式指令优先。
3. **`media_preferences`（媒体偏好）——内容检索加权与黑名单过滤**
   - **数据结构**：`{"music_like": ["民谣"], "music_dislike": ["重金属"], "video_like": ["科幻片"], "video_dislike": ["恐怖片"]}`
   - **接入方式**：检查响应中的 `media_matched == true` 后生效：
     - 当用户发出泛指播放/推荐请求（如“随便放首歌”“推荐部电影”）时，将 `music_like` / `video_like` 作为检索关键词或排序加权条件；
     - 在选曲/选片结果落地前，用 `music_dislike` / `video_dislike` 做强过滤，排除用户明确讨厌的风格、艺人或类型；
     - 若用户本次明确点了某个歌手/片名，以本次显式点播为准，不强行覆盖。
4. **`volume_preference`（音量偏好上限）——动作执行安全护栏**
   - **数据结构**：`{"defaultVolumeCap": "40"}`（字符串形式的 `0..=100` 整数）
   - **接入方式**：当 `media_matched == true` 且存在 `volume_preference[0].defaultVolumeCap` 时：
     - 播放媒体但用户未指定音量、或指令为“调大一点声音”时，将目标音量钳制（Clamp）在 `<= int(defaultVolumeCap)`，防止突发高音量扰民；
     - 仅当用户显式说出具体数值突破上限（如“把音量调到 80”）时，才按本次显式数值执行（或按产品策略提示确认）。
5. **`locale_preference`（语言偏好）——话术与多语种实体对齐**
   - **数据结构**：`{"locale": "zh-Hans"}`（支持 `"zh-Hans"` / `"en"` / `"de"`）
   - **接入方式**：若返回非空，将 `locale` 设为 `ha_agent` 生成执行回执、澄清反问、错误提示以及 TTS 播报的目标语种，并在实体名称多语种匹配时优先匹配对应语种标签。

#### B. `master-agent` 对 `reply_preferences`（与 `locale_preference`）的接入方案

- **`reply_preferences`（回复偏好）**：
  - **数据结构**：`[{"text": "回复尽量简短直接"}, {"text": "不要使用表情符号"}]`
  - **接入方式**：在 `master-agent` 汇总 `ha_agent` / `uclaw` 结果并生成面向用户的最终回复时，将 `reply_preferences[*].text` 拼接注入 System Prompt 的“用户回复风格约束”段落（如：`- 必须遵守以下用户回复偏好：1. 回复尽量简短直接；2. 不要使用表情符号`），同时结合 `locale_preference` 锁定输出语种，确保跨轮次、跨会话保持一致的交互体验。

---

### 4.2 公共上下文召回：4 KB 滚动摘要 + 最近对话轮次

`POST /v1/context/public` 是多 Agent 协同的共享对话上下文入口，具有以下特点：

1. **只读共享，写者唯一**：仅 `master-agent`（`public_writer = true`）写入的 `user` 和 `assistant` 消息会进入公共对话流；`ha_agent`、`uclaw` 与 `master-agent` 均可通过同一 `thread_id` 读取到完全一致的公共上下文。
2. **滚动摘要（`summary`，4 KB 压缩上限）**：
   - 后台每完成一轮 `master-agent` 对话，会异步执行 `note_refine` 提炼该轮核心事实（单条精炼上限 200 字节）并追加到 `summary.text`；
   - 当 `summary.text` 达到 **`summary_compression_threshold_bytes = 4096`（4 KB）** 阈值时，后台会在下一次维护时先执行 `note_compress` 将既有摘要压缩精简，再追加新轮次，使摘要长期稳定在 4 KB 预算内（物理存储上限 `summary_max_bytes = 4297` 字节）；
   - `summary_pending: true` 表示 `recent_turns` 中存在 `seq > summary.through_seq` 的最新对话尚未完成后台精炼，但这些最新对话已完整包含在 `recent_turns` 中，客户端直接一并使用即可，无需等待。
3. **最近几轮完整对话（`recent_turns`）**：
   - 默认返回当前 `thread_id` 下最近 **2 轮**已完成的 `master-agent` 公开对话（按时间正序排列，已自动排除 `tool` 消息）；
   - **客户端推荐拼装方式**：将 `summary.text` 作为“历史会话背景摘要”，紧接 `recent_turns` 中的最近 2 轮原文作为“近期对话上下文”送入 Prompt，既控制 Token 预算又保留近期指代连贯性。

---

### 4.3 私有记忆召回：超时控制与降级方案

`POST /v1/memory/private/recall` 用于为私有 Agent（如 `uclaw`、`ha_agent`）召回跨 `thread_id` 的个人长期事实/偏好（按 `(owner_id, home_id, agent_id)` 严格隔离，上限 200 条，自动过滤已过期的 `validity_date` 记忆）。

#### 1) `timeout_ms` 超时参数规则

| 调用方传入 `timeout_ms` | 实际行为 | `retrieval_method` | `degraded` / `reason` |
| :--- | :--- | :--- | :--- |
| `1` ~ `180000`（合法正整数） | 以该毫秒数限制大模型 `select_memory` 最大耗时 | 成功：`"model"`<br>超时：`"bm25_decay_fallback"` | 成功：`false` / `null`<br>超时：`true` / `"deadline_exceeded"` |
| `0` 或负整数（如 `-1`） | **直接跳过大模型**（也不加载近期对话），立即执行降级召回 | `"bm25_decay_fallback"` | `true` / `"model_bypassed"` |
| 省略或非法值（`null`、小数、字符串、布尔、`> 180000`） | **自动回退默认值 `3000` ms（3s）**（对应配置 `[recall].timeout_ms`） | 同上 | 同上 |

#### 2) 正常路径与超时降级方案

- **正常路径（`retrieval_method: "model"`）**：
  1. 先从全部未过期私有记忆中做两路粗召合并去重：BM25 相关性 Top N（默认 `20`，可配置 `[recall].bm25_candidates`）+ 使用热度/衰减分 Top M（默认 `10`，可配置 `[recall].score_candidates`）；
  2. 将候选集与最近 3 轮私有对话送入本地大模型 `select_memory`（严格受 `timeout_ms` 预算控制），精准挑选最多 **5 条**；
  3. 命中后更新对应条目的 `usage`（`access_count`、`recall_count`、`last_recalled_at_ms`），且统计更新与记忆内容 `revision` 解耦，不会引发并发冲突。
- **降级方案（`retrieval_method: "bm25_decay_fallback"`）**：
  - 触发条件：`timeout_ms <= 0`（`model_bypassed`）、大模型超时（`deadline_exceeded`）、模型不可用或返回非法 ID（`model_unavailable` / `invalid_model_output`），或召回期间记忆被后台维护修改（`memory_changed_during_recall`）；
  - 降级算法：直接在进程内对全部有效私有记忆执行 **BM25 相关性 + 时间衰减综合打分（`retrieval::rank`）**，取 Top **5 条**返回（耗时通常 `< 5ms`），同时完整保留 `degraded: true` 与 `reason` 供客户端观测与埋点。

---

### 4.4 私有上下文召回：超时/轮次/字节控制与降级方案

`POST /v1/context/private/search` 用于在单个 `thread_id` 的私有对话历史中按语义/日期/关键词回溯历史执行记录（包含 `user`、`tool`、`assistant` 完整轮次），按 `(owner_id, home_id, thread_id, agent_id)` 严格隔离。

#### 1) 三大核心参数说明

| 参数 | 默认值 | 有效范围 | 作用与截断表现 |
| :--- | :---: | :---: | :--- |
| `timeout_ms` | `3000`（3s） | 正整数 `1..=180000`；`<= 0` 直绕降级；非法值默认 `3000` | 限制 `search_plan` 大模型规划的最大耗时；`<= 0` 直接跳过大模型执行 FTS5+BM25 降级；超时自动切换降级，绝不长时间阻塞前台。 |
| `max_turns` | `10` | `1..=100` | 限制最多返回的完整 `user -> [tool...] -> assistant` 对话轮次数。超出时停止追加，响应中 `truncated: true`、`limit_reason: "max_turns"`。 |
| `max_bytes` | `4096`（4 KB） | `1..=1048576`（1 MiB） | 限制返回轮次中所有消息 `content` 的 UTF-8 字节总和上限（以完整轮次为单位累计，不截断半轮）。超出时停止追加，响应中 `truncated: true`、`limit_reason: "max_bytes"`，实际字节数见 `content_bytes`。 |

#### 2) 正常路径与超时降级方案

- **正常路径（`retrieval_method: "model"`）**：
  - 轻量策略先跳过无检索价值的纯寒暄/指令（返回 `retrieval_required: false`）；
  - 否则调用本地大模型 `search_plan` 生成 `date_term` 与 `keywords`，经日期语法严格解析为绝对时间窗口及实体属性配对后，通过 SQLite FTS5 + 字面匹配返回完整轮次。
- **超时/直绕降级方案（`retrieval_method: "fts5_bm25_fallback"`）**：
  - 当模型超时（`reason: "deadline_exceeded"`）或调用方显式传 `timeout_ms <= 0`（`reason: "model_bypassed"`）时，自动执行如下 4 步确定性降级：
    1. **日期泛词提取与包含去重**：复用内置日期泛词表/语法直接从原始 `query` 提取所有合法的历史/当天日期泛词作为 `date_term`；若匹配到多个存在包含关系的泛词，**仅保留更长的泛词**（例如同时匹配 `"上上周"` 和 `"上周"` 时保留 `"上上周"`，同时匹配 `"上月5号"` 和 `"上月"` 时保留 `"上月5号"`），并解析为绝对时间戳区间（时区由 `[recall].timezone` 决定，默认 `Asia/Shanghai`）；
    2. **原始 Query 剥离日期与分词**：按原始字节偏移将所有已匹配的日期片段从原始 `query` 中剥离（不破坏非日期中文数字，如 `"三天前去三亚"` 剥离后保留 `"去三亚"`），再剔除中/英/德停用词与疑问词进行分词；
    3. **SQLite FTS5 + BM25 检索**：使用分词后的关键词构造 scoped FTS5 bigram `MATCH` 查询，并结合 `bm25(private_messages_fts, 0.0, 1.0)` 按相关性排序（支持单字 `instr` 兜底与纯日期时间范围兜底）；
    4. **轮次装配与预算裁剪**：将命中的任意消息映射回所属的完整 `user -> [tool...] -> assistant` 轮次，按 BM25 相关性从高到低挑选并严格满足 `max_turns` 与 `max_bytes` 约束，最终按时间正序输出 `turns` 与平铺的 `messages`。

---

## 5. A36–A37 融合数据链路与完整调用时序指南

### 5.1 角色职责与数据流分工

在 A36–A37 融合架构下，一次完整的用户请求由 **`master-agent` 总控编排**、**`ha_agent`（家居控制执行）** 与 **`uclaw`（综合任务/工具执行）** 协同完成，各自通过自己的 UDS Socket 接入 `agent-session-service`：

- **`master-agent`（`master.sock`，`public_writer = true`）**：
  - 收到用户原始 `query` 后，**立即**以 `role: "user"` 写入 `/v1/messages`；
  - 召回公共上下文 `/v1/context/public` 与公共记忆 `/v1/memory/public/recall`，结合摘要、近 2 轮公开对话与用户偏好完成任务拆解与编排；
  - 等待 `ha_agent` / `uclaw` 返回执行结果后，参考 `reply_preferences` 与 `locale_preference` 总结生成最终答复给用户，并**立即**以 `role: "assistant"` 写入 `/v1/messages`（自动闭环本轮并触发公共滚动摘要与公共记忆后台维护）。
- **`ha_agent`（`ha_agent.sock`，`public_writer = false`）**：
  - 拿到 `master-agent` 下发的子任务后，**立即**将子任务 `query` 以 `role: "user"` 写入 `/v1/messages`；
  - 调用 `/v1/memory/public/recall` 获取 `device_aliases`、`clarification_defaults`、`media_preferences`、`volume_preference`、`locale_preference` 用于 **Grounding**（按需补充 `/v1/context/public` 或自身私有召回）；
  - 执行过程中每产生一次工具调用/执行结果，直接以 `role: "tool"` 写入 `/v1/messages`；
  - 任务执行完毕后，以 `role: "assistant"` 写入 `/v1/messages`（自动闭环本轮并触发 `ha_agent` 私有记忆维护），同时将执行结果交回 `master-agent`。
- **`uclaw`（`uclaw.sock`，`public_writer = false`）**：
  - 拿到 `master-agent` 下发的子任务后，**立即**将子任务 `query` 以 `role: "user"` 写入 `/v1/messages`；
  - 按需并行召回公共上下文 `/v1/context/public`、自身私有记忆 `/v1/memory/private/recall`、近期私有对话 `/v1/context/private/recent` 或历史私有检索 `/v1/context/private/search`；
  - 多步推理与工具调用过程中，将工具调用与返回结果持续以 `role: "tool"` 写入 `/v1/messages`；
  - 任务完成后以 `role: "assistant"` 写入 `/v1/messages`（自动闭环本轮并触发 `uclaw` 私有记忆维护及后续 Dream 整理），并将最终结果交回 `master-agent`。

### 5.2 完整接口调用时序参考示意图

```mermaid
sequenceDiagram
    autonumber
    actor User as 用户
    participant Master as master-agent (master.sock)
    participant Session as agent-session-service (SQLite + 异步维护)
    participant HA as ha_agent (ha_agent.sock)
    participant UClaw as uclaw (uclaw.sock)

    User->>Master: 发送原始 Query

    rect rgb(235, 245, 255)
        Note over Master,Session: 阶段 1：总控入口落盘与公共上下文/记忆召回
        Master->>Session: POST /v1/messages (role="user", 原始 Query)
        Session-->>Master: 200 {completed: false}（异步入队公共 memory 预提）
        par 并行召回公共上下文与公共记忆
            Master->>Session: POST /v1/context/public (thread_id)
            Session-->>Master: 200 {summary(<=4KB), recent_turns(近2轮)}
        and
            Master->>Session: POST /v1/memory/public/recall (thread_id, query)
            Session-->>Master: 200 {6类公共记忆: reply_preferences / locale_preference 等}
        end
        Note over Master: 任务编排：拆分子任务分发给 ha_agent / uclaw
    end

    par 阶段 2A：ha_agent 家居控制执行链路
        Master->>HA: 下发家居控制子任务 Query
        HA->>Session: POST /v1/messages (role="user", 子任务 Query)
        Session-->>HA: 200 {completed: false}
        HA->>Session: POST /v1/memory/public/recall (thread_id, 子任务 Query)
        Session-->>HA: 200 {device_aliases, clarification_defaults, media_preferences, volume_preference, locale_preference}
        Note over HA: Grounding 接入 5 类公共记忆：别名映射、免反问默认、媒体过滤、音量限幅与语种对齐
        opt 需要多轮指代或私有历史时按需调用
            HA->>Session: POST /v1/context/public 或 /v1/memory/private/recall
            Session-->>HA: 200 上下文 / 私有记忆
        end
        loop 工具调用过程（0..N 次）
            HA->>Session: POST /v1/messages (role="tool", 工具调用与执行结果)
            Session-->>HA: 200 {completed: false}
        end
        HA->>Session: POST /v1/messages (role="assistant", 子任务完成结果)
        Session-->>HA: 200 {completed: true}（自动回溯上一条 user 闭环轮次）
        HA-->>Master: 交付家居控制执行结果
    and 阶段 2B：uclaw 综合任务执行链路
        Master->>UClaw: 下发综合任务子任务 Query
        UClaw->>Session: POST /v1/messages (role="user", 子任务 Query)
        Session-->>UClaw: 200 {completed: false}
        par 按需并行召回公共上下文、私有记忆与私有上下文
            UClaw->>Session: POST /v1/context/public (thread_id)
            Session-->>UClaw: 200 {summary, recent_turns}
        and
            UClaw->>Session: POST /v1/memory/private/recall (query, timeout_ms=3000)
            Session-->>UClaw: 200 {memories(Top5), degraded?, retrieval_method}
        and
            UClaw->>Session: POST /v1/context/private/search (query, max_turns, max_bytes, timeout_ms)
            Session-->>UClaw: 200 {turns, messages, truncated?, retrieval_method}
        end
        loop 多步工具执行过程（0..N 次）
            UClaw->>Session: POST /v1/messages (role="tool", 工具调用与返回)
            Session-->>UClaw: 200 {completed: false}
        end
        UClaw->>Session: POST /v1/messages (role="assistant", 子任务最终结果)
        Session-->>UClaw: 200 {completed: true}（闭环轮次，入队私有 memory / dream）
        UClaw-->>Master: 交付综合任务执行结果
    end

    rect rgb(240, 250, 240)
        Note over Master,Session: 阶段 3：总控汇总答复与公开轮次闭环
        Note over Master: 结合 reply_preferences + locale_preference 汇总生成最终回复
        Master-->>User: 返回最终答复
        Master->>Session: POST /v1/messages (role="assistant", 最终回复)
        Session-->>Master: 200 {completed: true}（闭环本轮，异步触发公共 summary 精炼与公共 memory 维护）
    end
```

### 5.3 客户端接入最佳实践 Checklist

1. **`thread_id` 统一透传**：`master-agent`、`ha_agent`、`uclaw` 在同一次用户会话中应使用同一个 `thread_id`，这样私有 Agent 才能通过 `/v1/context/public` 读到 `master-agent` 维护的当前线程摘要与近 2 轮公开对话，同时各 Agent 的私有消息因 `agent_id` 隔离互不干扰。
2. **严格遵守 `user` 先行与 `role` 标注**：任何 `tool` 或 `assistant` 消息写入前，当前 `(owner_id, home_id, thread_id, agent_id)` 必须已有前置 `user` 消息；无需自行维护 `ordinal` 和 `final_message`，服务端严格以 `user -> [tool...] -> assistant` 自动成轮。
3. **为每条消息生成唯一 `message_id`**：网络抖动重试时复用同一个 `message_id`，服务端自动做幂等去重（`duplicate: true`），避免重复写盘与重复触发维护。
4. **合理设置 `timeout_ms` 保障端到端时延**：
   - 实时语音/强交互场景（如快速控制或低延迟要求）：私有召回可传 `timeout_ms: 1500`~`3000`，甚至在极端高负载下传 `timeout_ms: 0` 跳过大模型直走毫秒级 BM25 / FTS5 降级；
   - 离线或复杂深度任务：可适当放宽 `timeout_ms`（如 `5000`~`15000`），最大支持 `180000` ms。
5. **优雅处理 `degraded: true` 与 `truncated: true`**：
   - 当 `/v1/memory/private/recall` 或 `/v1/context/private/search` 返回 `degraded: true` 时，返回的 `memories` / `turns` 依然是有效的降级检索结果，可直接送入模型上下文使用，同时建议上报 `reason` 与 `retrieval_method` 用于可观测性监控；
   - 当 `/v1/context/private/search` 返回 `truncated: true` 时，可根据 `limit_reason`（`"max_turns"` / `"max_bytes"`）按需调整查询范围或预算参数。
