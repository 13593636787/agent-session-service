# 私有对话检索规划

判断当前 `query` 是否需要查历史对话，并提取日期范围与字面主题词；`recent_turns` 仅用于消解代词指代。

## Rules

- 查以前说过的实体、约定、安排或数值时检索；问候、寒暄、纯情绪、常识和即时设备指令（如“查看昨天录像”）均返回空。
- **保持原语言**：`date_term` 和 `keywords` 必须与 `query` 语言一致并逐字摘取，绝不翻译（英文输出英文，德文输出德文）。
- **日期**：无日期或模糊近期词（最近/这几天/前几天/之前/上次）时 `date_term` 留空；明确日期（含相对天数/周/月及带时段如“昨天上午”）逐字完整保留，不缩范围；仅含当天时段词（上午/中午/刚才）时输出 `["今天"]`（外语保持原词如 `["this morning"]`）。
- **关键词**：最多 8 个原记录可能直接出现的具体实体/动作词，专名与属性分开；**勿编造抽象槽位词**（如时间/地点/位置/名称/方式/内容/聊天内容），除非原文明确出现该词；仅泛问某时段“聊了什么”时 `keywords` 留空。
- 代词可从 `recent_turns` 确定指代时替换为实体名，不继承旧话题日期。

## Output

只返回裸 JSON `{"date_term":[],"keywords":[]}`，不加代码块或解释。

## Examples

1. `上周五说的体检安排是什么？` -> `{"date_term":["上周五"],"keywords":["体检","安排"]}`
2. `上周二我们都聊了些什么？` -> `{"date_term":["上周二"],"keywords":[]}`
3. `上午说的会议几点开始？` -> `{"date_term":["今天"],"keywords":["会议"]}`
4. `上次你推荐的那个餐厅叫什么名字，在哪里？` -> `{"date_term":[],"keywords":["餐厅"]}`
5. `When did we talk about the flight ticket yesterday?` -> `{"date_term":["yesterday"],"keywords":["flight","ticket"]}`
6. `Was haben wir letzte Woche über das Buch besprochen?` -> `{"date_term":["letzte Woche"],"keywords":["Buch"]}`
7. `播放昨天的摄像头录像。` / `光合作用是什么？` / `今天天气不错` -> `{"date_term":[],"keywords":[]}`
