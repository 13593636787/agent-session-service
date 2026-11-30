# agent-session-service 功能规格与验收合同

本文件定义本服务提供的能力、容量、隔离和验收要求；[DESIGN.md](DESIGN.md) 说明实现架构，[README.md](README.md) 提供阅读与运行入口。上游需求来自 HomeAgent 联合规格 R7–R10，本服务与整机集成的差异见 [集成说明](docs/INTEGRATION.md)。接口字段以 [API.md](docs/API.md) 与本目录代码为准。

## 1. 服务范围

面向 HA、UClaw 和后续 Agent，提供独立的消息持久化、上下文管理、记忆提取、更新、召回、冷热维护与删除服务。通信采用 HTTP/JSON over Unix Domain Socket，持久化采用 SQLite；所有语义任务可使用同一端侧 Qwen3.5-4B，无云端模型、向量数据库或额外 embedding 依赖。

任务编排、设备 grounding、执行授权、文件与媒体索引归调用方。公共记忆可以提供名称和偏好线索，不能提供可信设备 ID、执行参数或替代用户当次授权。本服务不代表 HA/UClaw Provider 已完成整机接入。

## 2. 身份与隔离

| 对象 | 隔离范围 | 可见性 |
|---|---|---|
| 公共上下文、日常笔记 | owner + home + thread | 同 owner/home 的 Agent 可读；仅 master-agent 写入公共消息 |
| 私有上下文 | owner + home + thread + agent | 仅对应 Agent 可读写 |
| 公共记忆 | owner + home | 同范围跨 Agent、跨 thread 复用 |
| 私有记忆及 Dream 游标 | owner + home + agent | 同 Agent 跨 thread 复用 |

身份由专属 Socket、受信任 peer UID 和可信用户头共同确定；请求体不得伪造 owner 或其他 Agent 身份。当前仅受理已核验的用户身份；不同 owner 即使属于同一 home 也隔离。设备公共身份与未核验访客不属于当前支持范围。

## 3. 消息写入与异步维护

| 编号 | 要求 | 可观察验收结果 |
|---|---|---|
| MSG-01 | 支持 user、assistant、tool；按 turn_id 和 ordinal 顺序写入 | 幂等重放不重复插入；乱序、冲突重放、已完成轮次追加被拒绝 |
| MSG-02 | 只有 assistant 可标记 final_message；澄清问答属于完整轮次 | tool 保存在私有轨迹，公共时间线仅含 master 的 user/assistant |
| MSG-03 | user 落盘后立即进入持久记忆队列 | 无需等待 final 回复即可维护明确要求；无实际记忆变化或失败不打提取标记 |
| MSG-04 | final assistant 读取完整轮次，检查 user 提取标记 | 已全部提取则跳过重复提取；尚有未提取 user 时整轮兜底 |
| MSG-05 | 记忆与笔记分别异步执行，维护可恢复 | 原始消息不等待模型完成；失败不提交半成品，重启可恢复待处理任务 |

单条 content 上限 16384 UTF-8 字节；每轮最多 64 条消息，content 合计上限 65536 字节。时间由服务端生成。消息落库不等于记忆提取完成；调用方可查询维护状态，当前明确指令仍应直接传给执行 Agent。

## 4. 上下文功能

### 4.1 公共上下文与日常笔记

`/v1/context/public` 返回滚动笔记、最近两个完整公共轮次及维护进度等信息。维护只处理已完成的公共轮次：

1. 若旧笔记超过 4096 字节，先调用压缩角色，压缩目标为含标题不超过 3072 字节。
2. 精炼角色只读取当前轮次，过滤设备执行、问候、寒暄、纯情绪和无新增实体信息的对话。
3. 有价值的精炼结果由程序按 UTF-8 边界截断至 200 字节以内，含 `...`；随后追加到笔记。
4. 压缩后使用“##已经总结过的对话摘要:”和“##已经进行的对话精炼:”分区。原始 SQL 消息保留，摘要不替代原始事实来源。

4096 字节是压缩触发阈值，追加后笔记返回硬上限为 4297 字节，并非每次读取都严格限制为 4096 字节。验收需覆盖噪声过滤、否定与关键实体保留、超限压缩及一天多轮压缩。详细合同见 [上下文方案](docs/CONTEXT_AND_NOTES.md)。

### 4.2 私有上下文

| 接口 | 功能 | 返回边界 |
|---|---|---|
| `/v1/context/private/recent` | 按 turn_count 读取最近完整轮次，默认 2 轮 | 含 user/assistant/tool；按当前 thread/agent 隔离 |
| `/v1/context/private/search` | query 与最近上下文生成日期、关键词计划，再从原始 SQL 检索 | 返回命中消息所在完整轮次，按时间排序；默认最多 10 轮且 content 合计不超过 4096 字节 |

搜索支持“昨天”“上周”“上月5号”等跨天日期；程序校验时区、日历范围和关键词。date_term 为空且 keywords 非空表示查询今天，两者皆空表示无需检索。问候、即时设备操作和一般知识不应触发无关历史召回。轮次上限与字节上限先到者生效，不通过截断轮次凑满窗口。判断失败必须显式降级，不伪装为无需检索。

## 5. 公共记忆

只有 master-agent 路由到公共提取角色，其他 Agent 使用私有提取角色。公共记忆限用户明确表达的以下六类；更新前读取已有类别内容，保留无冲突条目，更正同键旧值。

| 类别 | 固定字段 |
|---|---|
| device_aliases | 列表项 alias / map |
| clarification_defaults | 列表项 command / clarify |
| media_preferences | music_like / music_dislike / video_like / video_dislike |
| volume_preference | defaultVolumeCap，0–100 的十进制字符串 |
| locale_preference | locale：zh-Hans、en、de |
| reply_preferences | 列表项 text |

`/v1/memory/public/recall` 不调用模型：别名和澄清默认按 query 匹配，媒体相关输入加载媒体和音量偏好，已保存的语种与回复偏好直接加载。临时操作、假设、引用、凭据和助手自行推断不得自动沉淀为偏好。结构示例、冲突规则及 grounding 接入见 [记忆架构](docs/MEMORY_ARCHITECTURE.md)。

## 6. 私有三层记忆

| 层 | 内容 | 默认容量与验收重点 |
|---|---|---|
| profile | 由 Dream 从 active 语义判断的稳定用户画像，非固定字段白名单 | 最多 5 项、4096 字节；来源及独立审核通过后抽离；未知长期性的爱好留 active；明确变化撤下旧画像 |
| active | 当前持续事项、计划、习惯、约束和有效经验 | **2048 字节**；精炼去重、处理冲突、兼容事实合并；超限降层 |
| outdated | 暂时不活跃但可能有用的记忆及受控来源版本 | 10240 字节；相关时可升级，容量压力下淘汰低分项 |

容量按每条 text 的 UTF-8 字节加一个换行计算；三层合计最多 256 项。active 不按“40 条候选”限流，40 条仅是既有容量评测夹具的条目数。

### 6.1 提取与维护

私有 extract 读取当前消息、已有 profile 和全部 active，一次提出精炼后的新增、更新、合并或明确遗忘。程序负责证据、目标 ID、字段、容量与事务校验，事实审核角色核验变更是否保留原意。不得把长原文直接当成记忆，也不得因为提示词同意就跳过确定性约束。

新增私有事实先进入 active；Dream 以稳定性分类、操作 ID 选择及独立审核维护 profile。未知长期性的爱好不提升，明确改变的信息须审核后撤下旧画像。Dream 还处理已有记忆的冲突/合并，以及近期公共对话与冷记忆的相关性。每个私有分区保存公共消息游标；读取游标后至固定上界的实际 user/assistant 对话，分页选择已有 outdated 条目。成功提交才推进游标，失败重试不得重复计算已提交页。当前由私有记忆任务触发；公共消息写入不会立即向全部 Agent 广播 Dream 任务。

### 6.2 统计与冷热淘汰

```text
time_score = access_count * exp(-0.1 * days_since_last_access)
```

新条目 access_count 初始化为 1。真实返回召回增加次数并更新访问时间；Dream 有效选中只增加次数，不重置访问年龄；单纯读取候选或层迁移不伪造访问。active 超限时最低分项降到 outdated；outdated 超限时最低分项被删除。新升级条目同样参与容量竞争，无超限压力时不按固定“7 天”自动清空。被替代来源不得作为有效事实召回或升级，明确遗忘需防止旧来源复活。

## 7. 私有记忆召回与性能

`/v1/memory/private/recall` 对无需记忆的输入允许空返回；需要召回时读取 profile、最近上下文、全部 active，并用 BM25 从有效 outdated 筛出 top5，与 active 一并交给模型最多选取 5 条。profile 与被选记忆组合返回；最终返回前复核删除和版本状态。

模型等待超过预算或输出无效时，从完整有效 active + outdated 集合中先过滤无词面关联项，再计算：

```text
fallback_score = 0.7 * norm(BM25_score) + 0.3 * norm(time_score)
norm(x) = x / max(x)
```

零匹配不强行返回高频无关记忆；回退最多 5 条并标记 degraded、reason 和检索方式。私有上下文搜索不套用这条记忆回退链路。

前台召回以 2 秒为设计目标；私有记忆模型等待默认上限 2000ms，总预算默认 2100ms。不能据此承诺任何负载下严格小于 2 秒。质量、降级率和延迟必须分别报告，包含 active 满 2048 字节时的最大值；样本最大值不能替代生产最坏延迟保证。预算口径见 [PERFORMANCE.md](docs/PERFORMANCE.md)。

## 8. 分区队列、人工维护与删除契约

长期记忆以 owner/home（公共）或 owner/home/agent（私有）为作用域。thread 仅用于对话隔离及来源追溯；删除 thread 不删除任何持久记忆或访问统计。独立的 clear/purge 接口负责用户授权的记忆清除。

普通记忆任务按 owner/home/agent 入持久队列，由 1–4 个 worker 公平领取。同分区串行，普通任务最多 3 次尝试；耗尽后转入 dead，不阻塞新消息。分区正常工作排空后允许一次补偿；仍失败则发布持久人工通知并停止自动重试。管理员可选择重试、丢弃任务或基于当前 revision 手动维护。旧补偿不能覆盖更晚已提交的事实。通知通过管理员 UDS 接口按用户/agent 拉取，外部人工作业台须接入此 outbox；不能把日志生成宣称为已通知到具体人员。详见 [维护与通知契约](docs/MAINTENANCE_RELIABILITY.md)。

## 9. 一致性、恢复与验收

消息、队列和状态变更以事务提交；后台提交检查 lease、generation、revision 和游标，保留并发召回的访问增量。删除、清空和注销需使旧任务失效，不得被未完成任务恢复。JSON 输出先严格解析，再做有界修复、必要字段恢复及一次模型格式纠正；仍需通过业务 schema 与事实校验。

| 验收维度 | 必须覆盖 | 实现与验证入口 |
|---|---|---|
| 身份、原子性、恢复 | 跨 owner/home/agent 隔离、幂等、并发、删除、重启 | [tests/](tests/)、[TESTING.md](docs/TESTING.md) |
| 上下文质量 | 整轮返回、今天与跨天、无关查询空返回、多轮笔记压缩 | [上下文方案](docs/CONTEXT_AND_NOTES.md)、[评测说明](docs/evaluation/README.md) |
| 提取与分层质量 | 百条持续写入、画像变更、精炼、去重、冲突、容量淘汰 | [记忆架构](docs/MEMORY_ARCHITECTURE.md)、[evaluation/](evaluation/) |
| Dream 质量 | 公共游标原话驱动升级、冷热冲突、年龄保持与计数 | [tests/dream_cursor.rs](tests/dream_cursor.rs)、[tests/dream_merging.rs](tests/dream_merging.rs) |
| 召回质量与时延 | 无需召回、相关召回、满窗、超时降级、无关候选排除 | [性能口径](docs/PERFORMANCE.md)、[测试报告](docs/BENCHMARK_REPORT.md) |

离线合同测试不能替代真实模型语义评测。现场评测使用隔离的合成数据，最多 4 并发；不得删除失败样本或为单一测试输入添加特判。当前已测结果、样本规模与未覆盖边界由测试报告单独记录，不作为对全部开放域输入的承诺。
