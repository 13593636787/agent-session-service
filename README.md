# agent-session-service

面向 HA Agent、Master Agent、UClaw 及可扩展 Agent 的端侧会话与记忆服务，使用 HTTP over UDS、SQLite 和端侧 Qwen3.5-4B。

当前私有记忆采用**单一 memory 集合（每分区上限 200 条）**并原生支持 **中/英/德/意/法/西 6 语**：`POST /v1/messages`（`verified` + `manage_memory: true`）对**全部 Agent（含 `master-agent`、`ha_agent`、`uclaw` 等）统一执行「公共优先 → 私有回退」维护流水线**——先执行公共记忆前置过滤与提取（同家庭 `home_id` 跨 Agent 串行），命中公共变更即终止，未命中则回退至各自隔离的私有记忆提取与 `autoDream`；取消三层架构及独立 verify 链。公共记忆严格维护面向设备/助手执行的六类结构化偏好。

## 文档

- [194 NAS 更新部署：从交叉编译到接口验收与回退](docs/DEPLOY_194.md)
- [整体设计与全生命周期架构](DESIGN.md)
- [客户端 API 指南：逐接口示例、召回/降级机制、A36/A37 调用时序与 Langfuse 透传](AGENT_SESSION_SERVICE_API.md)
- [全模块及 6 语实测报告与 Langfuse 评测标准](AGENT_SESSION_SERVICE_TEST.md)
- [功能规格与验收合同](SPEC.md)
- [Langfuse 可观测与评测看板使用指南](LANGFUSE_GUIDE.md)

## 运行

在本项目根目录执行，使用 Rust 1.96 或以上：

```sh
cargo build --release --locked
cargo test --locked -- --test-threads=4
python3 -m unittest discover -s scripts -p 'test_*.py'
cargo clippy --all-targets --locked -- -D warnings
mkdir -p data
cp config/service.example.toml data/service.toml
# 按现场实际值填写模型 UDS、Agent UID、服务 socket 和数据库路径。
./target/release/ug-agent-sessiond --config data/service.toml
```

生产环境每个 Agent 使用独立受信 UID、socket 和一个显式的 `public_writer` 配置。标准配置由 `master-agent` 承担公共会话线程、滚动摘要与显式 `/v1/memory/public` 写删（`public_writer = true`），同时全部 Agent（含 `master-agent`、`ha_agent`、`uclaw`）在 `POST /v1/messages` 上共享统一的「公共优先 → 私有回退」自动记忆维护并各自拥有独立私有记忆分区；新增 Agent 只需追加 `[[agents]]`。示例不包含密码或 OpenID。NAS 上现有模型不由本服务安装或替换；`[langfuse].enabled` 默认为 `false`（关闭时零网络/零开销）。

## 能力与边界

公共上下文支持可配置滚动日常笔记（`[maintenance].summary_enabled` 全局开关，默认 `true`，关闭时零摘要任务/零模型调用；`[maintenance].summary_max_bytes` 动态压缩阈值，默认 `4096`，支持 `1024..=65536`）和最近两轮；私有上下文支持指定近轮数、6 语日期泛词精确检索与支持隐式指代补全的 FTS5+BM25 降级。公共记忆支持设备别名（含 6 语正/反向方向纠偏）、澄清默认、媒体、音量、语言与回复偏好，`POST /v1/memory/public/recall` 已面向 `unverified_voice` 与 `device_public` 放开只读访问（仅返回 `scope_type = "home"` 的 `device_aliases` 与 `clarification_defaults`，其余 4 类个人项置空、`media_matched: false`）。私有记忆跨 thread 复用，按 4 层规则淘汰（过期 → 安全/过敏保护 → 7 天确认冷静期 → 平滑衰减 `score`），删除会话不删除记忆。

私有召回采用三路粗召（6 语 fielded BM25F Top 12 + 近 1–2 轮用户上下文 BM25F Top 4 + 独立封顶平滑 `score` Top 3），由 LLM 选最多 5 条；默认 `4s` 模型超时（`[recall].private_memory_timeout_ms`，支持单次请求 `timeout_ms` 覆盖，`<= 0` 直绕降级），超时、熔断或异常时自动走 6 语追问虚词清洗 + 尺度无关 $\text{IDF}_{\max}(N)$ 准入 + 有界乘法弱加成与条件上下文降级（`< 5ms`，且降级仅记审计 `recall_count` 不刷新热度，并在 Langfuse 全链路追踪虚词命中与边界判定参数）。`GET /v1/memory/private` 返回统一 `memories`、`revision`、`content_bytes` 与 `limits`，不再返回旧的 profile/active/outdated。

## 源码

`src/lifecycle.rs` 编排任务；`src/extraction/` 负责公共/私有提案准入与别名方向兜底；`src/memory_stages/dream.rs` 负责单次整理与冷记忆轮巡；`src/memory.rs` 负责平滑衰减评分与 4 层容量淘汰；`src/retrieval.rs` 和 `src/recall.rs` 负责 6 语 fielded BM25F、乘法降级、隐式指代补全与熔断保护；`src/store/` 负责持久化、游标、分区队列与异步 `TouchBuffer`；`src/langfuse.rs` 负责可选全链路可观测性与 Prompt 托管；`prompts/` 为系统提示词（`v2` 为默认，`v1` 封存归档）。

## 版本 2：单层记忆，Extract + Dream

私有记忆使用单一 memory 集合；Extract（`BM25F Top 30 + Recent Top 5 + Score Top 5`，200B 软引导/512B 硬上限，无损紧凑载荷）更新现有记忆，独立 Dream（`变更 ≤ 10 + BM25F ≤ 25 + 冷记忆轮巡 Top 5`，总计 ≤ 30 条且记忆 ≤ `1300` tokens / 对话 ≤ `450` tokens 先到为准）按游标后有效用户对话合并、清理与补全 `recall_triggers`。全部模型调用统一受可配置 `[model].max_context_tokens`（默认 `4096`）硬上限控制，在保留高质量 V2 全量提示词的前提下平衡动态输出余量，并支持 HTTP 500/400 Token 超限自动裁剪重试与局部残余反引号 JSON 恢复。Qwen 维护任务（公共/私有 Extract、Dream）默认指定 `id_slot=3`，召回默认由服务端自动分配槽位；通过 `[model.slots]` 配置，JSON 格式纠正沿用同一槽位。
## A36/A37 底座能力与 21 接口统一架构（Schema v17）

除上述 LLM 认知记忆与上下文管理外，服务现提供 **21 个正交 HTTP over UDS 接口**（含 1 个零模型 `< 5ms` 四源并发融合视图 `POST /v1/recall/fused`），完整覆盖会话读写与双表记忆底座需求：
- **零模型一体化融合视图（`POST /v1/recall/fused`）**：单次并发返回 `recent_turns`、`public_memory`、降级 `private_memory` 与去重降级 `private_context`（`model_free: true`、`model_invocations: 0`，均耗 ~3ms，强制 `verified` + 本 Agent 隔离）。
- **统一双表长期记忆（`/v1/memory/public` & `/v1/memory/private`）**：底层仅维护两张记忆表——公共记忆 `shared_memories`（严格限定 6 类设备/助手执行偏好，显式 `PUT/DELETE` 仅 `public_writer` + `verified` 可写，`POST /v1/messages` 自动维护对全部 `verified` Agent 统一按「公共优先 → 私有回退」执行并按 `home_id` 串行）与私有记忆 `private_memories`（纯文本存储，各 Agent 含 `master-agent` 各自独立隔离，支持 `id` 与 `(namespace, memory_key)` 双路径 CAS 增删改查及 `?all=true` 清空）。各 Agent 显式写入的私有记忆（含 UClaw 显式归档规则及虚拟 `MEMORY.md` 磁盘映射）与模型自动提取的记忆一视同仁，同等参与 `extract_private`、`autoDream` 与 `/v1/memory/private/recall`。
- **对话级记忆托管开关（`manage_memory`，默认 `true`）与可配置摘要维护**：`POST /v1/messages` 统一承接三档安全分级的对话写入；在 `verified` 档位下 `manage_memory: true` 自动触发「公共优先 → 私有回退」记忆提取、`autoDream` 及滚动摘要（摘要受 `[maintenance].summary_enabled` 与 `[maintenance].summary_max_bytes` 全局动态控制），设为 `false` 时仅做对话持久化与 FTS5 检索，便于 UClaw 等自主维护记忆的 Agent 桥接虚拟 `.md` 文件。
- **三档主体安全分级与家庭/用户双域共享记忆**：`verified` / `unverified_voice` / `device_public` 硬隔离；`device_aliases` / `clarification_defaults` 按 `home_id` 共享（三档均可通过 `GET /v1/memory/public` 与 `POST /v1/memory/public/recall` 只读消费，非 `verified` 强制置空 4 类个人项且 `media_matched: false`），个人偏好按用户隔离；`admin.sock` 提供 `POST /v1/admin/subjects/{owner_id}:purge` 合规擦除。
- **精简公共线程与自由轨迹**：保留核心线程读写（`GET/PUT /v1/threads`、`DELETE /v1/threads/{thread_id}`、`GET /v1/threads/{thread_id}/messages`）、自由轨迹表 `agent_private_entries`（`GET /v1/private-entries` 查询与 `POST /v1/private-entries` 写入/`clear: true` 清理，含 `ephemeralSessionId` 30 分钟 TTL），以及 `--console-config` `${storage_path}` 展开与 CLI 覆盖参数。详细 21 接口文档与 2,500 例跨数据集验收报告见 `DESIGN.md`、`AGENT_SESSION_SERVICE_API.md` 与 `AGENT_SESSION_SERVICE_TEST.md`。
