# 与联合设计、Master、HA grounding 的集成关系

## 1. 责任边界

基线为 HomeAgent 联合设计第三节、联合规格 R7–R10 以及 HomeAgent 仓库中的 master-agent POC。本目录交付的是独立基础服务及验证材料，不修改HA turn runtime，不表示Master/UClaw已经切换到本服务。

```mermaid
flowchart LR
  UI[用户输入/展示] --> M[Master: 编排与唯一公共记账]
  M --> H[HA Sub-Agent]
  M --> U[UClaw Sub-Agent]
  M -->|公共消息/公共上下文| S[Session与Memory服务]
  H -->|私有轨迹/上下文/记忆| S
  U -->|私有轨迹/上下文/记忆| S
  S --> DB[(SQLite)]
  S --> Q[端侧Qwen3.5-4B]
  H --> G[HA grounding与授权执行]
```

Master决定委派、澄清、工具执行与最终回复；服务只保存会话、提取维护记忆并召回。当前Master POC自带的SQLite/记忆模块不应与本服务双写作为两份权威状态；Provider迁移需单独完成合同测试和切换。

## 2. 需求与当前实现对照

| 基线事项 | 本服务状态 | 集成时需明确 |
|---|---|---|
| R7 独立服务、Provider解耦 | 独立二进制、UDS API、SQLite生命周期 | HA/UClaw Provider调用改造尚未包含 |
| R8 公共＋agent私有视角 | owner/home硬隔离；公共跨agent读；私有socket绑定 | UClaw第一阶段摘要桥接仍由Master负责 |
| R9 一轮一次公共记账 | 由唯一`public_writer=true` Agent承担公共写者；示例`ha_agent`，消息幂等；澄清和final | AI NAS单机UClaw作为公共写者与此固定身份有差异，需顶层入口接入约定 |
| R10 通信协议演进与授权独立 | 记忆不授权，不改变SubAgentPort | AG-UI/A2A-Lite协议不由本服务实现 |
| 早期“主要存储服务” | 扩展为提取、证据审核、笔记、Dream、召回和遗忘全周期 | 不能继续按纯存储时延估算异步维护 |
| thread列表、UI blocks、重生成 | 未提供完整UI会话管理接口 | 本服务的messages/删除不是全部UI历史合同 |
| verified/unverified/device身份空间 | 仅verified user受理，其他拒绝 | 未实现设备公共空间或未验证访客共享记忆 |
| home共享记忆 | 同owner/home下公共 | 不跨用户合并家庭成员事实 |
| SQLite单写多读池设想 | 单Connection＋mutex＋spawn_blocking，WAL | max_connections控制网络连接，不是数据库读连接池 |
| 记忆跨thread | 公共owner/home，私有owner/home/agent | thread只用于来源与召回上下文 |
| 日常笔记4KB | 4096压缩触发、4297返回硬限 | 严格4096调用方需预留空间或另行变更合同 |
| 2s召回 | 短选择输出、确定性检索、超时回退 | 默认私有总预算2000ms，见性能文档 |

这些差异是当前代码事实，不以文档文字声称已经完成上游全部设计。

## 3. 公共记忆如何帮助HA grounding

以“打开宝宝房的灯”为例：

1. Master以可信owner/home身份查询公共记忆，返回 `device_aliases:[{"alias":"宝宝房","map":"次卧"}]`，并保留category revision。
2. NLU仍可得到room=宝宝房。HA在拥有该域的normalization/grounding模块使用该映射，将名称候选归一到次卧，同时保留用户原词与映射来源。
3. HA用当前owner的真实catalog验证次卧与灯具：不存在则失败/澄清，多候选按已有typed clarification流程处理。
4. 当前thread的InteractionBinding、权限、执行合同、必要确认继续校验，最后由现有Domain Compilation与Dispatch执行。

映射不提供设备可信ID、argv、授权或最终binding。不能把用户记忆直接当成执行参数；不能在gateway中新增另一条业务turn路径。真实接入应遵循HA原有 `RuntimeBuilder → RuntimeHandle → TurnRunner`。

| 公共类别 | 可供HA使用的线索 | 仍须检查 |
|---|---|---|
| device_aliases | 房间或设备昵称到规范名称 | 名称是否仍有效、是否唯一、是否跨主体 |
| clarification_defaults | 指令的楼层等默认澄清值 | 当前query是否明确覆盖默认；真实catalog是否匹配 |
| media_preferences | 推荐喜欢/不喜欢条件 | 仅推荐偏好，不替用户选择越权资源 |
| volume_preference | 默认音量候选 | 用户当前明确值、域取值范围和策略 |
| locale_preference | 回复语言 | HA locale合同与支持语言 |
| reply_preferences | 回复风格 | 不改变工具事实与执行结果 |

公共召回无模型调用，适合grounding前快速读取。对“卧室里多个灯”的歧义，别名和默认项只有在实际消除歧义时有用；没有匹配不能猜设备。清空、更正后revision变化，Provider缓存必须失效；本服务不实现HA侧缓存。

## 4. 推荐Provider调用顺序

- 顶层入口收到输入：master socket写user，允许异步快速记忆提取；并读取公共上下文/公共记忆构建当前任务。
- 被委派agent：通过自身socket读取最近私有轮次；需要历史时调用private/search，需要持久事实时调用private/recall。按需调用，避免每句问候都调用两个模型。
- 工具链：私有user/assistant/tool顺序记录；最终assistant设final。子任务回复不重复写公共表。
- Master最终统一回复：公共final落盘，触发独立summary任务；之后的查询可看到summary_pending并结合近两轮原话。

写入与提取是最终一致性，立即召回不保证已包含刚写入偏好。当前轮明确指令应继续随任务传递，不能等待后台记忆代替当前请求参数。后台完成状态用于验证和运维，不阻塞常规前台回复。

## 5. 可评审的后续集成验收

同一完整turn跨Master/HA/UClaw不重复公共消息；一个agent不能读另一agent私有轨迹；owner和home均不能串读；别名更正、失效、同名设备、跨楼层歧义仍走现有grounding规则；无模型/超时/服务重启可解释降级；线程删除和用户注销不会被旧作业复活。此处是接入验收清单，不是本次已经完成的HA现场验证。

## Agent 角色与扩展

`[[agents]]` 描述可信 UDS 入口，不是模型或 API 路由。当前部署合同要求恰好一个非 admin 条目设置 `public_writer = true`；公共写者拥有公共对话投影、日常笔记、公共六类记忆和 summary 任务。其余 Agent 自动使用各自的 `owner/home/agent` 私有消息与 memory 分区。

```toml
[[agents]]
agent_id = "ha_agent"
socket_path = "/run/agent-session/ha_agent.sock"
allowed_uids = [1000]
public_writer = true

[[agents]]
agent_id = "master-agent"
socket_path = "/run/agent-session/master.sock"
allowed_uids = [1001]
public_writer = false

[[agents]]
agent_id = "uclaw"
socket_path = "/run/agent-session/uclaw.sock"
allowed_uids = [1002]
public_writer = false
```

`ha_agent`、`master-agent` 和 `uclaw` 是三个独立 Agent，不能把 `ha_agent` 当作 `master-agent` 的别名。新增 Agent 只需增加独立 socket 和 UID 白名单，默认作为私有 Agent；业务代码不包含该 Agent 名称。公共写者必须唯一，公共读取从 `public_messages`、公共记忆表和 summary 表进行，不依赖当前写者名称。如需在生产中更换公共写者，应先在维护窗口清空其 pending/running 队列；已有公共投影和派生记忆无需按 Agent 搬迁。
