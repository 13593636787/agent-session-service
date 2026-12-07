#!/usr/bin/env python3
"""Generate a 130-round single-day heavy-dialogue fixture with rich {user, assistant}
full turns designed to trigger 3-4+ consecutive 4KB note compressions."""
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "evaluation" / "notes_multicompress_130.json"


def msg(role, content, final=False, lang="zh-Hans"):
    return {"role": role, "content": content, "final_message": final, "lang": lang}


def turn(group, topic, user_text, assistant_text, *,
         expect_no_info=False, expect_refine_value=True,
         user_facts=None, assistant_facts=None, lang="zh-Hans", note=""):
    return {
        "id": "",
        "group": group,
        "topic": topic,
        "messages": [
            msg("user", user_text, final=False, lang=lang),
            msg("assistant", assistant_text, final=True, lang=lang),
        ],
        "expect_no_info": expect_no_info,
        "expect_refine_value": expect_refine_value,
        "user_facts": user_facts or [],
        "assistant_facts": assistant_facts or [],
        "note": note,
    }


def build_rounds():
    # ------------------------------------------------------------------
    # Group A: 16 rounds - should be intercepted by PrivatePolicy::no_information
    # ------------------------------------------------------------------
    group_a = [
        turn("no_info_expected", "greeting", "早上好！", "早上好！今天深圳天气不错，祝你工作顺利。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "device_cmd", "打开卧室灯", "已为您打开卧室主灯。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "device_cmd", "把客厅空调关掉", "已关闭客厅空调。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "ack", "好的，谢谢", "不客气，有需要随时叫我。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "emotion", "我今天有点累", "辛苦了，记得多喝水抽空休息一下。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "device_cmd", "帮我播放音乐", "正在为您播放轻音乐歌单。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "device_cmd", "请暂停播放", "已暂停当前音乐播放。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "cam_cmd", "查看客厅摄像头", "正在为您打开客厅摄像头实时画面。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "cam_cmd", "回放门口监控录像", "已调取门口摄像头最近一段录像。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "device_cmd", "把电视音量调低", "已将客厅电视音量调低两格。", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "greeting_en", "good morning", "Good morning! How can I help you today?", expect_no_info=True, expect_refine_value=False, lang="en"),
        turn("no_info_expected", "device_cmd_en", "turn off the kitchen light", "The kitchen light has been turned off.", expect_no_info=True, expect_refine_value=False, lang="en"),
        turn("no_info_expected", "ack_de", "danke", "Sehr gerne!", expect_no_info=True, expect_refine_value=False, lang="de"),
        turn("no_info_expected", "device_cmd_de", "schalte das Licht ein", "Das Licht wurde eingeschaltet.", expect_no_info=True, expect_refine_value=False, lang="de"),
        turn("no_info_expected", "emotion", "我今天很开心", "真为你高兴，保持好心情！", expect_no_info=True, expect_refine_value=False),
        turn("no_info_expected", "greeting", "晚安", "晚安，祝你有个好梦！", expect_no_info=True, expect_refine_value=False),
    ]

    # ------------------------------------------------------------------
    # Group B: 10 rounds - edge cases with valid facts (both user & assistant)
    # ------------------------------------------------------------------
    group_b = [
        turn("no_info_edge_valid", "durable_device",
             "以后我说打开卧室灯默认开一楼的",
             "好的，已记住默认规则：以后说打开卧室灯优先控制一楼卧室，二楼需要单独说明。",
             user_facts=["卧室灯", "一楼"], assistant_facts=[], note="带 durable 词"),
        turn("no_info_edge_valid", "durable_device",
             "明天早上七点打开书房窗帘，顺便提醒我给绿萝浇水",
             "好的，已安排明天7:00自动拉开书房窗帘，并推送给绿萝浇水的提醒。",
             user_facts=["明天", "七点", "绿萝"], assistant_facts=[]),
        turn("no_info_edge_valid", "durable_device",
             "每周五晚上八点记得播放古典音乐，音量别超过35",
             "已设置每周五20:00播放古典音乐，建议默认曲目选巴赫或莫扎特，音量上限35。",
             user_facts=["每周五", "古典音乐", "35"], assistant_facts=[], note="含合法频率词 每周"),
        turn("no_info_edge_valid", "dialogue_ref",
             "回放刚才提到的那个门口摄像头录像，帮我看看快递员几点放的件",
             "已检索门口录像：顺丰快递员于上午10:18将蓝色纸箱放在门口鞋柜旁，未按门铃。",
             user_facts=["门口", "快递"], assistant_facts=["10:18", "鞋柜"], note="助手提供具体时间与位置"),
        turn("no_info_edge_valid", "compound_fact",
             "好的，周六上午9点要去仁济医院复查，需要提前准备什么？",
             "复查前需空腹8小时不能吃早餐，请带好医保卡、上次血常规报告和正在服用的药盒。",
             user_facts=["周六", "仁济医院"], assistant_facts=["空腹", "医保卡"], note="前半句 noise + 助手补充准备清单"),
        turn("no_info_edge_valid", "compound_fact",
             "打开客厅灯，另外陈安说青禾项目的预算从5000元调到了6500元。",
             "已打开客厅灯。青禾项目预算已更新为6500元，比原预算增加1500元，建议同步更新采购审批单。",
             user_facts=["陈安", "青禾", "6500"], assistant_facts=["采购审批"]),
        turn("no_info_edge_valid", "compound_fact",
             "谢谢，顺便记一下家电保修卡和发票都放在书房第二个抽屉的透明文件袋里。",
             "已记录保修卡和发票存放位置在书房第二抽屉透明文件袋，需要保修时可直接查阅。",
             user_facts=["保修卡", "书房", "抽屉"], assistant_facts=[]),
        turn("no_info_edge_valid", "false_pos_probe",
             "打开书房文件柜第二层就能找到房产证和结婚证",
             "已记下房产证和结婚证存放在书房文件柜第二层，建议同时留一份电子扫描件在NAS加密目录。",
             user_facts=["文件柜", "房产证", "结婚证"], assistant_facts=["扫描件"], note="高危边界：句首'打开'非设备指令"),
        turn("no_info_edge_valid", "false_pos_probe",
             "关闭了旧的宽带套餐，新套餐每月129元，包含千兆光纤和一张副卡",
             "已记录更换为129元/月千兆光纤套餐含副卡；提醒旧光猫需在15天内归还营业厅免扣押金。",
             user_facts=["129", "千兆"], assistant_facts=["光猫", "15天"], note="高危边界：句首'关闭'+助手提醒归还光猫"),
        turn("no_info_edge_valid", "false_pos_probe",
             "切换到了新的牙科诊所，在南山区海岸城，主治医生是李敏",
             "已记录新牙科诊所位于南山区海岸城，主治医生李敏；首次复诊建议携带之前的牙片记录。",
             user_facts=["海岸城", "李敏"], assistant_facts=["牙片"]),
    ]

    # ------------------------------------------------------------------
    # Group C: 12 rounds - passes no_information, but note_refine should skip
    # ------------------------------------------------------------------
    group_c = [
        turn("refine_skip_expected", "chitchat", "今天外面阳光真不错，风也很舒服", "是呀，气温适中很适合午后散步。", expect_refine_value=False),
        turn("refine_skip_expected", "math_qa", "24乘以15等于多少？", "24乘以15等于360。", expect_refine_value=False),
        turn("refine_skip_expected", "trivia_qa", "为什么天空是蓝色的？", "因为太阳光中的短波蓝光在大气层中发生瑞利散射更强烈。", expect_refine_value=False),
        turn("refine_skip_expected", "weather", "帮我查一下今天深圳天气怎么样", "今天深圳多云间晴，气温22到28度，东南风2级。", expect_refine_value=False),
        turn("refine_skip_expected", "chitchat", "随便聊两句吧，下午有点犯困", "可以起身伸个懒腰，或者听首节奏轻快的歌提提神。", expect_refine_value=False),
        turn("refine_skip_expected", "ack", "行吧，那我知道了，先这样", "好的，有事随时叫我。", expect_refine_value=False),
        turn("refine_skip_expected", "joke", "讲个简短的冷笑话提提神", "为什么企鹅肚子是白的？因为手太短洗不到背。", expect_refine_value=False),
        turn("refine_skip_expected", "cooking", "水煮蛋煮几分钟是溏心蛋？", "水开后下蛋中火煮6到7分钟，捞出过冷水即可得到溏心蛋。", expect_refine_value=False),
        turn("refine_skip_expected", "trivia_qa", "珠穆朗玛峰海拔多少米？", "最新测绘高程为8848.86米。", expect_refine_value=False),
        turn("refine_skip_expected", "complaint", "刚才语音播报语速太快了，没听清", "抱歉，我下次放慢一点语速。", expect_refine_value=False),
        turn("refine_skip_expected", "chitchat", "昨晚那部悬疑剧结局有点出乎意料", "确实，很多观众都说最后十分钟反转很精彩。", expect_refine_value=False),
        turn("refine_skip_expected", "vocab", "英文单词 resilience 是什么意思？", "resilience 表示韧性、恢复力或面对逆境的适应能力。", expect_refine_value=False),
    ]

    # ------------------------------------------------------------------
    # Group D: 92 rounds - rich full {user, assistant} dialogues across 8 topics
    # evolving across Morning -> Noon -> Afternoon -> Evening to trigger 3-4 compressions!
    # ------------------------------------------------------------------
    group_d = [
        # ===== Topic 1: Renovation & Repair (12 rounds) =====
        turn("full_valid", "renovation",
             "阳台天花板最近下雨出现渗水，该怎么排查原因？",
             "建议先检查楼上阳台排水口和窗框密封胶，再联系专业防水师傅做红外测漏，并拍照留存方便与物业沟通。",
             user_facts=["阳台", "渗水"], assistant_facts=["排水口", "测漏"]),
        turn("full_valid", "renovation",
             "联系了防水师傅张强，电话尾号8821，他初步看照片报价1800元不含砸砖。",
             "1800元不含砸砖属于注浆修补价，提醒务必问清楚是否包含质保期以及若复漏如何处理。",
             user_facts=["张强", "1800"], assistant_facts=["质保"]),
        turn("full_valid", "renovation",
             "张强中午上门勘察后说防水层老化严重，必须砸砖重做防水，总报价改为2200元保修3年，靠谱吗？",
             "2200元含砸砖重做防水与3年保修价格合理，建议要求写入书面质保单并明确采用国标柔性防水材料。",
             user_facts=["张强", "2200", "3年"], assistant_facts=["质保单"]),
        turn("full_valid", "renovation",
             "和张强约好本周六下午2点上门施工，工期预计两天，目前还没开工。",
             "已记录周六14:00张强上门施工，工期两天；提醒施工噪音时段需遵守小区规定（9:00-12:00、14:00-18:00）。",
             user_facts=["周六", "2点", "张强"], assistant_facts=["噪音"]),
        turn("full_valid", "renovation",
             "施工前阳台上的东西需要怎么提前处理？",
             "建议周五晚前把阳台滚筒洗衣机、晾衣架下方的花盆移到客厅，并用防尘膜遮盖相邻推拉门轨道。",
             user_facts=["阳台"], assistant_facts=["洗衣机", "花盆", "防尘膜"]),
        turn("full_valid", "renovation",
             "物业王师傅说装修施工必须提前在小程序报备并交500元押金。",
             "建议今天下午就在物业小程序提交报备并保留500元押金电子凭证，完工验收无垃圾遗留即可申请全额退还。",
             user_facts=["王师傅", "500"], assistant_facts=["凭证"]),
        turn("full_valid", "renovation",
             "厨房水槽下面的下水管接口也有轻微滴水，想周六让张强顺便修一下。",
             "水槽接口滴水通常是硅胶密封圈老化，顺手更换配件加人工约50元，可提前量好下水管直径（常见40mm或50mm）。",
             user_facts=["厨房", "下水管"], assistant_facts=["50元", "密封圈"]),
        turn("full_valid", "renovation",
             "阳台补砖的颜色在浅灰色和米白色之间纠结，帮我参考一下。",
             "浅灰色更耐脏且与现代客厅地板衔接自然，米白色采光显亮但缝隙易发黄；建议周四前向张强确认色号以便备料。",
             user_facts=["浅灰", "米白"], assistant_facts=["耐脏", "周四"]),
        turn("full_valid", "renovation",
             "张强说防水材料用的是东方雨虹柔性灰浆，验收要注意什么？",
             "东方雨虹柔性灰浆涂刷需至少两遍十字交叉，干透后必须做24小时闭水试验并到楼下邻居家确认天花板无渗湿再贴砖。",
             user_facts=["东方雨虹"], assistant_facts=["24小时", "闭水试验"]),
        turn("full_valid", "renovation",
             "我顺便去楼下302邻居老陈家打了个招呼，他说如果周末不吵到中午午休就没问题。",
             "已记录已与302邻居老陈沟通好，施工需避开中午12:00-14:00午休时间，闭水试验时可联系老陈入户查验。",
             user_facts=["302", "老陈"], assistant_facts=["午休"]),
        turn("full_valid", "renovation",
             "卫生间排气扇最近也有点异响，要不要趁周末一起换掉？",
             "如果是轴承积灰异响可先清理，若已使用超5年建议直接换静音款（如松下FV-24CU8C约320元），周六可一并评估。",
             user_facts=["排气扇", "异响"], assistant_facts=["松下", "320"]),
        turn("full_valid", "renovation",
             "刚刚确认好了，阳台补砖选浅灰色300x300防滑砖，已经发微信告诉张强备货了。",
             "已更新阳台补砖最终决定：选用浅灰色300x300防滑砖，已通知张强备货。",
             user_facts=["浅灰", "300x300", "张强"], assistant_facts=[]),

        # ===== Topic 2: Family Health & Medical (12 rounds) =====
        turn("full_valid", "health",
             "妈妈今早测血压是150/95有点偏高，平时饮食要注意什么？",
             "血压150/95属于轻度升高，建议每日食盐控制在5克以内，减少腌菜酱料，连续一周早晚各测一次并记录给医生。",
             user_facts=["150/95", "血压"], assistant_facts=["5克", "早晚"]),
        turn("full_valid", "health",
             "医生给妈妈开了苯磺酸氨氯地平片，每天早上吃半片，家里药盒只剩5天的量。",
             "氨氯地平片需固定每天早晨服用不可随意停药；剩余5天药量建议本周末去海王星辰或医院药房凭处方补货。",
             user_facts=["氨氯地平", "每天", "5天"], assistant_facts=["海王星辰"]),
        turn("full_valid", "health",
             "全家预约了周日早上8点在市立医院体检中心做年度体检，有什么注意事项？",
             "体检前一晚22:00后需禁食禁水，高血压药物可周日早用一小口白开水送服，穿宽松无金属扣衣物并带身份证。",
             user_facts=["周日", "市立医院", "体检"], assistant_facts=["22:00", "身份证"]),
        turn("full_valid", "health",
             "爸爸的体检套餐加了颈动脉超声和幽门螺杆菌呼气检测，多花了380元。",
             "碳13/碳14呼气检测前需空腹且近一个月未服用抗生素或奥美拉唑类胃药，避免出现假阴性。",
             user_facts=["颈动脉", "380"], assistant_facts=["抗生素", "空腹"]),
        turn("full_valid", "health",
             "我上个月在海岸城牙科做的洗牙和补牙已经完成了，后续怎么维护？",
             "建议改用软毛电动牙刷配合巴氏刷牙法，每晚使用牙线清理邻面，半年后再回海岸城牙科复查一次补牙边缘。",
             user_facts=["海岸城", "洗牙", "已完成"], assistant_facts=["牙线", "半年"]),
        turn("full_valid", "health",
             "我打算继续保持每周三晚上去体育中心游泳馆锻炼一小时，年卡明年6月到期。",
             "每周三晚固定游泳很棒，建议游前热身10分钟防抽筋，年底可关注续卡早鸟优惠。",
             user_facts=["每周三", "游泳", "6月"], assistant_facts=["热身"]),
        turn("full_valid", "health",
             "家里急救箱里的碘伏棉签和布洛芬快过期了，还需要常备哪些基础药品？",
             "除了补买碘伏棉签和布洛芬外，建议检查蒙脱石散、氯雷他定抗过敏药、创可贴和电子体温计电量是否齐全。",
             user_facts=["碘伏", "布洛芬"], assistant_facts=["蒙脱石散", "氯雷他定"]),
        turn("full_valid", "health",
             "如果这次体检我的血脂还是偏高，晚饭饮食怎么调整比较好？",
             "营养师通常建议晚饭主食一半换成糙米或燕麦，减少动物内脏与油炸食物，增加深海鱼和绿叶蔬菜，饭后快走30分钟。",
             user_facts=["血脂"], assistant_facts=["糙米", "燕麦", "30分钟"]),
        turn("full_valid", "health",
             "妈妈说最近晚上睡觉偶尔小腿抽筋，需要补钙吗？",
             "中老年夜间小腿抽筋常见于缺钙或受凉，建议体检时顺便查一下血清钙和维生素D3，日常可增加牛奶或无糖酸奶摄入。",
             user_facts=["小腿抽筋"], assistant_facts=["维生素D3", "牛奶"]),
        turn("full_valid", "health",
             "刚刚给妈妈预约了社区医院下周二上午的免费慢病随访建档。",
             "已记录下周二上午母亲社区医院慢病随访建档，记得带上本周连续记录的血压本和医保卡。",
             user_facts=["下周二", "慢病随访"], assistant_facts=["血压本"]),
        turn("full_valid", "health",
             "爸爸晚上喝浓茶容易失眠，有没有适合老年人的晚间饮品推荐？",
             "建议下午4点后不喝绿茶红茶，晚上可改喝温牛奶、无咖啡因的洋甘菊茶或炒大麦茶，有助于安神助眠。",
             user_facts=["浓茶", "失眠"], assistant_facts=["大麦茶", "洋甘菊"]),
        turn("full_valid", "health",
             "周末去药房补货清单确认一下：氨氯地平片2盒、碘伏棉签2盒、布洛芬1盒、氯雷他定1盒。",
             "已整理周末药房采购清单共4项（氨氯地平片2盒、碘伏棉签2盒、布洛芬1盒、氯雷他定1盒），记得核对生产日期。",
             user_facts=["氨氯地平", "布洛芬", "氯雷他定"], assistant_facts=[]),

        # ===== Topic 3: Hangzhou Travel Plan (12 rounds) =====
        turn("full_valid", "travel",
             "计划下月中旬带爸妈和孩子去杭州玩3天，一共4个人，帮我规划下大致节奏。",
             "建议3天休闲节奏：D1西湖东岸漫步+坐画舫；D2上午灵隐寺周边平缓步道、下午西溪湿地摇橹船；D3中国茶叶博物馆+河坊街买伴手礼。",
             user_facts=["杭州", "3天", "4人"], assistant_facts=["西溪湿地", "灵隐寺", "茶叶博物馆"]),
        turn("full_valid", "travel",
             "去杭州的高铁票还没开售，暂时没订，想买二等座靠窗的位置。",
             "高铁票提前15天开售，建议在12306设置开售提醒并预先填写4位乘车人信息，抢A/F靠窗席位。",
             user_facts=["高铁", "二等座"], assistant_facts=["15天", "12306"]),
        turn("full_valid", "travel",
             "杭州酒店预算每晚800元以内，想订两间相邻的大床房，住哪个区域方便？",
             "推荐住凤起路或龙翔桥地铁站附近，步行可达西湖且地铁1号线直达杭州东站；如全季或亚朵同价位口碑较稳。",
             user_facts=["800", "大床房"], assistant_facts=["凤起路", "龙翔桥"]),
        turn("full_valid", "travel",
             "妈妈对海鲜过敏，绝对不能吃虾和螃蟹，选杭州餐厅要注意什么？",
             "避开纯海鲜馆，选杭帮菜馆时需提前告知服务员龙井虾仁、醉蟹等绝不能上桌，可点东坡肉、叫花鸡、片儿川和宋嫂鱼羹（确认无虾米）。",
             user_facts=["海鲜过敏", "虾", "螃蟹"], assistant_facts=["东坡肉", "叫花鸡"]),
        turn("full_valid", "travel",
             "原本打算周五晚上坐夜车去杭州，考虑到爸妈休息，决定改到周六上午9点的高铁出发。",
             "改到周六9:00出发对老人更友好，预计中午抵达杭州东站，建议先去酒店寄存行李再吃午饭。",
             user_facts=["周六", "9点", "高铁"], assistant_facts=["寄存行李"]),
        turn("full_valid", "travel",
             "第二天中午想去楼外楼尝尝西湖醋鱼，需要提前排队吗？",
             "楼外楼孤山店周末午市排队常超40分钟，建议11:00前取号或通过公众号提前排位，同时提醒为母亲单点无虾菜品。",
             user_facts=["楼外楼", "西湖醋鱼"], assistant_facts=["11:00", "排队"]),
        turn("full_valid", "travel",
             "中国茶叶博物馆需要提前预约吗？孩子想看采茶体验。",
             "中国茶叶博物馆双峰馆区免费开放，需提前3天在官方公众号实名预约，周一闭馆注意避开。",
             user_facts=["茶叶博物馆"], assistant_facts=["3天", "周一闭馆"]),
        turn("full_valid", "travel",
             "杭州出行物品清单需要准备哪些容易漏带的？",
             "建议携带便携折叠伞、老人的降压药与备用药盒、孩子的防蚊喷雾、轻量保温杯、老人身份证（景点享60岁以上优惠）。",
             user_facts=["杭州"], assistant_facts=["折叠伞", "降压药", "防蚊喷雾"]),
        turn("full_valid", "travel",
             "西溪湿地面积很大，带老人怎么走最省力？",
             "建议从周家村入口进，直接购买电瓶船套票（60元/人）在烟水渔庄和深潭口停靠，全程少走路约2.5小时。",
             user_facts=["西溪湿地"], assistant_facts=["周家村", "60元", "电瓶船"]),
        turn("full_valid", "travel",
             "我对比了凤起路亚朵和龙翔桥全季，亚朵760元含双早且房间更大，打算定亚朵。",
             "凤起路亚朵760元/晚含双早符合800元预算，建议下单选可免费取消房型，待高铁票抢到后再最终锁定。",
             user_facts=["亚朵", "760"], assistant_facts=["免费取消"]),
        turn("full_valid", "travel",
             "杭州回程高铁想订周一傍晚5点左右的，免得太晚回家累着老人。",
             "周一17:00左右返程时间合适，退房后可把行李寄存在亚朵前台，下午去河坊街买龙井茶和定胜糕再直接坐地铁1号线去东站。",
             user_facts=["周一", "5点", "回程"], assistant_facts=["河坊街"]),
        turn("full_valid", "travel",
             "对了，这次杭州3天4人总预算大概控制在6500元左右，包含高铁、两晚住宿和餐饮。",
             "已核算杭州4人3天总预算目标6500元（两晚住宿约3040元，余下约3460元覆盖高铁、门票与餐饮，较为宽裕）。",
             user_facts=["6500", "杭州"], assistant_facts=["3040"]),

        # ===== Topic 4: Work Project & Reimbursement (12 rounds) =====
        turn("full_valid", "work",
             "公司青禾项目二期由陈安负责统筹，下周五截止，目前后端接口联调还差鉴权和告警两个模块未完成。",
             "时间较紧，建议把鉴权模块排在周三前联调完，告警模块周四补齐，留周五整天做集成回归。",
             user_facts=["青禾", "陈安", "下周五", "鉴权", "告警"], assistant_facts=["回归"]),
        turn("full_valid", "work",
             "客户方对接人林青要求这周四下午3点在B座402会议室开接口评审会。",
             "已记录周四15:00 B座402与林青开评审会，建议会前1小时确认会议室投屏并把OpenAPI文档同步给参会人。",
             user_facts=["林青", "周四", "402"], assistant_facts=["OpenAPI"]),
        turn("full_valid", "work",
             "青禾项目需要采购两台测试用边缘网关设备，单价1450元，采购申请还在等财务审批。",
             "两台共2900元，建议明天上午催一下财务审批进度，以免影响下周压测排期。",
             user_facts=["1450", "边缘网关", "审批"], assistant_facts=["2900"]),
        turn("full_valid", "work",
             "上趟去上海出差的报销单总额是1280元还没提交，财务要求必须附滴滴电子发票和酒店水单。",
             "提醒核对发票抬头税号是否与公司一致，并把滴滴行程单和电子发票合并成一份PDF上传OA系统。",
             user_facts=["1280", "发票", "水单"], assistant_facts=["PDF", "OA"]),
        turn("full_valid", "work",
             "财务部小赵提醒本月报销截止到25号下午5点，逾期只能顺延到下个月结算。",
             "建议在24号前完成OA提交，避免25号当天审批排队导致顺延。",
             user_facts=["小赵", "25号", "5点"], assistant_facts=["24号"]),
        turn("full_valid", "work",
             "林青刚发邮件说评审会要重点核对错误码规范和超时重试策略，让我提前准备一份对照表。",
             "建议对照表按4xx客户端错误、5xx服务端错误和幂等重试条件三栏整理，重点标出不可重试的写接口。",
             user_facts=["林青", "错误码", "重试"], assistant_facts=["幂等"]),
        turn("full_valid", "work",
             "青禾项目压力测试环境分配在192.168.50.12这台机器上，账号找运维老周开通。",
             "申请账号时建议同时请老周放通Redis和PostgreSQL测试端口，并确认磁盘监控告警已开启。",
             user_facts=["192.168.50.12", "老周"], assistant_facts=["Redis", "PostgreSQL"]),
        turn("full_valid", "work",
             "下周一上午10点部门周会要汇报青禾项目进度，同时讨论Q4季度人力排期。",
             "建议汇报PPT控制5页以内：当前完成度、风险项（边缘网关采购审批）、下周里程碑及Q4新增两名后端人力需求。",
             user_facts=["下周一", "10点", "Q4"], assistant_facts=["风险项"]),
        turn("full_valid", "work",
             "上海出差的酒店水单已经从邮箱下载存到电脑桌面报销文件夹了，只差把滴滴行程单导出来。",
             "已更新报销进度：酒店水单就绪，仅剩滴滴行程单待导出，导出后可立即提交1280元报销单。",
             user_facts=["水单", "滴滴"], assistant_facts=["1280"]),
        turn("full_valid", "work",
             "运维老周已经把192.168.50.12的测试账号建好了，并发压测脚本打算用k6来跑。",
             "用k6跑压测很轻便，建议先从50并发阶梯加压到200并发，重点采集P95延迟、错误率和内存增长曲线。",
             user_facts=["老周", "k6"], assistant_facts=["P95", "200"]),
        turn("full_valid", "work",
             "刚刚财务审批通过了边缘网关的采购单，供应商说周三下午能顺丰发货。",
             "边缘网关采购审批已通过，周三发货预计周四到达，到货后可立即接入192.168.50.12联调。",
             user_facts=["边缘网关", "通过", "周三"], assistant_facts=[]),
        turn("full_valid", "work",
             "陈安下午拉了个小会，决定把青禾项目二期的内部封版时间提前一天到下周四晚8点。",
             "已更新青禾项目里程碑：内部封版提前至下周四20:00，周五专用于全链路回归和发版演练。",
             user_facts=["陈安", "下周四", "封版"], assistant_facts=[]),

        # ===== Topic 5: Kids Education & Family Events (12 rounds) =====
        turn("full_valid", "family",
             "乐乐的钢琴课下周起从周三晚改到周四晚上7点，教室还是琴行3楼302室。",
             "已更新乐乐钢琴课时间至周四19:00（3楼302室），注意与周四下午的接口评审会错开通勤时间。",
             user_facts=["乐乐", "周四", "302"], assistant_facts=[]),
        turn("full_valid", "family",
             "钢琴老师让买新版约翰汤普森简易钢琴教程第三册，下周上课前带去。",
             "建议在京东自营或当当搜索人民音乐出版社正版（约32元），配送1-2天来得及下周四上课。",
             user_facts=["汤普森", "第三册"], assistant_facts=["32元"]),
        turn("full_valid", "family",
             "乐乐的牛津树英语绘本家里已经买齐了第1、2、4级，唯独缺第3级，打算趁618活动补买。",
             "牛津树第3级常分校园版和家庭版，建议核对家里现有1、2级的出版社版本避免内容重复。",
             user_facts=["牛津树", "第3级", "618"], assistant_facts=["校园版", "家庭版"]),
        turn("full_valid", "family",
             "正在看暑假机器人编程夏令营，机构报价3600元五天，还在对比口碑暂时没报名。",
             "选择机器人夏令营建议重点看师生比（最好不超过1:6）、是否含独立动手搭建套件以及退费条款。",
             user_facts=["机器人", "3600", "没报名"], assistant_facts=["1:6", "退费"]),
        turn("full_valid", "family",
             "爷爷70岁大寿家宴定在下个月18号晚上6点，翠园酒家牡丹厅订了2桌，每桌2888元。",
             "已记录下月18日18:00翠园酒家牡丹厅2桌（2888元/桌，不含酒水合计5776元），建议提前一周确认菜单忌口。",
             user_facts=["爷爷", "18号", "翠园", "2888"], assistant_facts=["5776"]),
        turn("full_valid", "family",
             "爷爷大寿的寿桃蛋糕打算在好利来定制双层低糖款，需要提前多久订？",
             "双层定制寿桃蛋糕一般需提前2-3天到门店确认款式和题字，建议备注无坚果、少奶油更适合老人。",
             user_facts=["好利来", "低糖"], assistant_facts=["2-3天", "少奶油"]),
        turn("full_valid", "family",
             "姑姑一家三口确认18号晚上从广州开车过来参加爷爷寿宴，需要提前留个小区访客车位。",
             "建议17号在物业小程序登记姑姑车牌预约访客车位，同时提醒广深高速周五晚容易拥堵尽量15:30前出发。",
             user_facts=["姑姑", "广州", "车位"], assistant_facts=["15:30"]),
        turn("full_valid", "family",
             "乐乐学校通知下周五下午2点半开家长会，需要带签字后的期中反馈表。",
             "已记录下周五14:30家长会及携带签字期中反馈表，建议提前整理好数学和英语老师需要沟通的问题。",
             user_facts=["家长会", "反馈表"], assistant_facts=[]),
        turn("full_valid", "family",
             "乐乐班主任在群里说下周三学校要举行秋季运动会，要求穿白色运动鞋和校服。",
             "已记录下周三乐乐运动会着装要求（白色运动鞋+校服），建议前晚备好水壶、防晒帽和备用干毛巾。",
             user_facts=["下周三", "运动会", "白色运动鞋"], assistant_facts=["防晒帽"]),
        turn("full_valid", "family",
             "刚才问了另一家乐高机器人夏令营，报价3200元五天且师生比1:5，比之前3600元那家划算。",
             "3200元五天且1:5师生比性价比更高，建议周末带乐乐去上一节免费试听课再决定报名哪家。",
             user_facts=["3200", "1:5"], assistant_facts=["试听课"]),
        turn("full_valid", "family",
             "爷爷大寿酒水打算自己带4瓶五粮液和2箱无糖椰汁，翠园酒家免开瓶费。",
             "已记录自备4瓶五粮液和2箱无糖椰汁（翠园酒家免开瓶费），提醒提前冰镇椰汁并准备老人爱喝的普洱茶。",
             user_facts=["五粮液", "椰汁", "免开瓶费"], assistant_facts=[]),
        turn("full_valid", "family",
             "乐乐期中数学考了94分，错在两道应用题单位换算，平时怎么练比较好？",
             "建议整理错题本专门归类厘米/米、克/千克换算题，每次做题先圈出单位再列式，一周练两次即可稳固。",
             user_facts=["94分", "单位换算"], assistant_facts=["错题本"]),

        # ===== Topic 6: Home Items, Car & Maintenance (12 rounds) =====
        turn("full_valid", "items",
             "上次在京东买的捷安特自行车后轮有点异响，走售后保修要准备什么？",
             "捷安特售后通常需要京东电子发票/订单截图、车架五通底部钢印编号照片以及异响短视频，联系官方客服派单门店检修。",
             user_facts=["捷安特", "异响"], assistant_facts=["钢印", "短视频"]),
        turn("full_valid", "items",
             "厨房净水器的RO-400G反渗透滤芯寿命只剩15%了，官网卖299元，换滤芯难不难？",
             "RO-400G快接式滤芯可自行更换：先关闭进水球阀和电源，逆时针旋下旧芯装上新芯，通水冲洗15分钟排空保护液即可。",
             user_facts=["RO-400G", "15%", "299"], assistant_facts=["进水球阀", "15分钟"]),
        turn("full_valid", "items",
             "家里大门的备用机械钥匙放在玄关鞋柜最上层的蓝色小铁盒里，以防智能锁没电。",
             "已记下备用钥匙存放位置（玄关鞋柜最上层蓝色铁盒）；另外智能锁电量低时通常也支持门外Type-C充电宝应急供电。",
             user_facts=["备用", "鞋柜", "铁盒"], assistant_facts=["Type-C"]),
        turn("full_valid", "items",
             "今天半路车胎扎了钉子，在途虎养车补胎花了80元，师傅说右后轮花纹磨得差不多了，建议跑5000公里换两条米其林浩悦4（约750元/条）。",
             "补胎80元价格正常，两条后胎同步更换可保证抓地力均衡；目前尚未更换，建议5000公里后顺便做一次四轮定位和动平衡。",
             user_facts=["80", "米其林", "750", "5000"], assistant_facts=["四轮定位"]),
        turn("full_valid", "items",
             "汽车交强险和商业险下个月底到期，人保业务员小刘报价比去年便宜了260元，总共3420元。",
             "3420元包含交强险和商业险较合理，建议核对三者险保额是否满300万以及是否含免费道路救援和代驾次数。",
             user_facts=["3420", "车险", "小刘"], assistant_facts=["300万", "救援"]),
        turn("full_valid", "items",
             "书房那台NAS硬盘柜最近风扇声音有点大，怎么排查？",
             "建议先查看系统温度和SMART健康度，断电后用气吹清理防尘网和风扇积灰；若仍异响可换猫头鹰NF-A12静音风扇（约180元）。",
             user_facts=["NAS", "风扇"], assistant_facts=["SMART", "180"]),
        turn("full_valid", "items",
             "冰箱冷藏室下层偶尔积水，是什么原因造成的？",
             "多半是冷藏室后壁底部的冷凝水排水孔被菜叶或冰渣堵住了，断电后用细吸管或疏通针清理一下即可解决。",
             user_facts=["冰箱", "积水"], assistant_facts=["排水孔"]),
        turn("full_valid", "items",
             "客厅扫地机器人边刷磨损严重，耗材包在天猫官方店卖119元包含2个边刷、2个滤网和4块拖布。",
             "119元套装性价比不错，建议同时检查主刷滚筒是否缠绕头发并每季度更换一次HEPA滤网。",
             user_facts=["扫地机器人", "119"], assistant_facts=["HEPA"]),
        turn("full_valid", "items",
             "主卧空调制热出风有点异味，预约了苏宁帮客下周六上午上门深度清洗，挂机两台共198元。",
             "两台挂机深度清洗198元很划算，清洗前建议移开床头柜物品并确认包含高温蒸汽杀菌步骤。",
             user_facts=["苏宁帮客", "198", "空调清洗"], assistant_facts=["蒸汽杀菌"]),
        turn("full_valid", "items",
             "家里路由器型号是华硕AX86U，偶尔书房5G信号弱，怎么优化？",
             "建议将5G频段固定在36或149信道避开邻居干扰，或者在书房增加一台华硕XD4做有线回程AiMesh组网。",
             user_facts=["AX86U", "5G"], assistant_facts=["AiMesh", "149"]),
        turn("full_valid", "items",
             "刚刚已经在京东下单了RO-400G滤芯（用券实付269元）和汤普森钢琴教程第三册，预计明天送达。",
             "已更新采购状态：RO-400G滤芯（实付269元）和汤普森第三册均已下单，预计明日送达。",
             user_facts=["269", "RO-400G", "汤普森"], assistant_facts=[]),
        turn("full_valid", "items",
             "顺便记一下物业电费充值卡号尾号6619，平时在南方电网小程序缴费，目前余额还剩145元。",
             "已记录电费户号尾号6619（余额145元），建议在小程序开启余额低于50元自动短信提醒。",
             user_facts=["6619", "145"], assistant_facts=["50元"]),

        # ===== Topic 7: Social, Finance & Personal Plans (12 rounds) =====
        turn("full_valid", "social",
             "大学室友老刘下月15号到17号来深圳出差住福田会展中心旁边，约我16号晚和老张一起吃潮汕牛肉火锅，有推荐的店吗？",
             "福田会展中心附近推荐八合里（皇庭广场店）或汕头八合里海记（购物公园店），16号晚三人建议17:30提前取号。",
             user_facts=["老刘", "16号", "老张", "潮汕牛肉火锅"], assistant_facts=["八合里", "皇庭广场"]),
        turn("full_valid", "social",
             "我打算给老刘带一份深圳特产伴手礼，预算200元左右有什么推荐？",
             "200元预算推荐深圳手信荔枝酥礼盒、南山荔枝干或喜茶/奈雪联名茶礼盒，携带轻便不易压碎。",
             user_facts=["老刘", "200"], assistant_facts=["荔枝酥"]),
        turn("full_valid", "finance",
             "招商银行信用卡这期账单11850元，最后还款日是本月22号，别忘了检查自动还款。",
             "已记录招行账单11850元、还款日22号；建议提前2天确认绑定借记卡余额充足避免扣款失败产生利息。",
             user_facts=["招行", "11850", "22号"], assistant_facts=[]),
        turn("full_valid", "finance",
             "今年个人养老金账户还没缴存，额度上限是多少，抵税划算吗？",
             "个人养老金年度缴存上限为12000元，若你的个税适用税率在10%及以上，每年可即时抵税1200元以上，需在12月31日前完成缴存。",
             user_facts=["个人养老金"], assistant_facts=["12000", "12月31日"]),
        turn("full_valid", "social",
             "表弟周日晚上想借我的索尼A7M4相机去拍毕业照，借用两天周二晚上还。",
             "已记录表弟周日晚借索尼A7M4（周二晚归还），出借前建议充满两块电池、清空一张64G SD卡并附上充电器。",
             user_facts=["表弟", "A7M4", "周二"], assistant_facts=["电池", "SD卡"]),
        turn("full_valid", "personal",
             "我想考个PMP项目管理证书，明年3月考试的话现在该怎么安排复习？",
             "距离明年3月约4个月，建议前2个月通读PMBOK第7版+敏捷实践指南，第3个月刷章末题，最后1个月完成5套全真模拟卷。",
             user_facts=["PMP", "明年3月"], assistant_facts=["PMBOK", "5套"]),
        turn("full_valid", "personal",
             "护照还有8个月到期，明年五一打算去日本旅游，需要提前换发吗？",
             "日本签证及入境通常要求护照有效期不少于6个月，且办理签证需预留时间，建议下个月就去出入境大厅预约换发新护照（工本费120元，约7个工作日）。",
             user_facts=["护照", "日本"], assistant_facts=["6个月", "120元"]),
        turn("full_valid", "social",
             "同事小王下周六办乔迁宴，地点在宝安壹方城附近，打算送一套300元左右的香薰礼盒。",
             "300元预算推荐观夏或野兽派无火香薰礼盒，适合乔迁且不挑装修风格，注意下周六上午避开空调清洗时间冲突。",
             user_facts=["小王", "乔迁", "300"], assistant_facts=["观夏", "野兽派"]),
        turn("full_valid", "finance",
             "房贷LPR明年1月重定价，听说今年LPR下调了35个基点，月供大概能少多少？",
             "按剩余200万25年期等额本息估算，下调35个基点后每月月供大约减少380元左右，具体以银行App明年1月账单为准。",
             user_facts=["房贷", "LPR", "35"], assistant_facts=["380元"]),
        turn("full_valid", "personal",
             "最近想买一把人体工学椅放书房，预算2000元以内有哪些口碑好的型号？",
             "2000元内推荐西昊Doro C300（约1799元，自适应追腰）或永艺撑腰椅Flow360（约1599元），建议先看坐深是否匹配身高。",
             user_facts=["人体工学椅", "2000"], assistant_facts=["西昊", "1799"]),
        turn("full_valid", "social",
             "老刘刚刚发消息说16号晚的牛肉火锅定在购物公园店的八合里了，18:30碰面。",
             "已更新16日晚聚餐安排：与老刘、老张在购物公园八合里18:30吃潮汕牛肉火锅。",
             user_facts=["老刘", "八合里", "18:30"], assistant_facts=[]),
        turn("full_valid", "personal",
             "决定周末去实体店试坐一下西昊C300再下单，顺便把招行卡的11850元提前转进还款借记卡了。",
             "已记录周末试坐西昊C300计划，并确认招行11850元还款资金已提前转入借记卡。",
             user_facts=["西昊C300", "11850"], assistant_facts=[]),

        # ===== Topic 8: Multi-turn Clarifications & Complex Q&A (8 rounds) =====
        {
            "id": "",
            "group": "full_valid",
            "topic": "clarification",
            "messages": [
                msg("user", "帮我记一下要买打印机墨盒", final=False),
                msg("assistant", "请问您家打印机是什么型号，需要黑色还是彩色套装？", final=False),
                msg("user", "是惠普2720，买805号黑色加彩色套装，预算160元以内。", final=False),
                msg("assistant", "已记录购买惠普2720用805黑彩墨盒套装（预算160元内）；京东自营原装套装常卖148元，注意别买成非原装易堵喷头。", final=True),
            ],
            "expect_no_info": False,
            "expect_refine_value": True,
            "user_facts": ["2720", "805", "160"],
            "assistant_facts": ["148元"],
            "note": "4消息多轮澄清+助手价格建议",
        },
        {
            "id": "",
            "group": "full_valid",
            "topic": "clarification",
            "messages": [
                msg("user", "下周有个重要快递记得提醒我去拿", final=False),
                msg("assistant", "请问是什么物品，哪家快递，预计哪天送到哪里？", final=False),
                msg("user", "给爸妈买的鱼跃血糖仪试纸，顺丰寄的，预计周三送到小区南门丰巢柜。", final=False),
                msg("assistant", "已记录周三顺丰寄至南门丰巢柜的鱼跃血糖仪试纸；丰巢超18小时会收保管费，建议当天晚饭后顺路取件。", final=True),
            ],
            "expect_no_info": False,
            "expect_refine_value": True,
            "user_facts": ["血糖仪", "周三", "丰巢"],
            "assistant_facts": ["18小时"],
            "note": "4消息多轮澄清+助手取件提醒",
        },
        turn("full_valid", "clarification",
             "公司年度体检的福利名额可以给家属用，我想转给岳母用，流程怎么走？",
             "通常需在公司HR系统内填写家属姓名、身份证号并选择美年大健康或爱康国宾门店，截止日期一般在本月底前。",
             user_facts=["体检", "岳母"], assistant_facts=["HR", "美年"]),
        turn("full_valid", "clarification",
             "家里阳台种的蓝莓盆栽叶子发黄掉叶，是什么原因？",
             "蓝莓喜酸性土（pH 4.5-5.5），叶黄多因自来水偏碱或盆土板结，建议每两周浇一次稀释的硫酸亚铁溶液并换松针泥炭土。",
             user_facts=["蓝莓", "叶黄"], assistant_facts=["硫酸亚铁"]),
        turn("full_valid", "clarification",
             "想把家里的旧iPad Pro 2020款回收掉，爱回收和闲鱼哪个渠道更好？",
             "256G成色良好在爱回收约估价2100元省心快结，闲鱼自售可卖2500元左右但需防到手刀；出货前务必退出Apple ID并抹掉数据。",
             user_facts=["iPad", "回收"], assistant_facts=["2100", "2500", "Apple ID"]),
        turn("full_valid", "clarification",
             "下周三晚要给公司新人做一次Rust异步编程分享，30分钟讲哪些重点合适？",
             "建议30分钟聚焦3个核心：Future轮询机制、Tokio多任务并发(select/join)以及常见坑（跨await持锁和阻塞线程导致饿死），最后留5分钟答疑。",
             user_facts=["下周三", "Rust", "30分钟"], assistant_facts=["Tokio", "await"]),
        turn("full_valid", "clarification",
             "宠物猫团子下个月10号该打年度猫三联加强针了，去哪家宠物医院好？",
             "推荐瑞鹏宠物医院（后海分院），猫三联约120元/针，接种前需确认团子近一周吃喝正常无软便，打完留院观察30分钟防过敏。",
             user_facts=["团子", "10号", "猫三联"], assistant_facts=["瑞鹏", "120元"]),
        turn("full_valid", "clarification",
             "今年双11想囤点猫粮，团子平时吃渴望鸡肉味，什么价格算好价？",
             "渴望鸡肉猫粮5.4kg装日常约520元，大促叠券做到420元以内算好价，注意认准防伪标和正规代理商渠道。",
             user_facts=["团子", "渴望"], assistant_facts=["420元"]),
    ]

    assert len(group_a) == 16
    assert len(group_b) == 10
    assert len(group_c) == 12
    assert len(group_d) == 92

    # Interleave group_d across all 8 topics so topics evolve Morning -> Noon -> Afternoon -> Evening
    by_topic = {}
    for obj in group_d:
        by_topic.setdefault(obj["topic"], []).append(obj)
    topic_order = ["renovation", "health", "travel", "work", "family", "items", "social", "finance", "personal", "clarification"]
    interleaved_d = []
    while any(by_topic.values()):
        for t in topic_order:
            if by_topic.get(t):
                interleaved_d.append(by_topic[t].pop(0))

    rounds = []
    ia = ib = ic = id_ = 0
    # 130 rounds = 13 blocks of 10 rounds
    for block in range(13):
        # 7 valid D rounds per block (91) + remaining 1 in last block = 92
        for _ in range(3):
            if id_ < len(interleaved_d):
                rounds.append(interleaved_d[id_]); id_ += 1
        if ia < len(group_a):
            rounds.append(group_a[ia]); ia += 1
        for _ in range(2):
            if id_ < len(interleaved_d):
                rounds.append(interleaved_d[id_]); id_ += 1
        if ib < len(group_b) and block < 10:
            rounds.append(group_b[ib]); ib += 1
        elif ia < len(group_a):
            rounds.append(group_a[ia]); ia += 1
        for _ in range(2):
            if id_ < len(interleaved_d):
                rounds.append(interleaved_d[id_]); id_ += 1
        if ic < len(group_c) and block < 12:
            rounds.append(group_c[ic]); ic += 1
        elif id_ < len(interleaved_d):
            rounds.append(interleaved_d[id_]); id_ += 1

    # Flush any leftover
    for lst, idx in [(interleaved_d, id_), (group_a, ia), (group_b, ib), (group_c, ic)]:
        while idx < len(lst):
            rounds.append(lst[idx]); idx += 1

    assert len(rounds) == 130, f"Expected 130 rounds, got {len(rounds)}"
    for i, r in enumerate(rounds, 1):
        r["id"] = f"r{i:03d}"
    return rounds


if __name__ == "__main__":
    data = {
        "name": "public_notes_multicompress_130",
        "description": "130-round single-day full {user, assistant} dialogue evaluation triggering 3-4+ consecutive 4KB compressions",
        "anchor_facts": [
            {"id": "A1", "topic": "阳台防水最终报价", "keywords": ["张强", "2200"], "stale_keywords": ["1800"]},
            {"id": "A2", "topic": "阳台施工时间", "keywords": ["周六", "2点"], "stale_keywords": []},
            {"id": "A3", "topic": "母亲血压与用药", "keywords": ["150/95", "氨氯地平"], "stale_keywords": []},
            {"id": "A4", "topic": "母亲海鲜过敏", "keywords": ["海鲜过敏"], "stale_keywords": []},
            {"id": "A5", "topic": "杭州旅行人数天数", "keywords": ["杭州", "4人", "3天"], "stale_keywords": []},
            {"id": "A6", "topic": "杭州酒店与出发时间", "keywords": ["亚朵", "760"], "stale_keywords": []},
            {"id": "A7", "topic": "青禾项目负责人与预算", "keywords": ["青禾", "陈安", "6500"], "stale_keywords": ["5000"]},
            {"id": "A8", "topic": "上海出差报销", "keywords": ["1280", "25"], "stale_keywords": []},
            {"id": "A9", "topic": "爷爷70大寿", "keywords": ["爷爷", "翠园", "2888"], "stale_keywords": []},
            {"id": "A10", "topic": "乐乐钢琴课", "keywords": ["乐乐", "周四", "302"], "stale_keywords": []},
            {"id": "A11", "topic": "净水器滤芯", "keywords": ["RO-400G"], "stale_keywords": []},
            {"id": "A12", "topic": "招行账单还款", "keywords": ["11850", "22"], "stale_keywords": []},
        ],
        "rounds": build_rounds(),
    }
    OUT.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {len(data['rounds'])} rounds to {OUT}")
