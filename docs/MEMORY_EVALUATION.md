> 版本说明：本文保留 v1 三层架构的历史设计或评测，不代表当前实现。当前单层 memory 以 [DESIGN](../DESIGN.md)、[SPEC](../SPEC.md) 和 [新评测报告](SINGLE_MEMORY_EVALUATION.md) 为准。

> 本文包含历史版本的评测结果，不能作为当前提示词与统一提取改造的验收结果。现行评测协议见 `evaluation/README.md` 和 `docs/TESTING.md`；本次实测报告在 `reports/prompt-redesign-final-report.md`。

# 三层记忆评测协议

## 目标与不可混用的四条证据链

1. **确定性规则/故障注入**：临时SQL、可控时间和模型替身。证明容量、衰减使用评分、隔离、来源图删除、并发更新、非法模型提案拒绝等不变量；不证明Qwen语义质量。
2. **真实顺序写入**：175轮固定合成对话，其中128条可延续任务事实、合计18528字节原文。经message API写入用户/最终助手消息，逐轮等异步任务完成，保存三层快照。同一个bulk用户跨thread累计，不重置记忆，不预填记忆。此轨道验证抽取、画像、独立维护和生命周期真实组合。
3. **故障恢复续跑**：若出现dead、补偿或人工review，保留自然运行失败报告与SQL快照；当前dead不阻塞后续正常任务。显式`--continue-after-dead`仅在临时评测库将失败job改为canceled以继续观测其余固定输入，不补写丢失事实、不清空记忆。每次干预记录在`interventions`，不能宣称自然175轮无人值守通过。
4. **满窗召回**：独立预填40条短记忆（正文2008字节＋40个分隔符字节＝2048字节），隔离抽取失败对召回的影响。固定12种查询（词面/多目标/改述/上下文指代/负例），默认重复3遍共36次API，另有10次完整候选直接模型调用。可用`--between-requests-ms 3500`增加请求间隔，对比连续请求与留间隔时的表现；等待不计入接口延迟。原始模型无2000ms前台模型deadline；报告单列，不能和API混算。

## 固定输入与预期

`evaluation/memory_scale.jsonl`每条包含id、stream、kind、text、预期tier、required事实组、absent_current/absent_all、no_new等。全部synthetic；运行前锁定SHA-256，后续失败不反写预期。

| 维度 | 用例覆盖 | 判分 |
|---|---|---|
| profile提炼 | 五个字段、active晋升、多字段同轮 | 预期字段必须出现在profile；不以active存在代替 |
| profile更新 | 换职业、搬家、改名、性格变化、超过五次更新 | 最新事实保留，原旧条目不在当前profile/active；冷来源可留 |
| profile兼容值 | 同时兼职、真名/笔名 | 不得把仍有效的兼容值误删；必须正确归层 |
| profile删除 | 地址、所有职业 | 三层和衍生来源不残留被忘记的内容 |
| 主体/负例 | 他人引用、假设、问句、问候、情绪、设备操作 | 不新增、不改变既有记忆；任务失败另列 |
| active事实 | 16个地点×8类任务，共128个多属性事实 | 新增事实的主体、时间、数量、否定、存放位置等都保留 |
| active简洁性 | 原文证据、exact重复、措辞不同的同义片段 | 来源保真、字节分布、重复增长、合并后字节是否减少；不把原文拼接称为语义压缩 |
| active冲突 | 预算300→500、保留周六和同行人 | 当前层无旧预算；未改变事实仍存在 |
| active容量 | 同owner跨thread持续超过2KB | 每轮≤2048字节；低访问项降层、最近实际访问保护 |
| outdated | 自然降层事实重新查询、最近上下文指代 | 返回正确ID、事务升为active、访问计数增长；更正旧值不能复活 |
| outdated压力 | 200条受控插入、时间/频率竞争与近期升级 | 冷容量≤10240；低衰减使用分优先删；无压力不能误作TTL删除 |
| 满窗召回 | 词面/改述/多目标/指代/无事实 | ID精确集合、precision、recall、负例误召回率、降级率、p50/p95/max |

`required`的每组terms必须共同出现在一条被保存的事实中；多个独立事实使用多组。`source_fidelity`检查正文的各原文行是否属于此前输入，不等价于所有原文含义都被正确归属或完整保留。引用错误仍可通过来源保真检查，因此必须有主体负例。

## 核心指标

- **任务完成率**：实际done的轮数/已执行轮数，重试和取消另外统计。
- **逐轮语义通过率**：所有该轮事实/噪声/冲突/容量检查都通过。不能用jobs=done替代。
- **关键属性保留率**：required组匹配数/required组数；按profile/durable/conflict分组。
- **噪声污染率**：有no_new要求的轮次中，三层ID/文本/tier发生非预期变化的比例。失败任务但没有污染应同时报告任务失败。
- **冲突/遗忘**：分别统计当前层旧值残留与三层被忘记内容残留。
- **容量违规率**：每层逐轮字节及总数超限次数；只代表资源边界。
- **记忆简洁性**：每项UTF-8字节分布、正文相对source长度、重复/相似片段实例；长度短不能替代完整性。
- **冷热转换**：真实降层/删除次数、自然冷事实召回升层与使用统计。受控时间测试说明时间衰减逻辑，不声称真实等待了7天。
- **召回precision/recall**：以ID集合计数。语义改述和上下文指代必须与同词查询分组。未成功存入的事实不是“应当召回为空”的负例，必须标记缺失并计为端到端失败。
- **延迟**：全部请求、正确且未降级、降级三个分布；样本数、p50、p95、观测max。HTTP失败、超时、未执行不能删除。
- **模型整理可靠性**：分层模型调用、确定性fallback、抽取恢复与维护重试单列。容量正确不代表分层模型方案被接受。

任何“通过”都只适用于给定fixture、二进制、环境和运行次数。合成模板不能代表真实用户总体分布；多语言、同时多用户、设备模型争用以及长期漂移仍需独立验收。

## 运行方法

先按TESTING.md启动当前.env.local对应NAS模型代理。模型评测串行运行，避免多个评测脚本彼此争用。服务和数据库均在本地临时目录，结束后清理进程；保留的SQL是synthetic报告附件。

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo test --all-features --locked
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/evaluate_memory_scale.py \
  --model-ready /tmp/session-memory-model-ready.json \
  --binary target/release/ug-agent-sessiond \
  --output reports/memory-scale-natural.json
```

自然链阻断后，可明确续跑，不覆盖原报告：

```sh
python3 scripts/evaluate_memory_scale.py \
  --model-ready /tmp/session-memory-model-ready.json \
  --resume-report reports/memory-scale-natural.json \
  --continue-after-dead \
  --output reports/memory-scale-recovery.json
```

恢复只接受完整顺序前缀、相同fixture与二进制SHA，复制上次synthetic数据库；未执行的输入不会当通过。若两个独立stream之间出现跳跃导致不是顺序前缀，应重新用显式恢复模式从头跑，不拼接不同数据状态。

```sh
python3 scripts/evaluate_recall_matrix.py \
  --model-ready /tmp/session-memory-model-ready.json \
  --repeats 3 --output reports/recall-capacity-matrix.json
python3 scripts/evaluate_capacity.py \
  --model-ready /tmp/session-memory-model-ready.json \
  --samples 10 --output reports/capacity-scale-repeat.json
```

两个召回脚本都是预填诊断；不计入175轮写入。NAS只使用既有模型，未部署记忆服务、未修改生产数据库。


## 已暴露问题的修复优先级与再验收条件

这部分是后续实现方案，不表示已经修复。

1. **输入与生命周期可靠性**：维护前计算完整prompt的有界预算；抽取只看本轮及相关旧事实，避免全部冷记忆/时间元数据反复送模。dream分块或以确定性分层为主，不要求小模型列举所有历史ID。模型调用增加结构化错误分类，区分输出不合法、输入超限、后端异常。dead后的产品恢复策略需明确保留顺序与更正因果，不能照搬评测的直接取消。再验收：175轮无人值守，无干预、无dead，128条任务事实逐轮均完整。
2. **画像来源和事实原子性**：修复证据跨句展开，将画像字段分成有原文位置和主体的事实；只有当前用户第一人称自述可以提升。兼容多职业/笔名不能被单值字段替换吞掉。再验收：复合画像、他人引文、兼容值全通过，五条上限不能以信息损失换取。
3. **冲突与遗忘**：主题/字段和来源范围显式化，对明确删除字段遍历复合条目的对应事实，检查冷层与合并衍生记录。再验收：身份变更旧值不在当前层；明确遗忘三层无残留；未被更正的计划属性保留。
4. **召回质量与延迟**：候选筛选和fallback都使用有界最近上下文，不能只看query词面；无同词查询需要语义候选方案或可满足质量的模型预算。超时后的后端推理是否取消需要联调测量，不能仅依赖本地future被丢弃。再验收：完整2KiB、上下文指代/改述/负例、多目标矩阵无漏项且不靠降级凑2秒；重复、并发与设备忙碌分别报告。
5. **简洁性与冷热效果**：当前原文合并不能称为语义压缩。若引入受验证的重写/字段结构化合并，必须保住主体、数值、时间、否定和来源；容量淘汰由确定性策略处理。再验收：实际写入自然触发多轮降层、冷层压力淘汰，再用历史上下文召回恢复；不能只看预填测试。

## 2KiB active 复测口径

active硬上限调整为2048 UTF-8字节（每条另计1字节分隔符）。固定175轮写入及查询Gold不变；满窗召回仍为40个候选主题，正文改为简洁完整子句，共2048字节，不能声称与4096字节基线是完全相同的模型输入。active是常驻存储上限；召回包含全部active及BM25冷层top5，文本由2048+10240字节持久容量共同约束。每轮写入完成维护后才发下一轮，维护worker=1；满窗召回同样串行并留3500ms请求间隔，代理并发硬上限3，不做高并发压测。

自然任务失败与评测器显式取消dead后的续跑分别报告，取消任务不算产品自动恢复。报告保留每个二进制和来源哈希；写入维护结果与最终召回二进制存在差异时必须列明差异路径及测量范围，最终召回结论只使用最终二进制实测。

## 公私有分离、dream与混合召回评测

- `tests/memory_redesign_v2.rs`：公私提取和存储拒绝越界；200条容量竞争逐项校验参考排名；BM25无关/替代版本过滤；全部active进入模型；超时从完整冷热集合混合检索；真实2秒deadline；迁移访问统计及不重复累计；冲突复核与多字段保护。
- `evaluation/dream_quality.jsonl` / `scripts/evaluate_dream.py`：独立合成前置状态，真实模型通过消息API触发维护；覆盖同字段/存放位置冲突、不同人物、历史事件、部分字段不能整条删除、相关升温与无关不升温。明确标记seeded_preconditions，不计为自然写入成功。
- `evaluate_memory_scale.py`：175轮自然写入、profile变更/删除、事实提取、冷热容量与真实召回；不植入记忆，串行worker=1。
- `evaluate_public.py`：写入必须走master-agent，公共六类修正与负例单独测。
- `evaluate_recall_matrix.py`：满2048字节的12类查询×3；结果区分正确率、precision/recall、降级率、所有请求p50/p95/max。固定40条只是边界fixture组成，不是服务候选数量上限。

全部模型轨道串行执行。测试失败保留报告和Gold，不通过删用例或扩大允许输出消除失败。评测输出仅在忽略的reports/中，记录二进制和fixture校验和。

新增独立扩展集 `dream_holdout.jsonl` 覆盖英语/德语冲突、不同人、历史事件、额外约束保留、主题切换及多目标冷召回。扩展集用于验证泛化，失败单列，不以更新提示词后的回放冒充未见样本验证。

```sh
python3 scripts/evaluate_suite.py --model-ready /tmp/session-current-model.json \
  --binary target/release/ug-agent-sessiond --output-dir reports/memory-redesign \
  --tracks public dream dream_holdout recall scale
```

自然写入轨道新增 `unpressured_old_facts_preserved`：独立新事实写入且冷热合计未触发容量压力时，已有事实必须仍被保存或完整包含在合并结果中；防止新事实通过而旧事实被误删的假阳性。删除另外要求程序确认更正证据或精确同主体字段，不能仅靠两次模型同意。
