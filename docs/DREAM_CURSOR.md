# Dream增量原话游标

游标按owner/home/agent跨thread保存。背景为同owner/home下公共和当前agent私有原话，不读取其他agent私有对话。每页64条/32KiB，失败不推进，重启从已提交游标继续。

完整架构图、各阶段输入输出、统计继承和事务边界见 [整体设计](../DESIGN.md)。接口见 [API](API.md)，容量和验收见 [SPEC](../SPEC.md)，实际质量与延迟见 [单层评测报告](SINGLE_MEMORY_EVALUATION.md)。
