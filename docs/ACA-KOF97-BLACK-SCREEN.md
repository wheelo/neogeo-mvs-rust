# 附记：ACA 版 KOF '97「进不了游戏、一直黑屏」的根因与排查记录

> **English version: [`ACA-KOF97-BLACK-SCREEN.en.md`](ACA-KOF97-BLACK-SCREEN.en.md)**
>
> 这份文档记录的是**另一条技术路线**（把 Switch 上的 ACA NEOGEO 移植到 macOS，代码在
> `games/kof/`），不是本仓库的 Rust 板子。放在这里，是因为它解释了「为什么还要从零写一台板子」，
> 也是一份可复用的**黑屏排查方法论**。所有结论都有日志/寄存器证据。

## 1. 结论先说（一句话）

**不是渲染坏了，也不是卡死：ACA 前端在按「+」进入游戏时会做一次在线登录，并把画面淡出到黑；
离线环境下登录必然失败，淡出就停在黑色不再恢复。** 所以玩家看到的是一块纯黑窗口。

## 2. 复现与观测方法（关键）

三条经验，缺一条就会误判：

1. **不要用 `TOTK_PRESENT_SKIP=1` 测 '97**。该模式下宿主 `mtl_present_wait` 是无超时
   `pthread_cond_wait`，主机线程会在 `nvnQueueFinish` 上锁死 —— 看起来像「只画一帧 SNK logo 就停住」，
   实际是宿主造成的。要用 `TOTK_ASSUME_FOCUS=1 TOTK_WINDOW_FLOATING=1` 真实上屏。
2. **判「黑」要抓窗口（`wshot`），不是游戏 drawable（`shot`）**。`shot` 取的是游戏自己的颜色目标，
   绕过了前端的淡出合成，会看起来完全正常。
3. **判「真卡住」看 `threads` dump**：`nsvc` 不增长 + `last_svc` 指名卡在哪个系统调用。

## 3. 证据链

### 3.1 窗口亮度：最大通道值 3/255

按「+」（键码 **24**，`=` 或小键盘 `+`；顺带纠正：`runtime/input.c` 注释里「Return=36 是 Plus」是错的，
Return 没有任何映射）之后，抓窗口像素统计：

```
第 13 秒，窗口 1962×1384：max channel = 3 / 255
```

把这张图做线性拉伸后能读出菜单：`RANKING MODE` / `HI SCORE MODE` / `CLEAR MODE` /
`2 PLAYER HI SCORE MODE` / `2 COIN 1 CREDIT` —— **UI 是画出来的，只是亮度≈0**。

### 3.2 登录流程（guest 自己的字符串）

`main` 模块里能找到这些字符串，且日志里按顺序出现：

```
Initializing socket.
[totk-ipc] opened service bsd:u          ← 打开 socket 服务
Connecting to the network...
Network is ready.
Game Server Login
Logging in to Game Server...
LOGIN INFO GameServerId:0x2e8ba600 AccessKey:21e82136
Network Service Account ID: 0000000100000001
Login failed.
End.
Finalizing socket.
```

对照 KOF '98：**完全没有这一段**（98 不进游戏时不做联网登录），所以 98 能正常进游戏。

### 3.3 网络不可用时的另一条死路

把网络结果答成「不可用」时，guest 打印：

```
net init failed...
Leaving application...      ← 主循环结束，画面冻结
```

也就是说这条 build 只有两条路：**登录（需要服务器）** 或 **退出**。没有「离线继续」。

## 4. 排查中补掉的真实缺口（宿主侧）

三个符号**之前根本没有绑定**。未绑定的 HLE 符号不会报错，而是静默回落到 SDK 自己的实现 ——
它会去连一个我们没提供的服务，于是失败得莫名其妙：

| 符号 | 症状 |
|---|---|
| `nn::nifm::HandleNetworkRequestResult` | 旧桩把名字写成了 `...ErrorResult`，于是真正的那个走了 SDK |
| `nn::nifm::SetLocalNetworkMode` | 未实现 |
| `nn::account::IsNetworkServiceAccountAvailable` | 未实现（`GetNetworkServiceAccountId` 由它决定成败） |

补上后，配合两个开关：

```sh
TOTK_NET_AVAILABLE=1     # 网络答「已连接」（SubmitNetworkRequestAndWait / HandleNetworkRequestResult → 0）
TOTK_ACCOUNT_ON=1        # 网络账号答「存在」+ 固定本地 ID 0000000100000001
```

`Leaving application` 消失，流程干净地走到 `Login failed. / End.` —— 但登录仍然失败，淡出仍在黑色。

## 5. 两次失败尝试（留给下一个人，不要重踩）

登录链最后一步是 `nn::account::EnsureNetworkServiceAccountIdTokenCacheAsync(AsyncContext*, UserHandle const&)`。

| 尝试 | 结果 |
|---|---|
| 直接返回 0，不动 `AsyncContext` | guest **data abort**：`esr=0x92000006`（translation fault）、`pc=sdk+0xbd9a8` |
| 往上下文填 `{u32 revent, u32 wevent}` 一对事件句柄并置位 | 同样崩；寄存器里能看到句柄值，说明布局不是这个 |

**4.5.0 SDK 的 `nn::account::AsyncContext` 布局未知**。两次都已回退，现状保留诚实的「不可用」。

## 6. 下一步（两条路）

1. **guest 侧跳过登录**（成本最低）：在 `main` 里定位 "Game Server Login" 那段的分支，让它在离线时
   直接走「开始游戏」。需要 ARM64 反汇编 + 改写（项目已有 d2r rewriter 与 patch 机制）。
2. **把网络栈真做出来**：`bsd` socket + TLS + 账号 `AsyncContext`，再给一个假的 game-server 应答。
   工作量大，且要维护协议。

## 7. 顺带确认：97 的显示链路是好的

同一局里用 `shot`（游戏 drawable）能看到 ACA 菜单、SNK logo、模式选择；音频从
`rms 0.0000` 变成 `rms 0.0214 peak 0.2423`。所以「黑」是**前端淡出 + 登录失败**，不是渲染层。

## 8. 对照：Rust 板子（本仓库）为什么没有这个问题

Rust 板子是**从 BIOS 开始重新跑一台 MVS**，不经过任何 ACA 前端，因此没有登录、没有淡出、
没有 applet 生命周期。KOF '97 在这里是 BIOS → attract → 投币 + Start → `MODE SELECT`。

这也是两条路线的分工：**路线 A 追求「尽快可玩」，路线 B 追求「可读、可验证」**。附记写在这里，
是为了让后来者知道：遇到「黑屏」先分清是**链路**、**淡出**、还是**确实没画**。
