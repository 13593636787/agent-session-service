# 记忆架构：结构化公共记忆与私有记忆三层架构生命周期

## 1. 设计目标与处理分工

记忆的价值是为后续同一用户、同一Agent提供准确、简洁、当前有效的事实。它不同于完整聊天历史，也不能代替授权。公共与私有extract分开：`master-agent`只维护owner/home公共六类；其他agent只维护owner/home/agent私有空间。长期记忆跨thread复用，source_thread_id/turn_id仅用于溯源，不决定记忆归属，删除会话不删除记忆。

Qwen3.5-4B负责语义提案与审核；代码负责证据、scope、ID、容量、计数、排序、队列与提交。所有角色共用一个端侧模型服务，不需要云端模型或embedding。分阶段的目的是让每一步输入和失败影响可检查，不能把同一模型的两次同意当成绝对正确。

## 2. 公共记忆：六类固定结构

| category | 固定value形状 | 召回时机 |
|---|---|---|
| `device_aliases` | `[{"alias":"宝宝房","map":"次卧"}]` | query命中别名或映射名称 |
| `clarification_defaults` | `[{"command":"打开卧室灯光","clarify":"一楼"}]` | command受控文本匹配 |
| `media_preferences` | `{"music_like":["民谣"],"music_dislike":[],"video_like":["武打片"],"video_dislike":[]}` | query含播放/推荐/音乐/音量等媒体词 |
| `volume_preference` | `{"defaultVolumeCap":"40"}` | 媒体相关查询 |
| `locale_preference` | `{"locale":"zh-Hans"}` | 始终加载已保存值 |
| `reply_preferences` | `[{"text":"以后回复简洁明了"}]` | 始终加载已保存值 |

- **别名映射**：宝宝放就是次卧 `device_aliases`：`[{"alias":"宝宝房","map":"次卧"}]`
- **澄清默认**：以后打开卧室灯光默认就是打开一楼的卧室灯光 `clarification_defaults`：`[{"command":"打开卧室灯光","clarify":"一楼"}]`
- **影音偏好**：以后不要播放周杰伦的歌，电影推荐武打片 `media_preferences`：`[{"music_dislike":"周杰伦","video_like":"武打片"}]`
- **音量偏好**：以后音量默认调到40 `volume_preference`：`{"defaultVolumeCap":"40"}`
- **语言偏好**：以后都用中文回答我 `locale_preference`：`{"locale":"zh-Hans"}`
- **通用偏好**：以后回答我的问题要简洁明了 `reply_preferences`：`[{"text":"以后回复简洁明了"}]`

`volume`为0–100的规范十进制字符串；locale仅zh-Hans/en/de；媒体四字段完整，喜欢与不喜欢不能同时包含同一对象。列表同类可多条并存，固定key冲突按明确的新要求更新，不把旧列表全部覆盖。

### 2.1 写入闭环

1. master的user事件立即排队，`extract_public_memory`读取messages、existing_shared和程序预筛选的eligible_shared_upserts。
2. 用户明确要求/陈述且命中六类，才允许提出新增/修改。没有合法类别且没有明确遗忘，程序跳过无意义模型调用。
3. 模型输出结构化提案；程序校验schema、类别、原话证据、数值、否定与敏感信息。
4. 加载现有类别后解决同key更新、媒体正负偏好冲突、删除；类别revision CAS保证并发一致性。
5. 事务提交后，才给相应user打memory_extracted标记。

“把音量调到40”是当前操作，不自动变成“以后默认40”；假设、引用、他人自述、密码和未确认助手推断不因模型提议而成为公共记忆。客户端不能直接提交任意memory JSON绕过证据。

### 2.2 对HA grounding的价值

公共召回是SQL读取＋确定性字段匹配，**不占用模型生成**。例如NLU仍提取room=宝宝房，读取别名候选后可由HA在grounding前解析为canonical room名称“次卧”，再在当前owner catalog中查真实房间/设备。澄清默认“一楼”可以在缺失楼层时缩小候选；用户当次明确说“二楼”时不能被旧默认覆盖。

这是接入设计，不表示已修改HA runtime。多实体、过期别名、房间不存在、跨owner或权限不足仍需澄清/拒绝；记忆既不能输出可信设备ID，也不能替代InteractionBinding或高风险确认。详见 [INTEGRATION.md](INTEGRATION.md)。

## 3. 私有记忆三层架构及容量

| 层 | 内容与定位 | 容量 | 模型召回可见性 |
|---|---|---|---|
| profile | 稳定描述用户且预期一两年仍有效的事实；语义判断，无固定字段白名单 | 最多5项，合计≤4096bytes | 非无需召回输入直接加载 |
| active | 当前持续事项、计划、习惯、约束、已准入的执行经验 | **2048bytes** | 全部交给select_memory |
| outdated | 冷却但仍可能有用的事实、暂存来源旧版本 | 10240bytes | 未被替代项BM25 top5参与前台候选 |

字节口径：每条text的UTF-8字节＋一个换行。active没有40条限制；40仅是既有满窗评测中恰好凑足2048bytes的一套夹具。`active_text`是SQL记录的文本投影，当前不维护第二份权威MEMORY.md文件。

三层总项数≤256，证据总量≤65536bytes；`superseded_by`非空的旧来源不得进入正常召回或升级。

## 4. user优先提取和更新

```mermaid
flowchart TD
  E[user或未提取final完整轮次] --> X[extract_private_memory]
  P[当前profile + 全部active] --> X
  X --> V[schema/目标ID/证据/事实审核]
  V --> U[应用新增 更新 合并 删除]
  U --> F[Profile主体/时间分类与ID选择]
  F --> D[Dream已存事实整理]
  D --> C[容量控制 + 冷冲突复核]
  C --> R[公共对话游标相关性选择]
  R --> B[冷热容量再次竞争]
  B --> T[事务提交 标记 游标 计数]
```

### 4.1 提取同时处理现有记忆

`extract_private_memory`读当前未处理消息和已有profile/active，一次完成精炼、去重、新增、补充、冲突更新与明确遗忘，不再拆成先extract后另一个conflict规划器。

```json
{"private":[{"operation":"upsert","target_ids":["c0"],"text":"家庭聚餐改为周日，仍不吃花生","evidence":"聚餐改到周日，其他安排不变。"}]}
```

新增target_ids为空；更新/合并/删除只能引用当前快照ID。每次≤16项，每项≤8个目标；text默认≤512bytes、evidence≤2048bytes。text是总结，evidence是当前消息连续原文，二者不必相同。不会在失败时用整段用户原话顶替精炼结果。

### 4.2 程序准入与事实审核

私有身份不允许修改公共类别。程序检查证据确在当前未处理消息中、目标属于同分区、profile 的 Dream 所有权、禁止凭据/噪声。破坏性替换需明确更正、同主体字段或保留原事实的补充依据。

`private_change_verify`只接受/拒绝精炼及破坏性变更，不重新规划维护；不能为压缩丢失仍有效主体、数字、条件、否定。错误可在共享任务deadline内向原extract做一次有界纠错。整个提案通过后才修改快照；失败不打提取标记。

### 4.3 profile维护

程序从已准入 active 按句号、分号和换行生成完整事实子句，轮转选取最多32条候选；不使用职业名单或五字段正则，不能补出隐含主体。无法独立成立的子句由语义审核拒绝。每项保留原来源及原文证据。

1. `profile_stability` 在看不到后续提案的情况下，独立判断候选长期稳定性。普通“喜欢”、最近尝试、临时借住或近期安排不进入可提升集合；爱好需要明确长期证据。
2. `profile_maintain` 读取已有 profile、候选、当前用户原话与可提升ID，只选择 promote_ids / remove_ids / demote_ids，不生成新文字。已有画像默认保留；明确当前变更可移除旧画像；容量不足时可降级较低价值项。
3. `profile_verify` 独立核验每个操作。程序拒绝非法/重复ID、非可提升候选、超过5项、没有当前用户消息的删除和任何未通过的审核。阶段有总deadline，提案校正最多一次，由 maintenance_policy 配置。
4. 程序把选中子句移入profile，并从active移除该子句，保留其余事项；正文和使用统计不让模型重写。没有选择的active不变；未明确选择操作的已有profile不变。

extract不能通过upsert目标直接撤下profile；新陈述先入active，再由Dream处理画像变化。明确遗忘仍可直接删除相关来源链。不同语义步骤共享同一端侧模型，错误可能相关；程序约束和真实泛化测试共同降低风险，但不承诺开放域零误判。

## 5. Dream维护的两个职责

### 5.1 整理已有事实：冲突与合并

`dream_consolidate`比较active内部、outdated内部及跨层事实。每次选择近期私有上下文相关锚点和按revision轮转的锚点，最多两组；每组≤12项/3072bytes。**模型只看到这组已存记忆**，不会从历史重新生成已删除事实。

合并需语义兼容、更短、保留独立信息，经 `note_verify`审核。全冷来源合并仍为冷；含热来源可为热；统计继承来源最大值，避免把一次访问多个来源机械累加成多次独立使用。

冲突删除要求同主体/适用范围、可靠更正依据、时间顺序以及完整覆盖；不同人、历史实际事件或未覆盖约束保留。`cold_conflicts`另分批比较outdated与当前active，`cold_conflict_verify`独立复核；未确认或有疑点的冷项本轮禁止升级。该保守设计可能保留潜在冲突，不代表开放域冲突都已解决。

轮转与相似候选受词面召回约束，不等于每次穷举全库任意两条关系。模型语义误判仍需长期质量测试。

### 5.2 公共对话驱动的冷记忆升级

`context_relevance.md`才是根据近期对话判断outdated是否应升级的角色，不在dream_consolidate提示词中混做。

- 私有分区保存 `dream_cursor`；领取维护任务时固定同owner/home公共消息上界 `dream_through_seq`。
- 从游标之后按seq读取实际公共user/assistant原话，包含thread/turn标识；不用当天笔记、不用私有触发语句替代。
- 跨thread、跨天消费；每页≤64消息、正文≤32768bytes，完整消息不截断。BM25只使用正文，避免元数据污染相似度。
- 从未被替代/未被冷冲突检查阻止的outdated里筛≤12项/3072bytes；Qwen最多选5个已有ID。
- 选中后access_count/context_hits各+1；保留原最后访问时间；尝试升active，再与现有active竞争容量。
- 每页的记忆、计数、游标原子提交。失败不推进；继续页设置extraction_done，不重复extract；固定上界后新消息由下个任务处理。

没有新公共消息或没有相关候选时无需相关性模型。当前触发方式仍是私有memory任务；仅写公共消息不会立即向全部agent扇出Dream任务。清空私有记忆推进游标屏障；重启和失败重试不重复计已提交页。

## 6. 时间衰减与使用频率复合评分

采用频率×时间衰减，避免只看最近时间或累计访问次数中的任一因素：

```text
access_count = 初始1 + 真实API召回次数 + Dream有效选中次数
last_use = max(created_at_ms, last_accessed_at_ms, last_recalled_at_ms)
days_since_last_access = floor(max(0, now_ms - last_use) / 86400000)
time_score = access_count * exp(-0.1 * days_since_last_access)
```

| 操作 | access_count | last_access / age | 额外统计 |
|---|---|---|---|
| 新条目 | 初始化1 | 创建当天age=0 | 来源与证据 |
| 真实返回召回 | +1 | 更新访问时间、age归零 | recall_count+1 |
| Dream有效选中 | +1 | **不更新访问时间** | context_hits+1 |
| 仅读候选/注入profile | 不变 | 不变 | 不伪造使用 |
| active降层、outdated升层 | 延用同条目 | 不因层迁移重置 | promotion/demotion审计 |

例如20天未访问、count=3，score约0.406；Dream选中后count=4，score约0.541，**不是4**。`last_promoted_at_ms`仅审计，不参与last_use。

active超2048bytes，最低score逐条降入outdated；outdated超10240bytes，最低score逐条删除。无压力时不因“7天未用”自动TTL清空。相同分依次按最后使用、创建时间、稳定ID确定顺序。比较使用 `log(count)-0.1*days` 防止指数下溢。刚被Dream选中的旧项也可能输掉容量竞争、留在冷层；有效选中次数仍保留。

明确遗忘独立于低分淘汰：按来源关系删除相关版本，禁止已忘事实由旧来源复活。原始对话仍在，若用户要求同时删除，另调用线程删除接口。

## 7. BM25与私有记忆前台召回

### 7.1 BM25参数与分词

本机小规模有界集合直接计算BM25，无需外部检索服务：

```text
BM25(q,d) = Σ IDF(t) * tf(t,d)*(k1+1)
                    / [tf(t,d)+k1*(1-b+b*|d|/avgdl)]
IDF(t) = ln(1 + (N-df(t)+0.5)/(df(t)+0.5))
k1=1.2，b=0.75
```

中文连续汉字bigram；拉丁字符与数字按词元，统一小写，忽略标点。有低文档频率的区分词时要求至少命中一个，减少纯泛词干扰。该算法对词面相似有效，但无法保证无词面重叠的语义改述召回。

### 7.2 正常模型选择

无需记忆的问候/即时命令直接空返回；其余加载profile和最近3轮上下文。**全部active**保留，outdated按query＋最近user上下文BM25选top5，统一交 `select_memory`。模型只能返回最多5个候选短ID，允许空数组，不能创造事实。

不按40条裁剪active，也不为提速截断记忆正文。返回前复核revision与删除状态；最终实际命中才touch更新全局访问统计。实际召回冷项可升级并参与容量竞争，单条超过active窗口则保留冷层，正文不截断。

### 7.3 超时和无效输出回退

```text
fallback_score = 0.7 * norm(BM25_score) + 0.3 * norm(time_score)
norm(x) = x / max(x)
```

回退在**完整active+outdated**上重新评分，不局限于先前模型候选；先排除被替代和无词面命中条目，再在相关集合分别归一化。时间分用 `exp(log_score-max_log_score)` 等价实现，避免极老事实下溢。最多返回5条，并明确 `degraded=true / reason / retrieval_method=bm25_decay_fallback`。

同一请求里模型排队、生成、JSON纠正共享预算。默认模型等待≤2000ms，总请求默认2100ms；详见 [PERFORMANCE.md](PERFORMANCE.md)。回退的速度不能代替语义正确率，无匹配时空返回优于输出高频无关记忆。

## 8. 端到端示例

1. uclaw收到“我是一名护士，每周二晚上参加英语课”：消息落私有表并入队；extract精炼为职业与课程，程序准入，职业进入profile，课程进入active；成功提交给user打标。
2. 用户说“我已经转做研究员”：extract读取已有profile，先写 active，Dream 核对本人明确变更，移除旧职业并决定新事实是否稳定；保留其他画像。
3. 大量新事项超过2KB：低衰退分的“自行车购买凭证在蓝色文件袋”降入outdated，访问统计保持。
4. master公共问答谈到“自行车送修需要什么”“需要购买凭证”：下次uclaw维护读取公共游标后的这两条原话，context_relevance选中现存凭证记忆；count+1、年龄保持，尝试升active。
5. 若active超限，比较所有热条目score；凭证不享受无条件保护，可能仍留冷层。
6. 用户真正问“凭证放在哪里”：全部active＋BM25冷候选交Qwen选择；最终返回命中并更新真实访问时间。若模型超时，按0.7/0.3回退，不把降级称为完整语义成功。

## 9. 系统提示词与角色索引

| 文件 | 角色及调用位置 | 输出 |
|---|---|---|
| [extract_public_memory.md](../prompts/extract_public_memory.md) | master公共六类提取，extraction/public.rs | shared变更 |
| [extract_private_memory.md](../prompts/extract_private_memory.md) | 读取profile/active后统一精炼更新，extraction/private.rs | private变更 |
| [profile_stability.md](../prompts/profile_stability.md) | 不读取维护提案的独立长期稳定性判断 | classifications（subject / persistence） |
| [profile_maintain.md](../prompts/profile_maintain.md) | Dream 的稳定画像判断、保留与变更 | promote_ids / remove_ids / demote_ids |
| [profile_verify.md](../prompts/profile_verify.md) | 画像稳定性及删除依据的独立核验 | accepted_ids |
| [private_change_verify.md](../prompts/private_change_verify.md) | 新增精炼/更新/删除的事实审核 | 接受/拒绝 |
| [dream_consolidate.md](../prompts/dream_consolidate.md) | 已存冷热事实冲突与合并，memory_stages/dream.rs | merges/conflicts |
| [note_verify.md](../prompts/note_verify.md) | **私有记忆合并**事实审核 | accepted_ids |
| [cold_conflicts.md](../prompts/cold_conflicts.md) | outdated与active矛盾提案 | conflicts |
| [cold_conflict_verify.md](../prompts/cold_conflict_verify.md) | 删除旧值前的独立复核 | accepted_ids |
| [context_relevance.md](../prompts/context_relevance.md) | **公共游标原话驱动outdated升级**，thermal.rs | ids≤5 |
| [note_refine.md](../prompts/note_refine.md) | 当前公共轮次精炼 | has_value/refined_dialogue |
| [note_compress.md](../prompts/note_compress.md) | 旧公共笔记超限压缩 | 纯文本 |
| [search_plan.md](../prompts/search_plan.md) | 私有历史检索计划 | date_term/keywords |
| [select_memory.md](../prompts/select_memory.md) | 前台私有候选相关性选择 | ids≤5 |

profile分类、容量、time_score、BM25、游标和统计是代码行为，不另设虚构的模型agent；没有全权“forget_memory”模型按心情淘汰冷记忆。
