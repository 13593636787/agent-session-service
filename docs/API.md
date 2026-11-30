# HTTP over UDS 接口

当前守护进程为 `ug-agent-sessiond`。客户端通过 Unix Domain Socket 发送 HTTP/1.1 + JSON；没有 TCP 监听器。路径中的 `http://localhost` 只是 HTTP 请求目标，连接实际由 `--unix-socket` 指定。

本文描述当前独立服务的实际合同。虽然路由使用 `/v1/` 前缀，它不兼容此前 storage-only 设计的 `/v1/threads`、`/v1/views/turn-context` 等接口；接入方需要按本合同改造。旧数据库不能直接覆盖新库，见 [存储与迁移](STORAGE.md)。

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

## 公共请求格式

除探活外，所有接口为 POST，请求与响应均为 JSON。未知 JSON 字段被拒绝。

```json
{"thread_id":"thread-demo","agent_id":"uclaw"}
```

需要 query 的接口增加：

```json
{"thread_id":"thread-demo","query":"昨天约定的归档规则是什么？"}
```

`thread_id` 非空、最多 256 UTF-8 字节，不能含控制字符。query 非空、最多 8192 字节，不能包含 NUL。记忆接口中的 thread 只用于来源/最近上下文，不限制跨 thread 的持久记忆读取。

普通 Socket 请求体最多96KiB，admin最多4096字节。默认HTTP总超时5000ms；私有记忆模型等待最多2000ms，额外100ms用于存储和装配，总预算默认2100ms。其他召回使用 recall.timeout_ms（默认2000ms）。模型超时不代表全接口能硬保证2秒内返回。

## 接口一览

| 路径 | body 附加字段 | 成功响应主体 |
| --- | --- | --- |
| `GET /healthz` | 无 | `{"status":"ok"}` |
| `GET /readyz` | 无 | 存储与模型 UDS 连通状态 |
| `/v1/messages` | `message` | 消息序号、duplicate、completed |
| `/v1/context/public` | 无 | 公共摘要、最近两完整轮、摘要是否落后 |
| `/v1/context/private/recent` | `turn_count` 可选 | 当前 Agent 最近指定数量完整轮，默认2轮 |
| `/v1/context/private/search` | `query`、可选 `max_turns` / `max_bytes` | 命中消息所属完整轮次，按时间升序展平 |
| `/v1/memory/public/recall` | `query` | 按类别组织的命中公共记忆与 revision |
| `/v1/memory/private/recall` | `query` | profile + 最多 5 条 active 记忆 |
| `/v1/memory/public/state` | 无 | 全部已存公共类别及版本 |
| `/v1/memory/private/state` | 无 | 当前 Agent 三层完整快照及窗口字节数 |
| `/v1/memory/write` | `turn_id` | 触发/重试已完成轮次的异步抽取 |
| `/v1/maintenance/status` | 无 | 当前 thread/Agent 的任务状态 |
| `/v1/maintenance/retry` | `turn_id`, `kind` | 重试 dead 任务 |
| `/v1/memory/clear` | `scope` | 清空 public 或 private 记忆 |
| `/v1/threads/delete` | 无 | 删除当前 owner/home/thread 的全部 Agent 对话、笔记及任务；保留记忆 |
| `/v1/admin/purge` | 无 | admin 专用：清除当前 owner/home 的所有数据 |

GET 探活无需用户 headers，但仍经过 Socket 的 UID 检查。`/readyz` 检查数据库可用和模型 UDS 能否在 200ms 内建立连接，不执行生成请求；成功包含 `model_transport_ready:true` 和 `model_inference_checked:false`，不代表模型质量已验收。

## 写入消息和澄清轮次

```json
{
  "thread_id":"thread-demo",
  "message":{
    "message_id":"turn-a-0",
    "turn_id":"turn-a",
    "ordinal":0,
    "role":"user",
    "content":"打开卧室的灯",
    "final_message":false
  }
}
```

`message_id` 和 `turn_id` 非空、最多 128 字节。`role` 可以为 `user`、`assistant` 或 `tool`；tool 永远不能标记 final_message=true。`ordinal` 从 0 开始连续递增；`final_message` 默认 false，只有 assistant 最终回复才能为 true。单消息正文最多 16 KiB，单轮所有正文合计最多 64 KiB、最多 64 条。

以下四条依次 POST 到同一个 `master-agent` Socket，构成包含澄清的一轮：

```json
{"thread_id":"thread-demo","message":{"message_id":"turn-a-0","turn_id":"turn-a","ordinal":0,"role":"user","content":"打开卧室的灯","final_message":false}}
{"thread_id":"thread-demo","message":{"message_id":"turn-a-1","turn_id":"turn-a","ordinal":1,"role":"assistant","content":"是一楼还是二楼的卧室？","final_message":false}}
{"thread_id":"thread-demo","message":{"message_id":"turn-a-2","turn_id":"turn-a","ordinal":2,"role":"user","content":"一楼，以后我说打开卧室的灯默认就是一楼","final_message":false}}
{"thread_id":"thread-demo","message":{"message_id":"turn-a-3","turn_id":"turn-a","ordinal":3,"role":"assistant","content":"已打开一楼卧室的灯。","final_message":true}}
```

每一行是独立请求，不能将四行直接当一个 JSON body。最终回复前，最近完整轮次接口不返回这一轮；最终回复成功提交后，一次返回四条消息。不要把面向用户的澄清回复标成 final，否则会提前关闭轮次。

响应示例：

```json
{"message_seq":4,"duplicate":false,"completed":true}
```

同 payload 重试返回原序号及 `duplicate:true`。复用 id/ordinal 修改内容返回 409。只有 `master-agent` 的 user/assistant 消息进入公共投影（tool 只写私有原文）；各执行 Agent 应在自己的 Socket 记录私有过程。所有 Agent 都会触发各自完整轮次的记忆维护。

## 上下文读取

公共上下文响应：

```json
{
  "summary":{"text":"","through_seq":0,"revision":0,"updated_at_ms":0},
  "summary_bytes":0,
  "summary_max_bytes":4297,
  "summary_compression_threshold_bytes":4096,
  "summary_pending":false,
  "recent_turns":[],
  "degraded":false,
  "elapsed_ms":1
}
```

实际 `recent_turns` 包含 `turn_id`、`completed_at_ms` 和 `messages`。每条消息含 `seq`、原 MessageInput 字段与 `created_at_ms`；没有被摘要替代的原话丢失。`summary_pending` 表示返回的最近消息序号超出摘要游标，调用方应把摘要与最近完整轮次一起使用。异步任务失败时旧摘要保持不变；通过维护状态接口检查 pending/dead。

私有最近上下文请求可传 `turn_count`（默认2，范围1–100）；返回 `{"recent_turns":[...],"degraded":false,"elapsed_ms":...}`，不调用模型。

私有上下文搜索先读取最近三轮的有界上下文，再调用 Qwen 生成：

```json
{"date_term":["昨天"],"keywords":["归档"]}
```

日期词必须来自当前 query，服务按配置时区确定实际日期范围；关键词为字面字符串，最多 8 个、每个 128 字节。多日期最多 4 项；日期与关键词均空时，返回 `retrieval_required:false`，不会扫描整个对话库。中英德的完整星期日期（例如 `上周五`、`last week on Friday`、`letzte Woche am Freitag`）必须完整保留，不能缩成整周。英语 `last Monday` / 德语 `letzten Montag` 表示严格早于今天的最近一个星期一。日期解析支持范围见源码与日期回归测试，不能将模型任意生成的词当成有效时间范围。

检索响应：

```json
{
  "plan":{"date_term":["昨天"],"keywords":["归档"]},
  "messages":[
    {"seq":9,"message_id":"old-0","turn_id":"old","ordinal":0,"role":"user","content":"发票按月份归档","final_message":false,"created_at_ms":1795473600000,"created_at":"2026-11-24T06:40:00+08:00"},
    {"seq":10,"message_id":"old-1","turn_id":"old","ordinal":1,"role":"assistant","content":"已记录","final_message":true,"created_at_ms":1795473600001,"created_at":"2026-11-24T06:40:00.001+08:00"}
  ],
  "retrieval_required":true,
  "turn_count":1,"content_bytes":33,"max_turns":10,"max_bytes":4096,"limit_reason":null,
  "truncated":false,
  "degraded":false,
  "elapsed_ms":620
}
```

时间值仅为结构示例，真实值由存储时间生成。默认 `max_turns=10`（1–100）、`max_bytes=4096`（1–1048576）。先选最新命中的完整轮次，再按 `(created_at_ms, seq)` 升序展平为 messages。字节数仅累计所有 content 的 UTF-8 字节，不计算 JSON 元数据。达到任一上限即停止；某轮放不下时不跳过它继续选旧轮，也不截断半轮。响应含 `turn_count`、`content_bytes`、`max_turns`、`max_bytes`、`limit_reason`（max_turns/max_bytes/null）；超限 `truncated:true`。空结果和降级也返回这些计数字段。

模型超时、非法计划或不支持的日期不会扩展成全库查询，而返回 `degraded:true`、`reason`、空 `messages`、`retrieval_required:null`。调用方应区别“无需检索”“查无结果”和“检索降级”。数据库不可用仍是 HTTP 错误。

## 公共记忆六类格式

每类别 JSON 字段严格固定。列表表示同类可并存多条；同一别名或 command 更新时合并进该类别。媒体四个字段总是同时存在，未设置项为 `[]`。

| category | value 示例 |
| --- | --- |
| `device_aliases` | `[{"alias":"宝宝房","map":"次卧"}]` |
| `clarification_defaults` | `[{"command":"打开卧室的灯","clarify":"一楼"}]` |
| `media_preferences` | `{"music_like":["民谣"],"music_dislike":["周杰伦"],"video_like":["武打片"],"video_dislike":[]}` |
| `volume_preference` | `{"defaultVolumeCap":"40"}` |
| `locale_preference` | `{"locale":"zh-Hans"}` |
| `reply_preferences` | `[{"text":"以后给我的回复要求简洁明了"}]` |

音量字段是规范十进制字符串 `"0"` 至 `"100"`，不是数字或百分号字符串。locale 只接受 `zh-Hans`、`en`、`de`。媒体喜好/不喜好同一对象不能同时存在。`null` 是内部类别删除墓碑，召回时省略；列表类别可以为空。

公共记忆仅接受当前用户明确表达且符合类别与证据规则的事实。模型返回的类别、实体、数值及证据还需确定性校验。暂时命令、假设、引用、否定记忆请求和凭据等不能仅凭模型提议写入公共记忆。不存在允许客户端任意提交 memory JSON 的直写接口。

公共召回不调用模型：

- aliases 按 query 命中别名或映射名称筛选。
- clarification_defaults 按已保存 command 的受控文本匹配筛选。
- query 命中配置中的播放、音量、推荐等媒体词时，加载 media_preferences 与 volume_preference。
- locale_preference 与 reply_preferences 始终加载已存在值。

```json
{
  "memories":{"device_aliases":[{"alias":"宝宝房","map":"次卧"}],"locale_preference":{"locale":"zh-Hans"}},
  "revisions":{"device_aliases":2,"locale_preference":1},
  "media_matched":false,
  "degraded":false,
  "elapsed_ms":1
}
```

记忆只提供上下文，不能替代设备 grounding、执行权限、确认或当前用户明确命令。

## 私有记忆与状态视图

私有召回对无信息输入短路为空，其余加载 profile，再让 Qwen 从 active 和相关、未被更正的 outdated 候选中选最多5条。命中冷条目后原子升层。返回字段为：

```json
{"profile":[],"memories":[],"revision":3,"degraded":false,"reason":null,"access_recorded":true,"elapsed_ms":450}
```

每条 `MemoryEntry` 含 id、text、tier、创建/更新/最近访问毫秒时间、source_thread_id、source_turn_id、user_asserted、evidence、superseded_by 和 usage。实际命中会更新访问时间及usage统计；读取全量候选和注入profile不算访问。

维护算法详见[MEMORY_LIFECYCLE.md](MEMORY_LIFECYCLE.md)：profile、active和冷热调度分别执行，公共笔记分精炼与超限压缩两阶段；旧dream/keep_ids协议已移除。

明确要求忘记某条私有记忆时，异步维护会删除该条目以及通过 `superseded_by` 关联的全部旧来源、合并结果和更正版本，防止遗留衍生副本。这可能连带删除同一合并项中的其他事实；无关记忆保留。原始对话仍受上下文接口管理，若需要一起删除，使用 `/v1/threads/delete`。

模型失败时，可以返回有明确词面依据的降级匹配，必须同时有 `degraded:true` 与 `reason`；无可靠命中可以返回空列表。服务会在模型完成后复查当前记忆版本；并发修改/删除时重新使用当前快照并标记 `memory_changed_during_recall`。`access_recorded:false` 表示结果已选出，但访问时间未能在预算内持久化。没有 active 候选的短路响应不含 reason/access_recorded 字段。

两个 state 接口用于查看完整持久状态，不调用模型、不根据 query 筛选、也不更新 LRU：

```json
{"categories":[{"category":"volume_preference","value":{"defaultVolumeCap":"40"},"revision":1,"updated_at_ms":1795500000000}]}
```

`/v1/memory/public/state` 返回所有**已保存**类别，包括内部 null 墓碑；未保存类别不补空记录。

```json
{
  "revision":2,
  "profile":[],
  "active":[],
  "outdated":[],
  "active_text":"",
  "active_bytes":0,
  "limits":{"active_bytes":2048,"outdated_bytes":10240,"profile_items":5}
}
```

`/v1/memory/private/state` 仅返回调用 Agent 的三层快照。`active_text` 是每条 active.text 后加换行拼成的文本投影，含最后一条的尾换行；`active_bytes` 是实际 UTF-8 长度。它不是额外权威文件；SQL 仍是事实来源。

## 异步写入、状态与重试

`/v1/messages` 写入user或assistant时即原子入队；tool仅落盘。user单条优先提取，非final assistant消费后跳过，final assistant检查对应user提取标记后决定是否整轮兜底。master的final assistant另入独立笔记队列。消息响应及查询新增只读memory_extracted布尔值。显式记忆写接口只接收已持久化的完整轮次：

```json
{"thread_id":"thread-demo","turn_id":"turn-a"}
```

`/v1/memory/write` 返回 `{"status":"pending"}`、已有任务状态，或已处理轮次的 `{"status":"complete"}`。未完成轮次返回 `turn_incomplete`，不存在返回 404，被删除屏障撤销返回 `memory_extraction_revoked`。它不能用来绕过证据校验或直接写入某条记忆。

状态响应含：

```json
{"counts":{"pending":1,"done":1},"oldest_pending_at_ms":1795500000000,"recent":[{"id":2,"kind":"summary","turn_id":"turn-a","state":"pending","attempts":0,"updated_at_ms":1795500000000,"last_error":null}]}
```

计数只包含当前 thread 和 Agent 的任务；未出现状态计数视为零。memory 按 owner/home/agent 跨 thread 串行，各 Agent 分区独立；dead 不阻塞正常队列。普通接口不泄漏其他 Agent 的任务详情。

普通维护重试请求：

```json
{"thread_id":"thread-demo","turn_id":"turn-a","kind":"summary"}
```

kind 为 `memory` 或 `summary`；summary 只允许 master-agent。成功返回该轮最早未完成事件的当前状态，dead返回409 human_review_required，须通过admin处置；memory重试允许未完成轮次，无需等待assistant。状态recent项新增message_seq标识具体消息。自动失败上限、租约及顺序保证见 [STORAGE.md](STORAGE.md)。不能把 `pending` 或 `running` 当成质量验收完成，也不能因为 HTTP 200 就忽略响应里的 degraded。

## 清空、线程删除与 admin purge

清空共享记忆仅 master-agent 可调用：

```json
{"thread_id":"thread-demo","scope":"public"}
```

清空私有记忆由各 Agent 自己调用，scope 改为 `private`。两者都跨 thread 生效，因为记忆命名空间不包含 thread；响应为 `{"status":"cleared"}`，原始对话继续保留。


`/v1/admin/purge` 只存在于 admin Socket，普通 Socket 固定返回 403。仍需可信用户 headers；body 仍要求一个合法 thread_id，但实际删除范围为整个 owner/home，而非该 thread。响应 `{"status":"purged"}`。admin Socket 另提供以下人工维护接口；普通业务路径仍拒绝。

删除和清空会撤销旧维护任务，过期模型输出不能恢复数据。不要把这些动作作为普通测试清理对生产用户执行；本地测试使用独立数据库和合成身份。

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

## 终端调用示例

以下只描述接入形状。`SESSION_SOCKET`、`SESSION_OPENID`、`SESSION_HOME_ID` 由可信本地运行环境提供；生产 OpenID 不写入脚本、日志或仓库。对话内容和 id 使用合成值。

```sh
curl --silent --show-error --fail-with-body \
  --unix-socket "$SESSION_SOCKET" \
  -H 'Content-Type: application/json' \
  -H 'x-subject-kind: user' \
  -H 'x-speaker-verification: verified' \
  -H "x-openid: $SESSION_OPENID" \
  -H "x-home-id: $SESSION_HOME_ID" \
  --data-binary '{"thread_id":"synthetic-thread","query":"打开宝宝房的灯"}' \
  http://localhost/v1/memory/public/recall
```

UDS 入口是给可信同机服务使用的接口；普通浏览器页面不应直接访问，也不应通过不鉴权的 TCP 代理公开此 Socket。

## 私有记忆与统计（schema 8）

profile最多5条（由Dream语义判断长期稳定信息，无固定字段白名单）；active正文加换行分隔符最多2048字节；outdated最多10240字节。只有master-agent维护公共六类记忆，其他身份只维护本owner/home/agent私有记忆。旧master_agent身份需迁移配置，不接受为公共别名。

每条usage包含access_count（初始1）、recall_count、last_recalled_at_ms、context_hits、last_context_hit_at_ms、cold_since_ms、last_promoted_at_ms、promotion_count、demotion_count。实际选中召回后access_count和recall_count各+1；Dream选中后access_count和context_hits各+1，recall_count不变。容量压力按 `access_count * exp(-0.1 * floor(age/24h))` 从低到高降层/删除，Dream升层/降层保持全局访问时间与age；没有七天TTL或额外优先级。

私有召回模型输入为全部active加BM25最多5条outdated；输出最多5条。不存在40条固定候选数，也不再按4096字节裁剪active。无信息问候、即时设备命令等直接返回空profile/memories。其余请求直接加载profile。超过2秒模型等待或输出失败，完整冷热集合做0.7 BM25+0.3衰减使用分归一化检索，返回degraded/reason；正文无词面匹配的条目不能靠高频入选。

完成候选选择的响应还返回retrieval_method（model或bm25_decay_fallback）、model_candidate_count、model_candidate_content_bytes、access_recorded。跳过召回或空候选的快速路径不含候选诊断字段。候选数量和正文bytes是本次请求观测，不是存储限制。完整算法、并发复核及失败路径见MEMORY_LIFECYCLE.md。

单条正文加分隔符超过active上限时，召回更新访问统计但条目保留在outdated，不截断正文。公共笔记维护前旧文本大于4096才压缩，当前轮次精炼后程序截断到200字节（含...）再追加，实际落库/返回最多4297字节。

## 笔记与分层维护元数据

公共context的summary.document版本2含has_sections、summaries/refined（text、消息序号范围）、compression_count。首次压缩前是逐轮精炼，压缩后程序添加两个固定区段标题。旧version0/1可读并惰性迁移；旧anchors/omission字段仅保留历史格式，不代表新流程有逐事实审计。详见[MESSAGE_NOTE_FLOWS.md](MESSAGE_NOTE_FLOWS.md)。

私有state各条目的usage区分真实召回与上下文预热：recall_count/last_recalled_at_ms和context_hits/last_context_hit_at_ms；promotion_count/demotion_count统计实际层级变化。只读取候选不增加计数。active上限2048字节、profile最多5项、outdated压力淘汰完全由程序执行。

`/v1/threads/delete`仅master-agent可调用，删除该owner/home/thread下所有agent上下文、公共笔记和关联任务；保留全部跨thread公共/私有记忆、revision和访问统计。其它thread原始记录保留。返回`{"status":"deleted"}`。

私有上下文检索：有检索主题但 `date_term=[]` 时，仅检索 `recall.timezone` 的当天（当地零点至次日零点，左闭右开）；不再跨所有历史日期。仅含今天日期可省略，明确的非当天日期不可丢失。两个数组均空表示无需检索。询问今天全部对话而无关键词时保留 `date_term:["今天"]` 以避免与无需检索混淆。整轮返回可能包含跨午夜的相邻消息，范围约束作用于命中的消息。

JSON模型输出恢复：严格解析 → 有界语法修复 → 必要根字段完整提取 → 最多一次模型格式纠正。重复键/不完整值/竞争对象不做猜测；首个解析错误与首个原文仅在当前调用内存中保留并作为纠正数据传回同模型，不写日志或HTTP错误。`model.json_repair_retries` 支持0或1，默认1；纠正和原调用共享总deadline，搜索/召回预算未增加。最终输出仍须通过调用方schema及证据校验。摘要压缩的纯文本输出不走JSON恢复。

检索词匹配：`recall.context_attributes` 为启动校验的通用属性后缀列表。模型把实体和属性拼接时（例如“青溪项目预算”），程序转换为同一消息内同时出现“青溪项目”和“预算”的字面条件；不会退化成只匹配“预算”。其余关键词仍逐字匹配，多个关键词组之间为OR。响应 `keyword_groups` 展示实际条件，日期/身份/整轮字节限制不变。

上下文搜索中，配置内的属性词若被模型作为独立关键词返回，会与同次提取的实体词组合检索；不会把“实体、预算”解释成“实体或任意预算”。多实体或多属性形成有界的候选组合，组合内AND、组合间OR。检索结果仍按完整轮次和内容字节上限裁剪。

维护状态 `/v1/maintenance/status` 新增 `dream_cursor`（整数 seq），按 owner/home/agent 持久保存；跨 thread 共享。它表示已提交处理的公共对话位置，不是私有消息位置或时间戳。分页与失败语义见 [Dream 游标合同](DREAM_CURSOR.md)。

## 人工维护接口（独立 admin socket）


三个接口均要求可信用户 headers，以 owner/home 限定权限。请求中的 `agent_id` 是待维护分区；无需 thread_id。普通 agent socket 不提供这些能力。管理员凭据不能由普通业务 agent 共用。

| POST 路径 | 请求 | 行为 |
|---|---|---|
| `/v1/admin/maintenance/notifications` | `{"agent_id":"uclaw"}` | 返回最多100个未处理通知；失败补偿事务异步发布、重启不丢失 |
| `/v1/admin/maintenance/inspect` | `{"agent_id":"uclaw","job_id":42}` | 查看该用户/agent的失败轮次消息及当前记忆，包括尚未完成的user轮次 |
| `/v1/admin/maintenance/resolve` | agent_id + decision | 仅处理 review 状态，记录决定并确认通知 |

重试：

```json
{"agent_id":"uclaw","decision":{"job_id":42,"action":"retry","note":"模型依赖恢复，人工批准再尝试"}}
```

丢弃任务（不删记忆）：将 action 改为 `discard`。私有手动维护示例：

```json
{"agent_id":"uclaw","decision":{"job_id":42,"action":"manual","note":"已核对原始用户陈述","expected_revision":7,"private_texts":["旅行凭证存放在书房文件柜"],"replace_ids":[],"shared":[]}}
```

`private_texts` 最多16条，每条≤512字节；`replace_ids` 最多32个，必须存在于当前分区。操作者需提供读取到的 `expected_revision`，并在该分区没有运行任务时提交，否则409。手动正文进入 active，不直接创建 profile；没有可验证用户证据的人工正文不冒充用户自述。公共手动维护只允许 master-agent 分区，使用 `shared:[{"category":"...","value":...,"expected_revision":...}]`，同样校验六类schema与类别revision。summary任务只允许重试/丢弃，不走手动记忆接口。

`/v1/maintenance/retry` 和 `/v1/memory/write` 不能绕过 review 自动恢复 dead；前者对 dead 返回409 `human_review_required`，后者返回现状。通知拉取不自动确认；成功的人工作业会确认，人工重试再次失败则重新打开通知。外部作业台需轮询该接口；本服务未绑定邮件或聊天收件人。

## 接口导航与调用示例

本文件保留独立项目的完整请求、响应、错误码及人工维护合同。逐步 curl 示例见 [RUNBOOK.md](RUNBOOK.md)；日期与整轮检索说明见 [CONTEXT_AND_NOTES.md](CONTEXT_AND_NOTES.md)，公共类别及冷热召回见 [MEMORY_ARCHITECTURE.md](MEMORY_ARCHITECTURE.md)。
