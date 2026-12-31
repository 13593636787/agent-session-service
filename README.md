# agent-session-service

面向 HA Agent、Master Agent、UClaw 及可扩展多 Agent 的端侧统一会话与长期记忆底座服务，基于 Rust、HTTP/1.1 over UDS、SQLite WAL + FTS5 以及端侧 `Qwen3.5-4B`（兼容无上限云端大模型）。

当前私有记忆采用**单用户可配置分区上限（`[maintenance].max_private_memories` 默认 `200` 条，显式 `.md`/KV 与对话记忆完全平权共享统一 5 级容量淘汰与召回链路，并支持 `0` 无上限万级 SQLite FTS5 `private_memories_fts` 毫秒级检索）的单层 `private_memories` 架构**，并原生支持 **中/英/德/意/法/西 6 语**：`POST /v1/messages`（统一采用 `messages` 消息列表 `1..=64` 条单事务原子写入，`verified` + `manage_memory: true`）对**全部 Agent（含 `master-agent`、`ha_agent`、`uclaw` 等）统一执行「公共优先 → 私有回退」维护流水线**——先执行公共记忆前置过滤与提取（同家庭 `home_id` 跨 Agent 串行），命中公共变更即终止，未命中则回退至各自隔离的单次高保真私有记忆提取（`evidence → text` 证据锚定、绝对事件日期固化、双维 10 触发词）与 `autoDream`；公共记忆严格维护面向家庭设备与助手执行的六类结构化偏好。

## 文档导航

- [整体设计与全生命周期架构](DESIGN.md)
- [客户端 API 指南：21 接口契约、召回/降级机制与 A36/A37 调用时序](AGENT_SESSION_SERVICE_API.md)
- [统一评测体系、全模块实测与公测集（LoCoMo / LongMemEval / PrefEval）对比报告](AGENT_SESSION_SERVICE_TEST.md)
- [功能规格与验收合同](SPEC.md)
- [统一四层评测目录说明与一键执行命令](evaluation/README.md)
- [194 NAS 更新部署：从交叉编译到接口验收与回退](docs/DEPLOY_194.md)
- [主流 Agent 记忆框架调研对比](docs/AGENT_MEMORY_FRAMEWORKS_SURVEY.md)

## 编译与启动

在本项目根目录执行（Rust 1.96 或以上）：

```sh
cargo build --release --locked
cargo test --locked -- --test-threads=4
python3 evaluation/runners/test_prompt_contracts.py
cargo clippy --all-targets --locked -- -D warnings -A clippy::nonminimal_bool

mkdir -p data
cp config/service.example.toml data/service.toml
# 按现场实际值填写模型 UDS、Agent UID、服务 socket 和数据库路径
./target/release/ug-agent-sessiond --config data/service.toml
```

生产环境每个 Agent 使用独立受信 UID、独立 UDS Socket 和显式的 `public_writer` 配置。标准配置由 `master-agent` 承担公共会话线程、滚动摘要与显式 `/v1/memory/public` 写删（`public_writer = true`），同时全部 Agent 在 `POST /v1/messages` 上共享统一的「公共优先 → 私有回退」自动记忆维护并各自拥有独立私有记忆分区；新增 Agent 只需追加 `[[agents]]`。

## 核心能力与架构边界

- **上下文管理**：公共上下文支持可配置滚动日常笔记（`[maintenance].summary_enabled` 默认 `true`，关闭时零摘要任务/零模型调用；`[maintenance].summary_max_bytes` 默认 `4096`，支持 `1024..=65536`）与最近完整两轮对话；私有上下文支持指定近轮数、6 语自然日期泛词（含单日时段/时刻）精确检索与无属性词表两阶段双通道 FTS5+BM25F 降级（`< 5ms`）。
- **公共记忆（6 类执行偏好）**：支持设备别名（含 6 语正/反向方向纠偏）、澄清默认、媒体偏好、音量上限、语言与回复风格；`POST /v1/memory/public/recall` 面向三档安全主体开放只读投影（`unverified_voice` 与 `device_public` 仅返回 `scope_type = "home"` 的设备别名与澄清默认，4 类个人偏好强制置空）。
- **单次高保真私有记忆维护（Extract + autoDream）**：
  - `extract_private` 采用单次 LLM 调用完成 `evidence` 原文证据先行锚定、`320B` 软引导 / `512B` 硬上限精炼正文、相对时间向绝对日历日期（`event_start_ymd` / `event_end_ymd`）固化及最多 `10` 个双维 `recall_triggers`（5 个口语同义词 + 5 个零词面场景/品类锚点）生成；按 `max_context_tokens` 自适应三档候选打包（`14 / 22 / 32` 条），万级大库先经 `private_memories_fts` Top-128 粗筛再做精排，未选中存量记忆 100% 原样保留；
  - **单用户 200 条记忆上限与零额外 LLM 调用 6 级淘汰过滤**：单分区 `(owner_id, home_id, agent_id)` 默认保留至多 `200` 条对话私有记忆（严格处于 `<= 256` 全量内存 BM25F 最优甜点区，杜绝长年运行后单库膨胀导致零词面/指代/时序/多跳/推荐五大场景退化）；超限时在不增加任何大模型调用的前提下，按「过期 `validity_date` → Tier 0 超 45 天未复访一次性历史情节事件与助手套话 → Tier 1 久远未访问普通琐事 → Tier 2 常态偏好/家庭关系/设备耗材与高频确认事实 → Tier 3 7 天新近与未来日程事件 → Tier 4 过敏/忌口/医疗/生日等高敏安全红线」逐级淘汰，同级内按 45 天半衰期热度与过往事件账龄折旧排序；
  - UClaw 等显式写入的 KV / `.md` 记忆永久豁免条数上限淘汰，且 `extract_private` 与 `autoDream` 对显式 KV 条目严禁覆写正文、合并或删除（`autoDream` 最多仅为其补充 `recall_triggers` 且不递增 `row_revision`）；
  - **A36/A37 融合底座第四节对齐**：完整支持标准 `OpenID + threadId` 统一会话模型、音箱语音设备会话（`threadType = voice/audio` 或 `x-session-source: voice`）长期记忆默认只读门控、设备标识 `deviceId` 绑定、客户端会话列表 `excludeVoice=true` 过滤与删会话四层单点级联清理。
- **私有记忆六维增强召回与 `< 5ms` 自适应降级**：有模型路径经三路粗召（BM25F Top 12 + 近轮上下文 Top 4 + 独立封顶热度 Top 3）送 `select_memory` 挑选最多 5 条（默认 `4s` 超时，`timeout_ms <= 0` 直绕降级）；四字段 BM25F 无模型降级路径系统性补齐 **① 尺度无关 A/B 条件上下文隐式指代路由、② 双维触发词 + 语料验证复合词/专名昵称零词面召回、③ 绝对日期固化 + 无裸数字日期词元 + 析取对比均衡交错时序召回、④ 受控查询残差驱动的二跳实体桥接多跳召回、⑤ 高频主体词阻尼 + 多槽位自适应相对截断（`3 → 6/10/12` 槽位）与互补词救援、⑥ 6 语开放式推荐常态偏好画像补充**。
- **21 接口统一底座（Schema v21）**：涵盖零模型 `< 5ms` 四源并发融合视图 `POST /v1/recall/fused`、统一双表记忆 CRUD（`/v1/memory/public` & `/v1/memory/private`）、公共线程管理（`/v1/threads*`）、对话写入（`/v1/messages`）、Agent 自由轨迹（`/v1/private-entries`，含 `ephemeralSessionId` 30 分钟 TTL）、上下文检索（`/v1/context/*`）、健康探针（`/healthz`）及管理员合规擦除（`/v1/admin/subjects/{owner_id}:purge`）。

## 源码目录结构

- `src/api.rs`、`src/api/`、`src/server.rs`：UDS 进程身份鉴权、三档安全分级与 21 个 HTTP 路由处理；
- `src/lifecycle.rs`：后台分区任务编排（「公共优先 → 私有回退」维护、`autoDream`、滚动摘要）；
- `src/extraction/`：公共 6 类偏好准入与别名方向纠偏、私有全信任模型单次/分段顺序提取与交错候选打包；
- `src/memory_stages/dream.rs`：`autoDream` 周期冲突消解、合并与触发词扩写；
- `src/retrieval.rs`、`src/recall.rs`：6 语 fielded BM25F、A/B 条件上下文路由、多槽位自适应截断、常态偏好画像补充与前后台分片熔断保护；
- `src/dates/`、`src/text_norm.rs`、`src/shared.rs`、`src/private_policy.rs`、`config/policies/`：6 语自然日期解析、5 步 Snowball 词干化与编译期内嵌的 6 语公共/私有正则门禁策略包；
- `src/store/`：SQLite WAL 单写多读池、Schema v21 幂等迁移、FTS5 同步索引、分区任务队列与异步 `TouchBuffer`；
- `src/model.rs`、`src/model/`：4096/无上限动态上下文裁剪、三层 JSON 语法/语义恢复与升温重试；
- `prompts/v2/`：中英双语 V2 系统提示词（`zh` / `en`）；
- `evaluation/`：统一四层评测数据集与自动化对比执行器（详见 [`evaluation/README.md`](evaluation/README.md)）；
- `scripts/`：194 NAS 打包、升级、冒烟与模型代理运维脚本。

## 统一四层评测快速命令

```sh
# 1. 395 条确定性模块门禁（前置过滤 + 召回跳过 + A/B 路由，毫秒级）
cargo run --release --locked --example module_gate_eval < evaluation/modules/prefilter_and_routing_395.json

# 2. 统一共享评测集（44 题 8 大维度：ass_memory vs ass_fused vs mem0 双模式同台对比）
python3 evaluation/runners/run_shared_benchmark.py --mode constrained_4096 --tag dev_check
python3 evaluation/runners/run_shared_benchmark.py --mode unconstrained --tag cloud_check

# 3. 权威公测集（PrefEval / LongMemEval / LoCoMo）快速回归、盲测防过拟合抽检与云端全量对比
python3 evaluation/runners/public_benchmarks/runner_dev_fast.py --run-tag dev_check --mode dev_fast
python3 evaluation/runners/public_benchmarks/runner_dev_fast.py --run-tag blind_check --mode held_out_spot
python3 evaluation/runners/public_benchmarks/runner_cloud_unconstrained.py --run-tag cloud_full --benchmarks prefeval longmemeval locomo

# 4. 端侧 Qwen3.5-4B 中/英文系统提示词对比 & 六语百轮端到端防过拟合验证
python3 evaluation/runners/run_multilingual_6lang.py --prompt-language zh --out evaluation/results/multilingual_6lang_e2e100_prompt_zh.json
python3 evaluation/runners/run_multilingual_6lang.py --prompt-language en --out evaluation/results/multilingual_6lang_e2e100_prompt_en.json
```
