> 版本说明：本文保留 v1 三层架构的历史设计或评测，不代表当前实现。当前单层 memory 以 [DESIGN](../DESIGN.md)、[SPEC](../SPEC.md) 和 [新评测报告](SINGLE_MEMORY_EVALUATION.md) 为准。

# 当前记忆维护设计

本文件描述现行实现；完整合同以 [MEMORY_LIFECYCLE.md](MEMORY_LIFECYCLE.md) 为准。
提示词设计依据和 JSON 提案见 [PROMPT_AND_EXTRACTION_REDESIGN.md](PROMPT_AND_EXTRACTION_REDESIGN.md)。

## 提取与提交

公共与私有 extract 按受信任 agent 身份物理分离。公共只有六类固定结构；私有读取已有 profile、active，直接提出精炼新增、更新、合并或明确遗忘，不再使用 extract 后的独立 active 冲突规划。

程序先校验 schema、ID、原文证据、敏感信息、字段兼容性和文本边界。摘要与破坏性提案需要事实审核；审核只决定接受/拒绝，不生成替代方案。全部通过后应用更新和来源关系，最后 CAS 提交。失败不标记 user 已提取，不把原始长消息复制成记忆。

## 分层与 dream

profile 最多5条/4096字节，无固定领域白名单。extract 新事实进入 active，Dream 通过主体/稳定性分类、操作 ID 选择、独立审核从 active 提升长期画像并处理明确变化；不确定爱好留 active。有效语义否决保留原画像。active 上限2048 UTF-8字节。冲突/合并、冷层复核和游标公共对话相关性升级仍独立执行，详见 [维护可靠性](MAINTENANCE_RELIABILITY.md)。

合并必须保留所有仍有效的事实，通过数字和语义审核，并实际缩短文本。公共游标对话的相关性选择增加 access_count 和 context_hits，recall_count 仍只计真实 API 召回。升层不重置全局使用年龄，继续参与容量竞争。参见 [Dream 游标合同](DREAM_CURSOR.md)。

## 遗忘与容量

显式遗忘通过 extract 的 delete 操作和来源图清理完成，已删除独立 forget_memory 提示词和任务。用户遗忘和压力淘汰不同：后者始终由程序按 access_count × exp(-0.1 × days_since_last_access) 排序。active 最低分降为 outdated；outdated 超10240字节时最低分删除。没有模型决定淘汰分数，也没有低于容量时自动七天删除。

## 笔记

最终 master 回复独立触发笔记：维护前旧笔记超4096字节先由 note_compress 压缩并加两个固定标题，再由 note_refine 仅精炼当前轮次。程序对精炼结果按 UTF-8 截断至200字节（含省略号）并追加。笔记内容质量与记忆提取质量分别评测。

## 验证

合同测试覆盖原子拒绝、来源图遗忘、并发统计、FIFO、分区隔离、容量与超时。真实 NAS 模型评测使用一次性本地数据库，固定写入、dream、独立保留集和满2KB召回分开执行；不以 mock 通过声称模型质量达标。结果保存在忽略的 reports/，最新报告会明确列出失败与未测项。
