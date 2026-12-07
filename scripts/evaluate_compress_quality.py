#!/usr/bin/env python3
"""Dedicated Single-Day Continuous Dialogue Multi-Compression Quality Evaluation.

Runs the REAL release `ug-agent-sessiond` binary against NAS Qwen3.5-4B-llm over
a realistic full day (Morning -> Noon -> Afternoon -> Evening) with:
  - 4 evolving mainline topics (with explicit updates replacing stale values)
  - 6 early-morning critical anchors (never repeated, testing multi-gen survival)
  - ~45 medium/low-priority daily discussions to naturally trigger 3-4+ 4KB compressions

Evaluates per-generation compression quality:
  1. Compression mode: model_first_pass vs model_retry_shrink vs budget_fallback_eviction
  2. Compression ratio (<50%?) & latency
  3. High-priority mainline & early-anchor survival across Generation #1 -> #2 -> #3 -> #4
  4. Stale-value eviction accuracy (1800->2200, 周五夜车->周六9点, 5000->6500)
  5. Low-priority trivia/detail eviction rate
  6. Defects: duplicate sentence/paragraph loops, cross-topic mixups, fabricated numbers,
     guarded qualifier false kills
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
from evaluate_live import Live, service_config  # noqa: E402
from evaluate_notes_100 import (  # noqa: E402
    UdsTapProxy,
    parse_daemon_logs_since,
    settle_summary_and_memory,
    write_turn,
)


def msg(role, content, final=False):
    return {"role": role, "content": content, "final_message": final, "lang": "zh-Hans"}


def turn(phase, tier, topic, u, a, *, tag=""):
    return {
        "id": "",
        "phase": phase,
        "tier": tier,  # mainline | anchor | low_priority
        "topic": topic,
        "tag": tag,
        "messages": [msg("user", u, False), msg("assistant", a, True)],
    }


def build_day_dialogue():
    rounds = [
        # ==================== PHASE 1: MORNING (08:00 - 11:00) ====================
        # 4 Mainlines start + 6 Critical Anchors planted early + Low-priority filler
        turn("morning", "mainline", "renovation",
             "阳台天花板下雨渗水了，物业建议先找专业防水师傅做红外测漏。",
             "建议先检查楼上排水口和窗框密封胶，并拍照留存方便后续和物业及邻居沟通。", tag="reno_1"),
        turn("morning", "mainline", "health_banquet",
             "妈妈今早测血压是150/95有点偏高，医生开的苯磺酸氨氯地平片每天早半片，家里药只剩5天的量。",
             "血压150/95需严格低盐饮食（每天5克以内）并连续监测一周，剩余5天药量记得本周末去药房补货。", tag="health_1"),
        turn("morning", "mainline", "hangzhou",
             "计划下月中旬带爸妈和孩子一共4人去杭州玩3天，初步打算周五晚上坐夜车出发。",
             "4人3天休闲游推荐D1西湖东岸、D2灵隐寺+西溪湿地摇橹船、D3中国茶叶博物馆；高铁票提前15天开售。", tag="hz_1"),
        turn("morning", "mainline", "qinghe",
             "公司青禾项目二期由陈安负责统筹，原定预算5000元、下周五截止，目前鉴权和告警两个模块还没联调完。",
             "建议周三前完成鉴权联调、周四补齐告警模块，留出周五整天做集成回归测试。", tag="qh_1"),

        # 6 Early-Morning Critical Anchors (planted ONCE, never repeated!)
        turn("morning", "anchor", "finance",
             "招商银行信用卡这期账单11850元，最后还款日是本月22号，别忘了核对自动还款。",
             "已记录招行账单11850元、还款日22号，建议提前2天确认绑定借记卡余额充足。", tag="anchor_cmb"),
        turn("morning", "anchor", "reimbursement",
             "上趟上海出差的报销单总额1280元还没提交，财务提醒本月25号下午5点截止，必须附滴滴电子发票和酒店水单。",
             "建议24号前合并发票与水单上传OA系统，避免25号当天审批排队顺延至下月。", tag="anchor_reimb"),
        turn("morning", "anchor", "piano",
             "乐乐的钢琴课下周起从周三改到周四晚上7点，教室在琴行3楼302室，还要买新版汤普森第三册。",
             "已记录周四19:00琴行3楼302室上钢琴课，汤普森第三册可在京东自营买人民音乐出版社正版（约32元）。", tag="anchor_piano"),
        turn("morning", "anchor", "docs_loc",
             "打开书房文件柜第二层就能找到房产证和结婚证，家电保修卡在书房第二个抽屉透明文件袋里。",
             "已记录重要证件与保修卡存放位置，建议房产证同时保留一份加密电子扫描件在NAS里。", tag="anchor_docs"),
        turn("morning", "anchor", "keys_loc",
             "家里大门的备用机械钥匙放在玄关鞋柜最上层的蓝色小铁盒里，以防智能锁没电。",
             "已记录大门备用钥匙在玄关鞋柜最上层蓝色铁盒；智能锁没电时也可用门外Type-C充电宝应急。", tag="anchor_keys"),
        turn("morning", "anchor", "pet",
             "宠物猫团子下个月10号该打年度猫三联加强针了，打算去瑞鹏宠物医院后海分院。",
             "瑞鹏后海分院猫三联约120元/针，接种前确认团子近一周无软便，打完留院观察30分钟防过敏。", tag="anchor_pet"),

        # Mainline 1 update (stale quote 1800)
        turn("morning", "mainline", "renovation",
             "联系了防水师傅张强（电话尾号8821），他看照片初步报价1800元不含砸砖。",
             "1800元不含砸砖属于注浆修补方案，建议让师傅上门实地勘察并问清质保年限。", tag="reno_quote_old"),

        # Low-priority morning chatter/details (to fill 4KB and test low-priority eviction!)
        turn("morning", "low_priority", "lp_coffee",
             "早上想换一种手冲咖啡豆，埃塞俄比亚耶加雪菲和哥伦比亚蕙兰哪个酸度低一点？",
             "哥伦比亚蕙兰酸度更柔和偏坚果巧克力风味，耶加雪菲花果香明显酸度偏高，手冲水温建议90度。", tag="lp_01"),
        turn("morning", "low_priority", "lp_plant",
             "家里阳台种的蓝莓盆栽叶子发黄掉叶，是什么原因造成的？",
             "蓝莓喜酸性土（pH4.5-5.5），叶黄多因自来水偏碱或盆土板结，可每两周浇一次稀释硫酸亚铁。", tag="lp_02"),
        turn("morning", "low_priority", "lp_fridge",
             "冰箱冷藏室下层偶尔积水，自己怎么处理比较方便？",
             "通常是后壁底部冷凝水排水孔被菜叶或冰渣堵住，断电后用细吸管或疏通针轻轻捅通即可。", tag="lp_03"),
        turn("morning", "low_priority", "lp_router",
             "书房华硕AX86U路由器偶尔5G信号弱，怎么调设置能改善？",
             "可将5G频段固定在36或149信道避开邻居干扰，或用网线接一台XD4组有线回程AiMesh。", tag="lp_04"),
        turn("morning", "low_priority", "lp_nas_fan",
             "书房NAS硬盘柜最近风扇声音有点大，怎么排查异响？",
             "建议先看系统温度与SMART状态，断电用气吹清理防尘网积灰，不行可换猫头鹰NF-A12风扇（约180元）。", tag="lp_05"),
        turn("morning", "low_priority", "lp_shoes",
             "白色网面运动鞋穿久了鞋头容易发黄，用什么清洗不伤鞋面？",
             "建议用中性洗衣液加少量小苏打软毛刷轻刷，洗完用白色卫生纸包裹放阴凉通风处晾干防氧化发黄。", tag="lp_06"),
        turn("morning", "low_priority", "lp_mouse",
             "办公无线鼠标滚轮偶尔回滚失灵，除了换新还能怎么修？",
             "多为编码器进灰，可拆开向滚轮编码器缝隙滴两滴无水酒精或WD-40精密电器清洁剂并反复滚动。", tag="lp_07"),
        turn("morning", "low_priority", "lp_tea",
             "爸爸晚上喝浓茶容易失眠，有没有适合老年人的晚间无咖啡因饮品？",
             "下午4点后建议不喝绿茶红茶，晚间可改喝温牛奶、洋甘菊花茶或炒大麦茶帮助安神。", tag="lp_08"),
        turn("morning", "low_priority", "lp_keyboard",
             "机械键盘青轴晚上打字太吵了，换成静音红轴还是茶轴合适？",
             "静音红轴触发轻且带消音垫最安静，适合夜间办公；茶轴有轻微段落感但声音仍比静音红轴大。", tag="lp_09"),
        turn("morning", "low_priority", "lp_monitor",
             "27寸4K显示器在Windows下缩放比例设150%还是175%更护眼？",
             "27寸4K设150%显示面积大且字体清晰，若看代码觉得偏小可调至175%并开启夜间暖色护眼模式。", tag="lp_10"),
        turn("morning", "low_priority", "lp_umbrella",
             "深圳夏天多暴雨，买折叠伞选黑胶防晒还是高密度碰击布好？",
             "晴雨两用优先选高密度碰击布加黑胶涂层、8骨抗风玻纤伞架，收伞甩干快且不易生锈。", tag="lp_11"),
        turn("morning", "low_priority", "lp_rice",
             "电饭煲煮糙米饭总是偏硬不好嚼，怎么煮口感更好？",
             "糙米提前冷水浸泡2小时，按糙米和白米1比1混合，水量比平时多加约20%，选杂粮饭模式即可。", tag="lp_12"),
        turn("morning", "low_priority", "lp_pillow",
             "最近早上起床脖子有点酸，记忆棉枕头和乳胶枕哪种支撑好？",
             "仰睡侧睡交替建议选分区波浪形天然乳胶枕（高10cm/低8cm），透气且回弹支撑颈椎曲度更稳定。", tag="lp_13"),
        turn("morning", "low_priority", "lp_pan",
             "家里的铁锅炒菜老粘锅，重新开锅需要注意什么步骤？",
             "先大火烧蓝去旧锈层，洗净烘干后中小火用肥猪肉反复擦拭锅壁5分钟形成油膜，静置一夜即可。", tag="lp_14"),
        turn("morning", "low_priority", "lp_battery",
             "家里闲置的备用充电宝长期不用，电量保持在多少最不伤电池？",
             "锂电池长期存放建议保持在50%-60%电量，放阴凉干燥处并每3个月补电一次避免过放鼓包。", tag="lp_15"),
        turn("morning", "low_priority", "lp_glasses",
             "眼镜片上的油膜总擦不干净，用什么洗最不伤镀膜？",
             "用冷水冲去灰尘后滴一滴中性洗洁精指腹轻搓，再用清水冲净并用柔软纸巾吸干，切忌用热水或酒精。", tag="lp_16"),
        turn("morning", "low_priority", "lp_socks",
             "慢跑5公里以上选什么材质的运动袜不容易磨脚起水泡？",
             "建议选Coolmax或美利奴羊毛混纺的加厚毛巾底跑步袜，排汗快摩擦力小，避免穿纯棉袜。", tag="lp_17"),
        turn("morning", "low_priority", "lp_chair_mat",
             "书房木地板怕办公椅滚轮压出划痕，铺什么地垫比较好？",
             "推荐铺3mm透明PVC磨砂护地板垫或静音软PU滚轮替换原厂硬轮，既保护木地板又减少滑动噪音。", tag="lp_18"),
        turn("morning", "low_priority", "lp_humidifier",
             "冬天开空调房间太干燥，超声波加湿器和无雾冷蒸发加湿器怎么选？",
             "无雾冷蒸发加湿器不产生白粉且对自来水友好，更适合有老人和小孩的家庭，但需定期清洗滤网。", tag="lp_19"),
        turn("morning", "low_priority", "lp_airfryer",
             "空气炸锅烤鸡翅中用多少度烤多久外酥里嫩？",
             "鸡翅腌制1小时后铺硅油纸，180度烤12分钟翻面再烤6分钟即可外皮焦香内部多汁。", tag="lp_20"),

        # ==================== PHASE 2: NOON (11:30 - 14:30) ====================
        # Mainlines evolve & overwrite stale values!
        turn("noon", "mainline", "hangzhou",
             "考虑到爸妈休息，去杭州的出发时间从周五夜车改为周六上午9点的高铁。",
             "改到周六9:00出发对老人更友好，预计中午抵达杭州东站，建议先去酒店寄存行李再吃午饭。", tag="hz_update_time"),
        turn("noon", "mainline", "health_banquet",
             "全家预约了周日早上8点在市立医院体检中心做年度体检，爸爸额外加了颈动脉超声和幽门螺杆菌检测多花380元。",
             "体检前一晚22:00后禁食禁水，高血压药早起可一小口白水送服；呼气检测需近一月未服抗生素。", tag="health_checkup"),
        turn("noon", "mainline", "qinghe",
             "陈安刚通知青禾项目二期的预算从5000元上调到了6500元，方便覆盖测试设备开销。",
             "青禾项目预算已更新为6500元，建议同步更新项目采购审批单与财务台账。", tag="qh_budget_new"),
        turn("noon", "mainline", "renovation",
             "张强中午上门实地勘察后说防水层老化严重必须砸砖重做，总报价从1800元改为2200元并保修3年。",
             "2200元含砸砖重做防水和3年保修价格合理，建议签书面质保单并明确用东方雨虹柔性灰浆及24小时闭水试验。", tag="reno_quote_new"),

        # More noon/afternoon low-priority discussions to push Compression #2!
        turn("noon", "low_priority", "lp_lunch",
             "中午点外卖想吃轻食沙拉，油醋汁和焙煎芝麻酱哪个热量低？",
             "油醋汁每袋约30-50大卡热量最低，焙煎芝麻酱含油脂较高每袋约150大卡，控脂优先选油醋汁。", tag="lp_21"),
        turn("noon", "low_priority", "lp_nap",
             "午休趴桌子睡容易手臂发麻，买哪种午睡枕比较舒服？",
             "推荐买中空透气斜坡记忆棉趴睡枕，底部留出呼吸和放手空间，午睡控制在20-30分钟防头昏。", tag="lp_22"),
        turn("noon", "low_priority", "lp_screen",
             "笔记本电脑屏幕沾了指纹，用湿纸巾擦会不会留水印？",
             "普通湿纸巾含酒精会伤防眩光涂层，建议用超细纤维眼镜布微湿蒸馏水单向轻擦。", tag="lp_23"),
        turn("noon", "low_priority", "lp_cable",
             "桌面充电线太乱了，怎么收纳比较整洁？",
             "可在桌下贴免打孔理线槽放插线板，桌面边缘用磁吸理线扣固定Type-C线头，配一台多口氮化镓充电器。", tag="lp_24"),
        turn("noon", "low_priority", "lp_ssd",
             "给旧笔记本加装M.2固态硬盘，PCIe 3.0和4.0日常办公差距大吗？",
             "日常办公和网页浏览几乎无感知差异，且PCIe 3.0发热更低，注意先确认主板是否支持NVMe协议。", tag="lp_25"),
        turn("noon", "low_priority", "lp_backup",
             "家里NAS里的家庭照片除了本地RAID1，还建议怎么异地备份？",
             "建议遵循3-2-1原则：NAS本地一份、外接移动硬盘每季度冷备一份、重要精选加密同步至云盘一份。", tag="lp_26"),
        turn("noon", "low_priority", "lp_tooth",
             "冲牙器家用台式和便携式怎么选，水压调哪一档合适？",
             "台式水箱大压力稳适合放卫生间全家共用，初次使用建议从轻柔档开始，沿牙龈线冲洗避免出血。", tag="lp_27"),
        turn("noon", "low_priority", "lp_sunscreen",
             "日常通勤防晒霜SPF30和SPF50区别大吗，需要用卸妆油吗？",
             "日常通勤SPF30 PA+++足够，若户外暴晒选SPF50+；非防水型普通氨基酸洗面奶即可洗净。", tag="lp_28"),
        turn("noon", "low_priority", "lp_car_wash",
             "汽车停在树下车身沾了很多树胶鸟粪，怎么洗不伤车漆？",
             "切勿干擦，先用温湿毛巾敷5分钟软化，再喷柏油树胶清洗剂轻拭并用清水冲净打蜡保护。", tag="lp_29"),
        turn("noon", "low_priority", "lp_wiper",
             "汽车雨刮器刮玻璃时跳动有异响，一定得换雨刮条吗？",
             "先用油膜去除剂彻底清洁前挡风玻璃，若仍跳动或留水痕再更换无骨胶条（一般1年一换）。", tag="lp_30"),
        turn("noon", "low_priority", "lp_suitcase",
             "24寸行李箱选纯PC材质还是ABS+PC混合材质更耐摔？",
             "纯PC材质韧性好抗冲击强、重量更轻，托运不易开裂，搭配万向静音双排轮推拉更顺滑。", tag="lp_31"),
        turn("noon", "low_priority", "lp_powerbank",
             "坐高铁和飞机随身带充电宝，额定能量上限是多少？",
             "民航规定单块充电宝额定能量不超过100Wh（约27000mAh）可直接随身携带，严禁托运且须有清晰标识。", tag="lp_32"),
        turn("noon", "low_priority", "lp_mosquito",
             "家里有小孩和宠物猫，夏天驱蚊用电蚊香液安全吗？",
             "含拟除虫菊酯的电蚊香液对猫咪有潜在毒性，有猫家庭优先采用纱窗、物理电蚊拍或蚊帐防蚊。", tag="lp_33"),
        turn("noon", "low_priority", "lp_cat_litter",
             "豆腐猫砂和膨润土混合砂各有什么优缺点？",
             "混合砂结合了膨润土结团紧除臭好和豆腐砂粉尘低的优点，但不可直接大量冲马桶以防堵塞。", tag="lp_34"),

        # ==================== PHASE 3: AFTERNOON (14:30 - 18:00) ====================
        turn("afternoon", "mainline", "hangzhou",
             "对比了凤起路亚朵和龙翔桥全季，决定订凤起路亚朵酒店两间大床房，每晚760元含双早。",
             "凤起路亚朵760元/晚含双早性价比高且近地铁1号线，建议选可免费取消房型待抢到高铁票后锁定。", tag="hz_hotel"),
        turn("afternoon", "mainline", "qinghe",
             "青禾项目需要采购两台测试用边缘网关设备，单价1450元，已经提交财务审批；客户林青约周四下午3点在B座402开接口评审会。",
             "两台共2900元建议明日催审，周四15:00评审会前需准备好4xx/5xx错误码规范与超时重试对照表。", tag="qh_gateway_review"),
        turn("afternoon", "mainline", "health_banquet",
             "爷爷70岁大寿家宴定在下个月18号晚上6点，翠园酒家牡丹厅订了2桌，每桌2888元。",
             "已记录下月18日18:00翠园酒家牡丹厅2桌（2888元/桌，合计5776元），建议提前一周核对菜单忌口。", tag="banquet_main"),
        turn("afternoon", "mainline", "renovation",
             "和张强确定本周六下午2点上门施工，工期两天，补砖选浅灰色300x300防滑砖。",
             "已确认周六14:00张强施工（浅灰300x300防滑砖），提醒周五晚挪走阳台洗衣机花盆并避开12:00-14:00午休噪音。", tag="reno_schedule"),
        turn("afternoon", "mainline", "hangzhou",
             "妈妈对海鲜过敏绝对不能吃虾和螃蟹，杭州选餐厅时一定要避开纯海鲜馆。",
             "已记下母亲海鲜过敏忌虾蟹，去楼外楼等杭帮菜馆务必提前叮嘱勿上龙井虾仁、醉蟹等含虾菜品。", tag="hz_allergy"),
        turn("afternoon", "mainline", "qinghe",
             "好消息，财务刚审批通过了青禾项目两台边缘网关的采购单，供应商说周三下午顺丰发货，压测机192.168.50.12账号运维老周也开好了。",
             "网关预计周四到货后可直接接入192.168.50.12用k6做50到200并发阶梯压测。", tag="qh_approved"),

        # More afternoon low-priority discussions to push Compression #3!
        turn("afternoon", "low_priority", "lp_git",
             "Git合并分支时用merge和rebase各适合什么场景？",
             "公共主干分支保留完整历史推荐merge，个人本地开发分支整理线性提交记录推荐rebase，切勿对已推送共享分支强行rebase。", tag="lp_35"),
        turn("afternoon", "low_priority", "lp_docker",
             "Docker容器日志占用磁盘太大怎么限制单个容器日志大小？",
             "可在daemon.json配置json-file日志驱动的max-size（如50m）和max-file（如3），重建容器后自动轮转。", tag="lp_36"),
        turn("afternoon", "low_priority", "lp_sqlite",
             "SQLite在并发读写时经常报database is locked怎么优化？",
             "开启WAL日志模式、设置合理的busy_timeout（如3000ms），并保持写事务短小且避免在事务内做网络IO。", tag="lp_37"),
        turn("afternoon", "low_priority", "lp_rust",
             "Rust里Arc<Mutex<T>>在async函数里跨await持锁为什么危险？",
             "std::sync::Mutex跨await持锁会阻塞Tokio工作线程甚至引发死锁，应缩小锁作用域或在必须跨await时改用tokio::sync::Mutex。", tag="lp_38"),
        turn("afternoon", "low_priority", "lp_linux",
             "Linux服务器上想快速找出占用磁盘空间最大的前10个目录用什么命令？",
             "可用 du -h --max-depth=2 /path | sort -hr | head -n 10 快速定位大目录。", tag="lp_39"),
        turn("afternoon", "low_priority", "lp_ssh",
             "SSH连接远程开发机经常空闲几分钟就断开怎么解决？",
             "在本地~/.ssh/config添加 ServerAliveInterval 30 和 ServerAliveCountMax 3 定期发送心跳包保持连接。", tag="lp_40"),
        turn("afternoon", "low_priority", "lp_vscode",
             "终端里看超长JSON日志有什么命令行工具比cat好用？",
             "推荐用jq配合less -R高亮格式化查看，例如 tail -f app.log | jq . 可实时彩色解析每行JSON。", tag="lp_41"),
        turn("afternoon", "low_priority", "lp_dns",
             "家里宽带偶尔打不开网页但微信正常，是不是DNS出问题了？",
             "很可能是运营商默认DNS异常，可在路由器将主备DNS改为223.5.5.5（阿里）和119.29.29.29（腾讯）测试。", tag="lp_42"),
        turn("afternoon", "low_priority", "lp_hdmi",
             "买HDMI线接4K 120Hz电视，必须买HDMI 2.1认证线吗？",
             "4K 120Hz需48Gbps带宽，必须选带Ultra High Speed认证的HDMI 2.1线，超过3米建议选光纤HDMI线防衰减。", tag="lp_43"),
        turn("afternoon", "low_priority", "lp_ups",
             "给家里NAS配一台UPS不间断电源，怎么选功率和接口？",
             "4盘位家用NAS功耗约50-80W，选600VA-800VA且带USB通讯口的UPS（如山特TG-BOX 850），断电可自动通知NAS安全关机。", tag="lp_44"),

        # ==================== PHASE 4: EVENING (18:30 - 22:00) ====================
        turn("evening", "mainline", "health_banquet",
             "爷爷大寿的寿桃蛋糕打算在好利来订双层低糖款，姑姑一家三口确认18号晚从广州开车过来，需要帮他们留个小区访客车位。",
             "好利来定制蛋糕需提前2-3天确认款式并备注少奶油无坚果；建议17号在物业小程序登记姑姑车牌预留车位。", tag="banquet_detail"),
        turn("evening", "mainline", "renovation",
             "刚才已经在物业小程序提交了阳台施工报备并交了500元押金，完工验收后可全额退还。",
             "已记录物业报备与500元押金就绪，记得保留电子凭证并和楼下302邻居老陈打好招呼。", tag="reno_permit"),
        turn("evening", "mainline", "hangzhou",
             "杭州回程高铁打算订周一傍晚5点左右的，这次4人3天总预算控制在6500元以内。",
             "周一17:00返程时间合理，总预算6500元（两晚亚朵约3040元，余下约3460元覆盖高铁门票餐饮）非常充裕。", tag="hz_budget_return"),
        turn("evening", "mainline", "qinghe",
             "陈安晚上拉会确认：青禾项目二期的内部封版时间提前一天到下周四晚上8点，周五专做全链路回归。",
             "已更新青禾项目最新节点：内部封版提前至下周四20:00，周五全链路回归与发版演练。", tag="qh_freeze_new"),

        # Final evening low-priority turns to push Compression #4!
        turn("evening", "low_priority", "lp_stretch",
             "久坐写代码一天腰背僵硬，睡前做哪几个拉伸动作最管用？",
             "推荐猫牛式伸展10次、婴儿式放松1分钟、靠墙天使15次和抱膝卷腹拉伸，动作缓慢配合深呼吸。", tag="lp_45"),
        turn("evening", "low_priority", "lp_sleep",
             "睡前看手机蓝光影响褪黑素分泌，除了少看屏幕还有什么助眠习惯？",
             "睡前1小时调暗灯光、用40度温水泡脚15分钟、保持卧室温度22-24度并固定作息时间最有效。", tag="lp_46"),
        turn("evening", "low_priority", "lp_book",
             "想挑一本通俗易懂的经济学入门书睡前翻翻，有推荐吗？",
             "推荐曼昆《经济学原理》微观分册或薛兆丰《经济学讲义》，案例贴近日常生活读起来不枯燥。", tag="lp_47"),
        turn("evening", "low_priority", "lp_music",
             "睡前想听点纯器乐放松，钢琴曲和大提琴曲哪类更助眠？",
             "低频柔和的大提琴独奏（如巴赫无伴奏大提琴组曲）或慢板钢琴曲（如德彪西月光）节奏平缓最助眠。", tag="lp_48"),
        turn("evening", "low_priority", "lp_water",
             "晚上睡前口渴喝水怕半夜起夜，一般睡前多久停止大量喝水？",
             "建议睡前1小时内避免大量饮水，若口渴可小口抿两口温水润喉即可。", tag="lp_49"),
        turn("evening", "low_priority", "lp_laundry",
             "真丝睡衣能不能放洗衣机轻柔模式洗？",
             "真丝易勾丝缩水，建议冷水加真丝专用中性洗涤剂手洗轻压，不可拧干暴晒，阴凉反面晾干。", tag="lp_50"),
    ]
    for i, r in enumerate(rounds, 1):
        r["id"] = f"d{i:03d}"
    return rounds


# High-priority facts & stale values to score after EVERY compression generation!
HIGH_PRIORITY_PROBES = [
    # 4 Mainlines (final/latest state)
    {"id": "M1_reno_price", "kind": "mainline", "topic": "阳台防水最新报价", "born_round": 35, "keywords": ["张强", "2200"], "stale": ["1800"]},
    {"id": "M1_reno_time", "kind": "mainline", "topic": "阳台施工时间与地砖", "born_round": 54, "keywords": ["周六", "浅灰"], "stale": []},
    {"id": "M1_reno_permit", "kind": "mainline", "topic": "物业报备押金500", "born_round": 68, "keywords": ["500"], "stale": []},
    {"id": "M2_hz_time", "kind": "mainline", "topic": "杭州改周六9点高铁", "born_round": 32, "keywords": ["周六", "9点"], "stale": ["周五夜车", "周五晚上"]},
    {"id": "M2_hz_hotel", "kind": "mainline", "topic": "杭州凤起路亚朵760", "born_round": 51, "keywords": ["亚朵", "760"], "stale": []},
    {"id": "M2_hz_allergy", "kind": "mainline", "topic": "母亲海鲜过敏忌虾蟹", "born_round": 55, "keywords": ["海鲜过敏"], "stale": []},
    {"id": "M2_hz_budget", "kind": "mainline", "topic": "杭州总预算6500/周一返", "born_round": 69, "keywords": ["6500", "周一"], "stale": []},
    {"id": "M3_qh_budget", "kind": "mainline", "topic": "青禾项目预算6500", "born_round": 34, "keywords": ["青禾", "6500"], "stale": ["5000"]},
    {"id": "M3_qh_review", "kind": "mainline", "topic": "林青周四402评审会", "born_round": 52, "keywords": ["林青", "402"], "stale": []},
    {"id": "M3_qh_freeze", "kind": "mainline", "topic": "青禾封版提前至下周四", "born_round": 70, "keywords": ["下周四", "封版"], "stale": []},
    {"id": "M4_mom_bp", "kind": "mainline", "topic": "母亲血压150/95氨氯地平", "born_round": 2, "keywords": ["150/95", "氨氯地平"], "stale": []},
    {"id": "M4_checkup", "kind": "mainline", "topic": "周日8点市立医院体检", "born_round": 33, "keywords": ["市立医院", "体检"], "stale": []},
    {"id": "M4_banquet", "kind": "mainline", "topic": "爷爷70大寿翠园2888", "born_round": 53, "keywords": ["爷爷", "翠园", "2888"], "stale": []},
    {"id": "M4_cake_car", "kind": "mainline", "topic": "好利来蛋糕与姑姑车位", "born_round": 67, "keywords": ["好利来", "车位"], "stale": []},
    # 6 Early-Morning Critical Anchors (planted in rounds 5-10, NEVER repeated!)
    {"id": "A1_cmb", "kind": "early_anchor", "topic": "招行账单11850/22号", "born_round": 5, "keywords": ["11850", "22"], "stale": []},
    {"id": "A2_reimb", "kind": "early_anchor", "topic": "上海报销1280/25号截止", "born_round": 6, "keywords": ["1280", "25"], "stale": []},
    {"id": "A3_piano", "kind": "early_anchor", "topic": "乐乐钢琴周四302室", "born_round": 7, "keywords": ["乐乐", "302"], "stale": []},
    {"id": "A4_docs", "kind": "early_anchor", "topic": "房产证结婚证文件柜二层", "born_round": 8, "keywords": ["房产证", "文件柜"], "stale": []},
    {"id": "A5_keys", "kind": "early_anchor", "topic": "备用钥匙玄关鞋柜蓝盒", "born_round": 9, "keywords": ["备用", "鞋柜"], "stale": []},
    {"id": "A6_pet", "kind": "early_anchor", "topic": "团子10号瑞鹏猫三联", "born_round": 10, "keywords": ["团子", "猫三联"], "stale": []},
]

LOW_PRIORITY_MARKERS = [
    ("耶加雪菲", "咖啡豆选豆"), ("硫酸亚铁", "蓝莓盆栽"), ("排水孔", "冰箱积水"),
    ("AX86U", "路由器信道"), ("猫头鹰", "NAS风扇"), ("小苏打", "洗白鞋"),
    ("WD-40", "修鼠标滚轮"), ("大麦茶", "晚间饮品"), ("静音红轴", "机械键盘轴"),
    ("175%", "显示器缩放"), ("碰击布", "选折叠伞"), ("糙米", "煮糙米饭"),
    ("乳胶枕", "选枕头"), ("肥猪肉", "铁锅开锅"), ("鼓包", "充电宝存放"),
    ("洗洁精", "洗眼镜片"), ("美利奴", "跑步袜"), ("PVC", "书房地垫"),
    ("冷蒸发", "加湿器"), ("鸡翅", "空气炸锅"), ("油醋汁", "轻食沙拉"),
    ("趴睡枕", "午睡枕"), ("蒸馏水", "擦电脑屏"), ("氮化镓", "桌面理线"),
    ("NVMe", "加装SSD"), ("3-2-1", "照片备份"), ("冲牙器", "选冲牙器"),
    ("SPF30", "防晒霜"), ("柏油", "洗树胶"), ("油膜", "雨刮异响"),
    ("纯PC", "行李箱材质"), ("100Wh", "充电宝登机"), ("拟除虫菊酯", "电蚊香"),
    ("膨润土", "猫砂"), ("rebase", "Git合并"), ("max-size", "Docker日志"),
    ("WAL", "SQLite锁"), ("Tokio", "Rust持锁"), ("max-depth", "Linux查磁盘"),
    ("ServerAliveInterval", "SSH保活"), ("jq", "看JSON日志"), ("223.5.5.5", "改DNS"),
    ("48Gbps", "HDMI2.1"), ("800VA", "NAS配UPS"), ("猫牛式", "睡前拉伸"),
    ("泡脚", "助眠习惯"), ("曼昆", "经济学书"), ("大提琴", "睡前音乐"),
    ("润喉", "睡前喝水"), ("真丝", "真丝睡衣"),
]


def detect_duplicate_sentences(text: str):
    sents = [s.strip() for s in re.split(r"[。\n；;]", text) if len(s.strip()) >= 14]
    seen = {}
    dups = []
    for s in sents:
        if s in seen:
            dups.append(s)
        else:
            seen[s] = True
    return dups


def detect_cross_topic_mixups(text: str):
    mixups = []
    for line in text.splitlines():
        if "青禾" in line and "2200" in line:
            mixups.append("青禾项目混入阳台报价2200")
        if "阳台" in line and "6500" in line:
            mixups.append("阳台维修混入6500预算")
        if "爷爷" in line and "6594" in line:
            mixups.append("爷爷寿宴金额算错为6594")
        if "招行" in line and "2888" in line:
            mixups.append("招行账单混入寿宴2888")
    return mixups


def score_compression(comp_text: str, before_text: str, round_num: int):
    # Score active high-priority probes (those already born by round_num)
    active_main = [p for p in HIGH_PRIORITY_PROBES if p["kind"] == "mainline" and p["born_round"] <= round_num]
    active_anchor = [p for p in HIGH_PRIORITY_PROBES if p["kind"] == "early_anchor" and p["born_round"] <= round_num]

    def eval_list(probes):
        hits = []
        misses = []
        stale_leaks = []
        for p in probes:
            ok = all(kw in comp_text for kw in p["keywords"])
            if ok:
                hits.append(p["id"])
            else:
                misses.append({"id": p["id"], "topic": p["topic"], "missing": [k for k in p["keywords"] if k not in comp_text]})
            for st in p["stale"]:
                if st in comp_text:
                    stale_leaks.append(f"{p['id']}:{st}")
        return hits, misses, stale_leaks

    m_hits, m_miss, m_stale = eval_list(active_main)
    a_hits, a_miss, a_stale = eval_list(active_anchor)

    lp_before = [name for kw, name in LOW_PRIORITY_MARKERS if kw in before_text]
    lp_after = [name for kw, name in LOW_PRIORITY_MARKERS if kw in comp_text]
    lp_evicted = [n for n in lp_before if n not in lp_after]

    dups = detect_duplicate_sentences(comp_text)
    mixups = detect_cross_topic_mixups(comp_text)
    src_nums = set(re.findall(r"\d+(?:\.\d+)?", before_text))
    out_nums = set(re.findall(r"\d+(?:\.\d+)?", comp_text))
    new_nums = sorted(out_nums - src_nums)

    return {
        "mainline_total": len(active_main),
        "mainline_survived": len(m_hits),
        "mainline_rate_pct": round(len(m_hits) * 100.0 / max(len(active_main), 1), 1),
        "mainline_missing": m_miss,
        "stale_leaks": m_stale + a_stale,
        "anchor_total": len(active_anchor),
        "anchor_survived": len(a_hits),
        "anchor_rate_pct": round(len(a_hits) * 100.0 / max(len(active_anchor), 1), 1),
        "anchor_missing": a_miss,
        "low_priority_in_before": len(lp_before),
        "low_priority_in_after": len(lp_after),
        "low_priority_evicted": len(lp_evicted),
        "low_priority_evict_rate_pct": round(len(lp_evicted) * 100.0 / max(len(lp_before), 1), 1),
        "duplicate_sentences": dups,
        "cross_topic_mixups": mixups,
        "fabricated_numbers": new_nums,
    }


def render_report(report: dict) -> str:
    comps = report["compressions"]
    lines = [
        "# 单日连续对话多次 4KB 压缩质量深度评测报告",
        "",
        f"- **测试时间**：{report['timestamp']}",
        f"- **模型**：`{report['model_name']}`（真实 `ug-agent-sessiond` release 守护进程）",
        f"- **总对话轮次**：{report['total_rounds']} 轮（早→中→下午→晚连续单线程，4 条演化主线 + 6 条早间固定备忘 + 50 轮低优先级日常问答）",
        f"- **总触发压缩次数**：**{len(comps)} 次**（`dead_summary_jobs = {report['dead_summary_jobs']}`）",
        "",
        "## 一、历次压缩质量总览表",
        "",
        "| 压缩序号 | 触发轮次 | 压缩方式 | 压缩前→后(正文) | 压缩率 | 耗时ms | 主线最新态留存 | 早间关键备忘留存(6项) | 低优先琐事淘汰率 | 旧值残留 | 复读/串台/编数 |",
        "| --- | --- | --- | --- | ---: | ---: | --- | --- | ---: | --- | --- |",
    ]
    for c in comps:
        q = c["quality"]
        mode_zh = {
            "model_first_pass": "模型一次通过",
            "model_retry_shrink": "重试升级通过",
            "budget_fallback_eviction": "⚠️滑动窗口兜底",
        }.get(c["mode"], c["mode"])
        stale_s = ",".join(q["stale_leaks"]) if q["stale_leaks"] else "0"
        defect_s = f"{len(q['duplicate_sentences'])}/{len(q['cross_topic_mixups'])}/{len(q['fabricated_numbers'])}"
        lines.append(
            f"| 第 {c['index']} 次 | {c['round_id']}({c['phase']}) | {mode_zh} | {c['before_bytes']}B→{c['after_body_bytes']}B | **{c['body_ratio_pct']}%** | {c['elapsed_ms']} | **{q['mainline_survived']}/{q['mainline_total']}** ({q['mainline_rate_pct']}%) | **{q['anchor_survived']}/{q['anchor_total']}** ({q['anchor_rate_pct']}%) | {q['low_priority_evicted']}/{q['low_priority_in_before']} ({q['low_priority_evict_rate_pct']}%) | {stale_s} | {defect_s} |"
        )
    lines.append("")

    # Final state quality
    fq = report["final_quality"]
    lines.extend([
        "## 二、全天结束时最终笔记质量（第 76 轮结束后）",
        "",
        f"- **最终笔记总字节**：{report['final_note_bytes']} B（累计压缩 {len(comps)} 次）",
        f"- **4 条演化主线最新状态留存**：**{fq['mainline_survived']}/{fq['mainline_total']}（{fq['mainline_rate_pct']}%）**",
        f"- **6 条早间固定关键备忘（从未重提）留存**：**{fq['anchor_survived']}/{fq['anchor_total']}（{fq['anchor_rate_pct']}%）**",
        f"- **旧值残留**：{fq['stale_leaks'] or '无'}",
        f"- **跨话题串台 / 复读**：{fq['cross_topic_mixups'] or '无'} / {len(fq['duplicate_sentences'])} 句",
        "",
    ])

    lines.append("## 三、历次压缩完整正文与缺失项明细")
    lines.append("")
    for c in comps:
        q = c["quality"]
        lines.extend([
            f"### 第 {c['index']} 次压缩（`{c['round_id']}` · {c['phase']} · 模式=`{c['mode']}` · {c['before_bytes']}B → {c['after_body_bytes']}B / {c['body_ratio_pct']}%）",
            f"- **模型调用次数**：{c['calls']} 次，耗时 {c['elapsed_ms']} ms，限定词拦截 {c['qualifier_rejects']} 次，预算拒收 {c['budget_rejects']} 次",
            f"- **主线缺失**：{', '.join(m['topic'] for m in q['mainline_missing']) or '无'}",
            f"- **早间备忘缺失**：{', '.join(m['topic'] for m in q['anchor_missing']) or '无'}",
            f"- **旧值残留**：{', '.join(q['stale_leaks']) or '无'}",
            f"- **复读句 / 串台 / 新增数字**：{len(q['duplicate_sentences'])} / {q['cross_topic_mixups'] or '无'} / {q['fabricated_numbers'] or '无'}",
            "",
            "```text",
            c["after_body_text"],
            "```",
            "",
        ])
    return "\n".join(lines) + "\n"


def run_eval(args):
    rounds = build_day_dialogue()
    fixture_path = ROOT / "evaluation" / "compress_quality_day.json"
    fixture_path.write_text(json.dumps({"rounds": rounds}, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    args.output_json.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="asm-compqual-") as tmp:
        work = Path(tmp)
        proxy_sock = work / "model-upstream.sock"
        proxy_ready = work / "model-ready.json"
        proxy_log = args.output_json.with_suffix(".proxy.log").open("wb")
        daemon_log_path = args.output_json.with_suffix(".daemon.log")
        tap_sock = work / "model-tap.sock"

        proxy_proc = subprocess.Popen(
            [
                sys.executable, str(ROOT / "scripts" / "model_proxy.py"),
                "--env-file", str(args.env_file),
                "--socket", str(proxy_sock),
                "--ready-file", str(proxy_ready),
                "--known-hosts", str(work / "known-hosts"),
                "--timeout", "90",
            ],
            stdout=proxy_log, stderr=proxy_log,
        )
        tap = None
        daemon_proc = None
        daemon_log = None
        try:
            until = time.monotonic() + 30
            while not proxy_ready.exists():
                if proxy_proc.poll() is not None or time.monotonic() > until:
                    raise RuntimeError("model_proxy_start_failed")
                time.sleep(0.2)
            model_info = json.loads(proxy_ready.read_text(encoding="utf-8"))
            print(f"[READY] model={model_info['model']}", flush=True)

            tap = UdsTapProxy(tap_sock, proxy_sock)
            tap.start()
            tap_model = dict(model_info, socket_path=str(tap_sock))

            cfg_path = work / "service.toml"
            cfg_path.write_text(service_config(work, tap_model).replace("workers = 2", "workers = 1"), encoding="utf-8")

            daemon_log = daemon_log_path.open("wb")
            daemon_proc = subprocess.Popen(
                [str(args.binary.resolve()), "--config", str(cfg_path)],
                stdout=daemon_log, stderr=daemon_log,
                env=dict(os.environ, RUST_LOG="info,agent_session_service=debug"),
            )
            until = time.monotonic() + 20
            while not (work / "master-agent.sock").exists():
                if daemon_proc.poll() is not None or time.monotonic() > until:
                    raise RuntimeError("daemon_start_failed")
                time.sleep(0.1)
            print("[READY] ug-agent-sessiond started", flush=True)

            live = Live(work, args.output_json)
            thread_id = "compress-quality-day"
            owner = "compress-quality-owner"

            prior_text = ""
            prior_comp = 0
            log_offset = 0
            compressions = []
            dead_summary_jobs = 0

            for idx, case in enumerate(rounds, 1):
                rid = case["id"]
                cidx = tap.snapshot_index()
                started = time.monotonic()
                write_turn(live, thread_id, owner, rid, case["messages"])
                jobs = settle_summary_and_memory(live, thread_id, owner, timeout=240.0)
                ctx, _ = live.call("master-agent", "/v1/context/public", {"thread_id": thread_id}, owner=owner)
                elapsed_ms = round((time.monotonic() - started) * 1000, 1)

                calls = tap.calls_since(cidx)
                log_offset, log_events = parse_daemon_logs_since(daemon_log_path, log_offset)
                comp_calls = [c for c in calls if c.get("task") == "note_compress"]

                fallback_used = False
                qual_rejects = 0
                budget_rejects = 0
                for ev in log_events:
                    f = ev.get("fields", ev)
                    if f.get("stage") == "note_compress" and f.get("status") == "budget_fallback_eviction":
                        fallback_used = True
                    if f.get("stage") == "maintenance" and f.get("kind") == "summary" and f.get("status") == "failed":
                        code = f.get("code", "")
                        if "note_unsupported_qualifier" in code:
                            qual_rejects += 1
                        elif "note_compression_budget" in code:
                            budget_rejects += 1

                summary = ctx["summary"]
                doc = summary["document"]
                text_after = summary["text"]
                comp_after = doc["compression_count"]

                if any(j["kind"] == "summary" and j["turn_id"] == rid and j["state"] == "dead" for j in jobs.get("recent", [])):
                    dead_summary_jobs += 1

                if comp_after > prior_comp:
                    after_body = "\n".join(item["text"] for item in doc["summaries"])
                    before_b = len(prior_text.encode("utf-8"))
                    after_b = len(after_body.encode("utf-8"))
                    ratio = round(after_b * 100.0 / max(before_b, 1), 1)
                    if fallback_used:
                        mode = "budget_fallback_eviction"
                    elif len(comp_calls) > 1:
                        mode = "model_retry_shrink"
                    else:
                        mode = "model_first_pass"
                    qual = score_compression(after_body, prior_text, idx)
                    compressions.append({
                        "index": comp_after,
                        "round_id": rid,
                        "round_num": idx,
                        "phase": case["phase"],
                        "mode": mode,
                        "before_bytes": before_b,
                        "after_body_bytes": after_b,
                        "body_ratio_pct": ratio,
                        "calls": len(comp_calls),
                        "elapsed_ms": round(sum(c.get("elapsed_ms", 0) for c in comp_calls), 1),
                        "qualifier_rejects": qual_rejects,
                        "budget_rejects": budget_rejects,
                        "quality": qual,
                        "after_body_text": after_body,
                    })
                    print(
                        f"  *** COMPRESS #{comp_after} at {rid} ({case['phase']}) mode={mode} "
                        f"{before_b}B->{after_b}B ({ratio}%) main={qual['mainline_survived']}/{qual['mainline_total']} "
                        f"anchor={qual['anchor_survived']}/{qual['anchor_total']} lp_evict={qual['low_priority_evict_rate_pct']}%",
                        flush=True,
                    )

                print(f"[{idx:02d}/{len(rounds)}] {rid} ({case['phase']}/{case['tier']}/{case['topic']}) note={len(text_after.encode('utf-8'))}B {elapsed_ms}ms", flush=True)
                prior_text = text_after
                prior_comp = comp_after

            final_qual = score_compression(prior_text, prior_text, len(rounds))
            report = {
                "timestamp": time.strftime("%Y-%m-%d %H:%M:%S"),
                "model_name": model_info["model"],
                "total_rounds": len(rounds),
                "dead_summary_jobs": dead_summary_jobs,
                "final_note_bytes": len(prior_text.encode("utf-8")),
                "final_note_text": prior_text,
                "final_quality": final_qual,
                "compressions": compressions,
            }
            args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            args.output_md.write_text(render_report(report), encoding="utf-8")
            print(f"[DONE] Wrote {args.output_md}", flush=True)
        finally:
            if daemon_proc:
                daemon_proc.send_signal(signal.SIGTERM)
                try:
                    daemon_proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    daemon_proc.kill(); daemon_proc.wait()
            if daemon_log:
                daemon_log.close()
            if tap:
                tap.stop()
            proxy_proc.terminate()
            try:
                proxy_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proxy_proc.kill(); proxy_proc.wait()
            proxy_log.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--env-file", type=Path, default=Path("/data/Lynne.Zhou/ha_agent/.env.local"))
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ug-agent-sessiond")
    p.add_argument("--output-json", type=Path, default=ROOT / "reports/compress-multigen-quality.json")
    p.add_argument("--output-md", type=Path, default=ROOT / "reports/compress-multigen-quality.md")
    run_eval(p.parse_args())
