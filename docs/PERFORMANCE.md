> 版本说明：本文保留 v1 三层架构的历史设计或评测，不代表当前实现。当前单层 memory 以 [DESIGN](../DESIGN.md)、[SPEC](../SPEC.md) 和 [新评测报告](SINGLE_MEMORY_EVALUATION.md) 为准。

# 召回延迟、端侧资源与验收口径

## 1. 2秒是前台目标，不是后台维护预算

服务所有语义工作使用同一个端侧 **Qwen3.5-4B**，模型经HTTP over UDS访问。无需云端LLM、额外embedding模型或向量数据库。程序执行身份隔离、日历计算、SQL、BM25、容量与事务；模型负责有界提案和相关性判断。

前台采用短计划/短ID输出，search_plan和select_memory默认各128输出token；私有active全文≤2048bytes，冷候选最多5条。后台extract、审核、压缩与Dream包含多个阶段，不应计入“召回2秒”，也不保证2秒内完成。

## 2. 当前代码的准确预算

依据 [recall.rs](../src/recall.rs)、[model.rs](../src/model.rs)、[lifecycle.rs](../src/lifecycle.rs)：

| 路径 | 默认预算 | 超时或失败行为 |
|---|---:|---|
| 公共上下文/公共记忆/私有recent | 2000ms | SQL读取，必要时HTTP错误 |
| 私有context/search全链路 | 2000ms | 计划失败返回degraded空结果；SQL/总deadline可能HTTP504 |
| 私有memory/recall模型等待 | ≤2000ms | 回退至全量冷热BM25＋衰退分 |
| 私有memory/recall总预算 | **2100ms** | 预留使用计数、revision复核等后处理 |
| 外层HTTP请求 | 5000ms | deadline_exceeded |
| 单后台维护任务 | 120000ms | 持久重试与dead状态 |
| 后台模型阶段 | 通常≤15000ms | 共享任务总deadline，不无限重试 |

私有记忆具体计算：

```text
total_deadline = start + min(recall.timeout_ms, 2000) + 100ms
model_deadline = min(now + min(recall.timeout_ms, 2000), total_deadline - 50ms)
```

模型排队、传输、生成与JSON格式纠正共享调用deadline。实际UDS客户端耗时包含序列化、调度等开销，不能仅以返回elapsed_ms证明严格SLA。默认2000配置不是“所有请求<2000ms”的保证。

若集成要求为客户端预留余量，可设timeout_ms=1800，此时私有记忆内部总预算1900ms；通常更早进入词面回退，必须重新测准确率与降级率。本次默认配置测试不能代替1800配置的性能证据。

## 3. 召回为何可在2秒内完成

公共读取不调用模型；私有context只生成日期和词，实际日期边界与完整轮次SQL由程序做；私有memory向模型传全部2KB active＋有限冷候选，模型只选最多5个ID。两条前台链路均不运行extract、Dream或笔记压缩。

程序缓存/热库之外的速度不能通过截断记忆正文、偷偷预筛active或固定40条候选取得。40是容量测试构造的条目数，真正上限是UTF-8正文＋换行2048bytes。真实长短记忆决定实际条数。

本次正常非降级请求的结果与异常见 [BENCHMARK_REPORT.md](BENCHMARK_REPORT.md)。准确表述是“已验证端侧正常召回路径可在2秒内完成”，不是“全负载最坏延迟已经保证小于2秒”。

## 4. 超时后的质量边界

私有记忆回退：

```text
score = 0.7 * norm(BM25_score) + 0.3 * norm(time_score)
time_score = access_count * exp(-0.1 * days_since_last_access)
norm(x) = x / max(x)
```

从有词面相关性的全active/outdated条目中取top5。时间分不能让无关高频事实混入。没有词面重叠的改述/指代可能漏召回，所以必须报告degraded、准确率、precision/recall和负例误召回率。context/search没有同等BM25兜底，失败空结果不能当作“无需检索”。

## 5. 并发与物理资源

模型信号量前台2、记忆后台与 worker 数一致（默认2，上限4）、笔记1；另有全局4并发硬上限。后台worker不等于独立物理模型，增加worker不能保证端侧推理吞吐同比增加。测试脚本客户端顺序执行，不同时启动多个长评测。代理另有并发限制；NPU上的其他服务竞争、队列、冷启动、长提示词都会影响耗时。

本次是在本机运行独立服务，通过测试代理调用NAS既有模型；代理链路耗时包含在UDS客户端测量内，不等价于纯NAS同机部署性能，也不是完整用户语音端到端延迟。未部署新的NAS服务或修改NAS生产数据。

## 6. 测量规范

每组记录源码/二进制/fixture哈希、运行日期、时区、模型与预算、种子数据方式、active_bytes、并发、样本数。分别统计：全部请求p50/p95/max、正确且非降级请求延迟、降级率、HTTP错误率、正负例质量。小样本最大值仅为观测最大值，不能推出未来最坏上界。

直接模型诊断取消前台deadline，定位模型本身速度/质量；不得混入服务API SLA。预置SQL的2KB容量实验只证明召回，不能证明自然extract能持续写入同等质量的事实。

新增 Profile 语义阶段的延迟计入后台维护，不计入前台 2 秒预算；历史召回报告不构成本次并发配置的负载保证。
