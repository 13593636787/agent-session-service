# 会话与记忆全生命周期架构

功能与验收合同：[SPEC.md](SPEC.md)；阅读与运行入口：[README.md](README.md)。

配套：[整体架构图与读图说明](docs/ARCHITECTURE_MAP.md) · [可缩放查看](docs/ARCHITECTURE.html)。

流程阅读导航：上下文写入见5.2，公共笔记维护见5.3，上下文召回见5.4；记忆写入见5.5，公共类别与私有三层维护见5.6，记忆召回见5.7。第6节统一说明并发、失败恢复与删除。

## 1. 定位与设计原则

`ug-agent-sessiond` 是独立、同机、多Agent的数据服务。Agent通过自己的Provider访问公共连续层和自己的私有层；服务把原始消息、上下文投影与持久记忆分开管理。职责包括提取、精炼、更新、冲突/合并、召回、降层、遗忘和删除一致性。

它不承接Master任务编排，不解析/执行设备CLI，不拥有文件/相册/知识向量索引，也不把历史偏好当作权限。与HomeAgent 联合设计的“控制面和数据底座正交”一致；早期方案中只存储的边界已按记忆全生命周期要求扩展。

```mermaid
flowchart TB
  M[Master Agent] -->|公共原话 / 澄清 / 最终回复| U[专属UDS HTTP入口]
  H[HA Provider] -->|HA私有轨迹 / 召回| U
  C[UClaw及后续Provider] -->|各自私有轨迹 / 召回| U
  U --> A[身份与请求合同]
  A --> S[(SQLite WAL)]
  A --> R[前台上下文 / 记忆查询]
  S --> J[持久memory / summary队列]
  J --> L[记忆维护阶段]
  J --> N[笔记精炼 / 压缩]
  L --> Q[同一端侧Qwen3.5-4B]
  N --> Q
  R --> Q
  R --> D[日期 / BM25 / 衰退分 / 版本复核]
  L --> V[证据 / schema / 容量 / CAS]
  N --> V
  V --> S
  D --> S
```

## 2. 运行模型与源码职责

| 模块 | 拥有的行为 | 明确边界 |
|---|---|---|
| `main.rs / config.rs` | 启动配置校验、Socket与数据目录、worker cancellation/join | 独立composition root，不改HA workspace |
| `api.rs / server.rs` | 可信调用者、scope、HTTP JSON、peer UID、连接及响应边界 | 不信任body自报owner/其他agent |
| `store.rs / store/*` | 单Connection的有界blocking执行、事务、消息/记忆/队列 | 当前实现不是“N个读连接池”，不在async线程直接阻塞SQL |
| `lifecycle.rs / extraction/*` | 消息事件处理、精炼提案、事实准入、标记 | 模型只提出变更，程序提交 |
| `memory_stages/* / tiering.rs` | 独立维护阶段、衰退与容量 | 没有一个全权dream提示词任意重写三层 |
| `notes.rs` | 旧笔记先压缩、当前轮精炼再追加 | 原始对话仍为权威来源 |
| `recall.rs / dates.rs / retrieval.rs` | 搜索计划、日期、整轮拼装、模型选择与回退 | 不把工具结果转成新执行授权 |
| `model.rs / model/json_recovery.rs` | UDS模型transport、固定任务prompt、输出预算、格式恢复 | 不拥有设备业务策略 |

所有语义角色调用同一个配置的 `Qwen3.5-4B-llm`，各语义角色共享同一个物理模型服务。分角色prompt有利于限制职责和独立评测。前台、记忆后台、笔记后台有独立并发信号量；物理推理设备仍可能争用，不能据此宣称硬件算力隔离。

## 3. 作用域与公共/私有含义

| 数据 | 权威隔离键 | 跨thread复用 | 典型内容 |
|---|---|---|---|
| 公共原始消息、笔记 | owner + home + thread | 否 | 用户原话、澄清、统一回复 |
| 私有原始消息 | owner + home + thread + agent | 否 | user/assistant/tool完整执行轨迹 |
| 公共六类记忆 | owner + home + category | 是 | 房间别名、澄清默认、明确偏好 |
| 私有三层记忆 | owner + home + agent + memory_id | 是 | 画像、持续事项、领域经验 |
| Dream进度 | owner + home + agent | 是 | 上次处理到的公共message seq |

公共指“同一owner/home下，agent之间共享”，**不代表不同用户共享**。同home的两个owner也隔离；早期设计的独立home级跨用户共享池不在当前服务中。

`SO_PEERCRED` UID白名单＋每agent专属Socket提供调用者边界；可信本地代理注入 `x-openid / x-home-id`。`owner_id=usr:SHA256(x-openid)`由服务计算。当前仅接受 `user + verified`；未核验说话人、device_public直接拒绝，避免错误落入私人空间。详见[集成差异](docs/INTEGRATION.md)。

## 4. SQLite数据和不变量

完整DDL在 [`src/schema.sql`](src/schema.sql)，当前 `user_version=9`。

| 表 | 关键字段与作用 |
|---|---|
| `turns` | 每agent轮次、next_ordinal、completed_at_ms、memory_done/summary_done |
| `private_messages` | seq、role、content、final_message、memory_extracted、时间；消息与ordinal双幂等 |
| `public_messages` | master的user/assistant投影，复用私有seq及外键；无tool |
| `summaries` | text、document_json、through_seq、revision；公共笔记投影 |
| `shared_memories / shared_sources` | 固定类别JSON、revision、来源thread |
| `private_memories / private_sources` | tier、精炼text、evidence、来源、superseded_by、usage_json |
| `maintenance_queues` / `dead_jobs` / `maintenance_notifications` | 分区调度、失败补偿状态与持久人工通知 |
| `private_state` | 私有revision、删除屏障、dream_cursor |
| `owner_state` | generation、公共清空屏障 |
| `jobs` | message_seq、kind、state、attempts、lease、extraction_done、dream_through_seq |

WAL、foreign_keys、synchronous=NORMAL、busy_timeout=1000ms；数据文件0600。普通SQL写事务保证原子性；NORMAL的断电持久性边界不等于FULL逐事务落盘，部署需按产品耐久要求评审。不是宣称已实现多进程共享写入或分布式锁。

## 5. 从message到持久维护

```mermaid
sequenceDiagram
  participant A as Agent
  participant S as Service/SQLite
  participant W as Memory worker
  participant Q as Qwen3.5-4B
  A->>S: user message
  S->>S: 保存消息 + 入队（同事务）
  S-->>A: message_seq / duplicate / completed
  W->>S: 按分区FIFO领取user事件
  W->>Q: 公共或私有提取（按Socket身份）
  Q-->>W: 有界JSON变更提案
  W->>W: 证据审核 + 分层维护 + 容量
  W->>S: 记忆 + 提取标记 + Dream游标原子提交
  A->>S: tool / 非final assistant / final assistant
  W->>S: final读取完整轮次和user标记
  W->>W: 已提取则跳过；否则整轮兜底
  Note over S: master的final另入独立summary队列
```

- user立即入队，仅当前user消息用于提取；没有记忆或没有实际变化则不打提取标记。
- assistant非final消费事件而不做新提取；final读取完整轮次，全部user已标记才跳过。澄清产生新user时仍可兜底。
- tool只落盘，不生成单独memory任务，不作为提取模型的独立事实来源。
- 即使跳过提取，私有维护若有未处理公共对话仍可推进Dream游标。
- model/transaction失败不打标；纯冷热变化或计数变化也不冒充“已提取新记忆”。

### 5.1 六条处理流程与数据关系

上下文保存“当时说了什么、执行了什么”，记忆保存“经过提炼后值得跨会话复用的事实”。两者共用消息入口，各自维护独立的存储与读取路径。一次写入可以产生记忆维护任务，也可以在公共轮次结束后产生笔记任务；两条后台任务不互相等待。

| 流程 | 入口或触发 | 主要输入 | 产物与可见时机 |
|---|---|---|---|
| 上下文写入 | `/v1/messages` | 可信身份、thread、消息、轮次顺序 | 事务保存原始消息；完整轮次结束后进入 recent/search 的结果范围 |
| 上下文维护 | master-agent 的最终 assistant | 当前完整公共轮次、此前笔记 | 异步更新公共笔记及处理位置；私有原始轨迹保持原文 |
| 上下文召回 | public / private/recent / private/search | thread，按接口提供 query 或轮次数 | 公共笔记＋近两轮，或私有完整轮次消息 |
| 记忆写入 | user 事件优先；final 事件兜底 | 未提取消息、已有公共类别或私有记忆 | 经过准入的变更提案，维护成功后与提取标记一并提交 |
| 记忆维护 | memory worker 处理分区任务 | 已有记忆、当前证据、增量公共对话 | 公共类别更新，或私有三层整理、统计和 Dream 游标更新 |
| 记忆召回 | public/recall / private/recall | owner/home，私有增加 agent；query及当前thread上下文 | 按类别返回公共记忆，或画像＋最多5条相关私有记忆 |

后三条流程中的 thread 用于定位触发消息、溯源和查询上下文，不是长期记忆的归属键。以下各节按照当前代码的实际执行顺序展开。

### 5.2 上下文写入：消息、轮次与任务原子落盘

入口是 `POST /v1/messages`。UDS 对端 UID 与监听配置确定调用 Agent，可信身份头确定 owner/home；body 中的 `agent_id` 只能与监听身份一致。调用方提供 `thread_id`，以及消息的 `message_id`、`turn_id`、`ordinal`、`role`、`content` 和 `final_message`。时间戳和持久 `seq` 由服务生成，客户端不能写提取标记。

1. **校验消息合同。** 新轮次必须以 `ordinal=0` 的 user 开始；后续 ordinal 连续递增。role 支持 user、assistant、tool，只有 assistant 可以设置 `final_message=true`。单条正文最多16384字节，每轮最多64条、正文合计65536字节；已经结束的轮次不能继续追加。
2. **检查幂等。** 同一作用域的 message_id 或同轮 ordinal 已存在时，内容与所有消息字段一致则返回原记录，`duplicate=true`；内容冲突则拒绝，不以重试覆盖原始对话。客户端因超时重试时应复用原 ID。
3. **保存私有原文。** 所有 Agent 的所有角色消息先写入 `private_messages`，按 owner/home/thread/agent 隔离；同时更新 `turns.next_ordinal`、最后消息位置及轮次完成时间。tool 的执行结果属于原始轨迹，保留顺序和时间。
4. **投影公共原文。** 只有 master-agent 的 user/assistant 同步写入 `public_messages`。公共投影复用原消息 seq；master 的 tool 和其他 Agent 的消息不会进入公共时间线。Master 应写用户原话、澄清问答及最终统一回复，避免子 Agent 重复公共记账。
5. **创建持久任务。** user、assistant 各产生对应消息的 memory 事件。master-agent 的 final assistant 额外创建 summary 任务。消息、公共投影、轮次状态和任务处于同一事务；任务容量不足时整体回滚，不接受无法安排后续维护的消息。
6. **返回写入结果。** 提交后返回 `message_seq`、`duplicate`、`completed` 和当前 `memory_extracted`。其中 completed 表示本次消息是否结束轮次，不表示后台记忆或笔记完成。worker 通过通知或轮询领取任务，前台写入不等待模型生成。

例如，一个澄清轮次可写为 `user(0) → assistant澄清(1) → user补充(2) → tool(3) → assistant最终回复(4, final=true)`，全部使用同一 turn_id。recent/search 返回完整已结束轮次；尚未 final 的轨迹虽已持久保存，却不会作为完整轮次返回。私有完整轮次包含 tool，公共完整轮次只有 master 的 user/assistant。

实现入口：[写入事务](src/store/writes.rs)、[消息合同](src/contract.rs)、[HTTP身份与路由](src/api.rs)。

### 5.3 上下文维护：公共笔记的压缩与精炼

公共笔记按 owner/home/thread 保存在 `summaries`，是该 thread 持续滚动的派生窗口。私有上下文保留各 Agent 的执行轨迹，不建立另一套自动压缩原文的流程。

summary worker 按公共 thread 串行领取已结束轮次，读取该轮原话和上次提交的笔记快照。一次维护按以下顺序进行：

```mermaid
flowchart TD
  A[master最终回复产生summary任务] --> B[读取旧笔记和当前完整轮次]
  B --> C{旧笔记超过4096字节?}
  C -->|是| D[note_compress压缩旧笔记]
  D --> E[校验压缩结果并添加固定标题]
  C -->|否| F[过滤当前轮次的无信息和凭据内容]
  E --> F
  F --> G{需要精炼?}
  G -->|是| H[note_refine只读取当前轮次]
  H --> I[有实体价值则规范空白并截断至200字节后追加]
  G -->|否| J[本轮不追加正文]
  I --> K[校验容量与版本并提交笔记和任务进度]
  J --> K
```

**先维护旧笔记容量。** 维护开始时，只有旧文本严格大于4096 UTF-8字节才调用 `note_compress`。压缩输入是已有摘要及后续精炼的完整旧笔记，不包含当前新轮次；模型返回纯文本。程序要求内容非空、没有自带标题或 JSON 包装、实际缩小，并检查配置中的受保护限定词，防止凭空加入“每日”“已完成”等表述。程序添加以下固定分区：

```text
##已经总结过的对话摘要:
[压缩后的关键摘要]

##已经进行的对话精炼:
[后续逐轮精炼]
```

默认压缩目标为含标题不超过3072字节，同时须为本轮追加预留空间。程序不会用机械截断替代压缩模型的保真工作；输出超预算或不合法则本次失败，旧笔记保持不变。

**再精炼当前轮次。** 程序先排除无信息轮次和含凭据的内容；`note_refine` 只接收当前轮次的非 tool 原话，不接收全部旧笔记进行重写。模型判断是否有新增实体价值，过滤设备操作、问候、寒暄、纯情绪等，返回 `has_value` 与 `refined_dialogue`。无价值时结果应为空；有价值时将空白规范为单行，超过200字节则在 UTF-8 边界截断并附 `...`，省略号包含在200字节内，再追加一行。

**最后提交进度。** 程序生成新的 text/document、处理位置 `through_seq` 和压缩次数，校验 revision、lease、generation 后提交。没有新增正文的成功任务也推进本轮处理位置，避免反复处理噪声。压缩后若精炼或最终事务失败，整个本次更新不落盘；普通重试、dead补偿与人工处置沿用第6节机制。

4KB是触发阈值，最后一次追加后持久窗口最多为 `4096 + 200 + 1 = 4297` 字节；下一轮维护再检查压缩。一天内多次超限会重复“旧笔记压缩→新轮精炼追加”，不覆盖原始消息。200字节截断可能损失尾部信息，摘要也可能失真，因此公共读取同时提供近两轮原话，历史精确问题应检索原始上下文。类型、限定词和体积检查不等于语义保真；当前生产笔记链路只有精炼和压缩两个模型角色，没有额外的第三次语义审核调用。

失败任务进入 dead 后，后续正常轮次仍可继续。`through_seq` 是处理位置，不能单独证明此前没有失败空缺；调用方须结合 `/v1/maintenance/status` 和人工通知判断覆盖情况。实现入口：[notes.rs](src/notes.rs)、[note_refine.md](prompts/note_refine.md)、[note_compress.md](prompts/note_compress.md)。

### 5.4 上下文召回：公共窗口、私有近轮次与跨天检索

三种上下文接口用途和执行成本不同，返回内容均受可信身份与 thread 限定：

| 接口 | 执行过程 | 模型调用 |
|---|---|---|
| `/v1/context/public` | 同一owner/home/thread读取公共笔记及最近2个完整公共轮次 | 无 |
| `/v1/context/private/recent` | 同一owner/home/thread/agent读取最近N个完整私有轮次 | 无 |
| `/v1/context/private/search` | 判断检索需求→日期/关键词计划→原始SQL检索→展开完整轮次 | `search_plan`，明确无须检索可短路 |

**公共上下文读取。** 返回 `summary`（含正文、结构文档、revision、through_seq）、`recent_turns`、字节数、阈值和 `summary_pending`。

**私有最近上下文。** `turn_count` 默认2，允许1–100，只读取当前 Agent 当前 thread 的已结束轮次，保留每轮全部 user/assistant/tool。

**私有上下文搜索。** 输入 query、`max_turns`、`max_bytes`，后两者默认10轮和4096字节。流程如下：

1. 校验作用域与参数。程序对明确无需历史的问候、即时设备操作等输入短路，返回 `retrieval_required=false`。
2. 读取同 thread/agent 最近3个完整轮次的有界片段，与 query、当前时间及配置时区送入 `search_plan`,模型输出 `{"date_term":[],"keywords":[]}`。
3. 解释计划：两数组都空表示无需检索；date_term空而keywords非空表示今天。明确询问某日全部对话时可保留日期而无关键词。日期词必须有当前 query 依据，由程序解析“昨天”“上周”“上月5号”等日历区间，不允许模型任意扩展时间范围。
4. 按 home 配置时区计算 `[起始时刻, 结束时刻)`，处理跨月、跨年及夏令时。关键词转为参数化字面包含匹配。
5. 逐轮累计正文的 UTF-8 字节数。最多返回max_turns轮，且全部content合计不超过max_bytes。后将已选轮次展平为 `messages`，按 `(created_at_ms, seq)` 正序返回。
6. 响应包含消息的turn_id、ordinal、role、时间戳及带时区时间，以及plan、turn_count、content_bytes、truncated、limit_reason。`max_turns`允许1–100，`max_bytes`允许1–1048576。

例如查询“上月5号聊到的发票放在哪里”，模型提出日期“上月5号”和关键词“发票”，程序确定日期范围，命中user或tool原文后，返回该轮完整user/assistant/tool消息。
实现入口：[recall.rs](src/recall.rs)、[dates.rs](src/dates.rs)、[原始消息查询](src/store/queries.rs)。

### 5.5 记忆写入：用户优先提取与完整轮次兜底

常规记忆写入由已保存的对话驱动，客户端不能直接提交任意模型记忆JSON绕过证据校验。`/v1/memory/write` 用于完整轮次的维护调度，不是任意记忆插入接口；review中的手动维护只能经过独立admin接口和当前revision检查。

memory队列按owner/home/agent跨thread串行，worker领取与消息绑定的快照。user事件只读取当条user作为提取输入，不能把稍后已写入的assistant当作先验。final事件读取对应完整轮次，结合每条user的标记决定是否兜底：

| 事件状态 | 提取处理 | 提交后的标记 |
|---|---|---|
| user尚未提取 | 仅当前用户消息进行公共或私有提取 | 实际内容变更成功提交才标记该user |
| user已经提取 | 跳过重复提取 | 保持原标记 |
| 非final assistant | 不进行新提取 | 不新增标记 |
| final且本轮所有user均已提取 | 跳过整轮重复提取 | 保持原标记 |
| final且仍有未提取user | 输入完整非tool轮次及标记，维护未处理事实 | 实际变更提交后标记本轮其余user |
| tool | 无独立memory事件 | 不产生提取标记 |

跳过提取不等于整个任务完全不调用模型：对于私有Agent，若Dream游标之后仍有公共对话，任务可以继续已有记忆维护和冷层相关性处理。无信息输入也可以推进这部分工作。新增、修改、明确遗忘属于内容变化；没有记忆、纯重复事实、只改冷热层或访问统计不会冒充“已提取新记忆”。

按可信Agent身份选择两条物理分离的提取路径：

- **master-agent：公共提取。** 输入当前可处理原话、已有公共类别及程序计算的允许更新类别，调用 `extract_public_memory`。输出只能是shared变更；只接受六类显式要求。没有可写类别且没有明确遗忘时，直接完成无变更处理。
- **其他Agent：私有提取。** 输入当前消息、该owner/home/agent全部profile与active；明确遗忘时额外提供outdated候选。`extract_private_memory`在同一次提案中比较旧记忆、跳过重复、精炼新增、处理更新/合并及明确删除。

私有提案使用operation、target_ids、text、evidence。text是可独立理解的精炼事实，默认单条最多512字节；evidence为原话连续片段，最多2048字节。程序验证原文依据、作用域、目标ID、噪声/凭据、破坏性替换条件和容量；`private_change_verify`审核提案是否受事实支持。

提取准入成功后还需完成5.6节的维护。最终记忆内容、相关来源、revision、user提取标记和本页任务状态在同一事务提交。正常FIFO解决“user仍在提取时final已到达”的并发问题；若user失败进入dead，final可以继续兜底，旧dead后来再提交写入时受成功消息位置保护，避免反向覆盖新事实。

例如“以后音响默认音量40”经master入口维护公共volume_preference；同一文本发给其他Agent则进入其私有维护路径，不会越权写公共音量偏好。已经确认落盘的偏好可以跨thread召回，但写入响应返回时后台可能尚未完成，当前轮明确指令仍须直接传给执行Agent。

实现入口：[lifecycle.rs](src/lifecycle.rs)、[公共提取](src/extraction/public.rs)、[私有提取](src/extraction/private.rs)、[维护事务](src/store/maintenance.rs)。

### 5.6 记忆维护：公共类别与私有三层独立管理

#### 5.6.1 公共记忆维护

公共类别按owner/home/category保存结构化JSON及独立revision。提取前读取已有类别，程序将经证据准入的变化合入已有状态，不让模型把全类别随意重写。

| 类别 | 更新方式 | 保留原则 |
|---|---|---|
| device_aliases | alias作为同键，更正其map | 保留其他别名映射 |
| clarification_defaults | command作为同键，更新clarify | 保留其他指令默认值 |
| media_preferences | 在music/video的like/dislike列表中更新 | 同对象喜恶互斥，保留无关对象 |
| volume_preference | defaultVolumeCap单值替换 | 必须是0–100的规范十进制字符串 |
| locale_preference | locale单值替换 | 仅zh-Hans、en、de |
| reply_preferences | 增加或按已存在目标替换回复要求 | 不因新增一条而删除其他有效要求 |

字段、类型、条目数量、显式声明和原文依据由程序验证；临时操作或助手推断不能自动变成偏好。多个类别变更及提取标记一起检查revision并提交，任一冲突则整次回滚。删除须有明确遗忘依据或独立clear授权，不能将模型未提及的旧条目视为应删除。

公共记忆没有profile/active/outdated分层，也不使用私有记忆衰减分自动淘汰。其用途是给其他Agent提供结构化上下文；别名是否仍对应真实房间、默认澄清是否消除歧义，仍须HA grounding校验。

#### 5.6.2 私有维护顺序与分工

私有记忆以owner/home/agent为分区。第一次处理事件时，实际顺序为：

```mermaid
flowchart TD
  A[当前消息提取与事实准入] --> B[新增或更新进入active]
  B --> C[Profile稳定性分类 / 操作选择 / 独立审核]
  C --> D[已有冷热事实合并与冲突整理]
  D --> E[第一次按衰减使用分控制容量]
  E --> F[outdated与当前active冲突检查及复核]
  F --> G[游标后的公共原话选择相关冷记忆]
  G --> H[选中计数增加 / 尝试升active / 再次容量竞争]
  H --> I[事务提交记忆 / 统计 / 标记 / 游标]
  I --> J{固定上界之前还有公共对话?}
  J -->|是| K[同任务续页 / 不重复extract和主整理]
  K --> E
  J -->|否| L[任务完成]
```

整个任务采用有界总预算，阶段调用各有deadline；阶段可以因无候选而跳过。当前没有独立定时任务持续扫描全部用户，维护由该分区的消息任务触发；仅新增公共消息不会立即为所有私有Agent创建Dream任务。

#### 5.6.3 Profile：有证据的长期画像

Profile保存用户稳定画像，最多5条。稳定性的目标是内在持久或明确长期、预期一两年仍适用的信息，未知长期性的爱好保留active。

1. 程序从未被替代、有用户自述证据的active条目生成完整子句，不改写主语或补造事实。按revision轮转，每次最多32个候选；复合条目只有被选中的完整子句可抽离，其余事实仍保留active。
2. `profile_stability`独立判断每个候选的描述对象（owner/other/unknown）及持续性（intrinsic/explicit_long_term/temporary/unknown）。程序要求候选恰好分类一次，只允许owner且intrinsic或explicit_long_term进入可提升集合。
3. `profile_maintain`读取候选、现有profile和当前用户消息，已有画像默认保留；明确更正可以提出撤下旧画像并提升新事实，容量不足时可保留更重要的画像、将仍有效的其他项降回active。程序检查合法ID、动作冲突、条数及字节容量。
4. `profile_verify`根据来源及当前消息独立审核操作


#### 5.6.4 Active与outdated：冲突、合并和明确遗忘

active保存最近活跃记忆，正文上限2048字节。outdated保存最近不活跃记忆，上限10240字节。根据score = access_count * exp(-0.1 * days_since_last_access)对记忆进行评分。

`dream_consolidate`对已经保存的非profile事实做分组整理，覆盖active内部、outdated内部及跨层关系。候选结合相关性和revision轮转，每组最多12条/3072字节，最多两组；它不在每轮穷举整个库。合并必须保留独立条件、时间、数字与主体，且减少字节，经`note_verify`核验后应用。这里的note_verify负责私有记忆合并审核，并非公共笔记压缩的第三个Agent。全冷来源合并保持冷层，含热来源则保持热层。

`cold_conflicts`随后分批比较outdated与当前active；被明确替代的来源链可清理，其余冲突提案须满足来源、时间及事实覆盖条件，再经`cold_conflict_verify`复核。旧条目还含未被新值覆盖的独立信息时，不能整条删除；不同主体、时间或互补事实也不能仅凭相似度删除。未完成检查或被阻止的冷项不进入本轮升级候选，避免旧值刚被怀疑冲突就又回到active。

明确遗忘是独立于容量淘汰的语义操作：extract提出delete，审核实际来源关联范围，程序删除关联的旧版本和衍生记录，避免已忘内容经旧来源复活。来源图的保守删除可能连带影响同一合并条目中的其他事实，因此须审核范围；这不等同于删除原始聊天记录。

#### 5.6.5 Dream游标：以公共原话判断冷记忆是否重新需要

每个owner/home/agent持久保存自己的dream_cursor。领取任务时固定同owner/home公共消息最大seq作为本任务上界，从游标之后按seq读取真实user/assistant消息，跨公共thread、不限制今天、不使用日常笔记代替原话。

每页最多64条消息、正文32768字节，保留消息边界。程序以该页正文对未被替代且未被冲突检查阻止的outdated进行BM25预筛，最多12条、正文预算3072字节；`context_relevance`结合原话最多选5个已有ID。没有新公共消息或无相关冷候选时不调用该角色，也不会从对话重新创造已经删除的记忆。

有效选中增加access_count和context_hits，各加1；尝试将冷项放入active，随后立即参加容量竞争。每页记忆、统计、游标和任务进度原子提交；失败保留该页旧游标。还有积压时同一任务续页，extraction_done确保不会重复原事件提取和主整理。任务开始后新到的公共消息由后续任务处理，防止一个任务无限增长。

#### 5.6.6 全局访问统计与确定性容量淘汰

```text
last_use = max(created_at_ms, last_accessed_at_ms, last_recalled_at_ms)
days_since_last_access = floor(max(0, now - last_use) / 24小时)
time_score = access_count * exp(-0.1 * days_since_last_access)
```

| 事件 | 次数变化 | 访问时间与层级 |
|---|---|---|
| 新建事实 | access_count初始化1 | 新条目年龄0，通常先进入active |
| 真实API选中并成功记录访问 | access_count、recall_count各+1 | 更新全局访问时间；有效冷项可升active |
| Dream相关性选中 | access_count、context_hits各+1 | 不刷新访问时间、不重置年龄；尝试升active |
| 只读state、profile或候选 | 不增加 | 不伪造使用 |
| 单纯升层、降层 | 不独立增加 | 保留原条目的全局统计，迁移时间仅用于审计 |

active超限时最低time_score降到outdated；outdated超限时最低time_score删除，直到容量合规。相同分数按最后使用、创建时间及稳定ID确定顺序；实现比较对数分避免指数下溢。没有“超过7天就自动清空”的TTL，淘汰由容量压力触发。

例如一条冷记忆20天未访问、access_count=3，Dream选中后分数从`3×exp(-2)`变为`4×exp(-2)`，而不是4。它即使被模型选中，仍可能因分数较低在容量竞争后留在outdated；本次有效选中次数保留，不能把尝试升级一律记为成功升层。合并继承来源的访问统计而不凭空累加独立使用；后台提交还需合并快照之后的真实召回增量，防止慢维护覆盖前台计数。

#### 5.6.7 一条私有消息的维护示例

假设用户向uclaw写入“我是一名建筑师。这周试着晨跑。相机保修凭证现在改放蓝色文件袋”，已有旧凭证位置记忆：

1. user事件读取当前消息和已有profile/active，提取精炼事实及原文证据；已有active旧位置可在同次提案中更新，新内容先进入active。
2. Profile阶段判断“建筑师”为本人稳定职业候选，可经审核提升；“这周试着晨跑”属于短期尝试，留在active，不推断成长期运动爱好。
3. 已有事实整理及冷冲突阶段检查旧凭证位置。只有新旧主体一致、时间/更正依据充分、旧信息被完整替代并通过复核时，才删除旧值或其失效来源；否则保守保留，不以语义相似强删。
4. 若游标后的公共对话提出“准备送修相机，需要找凭证”，相关性阶段可从outdated选择有效凭证记忆升active；仅私有原话出现送修，不等于该阶段已经收到同样公共输入。
5. 程序执行2KB/10KB容量控制，再将记忆、统计、游标及提取标记一起提交。任一必须成功的阶段或事务失败，不提前将该user标记为已提取。

此例用于说明处理路径，实际语义判定仍受模型、候选覆盖和证据质量影响。阶段实现见 [memory_stages](src/memory_stages)、[容量算法](src/tiering.rs)、[Dream游标存储](src/store/dream.rs)。

### 5.7 记忆召回：公共类别过滤与私有模型选择/回退

#### 5.7.1 公共记忆召回

`/v1/memory/public/recall`按owner/home读取当前类别及revision，不调用模型。query先按服务的规范化规则处理，然后逐类别过滤：

- device_aliases：匹配alias或map，返回相关映射。
- clarification_defaults：按command匹配规则选择相关默认值。
- media_preferences、volume_preference：query命中配置中的媒体操作词时加载类别内容。
- locale_preference、reply_preferences：已保存的有效内容直接加载。

返回memories、各类别revisions及media_matched；不存在或已删除类别不返回。thread不限制长期记忆范围，因此在新会话仍可读到旧会话保存的别名。HA需再用真实catalog、权限和typed clarification处理设备绑定；公共记忆自身不能授权执行。

#### 5.7.2 私有记忆正常召回

`/v1/memory/private/recall`的持久范围是owner/home/agent，query理解所用近轮次来自请求thread。流程为：

1. 对明确无须记忆的输入返回空profile/memories及retrieval_required=false。其他请求读取当前私有快照、revision，并加载profile。
2. 读取当前thread最近3个完整私有轮次的有界上下文。以query及近期user原话对未被替代的outdated运行BM25，取最多5条；全部active均保留，不因候选数量或加速要求预裁active。
3. 将query、近期上下文及“全部active＋BM25冷候选”交给`select_memory`。候选正文对应服务生成的短ID，模型最多返回5个合法ID，也可以返回空；程序校验越界、重复和格式，并对高度近似但名称不同的记录执行受限消歧。
4. 模型成功返回空数组属于正常无命中，不为凑足5条而追加内容。需要记忆的请求仍可返回profile；若没有冷热候选，则直接返回profile及空memories，省去模型调用。
5. 读取当前revision复核并发变化；若期间记忆已更改，按最新有效集合重新作混合检索，标记memory_changed_during_recall。对最终选中ID在请求预算内执行touch，记录真实访问、冷项升层及容量调整。
6. 再读取最新状态，去除已删除或被替代的条目，返回当前profile、选中记忆、revision、检索方式、降级原因和access_recorded。若统计未能记录，不能声称本次访问已持久化；存储不可用或总deadline耗尽也可能返回HTTP错误。

BM25使用`k1=1.2`、`b=0.75`，对中文采用连续字符bigram，对拉丁字母/数字按词元处理，并进行小写化。词面相关性用于缩小冷候选；最终语义选择由端侧模型完成。只读候选和注入profile不增加召回次数。

#### 5.7.3 超时回退、延迟与失败含义

模型等待上限为`min(recall.timeout_ms, 2000)`毫秒，排队、生成和JSON格式纠正共享模型调用预算；整个私有记忆请求预算为该值加100ms，默认2100ms。模型等待还受剩余请求时间约束，为存储复核预留时间。2秒是优化目标及模型等待上限，不能写成任意负载下全接口严格小于2秒的保证。

模型超时、不可用或输出无效时，程序从**完整有效active＋outdated**重新检索，不局限于前面交给模型的冷top5：

```text
fallback_score = 0.7 * norm(BM25_score) + 0.3 * norm(time_score)
norm(x) = x / max(x)
```

先排除已被替代及没有词面相关性的条目，再在相关集合中分别归一化；时间分以对数方式等价计算以避免下溢。最多返回5条，零相关候选则返回空。高访问频率不能把无关记忆挤入结果；纯语义改述没有词面关联时也可能漏召回，这属于降级能力边界。

响应区分`retrieval_method=model`与`bm25_decay_fallback`，并提供degraded/reason和耗时。混合回退后同样经过版本复核与访问记录；不能因为快速返回就计为模型成功。公共记忆、私有历史搜索和私有记忆各有独立路径，调用方不应把这三种接口的“无命中”“无需召回”“降级”混为一谈。实现入口：[recall.rs](src/recall.rs)、[BM25与混合排序](src/retrieval.rs)、[访问统计](src/store.rs)；验收口径见 [PERFORMANCE.md](docs/PERFORMANCE.md)。

## 6. 并发、恢复、删除

memory 持久队列按 owner/home/agent 分区，summary 按 owner/home/thread 分区。同分区正常任务 FIFO 串行，分区之间按上次调度序号公平轮转。默认 2 个 memory worker（可配置 1–4）与独立 summary worker；模型后台并发随 worker 数配置，总模型请求最多 4。任务总预算 120s，单阶段默认 15s。普通任务最多尝试 3 次，之后进入独立 dead 队列，不阻塞后续正常消息。正常分区排空、无可调度正常任务时尝试一次补偿；再失败进入 review，事务发布持久人工通知。具体状态机及人工接口见 [队列与人工维护](docs/MAINTENANCE_RELIABILITY.md)。

领取与快照同事务；提交同时校验lease、generation、revision和Dream游标旧值。真实前台召回的访问增量与后台维护增量合并；发生结构版本变化则拒绝旧提交重试。清空/删除令旧任务失效；清空私有记忆推进Dream游标至清空屏障。明确遗忘删除相关来源链，原始对话是否删除是独立操作。

删除 thread 只删除其对话、笔记和待处理作业，不删除公共或私有记忆，不改变记忆 revision、访问统计或跨会话身份。清空记忆与注销是独立操作。

容量上限：每个队列最多 128 个未完成任务，全局100000原始消息、1024未完成任务、最多2048已完成/取消任务留档；profile5条/4096bytes、active2048bytes、outdated10240bytes，三层合计最多256项。输入单消息≤16384bytes、单轮≤65536bytes。达到边界返回稳定错误，不无限积累。

## 7. 模型输出恢复与准入

JSON任务按同一有界链路处理：严格解析（拒绝重复key）→保留最初解析错误→语法修复→按任务白名单提取完整字段构造JSON→仍失败时把原始输出和最初错误交给模型作一次格式纠正。所有尝试共享原调用deadline，不增加无界重试。

修复只处理围栏、尾逗号、完整值外缺少闭合容器等语法；不补事实、不猜缺失字符串，不从多个答案中挑便利字段。重复key、未知字段或存在歧义时不静默丢弃。格式恢复之后仍须经过任务schema、证据、scope和候选ID校验；“能解析”不表示“可写库”。原始错误与正文不写入常规日志。

note_compress合同为纯文本，不套JSON修复。代码入口见 [json_recovery.rs](src/model/json_recovery.rs) 和 [model.rs](src/model.rs)。

## 8. 本服务的交付边界

本目录提供真实服务、真实UDS协议、SQLite与测试，不只是算法示意。它是独立 Cargo 项目，不加入 HomeAgent workspace。Master现有POC内置会话存储与本服务仍需Provider接入，两个组件都能独立运行不代表已经完成整机集成。完整线程UI/富文本/重生成、未核验语音分区等差异列于[INTEGRATION.md](docs/INTEGRATION.md)。

## 9. 深入阅读

详细事实准入、需求映射与工程限制见 [ENGINEERING_DESIGN.md](docs/ENGINEERING_DESIGN.md)；SQL、迁移与删除合同见 [STORAGE.md](docs/STORAGE.md)；Profile 三阶段审核、分区队列及人工接管见 [MAINTENANCE_RELIABILITY.md](docs/MAINTENANCE_RELIABILITY.md)。
