# agent-session-service 单层记忆功能规格

当前合同为单层 memory / schema 11。接口仍使用 `/v1/` 路由；私有状态结构属于破坏性变更，调用方必须同步升级。

## 1. 身份与存储

- UDS peer UID、固定 agent_id、可信用户与 home 身份构成访问边界。
- 上下文按 owner/home/thread 隔离，私有上下文额外按 agent 隔离。
- 公共记忆按 owner/home 隔离；私有 memory 按 owner/home/agent 隔离，跨 thread 复用。
- 删除 thread 不删除任何持久记忆。清空记忆使旧提取和 Dream 失效，不能通过旧任务恢复。

## 2. 写入与上下文

- role 接受 user、assistant、tool；客户端按完整轮维护 turn_id 与连续 ordinal。
- user 入队优先提取；final assistant 若所有对应 user 已提取则跳过，否则提取完整轮。
- 仅真实记忆变更成功提交才标记 memory_extracted。
- 公共笔记先按需压缩旧笔记，再精炼当前轮，精炼追加上限 200 字节；现有笔记超过 4096 字节才触发下次压缩。
- private/recent 默认两完整轮，支持 turn_count；private/search 支持自然日期和默认今天，返回完整轮消息，默认10轮/4096 content字节。

## 3. 公共记忆

仅配置为 `public_writer=true` 的 Agent 维护六类：设备别名、澄清默认、媒体偏好、音量、语言、回复偏好。依照已有同类记录进行新增、修改、删除，严格验证类别和当前明确用户证据。公共召回不调用 LLM。

## 4. 私有 extract

- 唯一类型 `kind=memory`，每分区最多200条；新正文每条<=512 UTF-8字节，旧迁移文本原样保留。
- 输入包含全部已有记忆，不采用40条截断候选。
- extract 同时提炼、新增、更新、删除；重复不写，变更保留独立条件。
- 每条有效 memory 可带最多8个、总计最多512字节的 `recall_triggers`；它们是最终 `text` 中不存在的语义扩展词，程序会过滤正文已有词、重复项、控制字符及超出容量限制的词。相关性由 extract/Dream 模型负责，程序不维护泛词黑名单。
- 成功路径一次 extract 模型调用；没有独立 conflict/verify/profile 角色。
- 程序验证 ID、证据、容量、凭据、原子性；结构失败保留有界纠错和持久任务重试。

## 5. autoDream

- final memory 事件成功后检查持久 Dream 门；自上次完整 Dream 以来实际新增、修改或删除至少5条 memory 才入队独立任务。无实际变化的 extract 不计。与 extract 同分区互斥；提取优先，待执行 Dream 合并。
- 背景为游标后公共与本 agent 私有原话，分页64条/32KiB，不用笔记摘要替代。
- 加载全部 memory，一次模型调用输出 triggers、merges、deletes。triggers只更新已有条目的 recall_triggers；merges处理冲突、重复、冗余及适宜合并的相关事实，并重新生成合并后的触发词；deletes处理有对话证据的失效条目。
- 程序禁止同一条目同时出现在 triggers 与 merges/deletes 中；空 triggers 列表明确清空该条目的触发词，触发词更新不改变正文、证据或访问统计。
- root schema 恢复后，程序逐项忽略只有一个源 ID 的 merge。有效 delete 优先于重叠 merge：任何包含已删除源 ID 的多源 merge 整项忽略；无效 delete 为 no-op，不占用 ID 或阻止合法 merge。triggers 重叠、非法 ID 和合法多源 merge 间的冲突仍严格失败。
- 合并复制最高 score 源条目的整组访问次数和时间；无访问递增或年龄归零。
- memory 与游标同事务提交；分页 Dream 在最后一页完成后重置 Dream 门。Dream 失败不推进游标、不重置门，也不回滚之前 extract。

## 6. 统计与容量

`score=frequency_factor(access_count)×time_factor(days_since_last_access)`；频率因子向4饱和，时间因子按30天半衰期衰减且不低于0.25。新条目 access_count=1。真正命中召回才更新次数和时间；修改或合并不虚增热度。超200条按 score 及确定性时间/ID次序淘汰最低项。

## 7. 召回

BM25F 将 `text` 与 `recall_triggers` 作为两个字段，字段权重分别为 `0.75` 和 `0.25`，共享每个 term 的文档频率与 IDF，并在字段长度归一化后合并 term frequency；最多取20条正分候选，再以 score 补充最多10条未入选候选，最多30条全文与触发词交 LLM；模型选0～5条。不是全量200条都交召回模型，也不要求凑满5条。

模型等待默认 3s，调用 `/v1/memory/private/recall` 时可通过可选 `timeout_ms`（1–180000ms）指定单次模型召回超时；未传或参数无效时回退至默认 3s（或配置的 `recall.timeout_ms`）。超时或模型失败回退用全量 memory 的 `0.7 norm(BM25F)+0.3 norm(score)` 召回最多 5 条，无可靠词面命中返回空集合。禁止宣称所有请求硬保证在超时值内返回。响应必须暴露降级原因和统计写回是否成功。

## 8. 验收

默认离线测试不得访问模型。要求隔离、事务、JSON恢复、游标、回放、200容量、30候选和访问统计全部通过。真实模型评测单独显式运行，并发不超过4；报告区分提取、Dream、召回正确性及 p50/p95/max，保留失败与降级。

v1三层专属测试存档于 `tests/legacy_v1/`；不能用删除失败用例掩盖当前语义问题。当前固定用例位于 `evaluation/single_memory_v2.json`，运行报告在忽略的 `reports/` 中。详细流程见 [DESIGN.md](DESIGN.md)，接口见 [docs/API.md](docs/API.md)。
