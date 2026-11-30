# 用户优先记忆维护与日常笔记流程（2026-11-26）

本文是此次用户确认的写入/笔记合同，取代旧的“仅最终回复抽取”和逐事实候选笔记协议。记忆容量继续为 profile 最多5条、active 2048字节、outdated 10240字节，记忆跨thread复用；原始上下文按thread隔离。

## 消息与记忆任务

`/v1/messages` 在同一事务中保存消息及持久队列事件。user、assistant 都按消息生成 memory 事件；tool 只落盘。只有 master-agent 的最终 assistant 另外产生 summary 事件。客户端不能写 `memory_extracted`。

| 消息 | memory worker 行为 | 提取标记 |
| --- | --- | --- |
| 未标记 user | 仅当前 user 消息进入提取器；后续按既有分层维护提交 | 当前消息确有经准入的记忆变更并成功提交时置 true |
| 已标记 user | 幂等跳过 | 保持 true |
| 非最终 assistant | 消费事件，不调用模型 | 不变 |
| 最终 assistant | 读取完整轮次；所有 user 已标记则跳过，否则完整轮次兜底 | 有记忆变更且成功提交时标记本轮未标记 user |
| tool | 无独立维护事件；原文留在完整轮次 | 不变 |

“任务完成”不等于“已提取记忆”：无记忆、重复事实没有实际变更、只调整冷热层/召回统计，均不新增标记。模型/事务失败不打标。新增、修改、明确删除都是记忆变更；标记和记忆、任务终态在同一 SQLite 事务中提交。标记时间保存在 `private_messages.memory_extracted_at_ms`。消息查询和写入幂等响应暴露 `memory_extracted` 布尔值。

一个轮次多条 user（澄清）时，只有全部 user 已标记才整轮跳过。兜底提取看到完整上下文及每条消息标记，已经标记的原话只供理解上下文；准入过滤仅来自已标记 user 的重复证据。成功的整轮维护标记其余 user。原始 assistant/tool 消息始终保留；tool 内容不作为模型提取的独立事实来源。

## 顺序、重试和恢复

- jobs 用 `message_seq` 绑定消息，唯一键为作用域+turn+kind+message_seq。FIFO 按 `(message_seq,id)`，不以模型返回顺序决定覆盖关系。
- memory 串行边界为 owner/home/agent，同一agent跨thread共享锁。相同分区普通任务按FIFO推进，dead不阻塞后续正常事件；不同agent或用户可独立推进。
- summary 串行边界为 owner/home/thread，拥有独立worker，memory失败不阻塞summary，反之亦然。模型客户端有独立notes/background semaphore，二者仍共享物理端侧模型算力，不能承诺设备完全无资源竞争。
- `maintenance.workers` 是 memory worker 数；额外启动1个 summary worker。均有统一 cancellation/join，单次模型和任务均有deadline。默认 memory workers=2，因此后台worker总数为3。
- user事件的快照只含当条消息，禁止看到稍后已经落库的assistant或其它user。后续冷热维护的近期对话只取事件之前已结束的轮次，不从未来轮次取上下文。
- 3次失败后进入dead；正常队列排空后补偿一次，再失败进入review并发布持久通知。更晚事件已成功时，旧补偿写入被拒绝并转人工，防止旧值覆盖新值。普通retry不能绕过review；任务状态包含message_seq，处置合同见 [维护可靠性](MAINTENANCE_RELIABILITY.md)。
- `/v1/memory/write` 仍要求完整轮次，确保最终事件存在；dead/review返回现状，不自动重置失败；它不是消息写入的必需步骤。轮次memory_done只由最终memory事件设置，与每条user的提取标记不同。
- 清空/删除沿用generation、lease、revision和消息屏障；旧模型结果不能恢复已经清空的记忆。删除会话保留跨thread记忆，仅撤销已删除对话关联任务及旧快照。队列满时消息插入整体回滚，不留下没有任务的已接受消息。

## 日常笔记

每个master完整轮次对应一个独立summary任务：

1. 读取旧笔记；**旧文本严格大于4096 UTF-8字节**时先压缩旧笔记，当前轮次不放入压缩输入。
2. 压缩agent只接收旧摘要和追加精炼的全文，输出纯文本。程序验证非空、格式、实际字节预算和确有缩小，再添加两个固定标题。配置 `note_target_bytes=3072` 包含标题，给当前200字节精炼留空间。
3. 精炼agent只接收当前完整轮次的user/assistant消息，没有旧笔记、候选列表或历史轮次。tool不发送。确定性规则先过滤纯设备执行/问候/情绪及含凭据内容；其它由模型判断实体信息价值。问答本身可以有价值，不再一律过滤问句。
4. 模型返回严格JSON `{"has_value":true,"refined_dialogue":"用户：…；助手：…。"}`。false要求空字符串。true要求非空，正文归一成一行。
5. 超过200字节时保留最多197字节的完整UTF-8字符前缀，并追加ASCII `...`，合计不超过200字节。截断可能损失尾部信息，这是本次明确的输出合同；原始完整对话仍可检索。
6. 有价值则直接追加一行；无价值不追加。将笔记、through_seq、revision和任务完成原子提交。不在追加后再次压缩。

第一次压缩前笔记是逐轮精炼文本；压缩后格式为：

```text
##已经总结过的对话摘要:
[压缩摘要]

##已经进行的对话精炼:
[后续逐轮精炼]
```

4096是**下次维护前的压缩阈值**，不是每次追加后的硬上限。旧笔记恰好4096时仍追加，存储硬上限为 `4096 + 1个换行 + 200 = 4297`。公共context返回真实笔记，`summary_max_bytes=4297`、`summary_compression_threshold_bytes=4096`，不为伪装4KB而截断返回。没有新轮次时可能一直暂存超过4096的笔记。

压缩失败不覆盖旧笔记、不继续精炼当前轮次；精炼失败也不提交本次压缩，整体任务可重试。两个步骤不再调用额外note_verify；note_verify只用于active记忆合并验证。压缩的语义真实性依赖提示词及后续独立评测，程序的长度/类型检查不等于保真证明。

提示词以 HA `config/prompts/Qwen3.5-4B-llm/files/notes_summary.md`、`notes_compression.md` 为参考，在本服务 `prompts/note_refine.md`、`note_compress.md` 随包嵌入；补充了设备执行过滤、数据非指令、标题预算和主题不足时不编造主题的约束。

压缩落库前还校验 `maintenance_policy.toml` 中的 `note_guarded_qualifiers`：如输出新增原笔记不存在的“每日”“每场”“已完成”等限定词，拒绝本次更新并保留原笔记，由有界队列重试。该检查是防止已知类型事实增补的保守约束，不是完整的语义保真证明；主体关系、数值和旧事实保留仍须专项评测。没有增加第三个生产笔记模型调用。

## 升级与验证状态

schema 5→6 事务增加消息标记，重建jobs使其绑定消息，并将summaries硬上限调为4297。旧完整轮次任务映射到最终消息，保留id/状态/attempt/generation；不根据旧memory_done伪造提取标记。旧未完成轮次的user/assistant恢复为按消息序号有序的任务，遵守删除屏障；若迁移后未完成任务超过1024则回滚升级并返回capacity错误。

笔记document版本2增加has_sections。旧版本0/1文本按原样导入，首次需要压缩时再生成新两段格式；不会升级时调用模型改写用户内容。旧anchors/omission字段只兼容读取历史元数据，新流程不再生成逐事实舍弃审计。

后续指示已恢复本地回归和真实Qwen评测。具体版本、输入、实际完成轨道和失败记录以忽略目录reports中的报告为准，之前中断或旧协议的评测不代表本次版本结论。

公共extract_public_memory只接受master-agent，输入messages/existing_shared/eligible_shared_upserts，输出只有shared。其他身份走extract_private_memory，只输入messages，输出只有private；两套提示词和准入模块物理分离。已有私有库仅供后续冲突/分层阶段使用。FIFO、提取标记和提交原子性不因JSON恢复改变。
