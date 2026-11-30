# `agent-session-service`：端侧会话与记忆全生命周期服务

面向 HA、UClaw 与后续 Agent 的独立基础服务，提供 **HTTP/JSON over UDS + SQLite WAL + 端侧 Qwen3.5-4B** 的上下文、记忆提取、维护、召回与删除能力。控制编排由 Master 负责；本服务管理可追溯的数据与派生记忆。

本目录是服务源码和文档的维护位置，包含完整可编译服务、系统提示词、配置、数据库迁移、回归测试及真实模型评测程序。项目独立于 HomeAgent workspace，运行不依赖原开发目录、云端 LLM、向量数据库或额外 embedding 模型。所有运行命令均从本目录执行。

文档组织参考 HomeAgent 仓库中的 master-agent POC，需求基线为 HomeAgent 联合设计第三节 与 联合规格 R7–R10。具体契约以本目录代码为准；与早期设计及 Master POC 内置存储的差异见 [集成矩阵](docs/INTEGRATION.md)。

**架构全景：** [可缩放查看](docs/ARCHITECTURE.html) · [读图说明](docs/ARCHITECTURE_MAP.md) · [SVG 矢量图](docs/assets/architecture.svg) · [PNG 高清图](docs/assets/architecture.png)

![agent-session-service 整体架构：上下文、三层记忆、BM25与衰退评分](docs/assets/architecture.png)

## 1. 三个顶层文档与阅读导航

先读 README 了解入口，再读 SPEC 确认能力与验收合同，最后读 DESIGN 理解实现。模块细节、运行手册、评测材料和架构图放在 `docs/`；系统提示词属于开发资源，独立放在顶层 `prompts/`。

```text
agent-session-service/
├── README.md           # 入口、目录、构建与运行
├── SPEC.md             # 功能、容量、隔离与验收合同
├── DESIGN.md           # 整体架构、数据流与工程约束
├── docs/               # 模块详解、API、手册、评测与架构图
│   ├── evaluation/     # 评测说明
│   └── assets/         # 架构图资源
├── prompts/            # 编译时嵌入的系统提示词
├── src/                # 服务源码与数据库迁移
├── config/             # 配置与策略
├── tests/              # 程序回归
├── evaluation/         # 评测数据
└── scripts/            # 构建辅助与评测工具
```

| 文档 | 面向问题 |
|---|---|
| [SPEC.md](SPEC.md) | 功能范围、隔离、容量、接口行为与验收要求 |
| [ARCHITECTURE_MAP.md](docs/ARCHITECTURE_MAP.md) | 整体架构图、分区聚焦、三层维护与两种评分的作用位置 |
| [DESIGN.md](DESIGN.md) | 进程拓扑、四分区、源码职责、隔离、事务与恢复 |
| [CONTEXT_AND_NOTES.md](docs/CONTEXT_AND_NOTES.md) | 公共日常笔记双阶段、4KB窗口、私有跨天精确检索 |
| [MEMORY_ARCHITECTURE.md](docs/MEMORY_ARCHITECTURE.md) | 公共六类结构、已有记忆三层架构维护、Dream游标、记忆衰退评分、BM25 |
| [API.md](docs/API.md) | 真实接口、消息与澄清轮次、鉴权、请求/响应、错误 |
| [INTEGRATION.md](docs/INTEGRATION.md) | HA grounding 接入、Master/UClaw Provider、需求覆盖与差异 |
| [RUNBOOK.md](docs/RUNBOOK.md) | 从编译到启动、curl调用、端侧模型接入与退出 |
| [TESTING.md](docs/TESTING.md) | 离线合同、真实模型质量、跨天/满窗/持续写入评测 |
| [PUBLIC_BENCHMARK_PLAN.md](docs/PUBLIC_BENCHMARK_PLAN.md) | 公开基准评分、Mem0对照及瓶颈诊断计划 |
| [PUBLIC_BENCHMARK_RUNBOOK.md](docs/PUBLIC_BENCHMARK_RUNBOOK.md) | LongMemEval_S / LoCoMo 环境、实测命令、检查点、评分与可比性 |
| [PERFORMANCE.md](docs/PERFORMANCE.md) | 2秒召回目标、预算、降级及测量口径 |
| [RELIABILITY_VALIDATION.md](docs/RELIABILITY_VALIDATION.md) | schema9可靠性验证及独立项目同步验证 |
| [BENCHMARK_REPORT.md](docs/BENCHMARK_REPORT.md) | schema8历史POC验证及证据边界 |
| [ENGINEERING_DESIGN.md](docs/ENGINEERING_DESIGN.md) | 详细工程约束、事实准入、需求映射 |
| [STORAGE.md](docs/STORAGE.md) | SQL、迁移、事务及删除范围 |
| [TESTING_HISTORY.md](docs/TESTING_HISTORY.md) | 早期评测过程、失败记录与复现背景 |

## 2. 核心能力

| 能力 | 当前实现 |
|---|---|
| 公共上下文 | master-agent唯一公共写者；原话/澄清/统一回复；滚动日常笔记＋最近2个完整轮次 |
| 日常笔记 | 当前轮精炼≤200 UTF-8 bytes；旧笔记>4096时先压缩，再追加；摘要和原始SQL分离 |
| 私有上下文 | user/assistant/tool轨迹；最近N轮；“上周”“上月5号”等日历定位＋关键词检索＋完整轮次返回 |
| 公共记忆 | 别名、澄清默认、媒体偏好、音量、语种、回复偏好；召回零模型调用，可为HA grounding提供结构化线索 |
| 私有记忆 | profile≤5条；active≤2048bytes；outdated≤10240bytes；精炼、更新、冲突、合并、遗忘与冷热迁移 |
| 记忆衰退 | `access_count × exp(-0.1 × days_since_last_access)`；冷热共用统计、容量压力触发降层/删除 |
| Dream | 已存事实整理＋公共原始对话游标驱动的冷记忆相关性；选中次数+1、不重置访问年龄 |
| 私有记忆召回 | 全部active＋BM25冷层top5交给Qwen选择；失败从全冷热集按0.7/0.3混合分返回top5 |
| 运行边界 | owner/home/agent隔离；记忆跨thread；SQLite事务、CAS、持久队列和有界恢复 |

**性能表述：** 私有上下文、私有记忆支持端侧2秒内完成的正常召回路径，采用2秒目标设计；默认私有记忆总预算为2100ms，因此不能承诺所有请求、负载和降级结果都严格小于2秒。需要预留序列化余量时可配置 `recall.timeout_ms=1800`，代价是更早降级。准确率、延迟和降级率分开验收，详见 [PERFORMANCE.md](docs/PERFORMANCE.md)。

**模型表述：** 所有语义维护任务可以由同一个端侧 Qwen3.5-4B 服务承担，无云端模型依赖。身份、授权边界、日期运算、BM25、容量、衰退统计、事务等由程序完成；“只需4B作为模型依赖”不等于“只靠提示词保证质量”。

## 3. 独立编译与离线验证

在本目录执行（Linux；Rust 1.96或兼容版本，Python 3；依赖已缓存时无需联网）：

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo test --locked --all-features -- --test-threads=4
cargo fmt --all -- --check
python3 -m unittest discover -s scripts -p 'test_*.py'
cargo clippy --locked --all-features --all-targets -- -D warnings
cargo build --release --locked
```

测试使用Model替身、临时SQLite和UDS；它们验证程序合同，不代表真实模型的语义质量。真实模型测试使用本地合成数据，客户端顺序执行、并发≤4；见 [TESTING.md](docs/TESTING.md)。

```sh
# 准备模型连接配置和私有工作目录后启动实际守护进程：
"$CARGO_TARGET_DIR/release/ug-agent-sessiond" --config "${SESSION_RUNTIME:?请先按 RUNBOOK 初始化}/service/service.toml"
```

完整配置生成、启动和curl示例见 [RUNBOOK.md](docs/RUNBOOK.md)。本服务不安装NAS unit，不拷贝生产数据库、凭据、模型权重或运行报告。

## 4. 源码导航

- [`src/api.rs`](src/api.rs)、[`src/server.rs`](src/server.rs)：HTTP合同、UDS对端身份与请求边界。
- [`src/lifecycle.rs`](src/lifecycle.rs)：消息FIFO、user优先提取、final轮次兜底、维护总预算。
- [`src/notes.rs`](src/notes.rs)：笔记精炼、UTF-8截断、压缩、文档投影。
- [`src/extraction/`](src/extraction)：公共/私有提取物理分离及确定性准入。
- [`src/memory_stages/`](src/memory_stages)：profile、Dream合并、冷冲突、公共游标相关性维护。
- [`src/tiering.rs`](src/tiering.rs)、[`src/retrieval.rs`](src/retrieval.rs)：全局衰退评分、容量、BM25与超时回退。
- [`src/recall.rs`](src/recall.rs)、[`src/dates.rs`](src/dates.rs)：有界召回、自然日期验证与时区转换。
- [`src/store/`](src/store)、[`src/schema.sql`](src/schema.sql)、[`src/migrations/`](src/migrations)：原子存储、游标、统计合并和schema9升级。
- [`src/model.rs`](src/model.rs)、[`src/model/json_recovery.rs`](src/model/json_recovery.rs)：端侧模型I/O、排队、JSON恢复。
- [`tests/`](tests)、[`evaluation/`](evaluation)、[`scripts/`](scripts)：程序回归、固定语义用例及评测工具。

本地风险改进版本采用持久分区队列、worker 池与 dead → review 人工接管；删除会话保留跨会话记忆。Profile 由 Dream 语义维护和独立证据审核共同决定，不再采用固定职业/字段正则。接口与迁移说明见 [MAINTENANCE_RELIABILITY.md](docs/MAINTENANCE_RELIABILITY.md)，验证范围见 [RELIABILITY_VALIDATION.md](docs/RELIABILITY_VALIDATION.md)。

## 5. 配置与集成边界

复制 `config/service.example.toml` 到本地忽略目录，按实际环境配置数据库私有目录、各 Agent 的 UDS/可信 UID、模型 UDS 与可信身份环境变量，以及 home 日期时区。生产默认拒绝不同 Agent 共用 peer UID；开发演示须显式开启 development_mode。配置示例和启动步骤见 [RUNBOOK.md](docs/RUNBOOK.md)，身份与接口合同见 [API.md](docs/API.md)。

本服务使用独立数据库，拒绝未知旧库。HA/UClaw Provider 接线、旧服务数据转换与生产启动器集成尚未完成，不能直接以此目录替换生产数据库。三层记忆跨 thread 保存，删除 thread 只清理对话、笔记和关联作业；clear 与 purge 是独立操作。
