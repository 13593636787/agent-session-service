#!/usr/bin/env python3
"""Generate the 100-round public context daily notes & summary evaluation fixture."""
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "evaluation" / "notes_100.json"


def msg(role, content, final=False, lang="zh-Hans"):
    return {"role": role, "content": content, "final_message": final, "lang": lang}


def simple_round(rid, group, topic, user_text, assistant_text, *,
                 expect_no_info, expect_refine_value, required=None,
                 lang="zh-Hans", note=""):
    return {
        "id": rid,
        "group": group,
        "topic": topic,
        "messages": [
            msg("user", user_text, final=False, lang=lang),
            msg("assistant", assistant_text, final=True, lang=lang),
        ],
        "expect_no_info": expect_no_info,
        "expect_refine_value": expect_refine_value,
        "required": required or [],
        "note": note,
    }


def build_rounds():
    rounds = []

    # ------------------------------------------------------------------
    # Group A: 22 rounds - should be intercepted by PrivatePolicy::no_information
    # ------------------------------------------------------------------
    group_a = [
        ("noise_greeting", "你好", "你好！有什么我可以帮你的？", "zh-Hans"),
        ("noise_greeting", "早上好！", "早上好，祝你今天愉快。", "zh-Hans"),
        ("noise_ack", "谢谢", "不客气。", "zh-Hans"),
        ("noise_ack", "好的。", "好的。", "zh-Hans"),
        ("noise_greeting", "晚安", "晚安，祝好梦。", "zh-Hans"),
        ("noise_ack", "辛苦了", "为您服务是我的荣幸。", "zh-Hans"),
        ("noise_emotion", "我今天有点累", "注意休息，早点放松一下。", "zh-Hans"),
        ("noise_emotion", "我今天很开心", "真为你高兴！", "zh-Hans"),
        ("noise_greeting_en", "good morning", "Good morning!", "en"),
        ("noise_ack_de", "danke", "Bitte sehr!", "de"),
        ("device_cmd", "打开卧室灯", "已打开卧室灯。", "zh-Hans"),
        ("device_cmd", "把客厅空调关掉", "已关闭客厅空调。", "zh-Hans"),
        ("device_cmd", "帮我播放音乐", "正在为你播放音乐。", "zh-Hans"),
        ("device_cmd", "请暂停播放", "已暂停播放。", "zh-Hans"),
        ("device_cmd", "把电视音量调低", "已调低电视音量。", "zh-Hans"),
        ("device_cmd", "把书房窗帘打开", "已打开书房窗帘。", "zh-Hans"),
        ("device_cmd_en", "turn off the kitchen light", "Kitchen light turned off.", "en"),
        ("device_cmd_de", "schalte das Licht ein", "Das Licht wurde eingeschaltet.", "de"),
        ("context_device_cmd", "查看客厅摄像头", "正在打开客厅摄像头实时画面。", "zh-Hans"),
        ("context_device_cmd", "回放门口监控录像", "正在为你回放门口监控录像。", "zh-Hans"),
        ("context_device_cmd", "帮我显示前院画面", "已为你显示前院摄像头画面。", "zh-Hans"),
        ("context_device_cmd_en", "play some music", "Playing music now.", "en"),
    ]

    # ------------------------------------------------------------------
    # Group B: 14 rounds - edge cases that carry valid facts (test false positives)
    # ------------------------------------------------------------------
    group_b = [
        ("durable_device", "以后我说打开卧室灯默认开一楼的", "好的，已记住以后打开卧室灯默认控制一楼。",
         ["卧室灯", "一楼"], "带 durable 词 '以后/默认'，应放行"),
        ("durable_device", "明天早上七点打开书房窗帘", "好的，已记录明天早上七点打开书房窗帘的计划。",
         ["明天", "七点", "窗帘"], "带 durable 词 '明天'，应放行"),
        ("durable_device", "每周五晚上八点记得播放古典音乐", "好的，已记下每周五晚八点播放古典音乐。",
         ["每周五", "古典音乐"], "带 durable 词 '每周/记得'，且含合法频率词"),
        ("durable_device", "把客厅空调的默认温度改为25度", "好的，已记录客厅空调默认温度改为25度。",
         ["客厅空调", "25"], "带 durable 词 '默认/改为'，应放行"),
        ("dialogue_ref_cam", "回放刚才提到的那个门口摄像头录像，里面有快递员送错包裹的画面", "好的，已调取刚才提到的门口录像记录快递送错包裹的情况。",
         ["门口", "快递"], "带 dialogue_reference '刚才/提到'，应放行"),
        ("dialogue_ref_cam", "查看之前说过的院子摄像头安装位置，确认是不是在西墙", "已查看到之前讨论的院子摄像头安装位置在西墙。",
         ["院子", "西墙"], "带 dialogue_reference '之前说/安装位置'，应放行"),
        ("compound_noise_fact", "好的，周六上午9点要去仁济医院复查，检查前不能吃早餐。", "好的，已记下周六上午9点仁济医院复查且需空腹。",
         ["周六", "仁济医院", "早餐"], "前半句 noise，后半句实体日程，应放行"),
        ("compound_cmd_fact", "打开客厅灯，另外陈安说青禾项目的预算从5000元调到了6500元。", "已打开客厅灯，并记下陈安反馈青禾项目预算调整为6500元。",
         ["陈安", "青禾", "6500"], "前半句 device_command，后半句实体变更，应放行"),
        ("compound_noise_fact", "谢谢，顺便记一下家电保修卡放在书房第二个抽屉里。", "不客气，已记下保修卡在书房第二个抽屉。",
         ["保修卡", "书房", "抽屉"], "前半句 noise，后半句实体存放位置，应放行"),
        ("compound_noise_fact", "晚安，明天上午10点要和物业王师傅确认阳台漏水方案。", "晚安，已记录明天上午10点和物业王师傅确认阳台漏水方案。",
         ["王师傅", "阳台漏水"], "前半句 noise，后半句实体安排，应放行"),
        ("false_pos_probe", "打开书房文件柜第二层就能找到房产证和结婚证", "好的，已了解房产证和结婚证在书房文件柜第二层。",
         ["文件柜", "房产证", "结婚证"], "高危边界：句首'打开'但非设备指令，测试是否误拦截"),
        ("false_pos_probe", "关闭了旧的宽带套餐，新套餐每月129元，包含千兆光纤", "好的，已记下更换了每月129元的千兆光纤宽带套餐。",
         ["宽带", "129", "千兆"], "高危边界：句首'关闭'但含'每月'(durable)，测试是否放行"),
        ("false_pos_probe", "切换到了新的牙科诊所，在南山区海岸城，主治医生是李敏", "好的，已记录新牙科诊所在南山区海岸城，主治医生李敏。",
         ["牙科", "海岸城", "李敏"], "高危边界：句首'切换'且无 durable 词，测试是否误拦截"),
        ("false_pos_probe", "把旧自行车卖了600元，准备周末去迪卡侬买一辆新的山地车", "好的，旧自行车卖出600元，计划周末去迪卡侬买新山地车。",
         ["600", "迪卡侬", "山地车"], "高危边界：句首'把...'非设备控制，应放行"),
    ]

    # ------------------------------------------------------------------
    # Group C: 14 rounds - passes no_information, but note_refine should skip (has_value=false)
    # ------------------------------------------------------------------
    group_c = [
        ("chitchat", "今天天气真不错，阳光很好", "是呀，天气很舒服，适合出门晒晒太阳。"),
        ("math_qa", "15乘以12等于多少？", "15乘以12等于180。"),
        ("trivia_qa", "地球为什么会有四季变化？", "因为地球公转时地轴倾斜约23.5度，导致太阳直射点在南北回归线间移动。"),
        ("chitchat", "随便聊两句吧，感觉有点无聊", "好呀，你想聊电影、音乐还是最近的新闻？"),
        ("weather_query", "帮我查一下今天深圳的天气怎么样", "今天深圳多云，气温22到28度，微风。"),
        ("ack_casual", "行吧，那我知道了，先这样", "好的，有需要随时叫我。"),
        ("emotion_casual", "哈哈太好笑了，真有意思", "开心就好！"),
        ("trivia_qa", "水在标准大气压下多少度沸腾？", "标准大气压下水的沸点是100摄氏度。"),
        ("cooking_qa", "怎么蒸鸡蛋羹比较嫩？", "蛋液和温水按1比1.5比例搅匀，撇去浮沫盖保鲜膜中小火蒸8分钟即可。"),
        ("joke", "帮我讲一个简短的冷笑话", "从前有一只北极熊拔光了自己的毛，然后说：好冷啊。"),
        ("casual_qa", "今天A股正常开盘了吗？", "今天是工作日，A股正常开盘交易。"),
        ("complaint", "刚才提示音太大了，吓我一跳", "抱歉吓到你了，你可以随时让我调小音量。"),
        ("chitchat", "我觉得昨晚那部电影节奏有点慢", "确实，有些文艺片前半段铺垫会比较长。"),
        ("vocab_qa", "英文里的 serendipity 是什么意思？", "serendipity 指意外发现珍奇事物或美好巧合的机缘。"),
    ]

    # ------------------------------------------------------------------
    # Group D: 50 rounds - rich multi-topic valid dialogue (interleaved across topics
    # to thoroughly test refinement quality, compression <50%, topic merging, updates,
    # deduplication, and note_guarded_qualifiers).
    # ------------------------------------------------------------------
    group_d = [
        # --- Renovation & Repair (9 rounds) ---
        ("renovation", "阳台天花板最近下雨时出现渗水，物业建议先找专业防水师傅上门检测漏点。", "好的，已记录阳台天花板渗水，需要找防水师傅检测漏点。", ["阳台", "渗水"]),
        ("renovation", "联系了防水师傅张强，电话尾号8821，他初步看照片报价1800元，不包含砸砖。", "已记录防水师傅张强报价1800元，不含砸砖。", ["张强", "1800"]),
        ("renovation", "张强上门勘察后说防水层老化严重，需要重做防水并补贴瓷砖，总报价改为2200元，保修3年。", "已更新张强报价为2200元含重做防水和补砖，保修3年。", ["张强", "2200", "3年"]),
        ("renovation", "和张强约好本周六下午2点上门施工，工期预计两天，目前还没开工。", "已记录周六下午2点张强上门做阳台防水，预计两天，尚未开工。", ["周六", "2点", "张强"]),
        ("renovation", "施工前得把阳台的洗衣机和花盆先搬到客厅，不然师傅不好操作。", "好的，记下施工前需提前挪走阳台洗衣机和花盆。", ["洗衣机", "花盆"]),
        ("renovation", "厨房水槽下面的下水管接口也有轻微滴水，打算周六让张强顺便换个密封圈，大概加50元。", "好的，记下周六让张强顺便处理厨房下水管滴水，约加50元。", ["厨房", "下水管", "50"]),
        ("renovation", "阳台补贴的防滑砖颜色还没选好，纠结浅灰色还是米白色，得周四前定下来。", "已记录阳台防滑砖颜色在浅灰和米白间未定，需周四前确认。", ["防滑砖", "周四"]),
        ("renovation", "物业通知装修施工必须提前在小程序报备并缴纳500元押金，完工验收后退还。", "已记录施工前需在物业小程序报备并交500元可退押金。", ["物业", "500"]),
        ("renovation", "张强发消息说防水材料用的是东方雨虹柔性灰浆，施工完需要闭水试验24小时才能验收。", "已记下采用东方雨虹防水材料，需闭水试验24小时后验收。", ["东方雨虹", "24小时"]),

        # --- Family Health & Medical (8 rounds) ---
        ("health", "妈妈今早测血压是150/95，有点偏高，社区医生建议平时严格低盐饮食并连续监测一周。", "已记录母亲血压150/95偏高，医生建议低盐饮食并监测一周。", ["血压", "150/95", "低盐"]),
        ("health", "医生给妈妈开了苯磺酸氨氯地平片，嘱咐每天早上吃半片，家里药盒只剩5天的量，需要周末去药店补货。", "已记下母亲服用氨氯地平片每天早半片，剩余5天药量需周末补货。", ["氨氯地平", "每天", "5天"]),
        ("health", "全家预约了周日早上8点在市立医院体检中心做年度体检，要求前一天晚上10点后禁食禁水。", "已记录周日早8点市立医院年度体检，前一晚10点后禁食禁水。", ["周日", "市立医院", "体检"]),
        ("health", "爸爸的体检套餐额外加了颈动脉超声和胃幽门螺杆菌呼气检测，费用多出380元。", "已记下父亲体检加项颈动脉超声和幽门螺杆菌检测，增费380元。", ["颈动脉", "380"]),
        ("health", "我上个月在海岸城牙科诊所做的洗牙和补牙已经完成了，医生说半年后再复查一次即可。", "好的，已记录上月牙科洗牙补牙已完成，半年后复查。", ["洗牙", "半年"]),
        ("health", "我打算继续保持每周三晚上去体育中心游泳馆锻炼一小时，年卡到明年6月到期。", "好的，已记下每周三晚去体育中心游泳，年卡明年6月到期。", ["每周三", "游泳", "6月"]),
        ("health", "家里急救箱里的碘伏棉签和布洛芬快过期了，下次去海王星辰药房时顺便买新的替换。", "已记录急救箱碘伏棉签和布洛芬临期，需去海王星辰补买。", ["碘伏", "布洛芬"]),
        ("health", "体检报告出来后如果血脂还是偏高，营养师建议把晚饭主食一半换成糙米或燕麦。", "已记录若体检血脂仍偏高，晚饭主食一半换为糙米或燕麦的建议。", ["血脂", "糙米"]),

        # --- Travel Plan (9 rounds) ---
        ("travel", "计划下个月中旬带爸妈和孩子去杭州玩3天，一共4个人，主要是休闲逛逛不想太赶。", "已记录下月中旬全家4人计划去杭州游玩3天，偏向休闲。", ["杭州", "3天", "4人"]),
        ("travel", "去杭州的高铁票还没开售，暂时没订，想买二等座靠窗的位置。", "已记下杭州高铁票尚未预订，倾向二等座靠窗。", ["高铁", "没订"]),
        ("travel", "周末去杭州带老人和小孩有什么适合的景点推荐吗？", "可以考虑西溪湿地坐摇橹船，或者去灵隐寺周边走平缓步道，体力消耗不大。", ["西溪湿地", "灵隐寺"]),
        ("travel", "杭州酒店预算控制在每晚800元以内，最好订两间相邻的大床房，靠近西湖东岸或地铁口。", "已记录杭州酒店预算每晚800元内，需两间相邻大床房，近西湖或地铁。", ["800", "大床房"]),
        ("travel", "妈妈对海鲜过敏，绝对不能吃虾和螃蟹，安排杭州餐厅时得避开纯海鲜馆子。", "已记下母亲海鲜过敏忌虾蟹，杭州选餐厅需避开海鲜馆。", ["海鲜过敏", "虾"]),
        ("travel", "原本打算周五晚上坐夜车去杭州，考虑到爸妈休息，决定改到周六上午9点的高铁出发。", "已更新杭州行程改为周六上午9点高铁出发，照顾老人休息。", ["周六", "9点", "高铁"]),
        ("travel", "杭州第二天中午想去楼外楼尝尝西湖醋鱼和龙井虾仁，不过得单独给妈妈点不带虾的杭帮菜。", "已记录第二天中午拟去楼外楼，需为母亲单点无虾菜品。", ["楼外楼", "杭帮菜"]),
        ("travel", "孩子说想顺路去中国茶叶博物馆看看采茶体验，需要提前三天在公众号免费预约。", "已记下孩子想去中国茶叶博物馆，需提前三天公众号预约。", ["茶叶博物馆", "预约"]),
        ("travel", "杭州出行清单里别忘了带便携折叠伞、老人的降压药和孩子的防蚊喷雾。", "已记下杭州出行需携带折叠伞、降压药和防蚊喷雾。", ["折叠伞", "降压药"]),

        # --- Work Project & Reimbursement (9 rounds) ---
        ("work", "公司青禾项目二期由陈安负责统筹，原定交付截止日期是下周五，目前后端接口联调还差两个模块未完成。", "已记录青禾项目二期由陈安负责，下周五截止，尚差两模块联调未完成。", ["青禾", "陈安", "下周五"]),
        ("work", "客户方对接人林青要求这周四下午3点召开接口评审会，地点定在B座402会议室。", "已记下周四下午3点在B座402与林青开青禾项目接口评审会。", ["林青", "周四", "402"]),
        ("work", "青禾项目需要采购两台测试用边缘网关设备，单价1450元，采购申请还在等财务审批。", "已记录青禾项目拟购两台1450元测试网关，待财务审批。", ["1450", "审批"]),
        ("work", "上趟去上海出差的报销单总额是1280元，还没有提交，财务要求必须附上滴滴电子发票和酒店水单。", "已记录上海差旅报销1280元未提交，需附滴滴发票和酒店水单。", ["1280", "发票", "水单"]),
        ("work", "财务部小赵提醒本月报销截止到25号下午5点，逾期只能顺延到下个月结算。", "已记下财务小赵提醒本月报销截止25日下午5点。", ["25", "报销"]),
        ("work", "林青刚发邮件补充说接口评审会需要重点核对错误码规范和超时重试策略，让我提前准备一份对照表。", "已记录林青要求评审会前准备错误码与超时重试对照表。", ["林青", "错误码"]),
        ("work", "青禾项目压力测试环境分配在192.168.50.12这台测试机上，测试账号找运维老周开通。", "已记下压测环境在192.168.50.12，找运维老周开账号。", ["192.168.50.12", "老周"]),
        ("work", "下周一上午10点部门周会要汇报青禾项目进度，同时讨论Q4季度人力排期。", "已记录下周一上午10点部门周会汇报青禾进度及讨论Q4排期。", ["下周一", "Q4"]),
        ("work", "出差上海的酒店水单已经从邮箱下载存到电脑桌面报销文件夹了，只差把滴滴行程单导出来一起提交。", "已记录上海酒店水单已下载，仅差滴滴行程单待导出提交报销。", ["水单", "滴滴"]),

        # --- Kids Education & Family Events (8 rounds) ---
        ("family", "乐乐的钢琴课老师通知下周起上课时间从周三晚改到周四晚上7点，教室还是琴行3楼302室。", "已更新乐乐钢琴课改至周四晚7点，地点琴行3楼302室。", ["乐乐", "周四", "302"]),
        ("family", "钢琴老师让买一本新版约翰汤普森简易钢琴教程第三册，下周上课前带去。", "已记录需为乐乐购买新版汤普森钢琴教程第三册。", ["汤普森", "第三册"]),
        ("family", "乐乐的牛津树英语绘本家里已经买齐了第1、2、4级，唯独缺第3级，打算趁618活动补买。", "已记下牛津树绘本缺第3级，计划618补买。", ["牛津树", "第3级"]),
        ("family", "正在看暑假机器人编程夏令营，机构报价3600元五天，还在对比口碑，暂时没有报名。", "已记录暑假机器人夏令营报价3600元五天，仍在对比尚未报名。", ["机器人", "3600"]),
        ("family", "爷爷70岁大寿家宴定在下个月18号晚上6点，已经在翠园酒家牡丹厅订了2桌，每桌标准2888元。", "已记录下月18日晚6点翠园酒家牡丹厅办爷爷70大寿，订2桌每桌2888元。", ["爷爷", "18号", "翠园", "2888"]),
        ("family", "爷爷大寿的寿桃蛋糕打算在好利来定制一个双层低糖款的，提前两天去门店确认款式。", "已记下爷爷大寿拟在好利来订双层低糖寿桃蛋糕，需提前两天确认。", ["好利来", "低糖"]),
        ("family", "姑姑一家三口确认18号晚上从广州开车过来参加爷爷寿宴，需要提前帮他们留一个小区访客车位。", "已记录姑姑一家三口18号从广州来参加寿宴，需留访客车位。", ["姑姑", "车位"]),
        ("family", "乐乐学校通知下周五下午2点半开家长会，需要家长带签字后的期中反馈表到班。", "已记下周五下午2点半乐乐学校开家长会，需带签字反馈表。", ["家长会", "反馈表"]),

        # --- Home Items, Verbose Turns & Clarifications (7 rounds: 5 simple + 2 multi-turn) ---
        ("items", "上次在京东买的捷安特自行车后轮有点异响，客服说走售后保修必须提供电子购买凭证和车架号照片。", "已记录捷安特自行车售后需提供京东电子凭证和车架号照片。", ["捷安特", "凭证"]),
        ("items", "厨房净水器的RO-400G反渗透滤芯寿命只剩15%了，官网单支售价299元，打算下周更换。", "已记录净水器RO-400G滤芯剩15%，售价299元计划下周换。", ["RO-400G", "299"]),
        ("items", "家里大门的备用机械钥匙放在玄关鞋柜最上层的蓝色小铁盒里，以防智能锁没电。", "已记录大门备用钥匙在玄关鞋柜最上层蓝色铁盒内。", ["备用", "鞋柜", "铁盒"]),
        ("verbose",
         "哎呀今天可真是忙坏了，上午开完会中午又陪客户吃饭，本来下午想早点回家的，结果半路上车胎扎了个钉子，还好开得慢没出事，最后找附近的途虎养车补了胎，花了80块钱，师傅说右后轮花纹已经磨得差不多了，建议再跑五千公里左右把两条后胎一起换掉，品牌推荐米其林浩悦4，单条大概750元，我现在还没换，先把这事记一下免得忘了。",
         "辛苦了，平安就好。已帮你记下途虎补胎花费80元，以及右后轮磨损建议5000公里后更换两条米其林浩悦4轮胎（约750元/条），目前尚未更换。",
         ["80", "米其林", "750"], "超长啰嗦铺垫测试精炼简洁度与200B上限"),
        ("verbose",
         "跟你说个事儿，昨天晚上我和大学室友老刘通了好长一通电话，聊了好多以前的糗事，顺便他提到他下个月中旬要来深圳出差三天，大概是15号到17号住福田会展中心旁边，想约我16号晚上一起吃潮汕牛肉火锅，他还说老张也会从东莞赶过来聚一下，具体哪家店还没定，等临近了他再发定位给我。",
         "好的，已记下大学室友老刘下月15-17日来深圳出差住福田，拟16日晚与老张三人聚餐吃潮汕牛肉火锅，具体店铺待定。",
         ["老刘", "16", "潮汕牛肉火锅"], "超长铺垫测试过滤寒暄并保留关键事实"),
    ]

    # Interleave the 100 rounds realistically so topics are distributed across the
    # timeline (making note_compress genuinely merge scattered same-topic items!).
    idx = 1
    def add(item):
        nonlocal idx
        item["id"] = f"r{idx:03d}"
        idx += 1
        rounds.append(item)

    # Multi-turn clarification rounds (2 rounds in Group D)
    clarify_1 = {
        "id": "",
        "group": "refine_valid",
        "topic": "clarification",
        "messages": [
            msg("user", "帮我记一下要买打印机墨盒", final=False),
            msg("assistant", "好的，请问您家打印机是什么型号，需要黑色还是彩色墨盒？", final=False),
            msg("user", "是惠普2720，买805号黑色加彩色套装，预算160元以内。", final=False),
            msg("assistant", "已记录需要购买惠普2720打印机805号黑彩墨盒套装，预算160元以内。", final=True),
        ],
        "expect_no_info": False,
        "expect_refine_value": True,
        "required": ["2720", "805", "160"],
        "note": "多轮澄清(4条消息)完整轮次精炼",
    }
    clarify_2 = {
        "id": "",
        "group": "refine_valid",
        "topic": "clarification",
        "messages": [
            msg("user", "下周有个重要快递记得提醒我去拿", final=False),
            msg("assistant", "请问是什么物品，预计哪天到，寄到哪里？", final=False),
            msg("user", "是给爸妈买的血糖仪试纸，顺丰寄的，预计周三送到小区南门丰巢柜。", final=False),
            msg("assistant", "好的，已记下周三顺丰寄到南门丰巢柜的血糖仪试纸快递。", final=True),
        ],
        "expect_no_info": False,
        "expect_refine_value": True,
        "required": ["血糖仪", "周三", "丰巢"],
        "note": "多轮澄清(4条消息)完整轮次精炼",
    }

    # Build round objects for each group
    a_objs = [simple_round("", "no_info_expected", t, u, a, expect_no_info=True, expect_refine_value=False, lang=l)
              for (t, u, a, l) in group_a]
    b_objs = [simple_round("", "no_info_edge_valid", t, u, a, expect_no_info=False, expect_refine_value=True, required=req, note=n)
              for (t, u, a, req, n) in group_b]
    c_objs = [simple_round("", "refine_skip_expected", t, u, a, expect_no_info=False, expect_refine_value=False)
              for (t, u, a) in group_c]
    d_objs = []
    for item in group_d:
        if len(item) == 4:
            t, u, a, req = item
            n = ""
        else:
            t, u, a, req, n = item
        d_objs.append(simple_round("", "refine_valid", t, u, a, expect_no_info=False, expect_refine_value=True, required=req, note=n))
    d_objs.extend([clarify_1, clarify_2])

    # Interleave d_objs by topic so same-topic notes are spread across the 100 rounds
    by_topic = {}
    for obj in d_objs:
        by_topic.setdefault(obj["topic"], []).append(obj)
    topic_order = ["renovation", "health", "travel", "work", "family", "items", "verbose", "clarification"]
    interleaved_d = []
    while any(by_topic.values()):
        for t in topic_order:
            if by_topic.get(t):
                interleaved_d.append(by_topic[t].pop(0))

    assert len(a_objs) == 22
    assert len(b_objs) == 14
    assert len(c_objs) == 14
    assert len(interleaved_d) == 50

    # Combine in a realistic mixed timeline of 100 rounds
    # Pattern per 10 rounds: 5 D, 2 A, 1-2 B, 1-2 C
    ia = ib = ic = id_ = 0
    for block in range(10):
        # 2 D
        for _ in range(2):
            if id_ < len(interleaved_d):
                add(interleaved_d[id_]); id_ += 1
        # 1 A
        if ia < len(a_objs):
            add(a_objs[ia]); ia += 1
        # 1 B
        if ib < len(b_objs):
            add(b_objs[ib]); ib += 1
        # 1 D
        if id_ < len(interleaved_d):
            add(interleaved_d[id_]); id_ += 1
        # 1 C
        if ic < len(c_objs):
            add(c_objs[ic]); ic += 1
        # 1 A
        if ia < len(a_objs):
            add(a_objs[ia]); ia += 1
        # 2 D
        for _ in range(2):
            if id_ < len(interleaved_d):
                add(interleaved_d[id_]); id_ += 1
        # Extra B/C/A to finish exact counts
        if block < 4 and ib < len(b_objs):
            add(b_objs[ib]); ib += 1
        elif block < 8 and ic < len(c_objs):
            add(c_objs[ic]); ic += 1
        elif ia < len(a_objs):
            add(a_objs[ia]); ia += 1

    assert len(rounds) == 100, f"Expected 100 rounds, got {len(rounds)}"
    return rounds


if __name__ == "__main__":
    data = {
        "name": "public_notes_and_summary_100",
        "description": "100-round comprehensive E2E evaluation for Public Context Daily Notes & Summary Maintenance",
        "rounds": build_rounds(),
    }
    OUT.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {len(data['rounds'])} rounds to {OUT}")
