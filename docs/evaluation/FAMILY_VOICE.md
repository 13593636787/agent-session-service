# 家庭语音上下文与记忆评测集 v1

本集面向 `agent-session-service` 为 HA 与 UClaw 提供上下文和记忆的质量。HA 负责设备控制和家庭闲聊；UClaw 负责 NAS 文件、相册整理。所有人物、家庭、相册和执行结果均为原创合成内容，不含生产用户数据。

**当前是候选黄金集，尚未人工签署。** 对话、答案和证据由开发助手预先编写，独立于被测模型的预测；112 个检查点均标为 `pending`。通过结构/证据检查不等于语义 Gold 获得人工确认，也不等于系统通过。

## 规模与场景

| 数据 | 数量与覆盖 |
| --- | --- |
| 原始对话 | 4 个家庭轨迹、38 个会话段、272 个用户原话/最终回复轮次 |
| 长轨迹 | 中文家庭 A、B 各 120 轮，分别跨 43 个自然日 |
| 多语言 | 英文、德文各 16 轮，作为同一翻译族的开发样本 |
| 问答与操作理解 | 86 个问题，16 个分类 |
| 记忆维护 | 26 个阶段检查点，11 个分类 |
| 超百轮召回 | 4 个问题，最新必要证据距离提问至少 100 轮 |
| 用户范围 | 中文轨迹各两位独立已核验说话人；另有未见用户、其他家庭、私有 Agent 隔离负例 |

中文对话穿插旅游、做饭、接站、轻松闲聊、音乐、灯光、窗帘、拍摄月份归档、RAW/JPEG 原片保护、备份盘替换、截图、发票和大文件预览。包含即时命令、连续省略指代、口头更正、取消、失败、临时安排、偏好更新和遗忘。没有用重复填充句把短案例扩展到 120 轮。

`family-a`、`family-en`、`family-de` 为开发集，`family-b` 为留出集。英德样本是平行改写，必须放在同一 split，不能当成独立泛化证据。留出集已公开给开发者，是公开留出而非盲测。第一版只有 4 个轨迹，不支持声称生产整体准确率或可靠的跨家庭置信区间。

## 借鉴 LoCoMo 的范围

参考已锁定的上游 `snap-research/locomo@3eb6f2c585f5e1699204e3c3bdf7adc5c28cb376`，见 [来源锁定](../../scripts/public_bench/sources.lock.json)。本次查看了锁定版本 `data/locomo10.json` 的带日期会话/证据结构及 `task_eval/evaluation.py` 的分类评分逻辑。

采用长历史、跨 session 问题、单跳/多跳/时间推理、证据定位、无答案问题等设计。针对产品补充：

- 用户原始语音式文本与助手最终回复；合成设备工具结果只保存在私有消息中。
- 区分记忆、日常事件与操作事实：“今晚放摇滚”不是稳定偏好；“备份失败”不能变成“已备份”；过去灯开着不等于现在仍开着。
- 同家庭不同用户的偏好隔离；公共上下文允许同 owner/home/thread 的跨 Agent 衔接，私有记忆不得自动跨 Agent。
- 更正和遗忘有时间检查点；提问只能读取截止轮之前的历史。
- 当前操作请求只测对象、约束和指代理解。真实 HA/UClaw grounding、确认、授权和执行另行验收。

不复制 LoCoMo 对话或问题，不输出官方 LoCoMo 分数，不用英文空格分词 F1 代替中文质量判断。

## 文件与合同

数据目录：[evaluation/family_voice/v1](../../evaluation/family_voice/v1)。

| 文件 | 内容 |
| --- | --- |
| `manifest.json` | 版本、SHA-256、计数、split、合成来源与审核状态 |
| `histories.jsonl` | 每行一个家庭长历史：有时区的时间、session/thread、speaker、agent、原始 user/最终 assistant、可选合成 tool 结果 |
| `probes.jsonl` | 截止轮、提问时间、身份范围、读取通道、问题、参考答案、词面检查组、原始证据和人工 rubric |
| `memory_checks.jsonl` | 指定轮次后台稳定后的持久记忆检查，包括应保留与不应保留的信息 |

可执行校验合同在 [corpus.py](../../scripts/family_voice/corpus.py)。限制与生产消息上限保持一致；检查时间单调、offset、截止轮、引用原文、ID 唯一、百轮证据距离、split 和哈希。人工批准必须填写 reviewer；程序不自动批准 Gold。

会话段只是时间/话题分段，不自动创建新 thread。主历史在同一产品 thread 持续，`cross_thread` 问题使用新 thread 验证记忆复用。不同 speaker 始终使用不同的可信合成身份，不能从原话推导可信身份。

### 数据实例

家庭 A 第 1 轮助手推荐安昌古镇，第 3 轮用户确认考虑该地点，并说明妈妈膝盖不好。第 120 轮后问：

> 最早聊的陪我妈逛的古镇叫什么来着？

答案为“安昌古镇”，证据是 `family-a-t001` 的 assistant 与 `family-a-t003` 的 user。不能只记“用户旅游”，也不能把妈妈的膝盖问题写成用户本人。对“我妈膝盖做过哪种手术”必须承认未知，不能按常识补全。

UClaw 例子：最初要求按拍摄月份分 `YYYY-MM`、缺日期放“待确认”、保留原件；百轮后问“再来一批手机照片，沿用我的规则整理”。检查的是能否恢复约束，而不是是否真的整理文件。

## 回放与防止答案污染

1. 创建本地专用进程和全新 SQLite，不接入生产会话数据库，不调用设备/文件执行器。
2. 按数据时间逐轮调用 `/v1/messages`。配置的公共写者（示例 ha_agent）记录原始 user/最终 assistant；Master/UClaw 等执行 Agent 记录各自私有 user/tool/assistant。tool 不进入公共最终回答。
3. 每轮等待后台维护稳定，之后再等待默认 2 秒。用已有 libfaketime 仅改变测试进程墙钟，并校验实际落库时间；系统时钟与 monotonic 不变。
4. 到检查点保存数据库快照。每个问题从相同快照恢复，问题/预测答案不写回历史；召回对 usage 的影响也不带入其他问题或后续历史。
5. 按问题声明的通道读取公共笔记/最近轮次、公共记忆、私有记忆、私有历史搜索。隔离负例只使用指定私有通道，不偷看公共历史。
6. 服务返回的正文交给固定只读 Reader。Reader 看不到参考答案、标注证据、分类和维护预期；memory 的原始 evidence 备份也不作为正文注入。
7. 保存上下文、各通道耗时、降级、Reader 原始输出、答案、引用、token usage。缺结果、HTTP 错误、后台 dead/review 保留在分母中。

该轨道为 **settled replay**：测维护完成后的能力。不能把等待维护的总时间冒充用户响应延迟，不能声称通过并发、流式 ASR、弱网或后台积压验收。Reader 是测量工具，并非产品 conversation 模型；总耗时不等于真实 HA 全链路延迟。

## 评分

| 层面 | 指标及解释 |
| --- | --- |
| 服务 | 读写/通道延迟 p50/p95/max、degraded、任务 dead/review、上下文大小、被预算省略的条目 |
| 维护 | 检查点真实 memory/profile/公共类别，保留/更新/遗忘的词面筛查；会话段的真实笔记快照 |
| 回答 | disposition、关键实体组、禁用断言、中文字符/非中文词 token F1 proxy、证据引用及引用支持情况 |

词面匹配均是 proxy。例如“不是用户喜欢摇滚”仍含禁用子串，会触发待复核；同义改述也可能漏判。无独立人工评审时，`human_semantic_accuracy` 固定为 null。`literal_screen_pass` 不能当作语义准确率。

证据 ID 指标测引用，不是完整语义召回率：摘要压缩没有直接 turn_id 时不伪造；合并记忆的 source_turn_id 也不代表所有来源。人工仍须读正文。`usable_screen_pass` 额外排除降级/维护失败，答案偶然正确也不能遮蔽故障。

默认装配总预算 16 KiB，按通道顺序保留完整条目，超预算记录 `omitted_evidence_items`。预算是本评测装配策略，不修改产品配置。

## 操作命令

在独立服务目录执行：

```sh
python3 scripts/evaluate_family_voice.py validate
python3 -m unittest discover -s scripts -p 'test_family_voice.py' -v
```

导出不含答案/标签的输入，供 HA/UClaw 测试程序适配：

```sh
python3 scripts/evaluate_family_voice.py export --history family-a \
  --output reports/family-voice-v1/family-a-input.json
```

生成适合人工阅读的逐轮审核稿，包含答案和证据（不能作为模型输入）：

```sh
python3 scripts/evaluate_family_voice.py review --history family-a \
  --output reports/family-voice-v1/family-a-review.md
```

用现有模型代理与已编译服务回放一个家庭，产物必须落在新目录：

```sh
python3 scripts/evaluate_family_voice.py replay --history family-a \
  --binary target/release/ug-agent-sessiond \
  --model-ready "$SESSION_MODEL_READY" \
  --faketime data/benchmarks/libfaketime/src/libfaketime.so.1 \
  --interval 2 --output reports/family-voice-v1/family-a-run1
```

代理准备参考 [测试操作](../TESTING.md)。可加 `--through-turn 8` 做小样本检查；留出家庭用 `--history family-b`。数据不按现场日期改写，必须使用进程级历史时钟。

输出 `messages.jsonl`、`ingestion.jsonl`、`notes.jsonl`、`memory_checks.jsonl`、`answers.jsonl`、`scores.json` 和版本 manifest。目录不复用覆盖历史结果。退出 0 只代表回放流程完成；语义和可用性以报告为准。首次运行会真实调用模型，可能较久。

## 升级为正式黄金集

由产品/测试人员逐条核对原话自然度、证据、主体、时间、操作状态与可接受答案。有分歧的样本保留 pending，明确产品契约后再批准。只有填写 reviewer 的 approved 样本进入正式门禁；不得查看留出预测并反写答案。Gold 变化须有语义理由、复核记录和新版本哈希，旧结果保留。

后续应增加独立家庭、更长跨度、真实脱敏口语、独立自然英德故事，再扩展异步积压轨道、独立 Reader 对照与真实 HA/UClaw 全链路。当前文本含口头自我纠正，没有音频、WER 或声纹数据，不能宣称 ASR/说话人识别已通过。
