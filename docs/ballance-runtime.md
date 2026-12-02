# ballance-runtime 架构与执行流程

`ballance-core` 用 Cargo feature 选择运行时，默认启用 `ballance-runtime`（不编译 `virtools-runtime`），需要原版行为图执行器时再启用 `virtools`。`ballance-player` 与 `ballance-client` 同样默认走原生后端；`ballance-tas` 默认仅编入 `ballance-runtime`，传入 `--features virtools` 后同时编入两种后端（可用 `--ballance-runtime` 切换原生关卡包）。 [Core 依赖](../ballance-core/Cargo.toml) · [后端选择](../ballance-core/src/simulation/backend.rs)

两个后端共用 `ballance-host` 的场景对象、帧输入和物理接口，各自持有运行状态。Virtools 的 `Session` 解释零售版行为图。原生的 `ballance_runtime::Runtime` 直接调用 Rust 实现的关卡流程、玩家控制和机关。复制原生模拟时，进行中的变球、待投递的消息、计分时钟和机关进度会随实例一起复制。 [宿主接口](../ballance-core/host/src/host.rs) · [原版执行器](../virtools-runtime/src/session.rs) · [原生执行器](../ballance-runtime/src/runtime/mod.rs)

## 关卡包与加载

`Level_01.pack` 至 `Level_13.pack` 分别保存一张地图的对象、网格、扇区摆放、重生点、惯量和碰撞表面。每个地图包都用 SHA-256 指向同目录的 `shared.pack`。共享包保存球、机关和菜单使用的模板、材质、曲线、对象绑定及玩法参数。例如，检查点定义记录中心、检测半径和火焰对象，球靠近后何时点火、何时计入检查点由 Rust 决定。Player 启动选关前先用独立的菜单场景包。 [包格式与导出](../assets/runtime/README.md) · [只读场景定义](../ballance-runtime/src/scene.rs)

`ballance-transfer` 在导出时读取原版 NMO/CMO，从源图和表格提取具体的玩法配置。Core 启动原生后端时直接读取这些包，注册共享资源，再实例化入口场景 `base`。模板可在一个扇区内复制多次，每份实例独立持有活动状态和对象引用，共享几何、曲线和其他只读定义。 [离线转换器](../tools/transfer/src/compiler/) · [资源加载](../ballance-core/src/resources/native.rs) · [场景实例](../ballance-runtime/src/runtime/instance.rs)

原版的三个主场景在导出时分别绑定到 Rust 实现。`base` 负责启动和切换游戏阶段，`Levelinit` 组装地图，`Gameplay` 处理球、计分、教程和扇区。导出器把它们实际读写的参数绑定到存储位置，删去源图中间节点的临时值。关卡包中记录的是对象引用、玩法配置和状态初值，运行时按对应的 Rust 函数推进一帧。 [状态值导出](../tools/transfer/src/level_values.rs) · [关卡逻辑](../ballance-runtime/src/level/mod.rs)

## Rust 实现的位置

`runtime` 持有场景实例，按帧推进活动对象、投递消息并调用物理宿主。`game` 管理启动、主菜单与关卡之间的切换，`level` 组装当前地图、处理游玩事件。例如，检查点检测到玩家球后发送消息，`LevelState::receive` 将消息交给关卡事件处理，随后更新重生点并切换扇区。 [帧循环](../ballance-runtime/src/runtime/tick.rs) · [游戏流程](../ballance-runtime/src/game/flow.rs) · [关卡消息](../ballance-runtime/src/level/mod.rs)

| 修改内容 | 入口 |
| --- | --- |
| 启动、切换菜单、暂停、重开、进入下一关与结算 | [启动](../ballance-runtime/src/game/startup.rs) · [游戏流程](../ballance-runtime/src/game/flow.rs) |
| 放置赛道、机关、检查点和重生点 | [关卡组装](../ballance-runtime/src/level/setup.rs) · [地图摆放](../ballance-runtime/src/level/placement.rs) · [赛道物理](../ballance-runtime/src/level/terrain.rs) |
| 生成、变球、掉落、重生和方向输入 | [球的生命周期](../ballance-runtime/src/level/ingame.rs) · [方向控制](../ballance-runtime/src/player.rs) · [跟随相机](../ballance-runtime/src/level/camera.rs) |
| 计分、生命显示、教程、扇区与关卡事件 | [记分板](../ballance-runtime/src/level/scoreboard.rs) · [教程](../ballance-runtime/src/level/tutorial.rs) · [扇区](../ballance-runtime/src/level/sectors.rs) · [事件](../ballance-runtime/src/level/events.rs) |
| 检查点、起点火焰、运动机关、拾取物与终点 | [机关](../ballance-runtime/src/mechanism/) |
| 碎球、闪电、投影、音乐和撞击声 | [球的效果](../ballance-runtime/src/ball/) · [音乐](../ballance-runtime/src/music.rs) · [音效](../ballance-runtime/src/sound.rs) |
| 片头、菜单背景、设置及排行榜 | [片头](../ballance-runtime/src/opening.rs) · [菜单背景](../ballance-runtime/src/menu_background.rs) · [菜单](../ballance-runtime/src/menu/) |

## 一帧如何执行

`Runtime::tick` 的执行顺序决定了同一个输入帧可以观察到哪些变化。常规帧复用预分类的活动调用列表（`DispatchTarget` 直达对应状态机，避免每帧字符串与类型查找），仅在加载、复制、激活或销毁改变调度修订号时重建。对于空闲脚本，调度器支持零副作用休眠（`StepOutcome`）：例如 `Event_handler` 在空闲时进入信号休眠直至消息投递唤醒，距离触发类机关（奖励点、生命球、检查点、起点火焰、终点气球、运动机关和风扇）在采样冷却期内直接跳过中间帧，并在到期、提前激活或重建调用表前无损快进剩余倒计时。跨线程检查点通过 `Arc` 写时复制共享未触及的 `SceneInstance` 槽位、资源目录与场景页，恢复时按指针判等跳过静态对象。 [帧循环](../ballance-runtime/src/runtime/tick.rs) · [场景实例分派](../ballance-runtime/src/runtime/instance.rs)

1. 初始化新场景，采样本帧设备输入，用输入时长推进媒体。
2. 应用激活与停用请求，按场景顺序推进玩法。方向键按下时按当时的相机朝向安装持续力，松开时移除。起点火焰和检查点分别按各自的距离阈值和采样间隔检测玩家球。
3. 投递玩法消息。接收方在下一次玩法更新时处理消息，例如开始扣分、暂停计时或切换扇区。
4. Core 执行物理回调、步进物理世界并回写姿态。帧尾应用宿主命令并清理已销毁的对象，然后发布本帧的观测。 [物理宿主](../ballance-core/src/level/host.rs) · [Core 模拟](../ballance-core/src/simulation.rs)

### TAS 时间与关卡事件

`OnPostLoadLevel` 建立回放起点，下一次 `step` 消耗录像的第一个输入。关卡组装和新球的闪电动画仍按各自的帧数和毫秒计时。分数时钟先采样本帧时长，再应用暂停或恢复。跨过扣分时限时，每个逻辑帧最多扣一次分。BML 计时器单独处理 `OnCounterActive`、`OnCounterInactive`、暂停与恢复。 [计分](../ballance-runtime/src/level/energy.rs) · [BML 计时](../ballance-core/src/tas_support/sr_timer.rs)

检查点收到碰撞消息后发出 `OnPreCheckpointReached`，切换扇区完成后再发出 `OnPostCheckpointReached`。登上终点、停止扣分和结算分别有自己的触发时机。对照录像时可分别检查 `OnLevelFinish`、`OnCounterInactive`、`OnPreEndLevel` 的输入编号和当时的分数。 [玩法事件](../ballance-runtime/src/level/events.rs) · [结算](../ballance-runtime/src/game/flow.rs)

GUI 使用完整音效、粒子和 HUD。无界面 TAS 可跳过只用于显示的更新，仍用录制的输入与时长推进球、机关、计分和影响关卡流程的等待。 [TAS 加载配置](../ballance-tas/src/environment.rs)

## 更新资产与验证

修改地图摆放、机关参数或共享场景时，用 `transfer --pack` 重新生成资产。回放报告记录关卡包的 SHA-256，关卡包内的摘要标识共享包。 [生成命令](../assets/runtime/README.md) · [独立转换入口](../tools/transfer/src/main.rs)

从仓库根目录执行完整 SR01 对照。

```sh
cargo run --offline --release -p ballance-tas --features virtools --example reference_replay -- \
  assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz \
  --ballance-runtime
```

整关报告的验收状态为 `matched_to_level_finish`，并记录原版采样、检查点、通关事件和首个分歧帧。主 SR01 的完整回归还对比原生与 Virtools 两个后端采样的物理世界摘要。 [参考回放](../ballance-tas/examples/reference_replay.rs) · [整关回归](../ballance-tas/tests/original_game.rs)

13 个关卡在开球前分别对照机关、模板数量、检查点和重生点表，以及进入游戏的帧号。HS01-4741 的双后端回归使用相同的启动时长和录制输入，逐帧比较球、物理刚体、相机、扇区、计分、生命、事件顺序和 BML 计时。 [逐帧对照](../ballance-tas/tests/native_checkpoint.rs)

```sh
cargo test --offline --locked --release -p ballance-tas --features virtools --test native_checkpoint
```

要检查所有关卡，用仓库的 13 个原生地图包和 35 条归档录像运行全量对照。两套后端使用相同的启动帧时长、BML+ 0.3.4 计时和 `LegacyHeldOnly` 按键语义，逐帧比较相机、玩家球、每个刚体的运动与休眠状态、计分、事件和计时，并核对随机数状态、粒子源以及声音的播放状态。该命令也会运行 HS01-4741、中间状态恢复、零售版碎球、完整片头和菜单背景对照。第 12 关通关录像另外追加了 2,400 个 16 毫秒的空白输入帧，以核对飞碟的抓球、离场和结算。菜单对照等待相机走完整个循环，再点击进入 Twilight Zone，逐帧核对天空、灯光、对象变换、声音和关卡加载时点。片头对照从加载开始，按帧检查视频帧号、材质、云层坐标、声音和菜单出现的时点。指定环境变量 `BALLANCE_TAS_MOVIE` 可以单独检查清单中的某个文件。 [录像清单](../fixtures/tas/manifest.json) · [对照实现](../ballance-tas/tests/native_checkpoint.rs)

```sh
cargo test --offline --locked --release -p ballance-tas --features virtools --test native_checkpoint -- --include-ignored
```
