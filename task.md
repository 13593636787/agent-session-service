## task1
对系统继续完成以下改进：
1. 对extract_private_memory.md进行了改进，增加了记忆有效期validity_date字段，该字段会提取记忆的有效期描述如"这周"、“下个月”、“下月”、“下月3号”、“下下周五”等一些列的时间期限描述词，程序拿到这个字段后需要根据本地时间将其转为绝对年/月/日的时间格式:xxxx/xx/xx，然后保存在sql中。若为空则代表长期有效。程序层需要尽可能的兼容处理所有的这些时间描述。
2. 公共记忆、私有记忆所有的记忆条目在sql中都要有create_time字段(年/月/日格式即可)记录记忆的存入时间
3. 共有记忆召回时，按照要求召回这六个字段{"device_aliases":"","clarification_defaults":"","media_preferences":"","volume_preference":"","locale_preference":"","reply_preferences":""}。并且程序层要处理各个字段中记忆条目的冲突和合并：字段除了media_preferences字段，其他字段若有多个记忆条目如reply_preferences字段里的多条text字段记忆最终需组成[{text:},{text:}]；而media_preferences字段中的多条记忆条目需按照{"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]}四个字段合并；对于device_aliases、clarification_defaults、volume_preference和locale_preference字段，若记忆条目中有冲突，如对于device_aliases有{"alias":"宝宝房","map":"次卧"}、{"alias":"宝宝房","map":"主卧"}两条记忆，alias冲突，则保留时间最近的那一个条目，如对于clarification_defaults有{"command":"打开卧室灯光","clarify":"一楼"}、{"command":"打开卧室灯光","clarify":"一楼"}两条记忆，command冲突，则保留时间最近的那一个条目，如对于volume_preference和locale_preference需要根据时间处理defaultVolumeCap和locale冲突。
4. 私有记忆召回时，通过bm25f和scrocs算法召回30条记忆候选后，若记忆条目的validity_date字段不为空，则需要结合存入这条记忆的时间creat_time和这条记忆的有效期validity_date，跟当前的绝对时间做对比，看看这条记忆是否过期，若已经过期则丢弃该条候选，然后再交给llm模型选取
5. 所有的召回后的记忆都需要有create_time字段表明记忆的创建时间
6. **不要修改我的任何系统提示词**

## task2
对公共记忆模块进行维护：
1. 测试输出json解析的稳定性
2. 测试模型是否能正确识别6类记忆类型，对于不属于6类类别的信息是否能跳过，对于严格属于这6类的记忆是否能正确提取
3. 对6类类别的记忆分别进行测试，如测试device_aliases类型的alias和map是否能正确提取，测试clarification_defaults类型的设备操作command和澄清默认clarify是否能正确合理的提取，对于media_preferences的music_like、music_dislike、video_like、video_dislike是否能正确提取，对于volume_preference的defaultVolumeCap是否能正确提取，对于locale_preference的locale是否能正确设置，对于reply_preferences是否能正确识别文本回复偏好。分别进行更新、删除、新增测试。
4. 进行混合测试，对于同时涉及多个类别的意图，测试shared中是否能正确提取维护所有类别的条目。

## task3
对于extract_private进行测试：
1. 测试输出json解析的稳定性
2. 测试模型是否能正确识别提取记忆，对于无意义的对话是否能跳过，对于确有重要的记忆信息是否能正确提取以及记忆提取的质量
3. 测试模型是否能根据已有记忆准确判断是否新增、更新、删除，分别进行测试
4. 测试模型是否能正确根据text记忆进行语义扩展完成recall_triggers触发词的扩展，并测试recall_triggers触发词的质量，测试是否是 `text` 没有的、是否是对`text`的语义扩展补充、是否与 `text` 强相关。
5. 测试模型能否正确判断并提取记忆的有效期时间，只有当用户明确说明记忆的有效期或者能从用户的对话中明确推测出记忆的有效期才提取，否则不提取，并测试提取质量

## task4
对dream进行测试：
1. 测试输出json解析的稳定性
2. 测试dream是否能根据历史对话背景，识别并处理memory中的冲突条目
3. 测试dream是否能识别并合理合并memory中重复、相似、冗余的记忆碎片
4. 测试dream是否能识别不合理的recall_triggers，并进行合理的重写