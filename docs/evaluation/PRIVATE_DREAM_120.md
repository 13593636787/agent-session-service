# extract_private 与 Dream 120 轮评测

## 目标与边界

本评测使用 `evaluation/private_memory_120.jsonl` 和 `evaluation/dream_120.jsonl`，分别在正式 daemon 和真实 `Qwen3.5-4B-llm` 上执行 120 轮。extract_private 通过 `/v1/messages` 写入 user 和 final assistant，经过真实 maintenance queue、`PrivatePolicy::no_information`、模型、JSON 恢复、`PrivatePolicy::admits`、准入和 SQLite 提交。Dream 使用独立 owner/home、预置 memory 和实际 user/assistant 对话，逐个投递正式 dream job；最终状态由 `memory_stages::dream::apply` 校验并提交。

测试不修改 fixture 以迎合模型。程序恢复、模型重试、正式准入拒绝和 dead job 分开记录。

## 覆盖范围

| extract_private 分组 | 用例数 | 覆盖 |
|---|---:|---|
| noise | 14 | 问候、情绪、问句、设备命令、一般知识、临时要求、凭据 |
| insert | 20 | 用户画像、偏好、关系、计划、任务和证据约束 |
| update | 15 | 同主题变化、更正、数值和时间更新 |
| delete | 15 | 明确遗忘、删除和取消 |
| noop | 10 | 已存在事实、同义表达，要求不重复写入 |
| triggers | 15 | 语义扩展、正文外触发词、相关性和无关词控制 |
| validity | 18 | 显式有效期、无期限和绝对日期 |
| postfilter | 3 | 问句、即时命令、假设 |
| mixed | 10 | 增删改组合、噪声与有效事实混合 |

| Dream 分组 | 用例数 | 覆盖 |
|---|---:|---|
| conflict | 20 | 当前事实冲突、替代关系和无关条目保留 |
| merge | 40 | 重复、相似、互补和冗余 memory |
| trigger | 25 | 问句、重叠、泛词和无关触发词重写 |
| preserve | 20 | 历史事实、不同人物、不同项目、未再提及的事实 |
| mixed | 15 | 冲突、合并、触发词和保留规则组合 |

## 前置与后置过滤

`tests/private_dream_policy_120.rs` 对全部 120 条 extract fixture直接执行生产 Rust 策略。

- `PrivatePolicy::no_information` 命中 4 条，这 4 条在正式链路均未调用模型。
- 120 条中所有期望进入模型的输入均没有被 `no_information` 误杀。
- 这是保守噪声门：另外 20 条问候、一般知识、问句、情绪等仍会进入模型，由语义层跳过。它们不会因前置过滤被丢掉，但因模型语义错误产生 1 条一般知识误写。
- `PrivatePolicy::admits` 对 112 条应作为有效私有事实的候选全部准入，误杀 0；对 8 条问句/即时命令/假设候选全部拒绝，漏放 0。
- `admits` 是后置结构边界，不负责判断一般知识价值；这类问题由 extract 模型负责。

## 2026-12-02 正式服务结果

测试并发上限为 4，Dream 作业按单轮逐次投放，避免无关队列排队污染单次阶段时限。

| 模块 | 通过 | 总数 | 通过率 | p50 / p95 / max |
|---|---:|---:|---:|---|
| extract_private | 94 | 120 | 78.3% | 5443.78 / 11876.58 / 72519.16 ms |
| Dream | 27 | 120 | 22.5% | 4044.80 / 55614.90 / 78139.51 ms |

样本数较小且包含多轮模型重试，这是固定场景诊断结果，不应当作公开基准总分。

### extract_private 分组

| Group | Passed | Total |
|---|---:|---:|
| insert | 16 | 20 |
| update | 15 | 15 |
| delete | 7 | 15 |
| noop | 6 | 10 |
| noise | 13 | 14 |
| triggers | 14 | 15 |
| validity | 14 | 18 |
| postfilter | 2 | 3 |
| mixed | 7 | 10 |

表现较好的是 update：15/15 均保留已有 ID，并正确替换变化内容。主要问题：

- 8/15 条明确删除没有落库。模型有时把删除解释成无变更，正式准入因而没有删除授权；这些不是程序误删。
- 6/10 条重复事实产生了额外状态变化，说明模型对中文同义改写识别不稳定。
- 4/18 条有效期遗漏：`下下周五`、`今天`、`明天` 和 ISO 日期均失败。
- 3/20 条新增事实遗漏了用户姓名或英文/德文中的关键实体。“不加糖咖啡”经人工复核按同义语义通过。
- 1 条一般知识被错误写成用户记忆。
- 1/15 条触发词没有提供足够相关的语义扩展。
- 2 条复杂抽取在结构或证据校验中反复失败并进入 dead。

### Dream 分组

| Group | Passed | Total |
|---|---:|---:|
| conflict | 2 | 20 |
| merge | 0 | 40 |
| trigger | 1 | 25 |
| preserve | 18 | 20 |
| mixed | 6 | 15 |

Dream 对“不要过度修改”的保留能力相对较好，20 条中有 18 条保持历史事实、不同人物或不同项目。主要问题：

- 模型常把 `deletes` 嵌在 `merges` 数组中，或把单个源 ID 写成 merge；正式校验正确拒绝这些提案，重试后仍可能进入 dead。
- 冲突组中多数旧事实没有被删除；少数保留条目又被误删或错并。
- 40 条 merge 全部未达到验收：部分模型没有合并，部分合并后正文并不比源正文更短，部分沿用了源条目的泛化触发词。
- 25 条 trigger 中只有 1 条通过。常见问题是清空触发词、保留正文中已有词、重复使用泛词或没有产生强相关扩展。
- 部分看似“无操作”的场景被模型合并，说明模型仍会过度整理。正式程序不能推断用户意图，因此无法把这些错误 merge 自动纠正为 no-op。

## JSON 稳定性

| 指标 | 结果 |
|---|---:|
| 公共任务模型 HTTP 调用 | 493 |
| 原始严格 JSON | 88 |
| 标准 `json-repair` 后成功 | 405 |
| 最终 JSON 解析失败 | 0 |
| 任务级结构规范化发生作用 | 247 |
| 语义纠正重试 | 188 |
| dead jobs | 23 |

模型仍大量使用 Markdown 代码围栏，因此严格 JSON 命中率不高；标准 `json-repair` 能全部解析。结构规范化和业务校验挽救了部分字段问题，但没有替模型修正错误事实、错误 ID 或不可靠触发词。

Dream 的 93 个失败场景中，93 个都有模型调用；其首个响应有 60 个包含把 `triggers`、`merges` 或 `deletes` 放进另一个 root 数组的内嵌结构，61 个首个响应实际触发了结构规范化。正式后处理确实会递归把内嵌 root 字段提升到顶层，并随后补齐各数组条目的固定字段。提升之后仍可能得到单源 merge、同一 ID 同时参与 delete 与 merge、或其他违反业务约束的提案，正式 `dream::apply` 会拒绝这些提案；这些不是 root_schema 未被提升。

本次首轮长测的后 45 个 Dream 作业曾因 `/tmp` 被清理导致模型 UDS 文件消失，正式服务记录为 `model_unavailable`。这些基础设施失败没有计入最终质量结果；后 45 条改用仓库持久目录中的代理 socket 和本地 `json-repair` 重跑，并替换对应结果。前 75 条有效模型调用保留。

## 关键缺陷

1. extract_private 对明确删除的中文表达不稳定，遗漏率 8/15。
2. extract_private 对同义重复和一般知识仍可能误写。
3. 有效期提取仅识别部分日期表达，4/18 遗漏。
4. Dream 的模型输出结构不稳定，常把删除嵌入 merges 或形成单源 merge。
5. Dream merge 的压缩、冲突和触发词维护整体质量低。
6. Trigger 重写质量低：泛词、正文已有词、空触发词和低相关性较多。
7. 正式校验和 dead 队列能阻止错误提案落库，但模型连续两次失败后仍进入人工维护。

## 产物

- `reports/private-dream-e2e-live-final.json`：240 条最终状态、job、原始模型响应和耗时。
- `reports/private-dream-e2e-live-final.md`：逐条维护结果。
- `reports/private-dream-live-capture-final.jsonl`：首轮有效调用和 45 条补测的真实模型请求与响应。
- `reports/private-dream-e2e-live-final.service.log`：正式 daemon 日志。
- `reports/private-dream-rerun-final.json`：45 条基础设施失败补测的原始结果。

## 复现

安装 `scripts/task_eval_requirements.txt` 中的依赖。启动临时模型 UDS 代理和 capture 代理后：

```sh
PYTHONPATH=scripts python3 scripts/evaluate_private_dream_e2e_120.py \
  --model-ready /path/to/model-ready.json \
  --model-capture reports/private-dream-live-capture.jsonl \
  --binary target/release/ug-agent-sessiond \
  --output-json reports/private-dream-e2e-live-final.json \
  --output-md reports/private-dream-e2e-live-final.md \
  --workers 4
```

离线验证 fixture 和过滤合同：

```sh
cargo test --locked --test private_dream_policy_120
python3 -m unittest discover -s scripts -p 'test_*.py'
```
