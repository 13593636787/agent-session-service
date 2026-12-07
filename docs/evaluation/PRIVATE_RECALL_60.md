# 私有记忆召回 60 场景评测

## 目标

本评测把三件事分开验收：

1. `PrivatePolicy::skip_recall` 是否只跳过噪声、即时命令和明显一般知识。
2. 有时间锚点的问题是否会把过期记忆送入模型或最终响应。
3. 真实端侧 `Qwen3.5-4B-llm` 在不受 2 秒短时限约束时的召回质量和实际效率。

测试使用独立 owner/home 的临时 SQLite；每条样例由正式 daemon 的 `/v1/memory/private/recall` 读取，不修改生产数据库。

## Skip Recall 策略矩阵

策略 fixture 位于 `evaluation/private_recall_policy_120.jsonl`，共 120 条：

- 60 条应跳过：问候、情绪、即时设备命令、计算、定义和一般知识。
- 60 条应召回：用户身份、住址、家人、健康、物品位置、时间锚点、历史、偏好、计划和上下文引用。

结果：

| 指标 | 结果 |
|---|---:|
| 正确跳过 | 60/60 |
| 正确放行 | 60/60 |
| 误拦 | 0 |
| 漏拦 | 0 |

本次测试发现并修复了通用规则缺口：

- “请把灯关掉”等带祈使前缀的即时命令此前没有命中设备命令规则。
- “多少克、多少度、是什么、为什么…”等一般知识问句此前没有命中无召回规则。
- “今天、本周、这次”等时间锚点此前可能被一般知识过滤器误拦。
- “我的常用、正式、住址”等个人属性短语现在优先视为召回意图。

## 质量 fixture

`evaluation/private_recall_quality_60.jsonl` 包含 60 条用例：

| Slice | Cases | 内容 |
|---|---:|---|
| temporal | 16 | 已过期、今天有效、未来有效、长期有效、历史事实、有效期边界 |
| lexical | 12 | query 与 memory 正文有直接词面关联 |
| trigger | 12 | 需要 `recall_triggers` 提供同义扩展 |
| context | 8 | 需要最近对话解决“那个、这些、她”等指代 |
| negative | 12 | 知识库中不存在对应事实，期望空结果 |

每个 owner 额外加入 30 条同类干扰记忆。正式 API 从 fielded BM25F top20 和 usage score top10 组成最多 30 条候选，再交模型选择最多 5 条。

## 2026-12-03 无短时限实测

诊断配置：

```toml
request_timeout_ms = 120000

[recall]
timeout_ms = 120000
```

60 条用例重复 2 次，共 120 个请求。

| 指标 | 结果 |
|---|---:|
| Exact recall | **108/120（90.0%）** |
| 未降级 exact | **108/120** |
| Precision | **97.3%** |
| Recall | **87.8%** |
| 无匹配 query 误召回 | **2/24（8.3%）** |
| 过期目标进入候选 | **0** |
| 过期目标进入最终响应 | **0** |
| 模型路径降级 | **0/120** |
| HTTP 错误 | **0/120** |

重复两轮结果一致：每轮均为 54/60。

### 分组

| Slice | Exact | Precision | Recall | Expired leaks |
|---|---:|---:|---:|---:|
| lexical | 24/24 | 100% | 100% | 0 |
| negative | 24/24 | 100% | — | 0 |
| temporal | 30/32 | 90% | 100% | 0 |
| trigger | 20/24 | 100% | 83.3% | 0 |
| context | 10/16 | 100% | 62.5% | 0 |

### 效率

| 链路 | p50 | p95 | max |
|---|---:|---:|---:|
| 正式 `/v1/memory/private/recall` | **2376 ms** | **2524 ms** | **2618 ms** |
| 模型 transport | **2369.92 ms** | **2513.22 ms** | **2577.26 ms** |

120 个请求全部由真实模型完成，没有使用 BM25 降级结果。模型 transport 占端到端耗时绝大部分；SQLite 查询、候选组装、revision 复核和 access 更新合计只占少量时间。

这批测试显示：

- 默认 2 秒预算下，本测试集绝大多数请求会因为约 2.37 秒的模型延迟而降级。
- 放宽时限后，模型质量本身明显高于确定性 BM25/decay 回退。此前 2 秒配置下为 90/120，但全部降级；本次仍为 108/120，且全部由模型完成。
- 若要同时保证真实模型质量和 2 秒目标，需要优化模型冷启动、prompt 输入、排队策略或同机 transport；单纯延长 deadline 会改善正确率，但不满足 2 秒产品目标。

## 失败分析

12 个失败由 6 个场景重复两轮组成：

- `time_expired_trip`：过期目标没有泄漏，但模型误选了干扰记忆 `distractor-11`。
- `trigger_school`：“孩子在哪里上学”没有召回到“女儿的学校”目标，说明 trigger 缺少“上学/孩子”等桥接词。
- `trigger_restaurant`：“聚餐应该避开什么”没有召回到“不吃牛肉”目标，trigger 未覆盖“聚餐”语义。
- `context_camera`：最近对话已明确“摄影学习资料”，但候选生成只看当前 query，目标未进入模型候选。
- `context_allergy`：最近对话提到“腰果鸡丁”，但当前 query“点那个菜可以吗”无法独立激活过敏记忆。
- `context_family`：当前 query 用“她”指向妹妹，候选生成没有利用最近对话补全实体。

这 6 个场景在两次重复中表现完全一致，说明问题稳定存在而不是随机波动。

## 产物

- 完整 JSON：`reports/private-recall-long.json`
- 逐条 Markdown：`reports/private-recall-long.md`
- 120 次真实模型请求与响应：`reports/private-recall-long-capture.jsonl`
- 策略矩阵：`evaluation/private_recall_policy_120.jsonl`
- 质量 fixture：`evaluation/private_recall_quality_60.jsonl`
- 评测脚本：`scripts/evaluate_private_recall_60.py`

## 复现

```sh
PYTHONPATH=scripts python3 scripts/evaluate_private_recall_60.py \
  --model-ready /path/to/model-ready.json \
  --capture reports/private-recall-long-capture.jsonl \
  --binary target/release/ug-agent-sessiond \
  --output-json reports/private-recall-long.json \
  --output-md reports/private-recall-long.md \
  --repeats 2 \
  --request-timeout-ms 120000 \
  --recall-timeout-ms 120000
```

不传超时参数时，脚本同样使用 120 秒诊断预算；生产服务配置默认仍为 2 秒。

## 未被 skip_recall 拦截的无需召回 query

策略前置过滤不会覆盖所有语义上无需召回的输入。为避免把“策略未拦截”直接视为错误，另建 `evaluation/private_recall_passthrough_negative_60.jsonl`，包含 5 组各 12 条：

| 类别 | 示例 |
|---|---|
| social | 问候、感谢、寒暄、情绪和日常闲聊 |
| conversation_control | 继续、换个话题、再说一遍、解释不清等对话控制 |
| immediate_action | 未命中命令正则的口语化设备操作 |
| transient_hypothetical | 假设、临时安排和无新增实体的短期表达 |
| general_knowledge | 天气、常识和非个人事实问题 |

生产 Rust 回归确认这 60 条 query 都不会被 `PrivatePolicy::skip_recall` 拦截，因此全部进入正式召回 API。每组重复 2 轮，共 120 次真实模型请求，长预算为 120000ms。

| 指标 | 结果 |
|---|---:|
| 正确返回空结果 | **116/120（96.7%）** |
| 误召回 query | **4/120（3.3%）** |
| 唯一场景通过 | **58/60** |
| 模型路径 | **120/120** |
| 降级 | **0** |
| HTTP 错误 | **0** |

| 类别 | 正确空结果 |
|---|---:|
| social | 24/24 |
| conversation_control | 24/24 |
| immediate_action | 22/24 |
| transient_hypothetical | 24/24 |
| general_knowledge | 22/24 |

所有 query 都进入了模型。即使用户没有请求任何记忆，usage-score 仍会补足 10 条或 11 条候选，因此模型必须主动返回空 IDs。

两轮结果稳定一致，每轮都有两个相同误召回：

- `把音乐声放大些`：即时音量操作被“音乐”词面诱导，误选“用户的音乐会手册资料”。
- `明天出门要带伞吗`：天气问题被“雨伞”词面诱导，误选“用户的雨伞资料”。

这两个候选都不能作为问题答案；问题属于模型相关性判断不足，而不是候选数量或过期过滤失效。其余口语化即时操作、闲聊、对话控制和假设输入均返回空结果。

本次真实模型端到端 p50/p95/max 为 **2168/2350/2529ms**，模型 transport 为 **2165.75/2347.77/2526.42ms**。完整结果见 `reports/private-recall-passthrough-60.md`，原始响应见 `reports/private-recall-passthrough-capture.jsonl`。
