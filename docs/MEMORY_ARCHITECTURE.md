# 公共六类记忆与私有单层 memory

公共记忆独立extract并按六类保存；私有记忆最多200条，extract维护新增修改删除，autoDream按原始对话游标合并与删除。

完整架构图、各阶段输入输出、统计继承和事务边界见 [整体设计](../DESIGN.md)。接口见 [API](API.md)，容量和验收见 [SPEC](../SPEC.md)，实际质量与延迟见 [单层评测报告](SINGLE_MEMORY_EVALUATION.md)。
