# agent-session-service 单层记忆功能规格

当前合同为单层 memory / schema 10。接口仍使用 `/v1/` 路由；私有状态结构属于破坏性变更，调用方必须同步升级。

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

仅 master-agent 维护六类：设备别名、澄清默认、媒体偏好、音量、语言、回复偏好。依照已有同类记录进行新增、修改、删除，严格验证类别和当前明确用户证据。公共召回不调用 LLM。

## 4. 私有 extract

- 唯一类型 `kind=memory`，每分区最多200条；新正文每条<=512 UTF-8字节，旧迁移文本原样保留。
- 输入包含全部已有记忆，不采用40条截断候选。
- extract 同时提炼、新增、更新、删除；重复不写，变更保留独立条件。
- 成功路径一次 extract 模型调用；没有独立 conflict/verify/profile 角色。
- 程序验证 ID、证据、容量、凭据、原子性；结构失败保留有界纠错和持久任务重试。

## 5. autoDream

- final memory 事件成功后排独立任务，与 extract 同分区互斥；提取优先，待执行 Dream 合并。
- 背景为游标后公共与本 agent 私有原话，分页64条/32KiB，不用笔记摘要替代。
- 加载全部 memory，一次模型调用输出 merges/deletes。冲突失效删除，重复、冗余及适宜合并的相关事实精炼。
- 合并复制最高 score 源条目的整组访问次数和时间；无访问递增或年龄归零。
- memory 与游标同事务提交；Dream 失败不回滚之前 extract。

## 6. 统计与容量

`score=access_count×exp(-0.1×days_since_last_access)`；新条目 access_count=1，年龄按整天计算。真正命中召回才更新次数和时间；修改或合并不虚增热度。超200条按 score 及确定性时间/ID次序淘汰最低项。

## 7. 召回

BM25最多20条正分候选 + score补充最多10条未入选候选，最多30条全文交 LLM；模型选0～5条。不是全量200条都交召回模型，也不要求凑满5条。

模型等待最多2s。失败回退用全量 memory 的 `0.7 norm(BM25)+0.3 norm(score)`，无可靠词面命中返回空集合。默认内部总预算2100ms；禁止宣称所有请求硬保证2s。响应必须暴露降级原因和统计写回是否成功。

## 8. 验收

默认离线测试不得访问模型。要求隔离、事务、JSON恢复、游标、回放、200容量、30候选和访问统计全部通过。真实模型评测单独显式运行，并发不超过4；报告区分提取、Dream、召回正确性及 p50/p95/max，保留失败与降级。

v1三层专属测试存档于 `tests/legacy_v1/`；不能用删除失败用例掩盖当前语义问题。当前固定用例位于 `evaluation/single_memory_v2.json`，运行报告在忽略的 `reports/` 中。详细流程见 [DESIGN.md](DESIGN.md)，接口见 [docs/API.md](docs/API.md)。
