# 独立构建、启动与调用手册

## 1. 环境与范围

Linux、Rust工具链（本次验证1.96.0）、Python3、curl。Cargo依赖受Cargo.lock锁定，首次下载需可达依赖仓库。评测脚本使用Python标准库；NAS测试代理还需要本机ssh和NAS既有模型服务。

运行目录必须归当前UID所有且0700。不要将服务数据库直接设在共享临时目录根部。本地演示只在私有临时目录创建socket/SQLite；不安装NAS unit、不修改既有HA服务。生产同机访问模型可使用 [service.example.toml](../config/service.example.toml)，须按设备实际合同设置模型socket、可信agent UID与运行路径。

## 2. 独立构建

以下命令均在独立 agent-session-service 项目根目录执行。

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo test --locked --all-features -- --test-threads=4
python3 -m unittest discover -s scripts -p 'test_*.py'
cargo fmt --all -- --check
cargo clippy --locked --all-features --all-targets -- -D warnings
cargo build --release --locked
```

本项目独立构建，不加入 HomeAgent workspace。下文命令均在含 Cargo.toml 的独立服务根目录执行，不依赖个人绝对路径。提示词和默认策略在编译时嵌入，修改后须重新编译。

## 3. 连接现有端侧模型

本机测试借助 [model_proxy.py](../scripts/model_proxy.py) 读取仓库已忽略的.env.local，通过SSH调用NAS现有模型并暴露一个本地UDS。它仅是开发评测桥，不是生产部署方案。凭据不写入命令、不打印.env.local、不复制到文档目录。

每个新终端先进入 独立服务根目录（不要进入 docs/），再执行以下初始化。构建产物放在当前目录的`target/`；运行文件使用系统临时目录下按当前UID区分的短目录，避免UDS路径过长。各终端应使用同一用户与相同的TMPDIR设置；需要自定义时，统一调整SESSION_RUNTIME。

```sh
export CARGO_TARGET_DIR="$PWD/target"
export SESSION_RUNTIME="${TMPDIR:-/tmp}/session-dev-$(id -u)"
umask 077
mkdir -p "$SESSION_RUNTIME"
```

终端 A 前台启动代理。先将 `HA_ENV_FILE` 环境变量设为自己的 NAS 配置文件路径（只填写路径，不把凭据写进命令）；该文件需限制为0600。服务目录与 HomeAgent 仓库的相对位置没有约束。

```sh
umask 077
python3 scripts/model_proxy.py \
  --env-file "${HA_ENV_FILE:?set path to local NAS env file}" \
  --socket "$SESSION_RUNTIME/model.sock" \
  --ready-file "$SESSION_RUNTIME/model.json" \
  --known-hosts "$SESSION_RUNTIME/known-hosts" \
  --timeout 120
```

保留脚本执行位，代理的SSH_ASKPASS会用到自身。等待ready文件生成；失败先看稳定错误，不直接输出凭据。此ready JSON是本地模型路由配置，不是模型权重。代理120秒是传输外层上限，不覆盖召回请求自身2秒左右的deadline。

如果服务与模型就在同一NAS，直接按example配置真实UDS及model/app_id；SESSION_MODEL_OPENID由受控环境提供。无需代理，不需要为了每次HTTP调用另开SSH登录。

## 4. 生成开发配置并启动

终端B先执行上一节初始化，再生成配置并启动。service子目录必须尚不存在，脚本拒绝覆盖已有数据：

```sh
python3 scripts/configure_poc.py \
  --directory "$SESSION_RUNTIME/service" \
  --model-ready "$SESSION_RUNTIME/model.json"

"$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --config "$SESSION_RUNTIME/service/service.toml"
```

此配置development_mode=true，将master-agent/uclaw/third三个socket绑定当前UID，只用于隔离的本地合成数据演示。真实多agent部署必须用受信任、隔离的服务身份及socket权限，不对不受信任客户端开放。

终端C同样先执行上一节初始化，再检查：

```sh
curl --fail-with-body --unix-socket "$SESSION_RUNTIME/service/master-agent.sock" \
  http://localhost/healthz
curl --fail-with-body --unix-socket "$SESSION_RUNTIME/service/master-agent.sock" \
  http://localhost/readyz
```

readyz返回model_transport_ready=true且model_inference_checked=false，仅代表可连接。

## 5. 写一轮公共对话并查看维护结果

以下使用**仅限本地演示的合成身份**，不可作为生产HA `/run` 的身份样例。定义简短调用函数：

```sh
session_post() {
  curl --fail-with-body --silent --show-error \
    --unix-socket "$SESSION_RUNTIME/service/$1.sock" \
    -H 'Content-Type: application/json' \
    -H 'x-openid: synthetic-poc-owner' \
    -H 'x-home-id: synthetic-poc-home' \
    -H 'x-subject-kind: user' \
    -H 'x-speaker-verification: verified' \
    --data-binary "$3" "http://localhost$2"
}

session_post master-agent /v1/messages \
  '{"thread_id":"demo","message":{"message_id":"p1u","turn_id":"p1","ordinal":0,"role":"user","content":"宝宝房就是次卧。","final_message":false}}'
session_post master-agent /v1/messages \
  '{"thread_id":"demo","message":{"message_id":"p1a","turn_id":"p1","ordinal":1,"role":"assistant","content":"好的，已了解这个房间称呼。","final_message":true}}'

session_post master-agent /v1/maintenance/status '{"thread_id":"demo"}'
session_post master-agent /v1/context/public '{"thread_id":"demo"}'
session_post master-agent /v1/memory/public/state '{"thread_id":"demo"}'
session_post uclaw /v1/memory/public/recall \
  '{"thread_id":"another-thread","query":"打开宝宝房灯"}'
```

等待counts.pending/running为0且dead为0再检查提取；这不是固定耗时承诺。预期别名类别出现宝宝房→次卧，且uclaw在同owner/home可读。笔记是否产生内容取决于实体价值判断，不应把每条设备命令写成笔记。

## 6. 私有工具链、跨thread记忆和历史查询

```sh
session_post uclaw /v1/messages \
  '{"thread_id":"work","message":{"message_id":"u1","turn_id":"w1","ordinal":0,"role":"user","content":"请记住，我的自行车购买凭证保存在蓝色文件袋。","final_message":false}}'
session_post uclaw /v1/messages \
  '{"thread_id":"work","message":{"message_id":"u2","turn_id":"w1","ordinal":1,"role":"tool","content":"资料登记完成。","final_message":false}}'
session_post uclaw /v1/messages \
  '{"thread_id":"work","message":{"message_id":"u3","turn_id":"w1","ordinal":2,"role":"assistant","content":"已记录凭证位置。","final_message":true}}'

session_post uclaw /v1/maintenance/status '{"thread_id":"work"}'
session_post uclaw /v1/context/private/recent '{"thread_id":"work","turn_count":2}'
session_post uclaw /v1/memory/private/state '{"thread_id":"work"}'
session_post uclaw /v1/memory/private/recall \
  '{"thread_id":"new-work","query":"自行车购买凭证放在哪？"}'
session_post uclaw /v1/context/private/search \
  '{"thread_id":"work","query":"今天说的自行车购买凭证在哪里？","max_turns":10,"max_bytes":4096}'
```

private/recent和search返回完整轮次，包含tool；private/recall可以跨thread，private/search不跨thread。使用third socket或另一owner时应看不到uclaw私有内容。

API不允许指定历史写入时间。要验证“上周”“上月5号”，使用 [TESTING.md](TESTING.md) 的日历评测：只在可丢弃合成SQL中写入历史时间，不改系统时钟、不修改生产数据库。

## 7. 停止与故障诊断

终端B按Ctrl-C等待服务关闭；终端A按Ctrl-C退出代理。只清理自己创建且确认不再使用的SESSION_RUNTIME下的临时文件；不用广域pkill，也不触碰生产service。

| 现象 | 检查 |
|---|---|
| database_directory_must_be_private | 数据目录owner与0700权限 |
| socket_path_exists | 是否已有自己的实例或遗留socket；先确认owner再处理 |
| agent_uid_overlap | 多agent同UID仅在本地development_mode允许 |
| forbidden / 连接中止 | peer UID、headers、socket身份 |
| readyz失败 | 模型UDS、代理存活、SQLite；ready并不保证推理质量 |
| memory暂未变化 | maintenance/status；写入不是同步提取 |
| dead任务 | 稳定错误、源轮次和版本；查看补偿与review状态；review经admin接口人工处置 |
| degraded召回 | 检查reason与实际耗时，区分语义无命中与模型故障 |

运行日志、报告、SQLite、ready配置均不纳入提交。运行评测会启动并关闭自己的临时守护进程，不能把评测脚本指向生产数据库。

## 8. 分区失败与人工维护

维护任务达到普通重试上限后进入独立 dead 队列。正常任务排空后补偿一次，仍失败进入持久 review 通知；普通 retry 不再绕开人工决定。给运维进程配置独立 `admin=true` socket 与专用 allowed_uids，按 [API.md](API.md#人工维护接口独立-admin-socket) 拉取通知、检查原消息、提交决定。对每个已接入 owner/home/agent 轮询，成功 resolve 才确认通知。

建议监测 pending 最长等待时间、dead补偿次数、review未处理数、最早未确认通知时间、队列容量错误和前台降级率。review累积会占用有界容量，必须有人工作业台消费；服务不会静默抛弃这些消息。完整状态机见 [MAINTENANCE_RELIABILITY.md](MAINTENANCE_RELIABILITY.md)。
