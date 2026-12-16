# ballance-runtime 架构与执行流程

`ballance-core` 内置常开纯 Rust `ballance-runtime`（默认不编译 `virtools-runtime`），全仓仅保留 `virtools` 这一个可选后端 Cargo feature 供需要原版行为图执行器时启用。`ballance-player` 与 `ballance-tas` 传入 `--features virtools` 后同时编入两种后端（`ballance-tas` / `ballance-tas-studio` 可用 `--ballance-runtime` 参数显式切换回原生关卡包）。[Core 依赖](../ballance-core/Cargo.toml) · [后端选择](../ballance-core/src/simulation/backend.rs)

两个后端共用 `ballance-host` 的场景对象、帧输入和物理接口，各自持有运行状态。Virtools 的 `Session` 解释零售版行为图。原生的 `ballance_runtime::Runtime` 直接调用 Rust 实现的关卡流程、玩家控制和机关。复制原生模拟时，进行中的变球、待投递的消息、计分时钟和机关进度会随实例一起复制。 [宿主接口](../ballance-core/host/src/host.rs) · [原版执行器](../virtools-runtime/src/session.rs) · [原生执行器](../ballance-runtime/src/runtime/mod.rs)

## 关卡包与加载

`Level_01.pack` 至 `Level_13.pack` 分别保存一张地图的对象、网格、扇区摆放、重生点、惯量和碰撞表面。每张地图还保存排序后的机关摆放表、每行对应的模板实例、各扇区的机关启停顺序、最终对象组、起终点和检查点矩阵。每个地图包都用 SHA-256 指向同目录的 `shared.pack`。共享包保存球、机关和菜单使用的模板、材质、曲线、对象绑定及玩法参数。例如，检查点定义记录中心、检测半径和火焰对象，球靠近后何时点火、何时计入检查点由 Rust 决定。Player 启动选关前先用独立的菜单场景包。 [包格式与导出](../assets/runtime/README.md) · [只读场景定义](../ballance-runtime/src/scene.rs)

`ballance-transfer` 在导出时读取原版 NMO/CMO，从源图和表格提取具体的玩法配置。Core 启动原生后端时直接读取这些包，注册共享资源，再实例化入口场景 `base`。模板可在一个扇区内复制多次，每份实例独立持有活动状态和对象引用，共享几何、曲线和其他只读定义。 [离线转换器](../tools/transfer/src/compiler/) · [资源加载](../ballance-core/src/resources/native.rs) · [场景实例](../ballance-runtime/src/runtime/instance.rs)

原版的三个主场景在导出时分别绑定到 Rust 实现。`base` 负责启动和切换游戏阶段，`Levelinit` 组装地图，`Gameplay` 处理球、计分、教程和扇区。导出器把它们实际读写的参数绑定到存储位置，删去源图中间节点的临时值。关卡包中记录的是对象引用、玩法配置和状态初值，运行时按对应的 Rust 函数推进一帧。 [状态值导出](../tools/transfer/src/level_values.rs) · [关卡逻辑](../ballance-runtime/src/level/mod.rs)

19 个机关模板也在导出时解析输入和输出。每个实例保留自己的值，关节、力和粒子属性直接引用相应位置。粒子未连接的属性会使用发射器默认值。模板仍保留原始编号和复制顺序，避免改变同帧物理注册的先后次序。

### 关卡状态和表格

[NativeWorld](../ballance-runtime/src/world.rs) 持有一份 [GameState](../ballance-runtime/src/game/state.rs)。每个实例有自己的关卡进度、本局状态和扩展机关状态。快照把进度按值保存一次。新建分支时，参数图重新绑定到新实例的进度。原地读档时，参数图保留绑定，进度恢复为存档中的值。

[LevelProgress](../ballance-core/host/src/scene/progress.rs) 保存当前球、重生矩阵、扇区和分数。过检查点时，一次更新同时记下重生矩阵、待停用扇区和目的扇区。扇区控制器先停用旧机关，等它们复位后再启用下一批。[LevelRun](../ballance-runtime/src/level/run.rs) 保存本局的机关绑定、已领取的水晶、计分时钟和结算阶段。存档分支共享只读的摆放数据，领取记录在写入时分离。

加载场景时，[绑定代码](../ballance-runtime/src/game/state.rs) 按列名读取初值。整数和对象列直接指向进度字段，矩阵、布尔值和时间参数保留原来的参数编号。脚本和模组通过 `cell_value`、`set_cell` 或参数别名访问同一份状态。重新绑定不会覆盖已有进度。`update_level` 在闭包返回时只合并该次调用实际改过的字段。外层改生命、内层改分数时，两项都保留。同一字段发生冲突时，最后提交的改动生效。浮点数按位判断变化，保留正负零。

| 兼容表（第 0 行） | 指向游戏状态的列 |
| --- | --- |
| `CurrentLevel` | `Level ID`、`ActiveBall`、`Ball_Pos_Frame`、`CurrentResetpoint`、`Activation Phase?`、`Points` |
| `IngameParameter` | `Activetrafo`、`Activate Sector`、`Deactivate Sector`、`Tutorial activ?`、`RollSound activate?` |
| `Energy` | `Points`、`Lifes`、`StartPoints`、`StartLifes`、`Timefactor`、`LifeBonus` |

`level_progress()` 返回当前进度的副本，`score_timer()` 返回用于扣分的时钟读数。[菜单设置](../ballance-runtime/src/game/settings.rs) 由菜单表保存，`game_settings()` 按调用时的值生成快照。

### 编译后的关卡入口

导出器按原版的扇区排序和跨模板游标计算每个摆放点使用的实例。相同扇区内的等键排序也会改变实例绑定。以第一关为例，6 个箱子摆放点复用 3 个箱子实例。导出时从所有组中剔除标记和对应的网格，包括第三关 `Phys_Floors` 中的 `P_Modul_18_04`。最终地板组的顺序决定碰撞体的注册顺序。[地图编译](../tools/transfer/src/compiler/map_load.rs) · [地板注册](../ballance-runtime/src/level/terrain.rs)

导出器将 `PH_Groups` 和 `DepthTestGroups` 编译成 [FixtureProgram](../ballance-runtime/src/level/placement.rs)，分别指定每种机关如何启停、各扇区按什么顺序执行、哪些对象参加深度检测。`FixtureId` 从零开始，先排普通摆放，再排实际存在的起点和终点，最后按经过顺序排列检查点。加载时把每处摆放绑定到模型和控制器，并按摆放顺序分配 `FixtureId`。同一个模型可以跨扇区复用，每处摆放独立记录领取状态。原版每帧只检查一处同模型的摆放，原生加载时预先算出对应的等待帧数。[水晶收集](../ballance-runtime/src/mechanism/point.rs) 在等待结束时写入领取记录。[音乐控制器](../ballance-runtime/src/music.rs) 读取已绑定的终点实体和玩家球的位置节点。重开清空领取记录。原生运行时不再生成 `PH`、`Checkpoints`、`ResetPoints` 的数据行。旧版自定义地图沿用同一套编译规则。[启停实现](../ballance-runtime/src/level/sectors.rs)

包中为空出的源文件槽保留编号。运行时只分配这些编号，在对应的帧末按原顺序回收，后续激活和复制仍使用相同的 CK ID。加载清单由 Rust 直接传递。实际机关的物理初始化、稳定等待和扇区激活仍按录制的每帧时长推进。真实对象在重开、退出或脚本请求销毁时仍会触发清理回调。[编号分配](../ballance-core/host/src/scene/object_ids.rs) · [加载阶段](../ballance-runtime/src/level/setup.rs)

无界面 TAS 省去菜单背景实例，保留它对编号和随机序列的影响。关卡装配完成后只统计一次当前音效数，每个音效占一个加载帧，无需播放或逐帧采样。跳过片头时前 11 关各 51 帧，最后两关各 53 帧。保留片头时第一关只剩 50 个音效，两个加载回调均提前一帧。GUI 继续执行菜单、设备和音效逻辑。跳过片头时第一关的 `OnPostLoadLevel`、`OnStartLevel` 和 `OnCounterActive` 分别出现在 SR01 的输入 101、102、935。[回归测试](../ballance-tas/tests/native_checkpoint.rs)

### 机关和扩展

[内置机关](../ballance-runtime/src/mechanism/active.rs) 负责自己的激活、休眠、推进和资源释放。场景实例统一转发到 `DispatchTarget::Mechanism`。例如生命球的控制器可以休眠，动画仍按帧执行。机关发出的 `MechanismEvent.source` 标识地图上的摆放点，即使复用了同一个模型，水晶碎片仍保留最初碰撞的来源。

自定义地图可以用 `MapRule` 精确匹配某处摆放。需要计时或记住上一次触发时，可以向资源包注册 [Rust 机关](../ballance-runtime/src/game/extensions.rs)。每个注册项独立保存激活标记和定长的 `i64` 状态。回调可读本帧的进度副本、球位置和事件，并通过 `GameplayAction` 请求操作。内置关卡没有注册项时直接跳过。详见[注册示例和确定性约束](core-api.md#原生地图规则)。

## Rust 实现的位置

`game` 管理启动、主菜单和关卡切换。`level` 负责游玩、计分和扇区状态。`mechanism` 检测触发条件，`runtime` 按固定顺序执行这些状态机，提交事件并调用物理宿主。

载入关卡包时，`Gameplay::bind` 为每个控制器确定一个 `DispatchTarget`，激活与逐帧执行共用这份映射。缺失或冲突的绑定在载入时报告。实例化时，`Routes` 绑定游戏流程、关卡、声音和球的接收者，以及跨场景使用的控制器。无界面模式按功能关闭天空、阴影、生命球动画和声音。每个地图机关仍持有自己的实例参数和目标，可以多次摆放。[场景绑定](../ballance-runtime/src/scene.rs) · [事件与跨场景控制器](../ballance-runtime/src/runtime/events.rs) · [实例状态](../ballance-runtime/src/runtime/instance.rs)

重开和退出所需的停用顺序保存在 `FlowState`，随检查点一起恢复。导入原版资源时，旧 `Logic_Scripts` 表每行的参数曾占用对象编号。运行时只预留相应编号，表中不再创建这些行和参数对象。改变编号会影响同优先级对象的执行顺序，例如 HS10 的两个 `P_Modul_41` 机关会在输入 136 出现不同的角速度。[编号保留](../ballance-runtime/src/runtime/actions.rs) · [全场回归](../ballance-tas/src/world_reference/tests.rs)

| 修改内容 | 入口 |
| --- | --- |
| 自定义地图规则、触发条件、球控和生命奖励 | [规则类型](../ballance-runtime/src/game/rules.rs) · [注册与示例](core-api.md#原生地图规则) |
| 启动、切换菜单、暂停、重开、进入下一关与结算 | [启动](../ballance-runtime/src/game/startup.rs) · [游戏流程](../ballance-runtime/src/game/flow.rs) |
| 放置赛道、机关、检查点和重生点 | [关卡组装](../ballance-runtime/src/level/setup.rs) · [地图摆放](../ballance-runtime/src/level/placement.rs) · [赛道物理](../ballance-runtime/src/level/terrain.rs) |
| 生成、变球、掉落、重生和方向输入 | [球的生命周期](../ballance-runtime/src/level/ingame.rs) · [方向控制](../ballance-runtime/src/player.rs) · [跟随相机](../ballance-runtime/src/level/camera.rs) |
| 计分、生命显示、教程、扇区与关卡事件 | [计分规则](../ballance-runtime/src/level/energy.rs) · [记分板](../ballance-runtime/src/level/scoreboard.rs) · [教程](../ballance-runtime/src/level/tutorial.rs) · [扇区](../ballance-runtime/src/level/sectors.rs) · [事件](../ballance-runtime/src/level/events.rs) |
| 检查点、起点火焰、运动机关、拾取物与终点 | [机关](../ballance-runtime/src/mechanism/) |
| 碎球、闪电、投影、音乐和撞击声 | [球的效果](../ballance-runtime/src/ball/) · [音乐](../ballance-runtime/src/music.rs) · [音效](../ballance-runtime/src/sound.rs) |
| 片头、菜单背景、设置及排行榜 | [片头](../ballance-runtime/src/opening.rs) · [菜单背景](../ballance-runtime/src/menu_background.rs) · [菜单](../ballance-runtime/src/menu/) |

## 一帧如何执行

[CompatibilityOrder](../ballance-runtime/src/runtime/order.rs) 保存待处理的激活请求、有序的活动对象列表、菜单背景与 HUD 预留的编号，以及按批次回收的对象和表格单元。这个模块也计算音效加载帧数和复用水晶的查询延迟。`InstanceId`、`ControllerId` 和 `EntityId` 分别用于选择执行实例、调用控制器和定位场景对象。Rust 句柄用于定位对象，可复用的 CK 编号决定激活请求落在哪个槽。原版从低到高扫描槽位，同一对象的请求累计为零时也会加入列表。接着应用脚本启停和重置。只要有新对象加入，就按原版的优先级算法重新排序。只删除对象时保留其余对象的相对顺序。同优先级的对象可能在重排时交换位置，从而改变物理注册次序。[原版槽位规则](../ballance-core/host/src/activation.rs) · [优先级排序](../ballance-core/host/src/scene/order.rs)

[ExecutionPlan](../ballance-runtime/src/runtime/tick.rs) 根据活动对象和脚本顺序生成调用列表。相邻且由同一实例执行的关卡系统可以共用一次参数绑定。遇到插入的机关或多个对象共用的控制器就分开执行。调度器独立保存等待信号的对象和休眠的起止帧。只有唤醒或收到启停请求时才补齐倒计时。存档只保存决定执行顺序的数据。新实例在第一次步进时生成调用列表。原地恢复可以沿用本实例的列表，前提是场景布局标识、活动根集合、跳过执行的根集合、有序对象和资源键表全部匹配。通过写时复制的共享对象身份检查分支差异，两个分支即使恰好修改了相同次数也不会误用对方的列表。资源键直接借用已绑定的字符串。每帧都调用 `discard_execution_plan()` 也应得到相同的回放。

1. 清空上一帧的机关事件，再初始化新场景。GUI 更新键鼠缓存和媒体时钟，无界面 TAS 直接读取 `FrameInput`。两条路径都执行宿主帧前回调。
2. 应用上一帧的启停请求，按场景顺序推进控制器。方向键按下时按相机朝向安装持续力，松开时移除。机关按自己的阈值与采样间隔检测玩家球。
3. 每次机关触发只记录一个 `MechanismEvent`。内置请求先入队，匹配的地图规则按声明顺序追加动作。注册的扩展机关在内置玩法完成后按注册顺序执行。所有请求按入队顺序投递，接收者在下一次玩法更新处理。旧信号到本帧玩法结束时过期。
4. Core 推进物理并回写姿态。帧尾按需取出宿主命令、冻结成绩、回收编号和清理对象。宿主此时提交的信号要到下一帧的投递阶段才送达。[物理宿主](../ballance-core/src/level/host.rs) · [Core 模拟](../ballance-core/src/simulation.rs)

5. `Simulation` 对每一帧调用一次 `finish_frame`，提交阶段、事件与实际帧时长。`step_headless` 也完成这一步。`sample_gameplay()` 只读已完成的帧，重复采样不消费事件，也不替换完整观测。

资源加载与卸载完成只通知游戏流程。查询 `received_signals` 或 `received_kind_count` 时，未订阅的普通对象不会再收到这些通知。组播和按类广播仍可通过宿主的显式 `Command::Send` 使用。导入资产的编号、同优先级排序、部分旧数据表与对象引用仍保留兼容语义。

### TAS 时间与关卡事件

TAS 从 `OnPreLoadLevel` 的交接点开始消费录像输入，`OnPostLoadLevel` 在关卡组装完成后发出。关卡组装和新球的闪电动画仍按各自的帧数和毫秒计时。分数时钟先采样本帧时长，再应用暂停或恢复。跨过扣分时限时，每个逻辑帧最多扣一次分。BML 计时器单独处理 `OnCounterActive`、`OnCounterInactive`、暂停与恢复。 [计分](../ballance-runtime/src/level/energy.rs) · [BML 计时](../ballance-core/src/tas_support/sr_timer.rs)

以 SR01 为例，输入 7815 触发第一处 `CheckpointTouched`，当时仍在第一扇区。输入 7816 发出 `OnPreCheckpointReached`，输入 7826 切换完成，发出 `OnPostCheckpointReached`。登上终点、停止扣分和结算分别有自己的触发时机。对照录像时可分别检查 `OnLevelFinish`、`OnCounterInactive`、`OnPreEndLevel` 的输入编号和当时的分数。 [玩法事件](../ballance-runtime/src/level/events.rs) · [结算](../ballance-runtime/src/game/flow.rs)

终点触发后，开启即时奖励时在 `OnCounterInactive` 帧末结算，正常奖励则等到 `OnPreEndLevel` 帧末，计入停表后飞入的水晶。两个时点都包含该帧的扣分和奖励。`LevelProgress.result` 保存当时的分数、生命数、每条生命的奖励和关卡奖励。[结算页](../ballance-runtime/src/menu/score.rs) 只递减自己的动画计数，淡出时把总分发布到 `CurrentLevel.Points`。排行榜与原生搜索工具直接使用 `result.total()`。

### 无界面回放保留哪些状态

- [计分控制器](../ballance-runtime/src/level/energy.rs) 处理扣分、奖励、暂停和掉球延迟。`ScoreHud` 只消费显示指令。首次显示取第一次扣分后的值，后续显示取该帧扣分前的值。默认无界面配置跳过分数字体、加分闪光和生命图标，只预留对应的对象编号。GUI 从相同的玩法状态更新 [HUD](../ballance-runtime/src/level/scoreboard.rs)。
- [相机](../ballance-runtime/src/level/camera.rs)跳过镜头本身的跟随，仍逐帧更新 `Cam_Target` 和决定控制方向的子对象。原版的四个对象按父子顺序计算矩阵，在同一内存页时合并写入。自定义层级超过四个对象或缺少局部矩阵时，改用[通用场景更新](../ballance-core/host/src/scene/mod.rs)。
- [变球台](../ballance-runtime/src/level/ingame.rs)按实时位置选最近的实例，等距时保留组内顺序。单轴距离就能排除的实例无需再算其余两轴。最终仍用单精度开方检查距离是否严格小于 4.3。
- [掉落检测](../ballance-runtime/src/level/checks.rs)每帧只检查一个组员，组尾仍占一帧。检测盒的第二根轴竖直向上时，若高度差已超过两盒在该轴上可能覆盖的范围，就能直接排除碰撞。其余情况执行[完整的分离轴检测](../ballance-core/host/src/scene/intersection.rs)。
- 风扇叶片旋转、拾取物阴影检测和风暴照明可以略去，风力、随机序列以及暂停时序仍按帧推进。
- 检查点和生命球共用[接近与触碰检测](../ballance-runtime/src/mechanism/proximity.rs)，内外圈各有采样间隔。检查点优先处理已进入内圈的触碰，生命球先检查外圈。两种呈现配置共用[水晶小球的运动计算](../ballance-runtime/src/mechanism/point.rs)，奖励仍按原来的时机入账。

[二维对象复制](../ballance-core/host/src/scene/copy.rs)会影响后续机关的激活顺序。无界面模式省略了运行中的精灵，复制按钮或预留生命图标编号时，按复制策略从场景包解析材质和子对象，通过当前实例的映射取得存活对象的编号。这样两种呈现配置的分配顺序一致。

需要观察镜头或生命图标的工具可以在创建模拟前选择对应的表现配置。[Core 配置](core-api.md) · [TAS 加载配置](../ballance-tas/src/environment.rs)

## 更新资产与验证

修改地图摆放、机关参数或共享场景时，用 `transfer --pack` 重新生成资产。回放报告记录关卡包的 SHA-256，关卡包内的摘要标识共享包。 [生成命令](../assets/runtime/README.md) · [独立转换入口](../tools/transfer/src/main.rs)

从仓库根目录执行完整 SR01 对照。

```sh
cargo run --offline --release -p ballance-tas -- \
  reference-replay assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz \
  --ballance-runtime
```

整关报告的验收状态为 `matched_to_level_finish`，并记录原版采样、检查点、通关事件和首个分歧帧。主 SR01 的完整回归还对比原生与 Virtools 两个后端采样的物理世界摘要。 [参考回放](../ballance-tas/src/bin/ballance-tas/reference_replay.rs) · [整关回归](../ballance-tas/tests/original_game.rs)

[原生检查点测试](../ballance-tas/tests/native_checkpoint.rs) 覆盖 SR01 加载和检查点切换、HS01 的 4741 正常结算与 4742 即时结算、HS12 多刚体回滚，并检查同名但初始分数不同的场景会拒绝互相读档。恢复 HS01 存档时还逐位核对四个相机对象的世界矩阵和局部矩阵，之后每帧强制重建执行计划并与连续回放比较。启用 `runtime-profile` 后，还会检查无界面加载期间的设备和媒体采样、销毁次数。

```sh
cargo test --offline --locked --profile fast -p ballance-tas \
  --features runtime-profile --test native_checkpoint
```

其他回归覆盖了输入 4391 后解绑 `Gameplay_Energy` 的连续执行与读档对比、输入 101 和 102 的重复采样、只奖励 HS01 第一扇区第三颗水晶、扩展奖励等待中途分叉，以及配置版本不同的拒绝读档。`restore_fields!` 对调度器、资源、执行实例和槽位表做穷尽解构，新增字段时编译器会检查原地恢复逻辑是否已覆盖它。

用 `compare-world` 对照 Env_A 的全场刚体和矩阵。31 份参考包均已通过，包括第 12 关的绳索与沙袋，详见[一致性报告](consistency.md#当前完成度)。

```sh
cargo run --offline --locked --release -p ballance-tas -- \
  compare-world assets fixtures/reference --matrices --ballance-runtime
```
