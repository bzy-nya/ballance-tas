# ballance-runtime 架构与执行流程

`--ballance-runtime` 选择原生关卡后端。Level_01 的关卡规则定义生命周期和帧阶段，场景包提供对象、参数和机关状态机，组装数据描述关卡进入阶段的场景操作。一次 `Simulation::step` 消费一份 `InputFrame`，依次推进机关、消息和物理，返回帧末的 `Observation`。 [CLI 参数解析](../ballance-tas/src/replay.rs) · [Core 帧入口](../ballance-core/src/simulation.rs)

## 入口、资源和宿主

| 部件 | 职责 |
| --- | --- |
| `ballance-tas` | 选择后端，解码录制，构造启动输入和逐帧录制输入，决定起播与回放终止条件。 |
| `ballance-core` | 加载和注册场景资源，创建 Session，串接帧阶段、物理后端与观测。Core 的 BML/TASSupport 适配负责菜单自动选关、起播交接、SR 计时和显式兼容选项。 |
| `ballance-runtime` | 定义关卡生命周期状态机、帧计划和类型化效果，执行场景机关的扁平状态转移。 |
| `virtools-runtime` 的共享宿主层 | 管理场景实例、参数、端口、音效状态、生命周期和消息。它把类型化效果接到具体操作。原版 Virtools 图执行是另一个可选后端。 |
| `ballance-transfer` | 离线读取原版安装资源，生成原生场景包及兼容变体。 |

无界面的命令行回放调用 `environment::load_for_headless_runtime`，以所选关卡号读取 `runtime/Level_XX.pack` 及其指定的共享资源包，同时挂载音效、纹理、文本和数据库等客体文件。无界面的原生回放选用 `ParticleMode::Skip`。粒子节点消费输入后直接结束，省去发射器、输出信号和随机数调用。Core 调用方可以选择 `ParticleMode::Headless` 来保留发射、寿命和 RNG。同一入口将 `SimulationConfig.hud_render_bindings` 设为 `false`，让 Core 跳过 `Ui2TextV1/V2` 的 HUD 文本渲染登记，节点继续处理启停信号并沿用原有的端口输出和帧调度。同一入口停用 `Music_Manager`，跳过 `Sound_Manager` 的脚本执行，并关闭 `Sound` 资源内的可选音效处理。原生场景中的 WAV 节点由模拟事件执行。无 GUI 配置关闭这些事件的音频输出，继续推进流程所用的时序。无 GUI 的原生回放还停用天空更新、球影和额外生命道具的显示动画。额外生命的实体、范围检测、拾取和计分仍由 `P_Extra_Life_MF Script` 推进。GUI 默认启用 HUD、场景显示脚本和完整音效。兼容层选定场景变体后读取 `runtime/Level_XX.rules.json`，把事件绑定校验到对应场景。Core 根据帧计划注册资源并实例化入口 `base`。注册建立可按名称加载的目录，后续的场景加载动作从这个目录创建实例。原生回放可以使用只含原生场景包和所需媒体的资产目录。 [资源入口](../ballance-tas/src/environment.rs) · [原生场景加载器](../ballance-core/src/resources/native.rs) · [规则加载器](../ballance-core/src/resources/runtime_format.rs)

一次资源实例化会映射资源局部槽位到场景内实时 ID。例如同一个资源实例化两次时，两套机关拥有各自的端口、参数和延迟计数。场景资产的已绑定执行表可共享。刚体和约束在 `Physicalize`、关节等效果执行时由 Core 后端注册。后续的物理步进消费当时已经进入世界的对象。 [场景实例化](../virtools-runtime/src/context.rs) · [物理宿主](../ballance-core/src/backend/level/host.rs)

## 一帧如何执行

第一次 `step` 在自动启动模式下先执行 `Session::play`，按保存的场景描述处理初始加载和入口激活，再进入这一份输入的帧阶段。关卡资产声明以下八个阶段。v1 校验要求阶段顺序与表中完全相同。 [FramePlan](../ballance-runtime/src/level.rs) · [Session 帧分派](../virtools-runtime/src/session.rs)

| 阶段 | 实际行为 |
| --- | --- |
| `initialize_resources` | 处理待初始化的实例，绑定当前实例的事件并执行加载回调。 |
| `sample_devices_and_media` | 应用本帧鼠标状态，按输入时长推进声音与短音效实例，调用 `before_scripts`。键盘效果读取同一份帧输入。 |
| `apply_transitions` | 提交待处理的机关激活、停用和重置请求，更新活动入口与其宿主对象。 |
| `run_mechanisms` | 按已绑定的活动入口列表执行状态机，调用类型化效果，计算输出信号和后续激活。 |
| `deliver_messages` | 分发已排队的消息，更新收件箱并唤醒匹配的等待机关。此时本帧的机关阶段已结束。 |
| `advance_physics` | 调用 `before_physics`，由 Core 处理待提交的物理回调、步进世界、更新场景姿态，再调用 `after_physics`。TASSupport 的延迟动作在后一个钩子内处理。 |
| `apply_host_commands` | 收集物理宿主和兼容层提交的端口与消息命令。此阶段排入的消息由后续帧的消息阶段投递。 |
| `remove_destroyed` | 完成待销毁对象的生命周期和资源清理。 |

Core 在全部阶段成功后刷新 `Observation`，兼容层附加本帧的游戏事件。帧号包括调用方提交的启动帧。录制输入索引从起播后的第一份录制输入开始单独计数。 `InputFrame.delta` 是模拟使用的时长，场景规则里的 `frames` 表示管理器帧数。 [Core 帧与观测](../ballance-core/src/simulation.rs) · [起播循环](../ballance-core/src/tas_support/mod.rs)

### 音频事件与玩法时序

原生执行表把 WAV 节点绑定为 `WaveCue`，并保留原场景的输出端口、执行优先级与连线延迟。接到播放命令时，直接在当前脚本阶段发出开始信号。教程因此在接到同一个提示事件的帧内设置物理参数。需要等到结束的路径在每帧的设备与媒体采样阶段，用输入 `dt` 推进模拟计时，保留素材时长、播放速率、暂停、循环与停止规则。随后由机关执行阶段发出完成信号，原来的延迟连线继续决定后继在哪一帧执行。无界面和 GUI 使用同一套计时，GUI 将事件同步给音频输出。 [原生动作](../ballance-runtime/src/machines.rs) · [模拟计时](../ballance-runtime/src/wave.rs)

Level_01 的 `Sound_Manager` 接收玩法消息，读取球的接触和速度，并控制滚动声、碰撞声、提示音及淡出。其输出连线和参数写入都留在脚本内，计时与序列节点只安排音效。无界面模式保留它的所属对象在活动排序中的位置，脚本体不执行。CK 的同优先级排序会受活动对象集合影响，直接移除该项会调换 `Gameplay_Ingame` 和机关脚本的执行顺序。无界面模式仍加载 `Sound` 资源并执行初始化脚本，菜单、教程和机关中参与流程的 WAV 信号继续由各自的模拟事件派发。 [场景包](../assets/runtime/Level_01.pack) · [无界面配置](../ballance-tas/src/environment.rs)

### Gameplay_Energy 计时与扣分

`3D Entities/Gameplay.nmo` 中，`Init` 重置 `verifyTime` 并从 `Energy` 表读取 `Timefactor`。`TT_Timer` 的重置输出同时接到自身的暂停输入和扣分循环的入口。暂停关卡与 `Counter inactive` 走暂停端口，恢复关卡与 `Counter active` 走播放端口。Rust 沿用这些连线和机关阶段的执行顺序。`TT_Toolbox_RT.dll` 的 `TT_Timer` 执行函数（`0x10022800`）先处理重置，再按暂停、播放、关闭的顺序处理输入。普通采样发布 `elapsed + dt`，仅在计时开启时将结果计入共享时钟。 [Rust 计时](../ballance-runtime/src/energy.rs) · [端口绑定](../virtools-runtime/src/session/energy.rs)

在兼容调度路径中，扣分在原版 `Timer` 图的第一个 `Op` 就绪时执行。先用单精度毫秒计算 `realTime - verifyTime`，结果大于等于零时先把 `TimeFactor` 加到 `verifyTime`，再读取 `Energy.Points`。积分非零时减 1 并立即写回。时间未到、积分为零和写入成功分别走原图各自的 1 帧延迟连线，每次检查最多扣 1 分。加载器检查原图的操作、参数别名与连线后才启用原生规则。完整端口追踪沿用原图执行。 [加载校验](../virtools-runtime/src/assets/frozen/energy.rs) · [延迟信号调度](../ballance-runtime/src/machines.rs)

### 计分的每帧调度

常规帧的计分由单次 Rust 更新完成。加载器根据原图确认 HUD 采样、时钟推进和扣分检查的顺序。更新保留共享时钟、下一次扣分检查时间和 `Energy` 表。GUI 直接收到扣分前的分数快照，无界面模式省去这次发布。时钟推进后，更新用实时读取的 `TimeFactor` 计算下一次检查时间，到期时最多扣 1 分。暂停期间仍按原版规则发布 `elapsed + dt`，共享时钟本身停留在暂停时刻。 [原生计分帧](../virtools-runtime/src/session/energy.rs)

`Gameplay_Energy` 的场景槽位提供排序位置和 profiler 标签。调度器在该位置检查就绪的阶段和待处理信号，常规帧直接调用计分更新。初始化、暂停或恢复命令、生命图标动画、尚未完成的延迟和完整端口追踪走原有调度路径。GUI 缺少分数标签的渲染绑定时，同一条兼容路径负责重新登记。两条执行路径使用同一份计时和积分数据，因此可以在相邻帧切换。 [阶段绑定](../virtools-runtime/src/assets/frozen/energy.rs) · [帧派发](../ballance-runtime/src/machines.rs)

### 奖励分数与生命

`P_Extra_Point_MF Script` 根据奖励来源选取每次命中的分值，再乘以当前命中数。它读取 `Energy.Points`，加上奖励后在原写回节点提交。写回成功才会触发 `Extrapoint` 和道具文字。`Gameplay_Energy` 收到 `Extrapoint` 时显示提示。原生规则读取这些节点原有的输入，整数运算保留原版的 32 位回绕。 [奖励规则](../ballance-runtime/src/energy.rs) · [原图绑定](../virtools-runtime/src/assets/frozen/energy_updates.rs)

`Life_Up` 唤醒 `Gameplay_Energy` 的 `add Life`，先读取 `Energy.Lifes` 并写回加一后的值，再创建新的 HUD 图标。掉球分支在 `Gameplay_Ingame` 读到剩余生命大于零后，沿原图完成停球过渡并扣一条命。`Gameplay_Energy` 收到 `Ball Off` 后按原有的 2,000 ms 延迟移除图标，收到 `Sub Life` 时则立即进入图标移除分支。两条路径都以 `Energy` 表作为分数和生命数的唯一存储，原有端口继续安排消息、重生和 HUD 动画。 [写回与分支](../virtools-runtime/src/session/energy.rs)

`P_Extra_Point_MF Script` 的小球控制器用 Rust 状态记录绕转、散开、追踪拾取和结束。原版 `TT Extra` 的优先级高于外层距离检查。常规帧先推进小球，再推进距离检查的倒计时，两项工作可直接执行。需要采样距离、处理端口信号或发布触发和命中结果时，原有连线安排后续动作。小球的轴、归一化和逐帧积分顺序沿用原版，定期重采样的帧间隔与散开的剩余时长由控制器维护。 [奖励状态](../ballance-runtime/src/reward.rs) · [宿主适配](../virtools-runtime/src/session/extra.rs)

无界面模式验证小球的子树只承载粒子效果后，每次只更新小球的世界平移，局部矩阵在其他场景操作需要它时恢复。拾取和碰撞距离仍读取实时世界坐标。启用粒子的模式继续传播变换，供发射器使用。 [场景变换](../virtools-runtime/src/context.rs)

## 关卡规则资产

`Level_01.rules.json` 配置整关生命周期。菜单、加载、暂停和通关状态由这层维护。场景内每个机关的执行状态保存在各自的实例中。 [规则资产](../assets/runtime/Level_01.rules.json) · [规则类型与求值](../ballance-runtime/src/rules.rs)

| 字段 | v1 语义 |
| --- | --- |
| `version` | 当前为 `1`。 |
| `level` | 关卡编号，必须为正数，并与调用方所选关卡及文件名相符。 |
| `frame.entry` | 入口资源名，如 `base`。启用自动启动时从该资源创建入口场景。 |
| `frame.scene` | 指定目标关卡资源，如 `Level_01`。Core 解析其名称并保留共享资源和该关卡资源。关卡实例的实际加载时机由后续的加载动作和消息决定。 |
| `frame.phases` | 完整的八阶段顺序，供宿主逐项分派。 |
| `initial` | 生命周期状态机的初始状态。Level_01 从 `boot` 开始。 |
| `transitions` | 按数组顺序查找首条命中的事件规则，每条规则带有有序的动作列表。 |

每条规则包含 `event`、可选的 `from` 和 `to`，以及有序的 `actions`。事件名精确匹配。`from` 省略或为 `[]` 时允许任意当前状态，列出状态时只匹配其中之一。**每次事件采用第一条满足条件的规则**。如果设置了 `to`，先更新状态，再执行动作。`to` 省略或为 `null` 时保留原状态，`actions: []` 可用于只切换状态。没有命中时保留状态，宿主仍可记录该事件。支持的状态是 `boot`、`menu`、`loading`、`starting`、`playing`、`paused`、`dead` 和 `finished`。观测把 `starting` 与 `playing` 都映射为 `LevelPhase::Playing`。 [规则求值](../ballance-runtime/src/rules.rs) · [状态与观测适配](../ballance-core/src/tas_support/mod.rs)

例如，`OnCounterActive` 在 Level_01 有两条规则。第一条限定 `from: ["starting"]`，进入 `playing` 并启用计时。第二条适用于其他状态，只启用计时。把通用规则调到前面会覆盖第一条。 [Level_01 规则](../assets/runtime/Level_01.rules.json)

### 动作与时间

| 动作 | 宿主效果 |
| --- | --- |
| `load_selected_level` | 有选定关卡且尚未到起播锚点时，将一份菜单操作序列安排到当前管理器 tick 加 `frames` 的物理后阶段。内层动作按数组顺序执行。 |
| `reset_replay_clock` | 启用 TAS 启动时，安排在指定帧的物理后阶段重置物理模拟时钟。首次交接还会恢复 Env_A 菜单预热留下的运动检查和随机状态。 |
| `reach_input_anchor` | 当场把 TASSupport 标记为就绪。调用方完成这一整帧后，从下一次 `step` 开始提交录制输入。 |
| `counter` | 把 `start_level`、`pause`、`resume`、`enable` 或 `disable` 映射到 SR 计时器事件。每帧计时处理使用该帧输入的 dt。 |
| `begin_checkpoint` | 标记一次检查点提交待完成。 |
| `commit_checkpoint` | 消费待提交标记并增加计数。单独的提交事件或重复提交不会重复增加计数。 |

Level_01 的菜单规则在 `OnPostStartMenu` 后等待 2 帧，按顺序写入 `CurrentLevel` 的 `Level ID`、给关卡事件宿主发送 `Load Level`、给音效宿主发送 `Menu_Load`、隐藏黑屏并触发主菜单退出端口。随后，`OnPreLoadLevel` 将生命周期置为 `loading`，安排 1 帧后的时钟重置，同时建立起播锚点。起播锚点和时钟重置分别发生在不同的时机。 [动作执行](../ballance-core/src/tas_support/mod.rs) · [物理后动作和时钟](../ballance-core/src/tas_support/bootstrap.rs)

## 原生场景包与机关状态机

v2 关卡由 `Level_XX.rules.json`、`Level_XX.pack` 和关卡指定的共享包组成。每个包包含四个独立压缩块，按顺序保存场景元数据、对象槽位和名称、渲染网格、碰撞表面。关卡包记录共享包的 SHA-256。Core 按摘要复用已加载的共享场景，单独实例化本关地图。 [部署与导出](../assets/runtime/README.md) · [包读写](../ballance-core/src/resources/native/pack.rs)

| 内容 | 含义 |
| --- | --- |
| 场景元数据 | 保存场景归属、参数、表格、行为拓扑、类型化动作和用于核对原版资产的路径及摘要。 |
| 对象槽位和名称 | 每个对象保存原始编号、类别和名称索引。字典保存原名称的字节，由多个对象共用。 |
| 网格 | 顶点、法线、UV 和颜色按原始 `f32` 写入，索引与材质引用保留原记录顺序。 |
| 碰撞表面 | 顶点和包围盒保留 `f64` 位模式。保存三角形、特征编号和树节点的原有顺序。 |
| 共享行为拓扑 | 同一套行为、端口和连线用于生成执行表与宿主绑定。兼容选项只存基线之上的变更，保留同优先级的原有决胜顺序。 |

导入器通过 Core 初始化关卡，按网格及局部缩放的摘要保存碰撞表面，并按碰撞形状摘要保存与质量无关的惯量因子。`Physicalize` 在触发帧读取实时变换并插入刚体。Core 根据实际质量计算最终惯量，并即时构建离线表中缺失的形状。 [几何编码](../ballance-core/src/resources/native/geometry.rs) · [碰撞表面缓存](../ballance-core/src/backend/level/surfaces.rs)

关卡差异同时体现在流程规则和摆放数据中。当前场景包包含 40 个资源。名为 `Level_01` 的资源主要保存地图实体与分组，如检查点和扇区。该资源的机关执行表为空，关卡运行使用 `base`、`Gameplay`、`Balls` 等共享资源中的机关。查看或调整关卡差异时，可以沿着地图实体和分组、共享机关参数、生命周期规则依次定位。 [地图摆放与分组](../ballance-core/src/backend/level/definition.rs) · [转换工具](../tools/transfer/src/main.rs)

### Level_01 场景组装

`ballance-transfer` 从原版 `Levelinit.nmo` 的 `Levelinit_build` 导出逐批组装记录并写进关卡包。导入器沿原图确定占位符、区段、检查点和重生点相关表值，记录机关模板、摆放矩阵、刚体输入和表格赋值。数据用资源名和文件局部槽位引用对象，复制体也按其模板实例绑定。运行时将这些引用解析为当前对象 ID，直接应用位置和表值。加载器核对记录的来源摘要。 [离线导出](../tools/transfer/src/main.rs) · [组装记录类型](../ballance-runtime/src/assembly.rs)

Rust 组装器在 `Levelinit_build` 原来的活动顺序位置提交每批操作。批次边界保留区段激活后的 4 帧等原版延迟。等待子脚本时检查其活动状态。声音预热遍历加载时的实际声音组，每帧停止上一段声音并开始下一段。模板复制、资源加载、物理注册和消息投递使用共享宿主，沿用原来的对象分配顺序。 [批次执行](../virtools-runtime/src/behavior/assembly.rs) · [离线值与实时引用](../virtools-runtime/src/behavior/assembly/layout.rs)

### 执行表字段

| 字段 | 含义 |
| --- | --- |
| `slots` | 对象局部槽位总数，作为该资源的索引范围。 |
| `actions` | `[槽位, 动作]`，例如 `[5, "timer"]`。输入变化、消息、距离采样、计时器和奖励点有各自的动作类型。其他操作使用 `{"effect": "名称"}`。 |
| `events` | 此执行表需要通知 Core 的事件位置。加载器核对它与场景事件绑定一致。 |
| `arithmetic_continuations` | transfer 识别的 `[前驱槽位, 后继槽位]`，至少一端是 `Op`。结果有直接参数依赖，控制边在同一状态内即时生效，且该边和输出未绑定 Core 事件。 |
| `scans` | `[扫描槽位, 规则]`，绑定一帧一次的 `below_depth` 或 `ball_intersection` 判定。规则通过局部槽位引用高度限制、当前球、包围盒参数、命中后继和重生入口。 |
| `transitions` | 每个控制槽位的进入记录。`signals` 和 `ready` 是左闭右开索引范围，分别指向信号表与激活表。 |
| `signals` | 进入时检查的信号。条目包含连接 ID、源端口、可选目标和延迟。目标声明目标端口、所属槽位及其输入方向。 |
| `activations` | 每个控制槽位内的候选槽位，顺序由导入器写入。 |
| `publications` | 槽位的输出通道，按通道顺序声明输出端口及其连边。 |
| `ranks` | 槽位的调度优先级，供执行中被立即唤醒的槽位插入就绪队列时使用。 |

每帧用预绑定的活动入口列表推进机关。进入状态时先采样可用的输入，再消费源信号并收集就绪动作。仅有一条即时输入连边的输出绑定为直接后继。目标动作优先级允许时，执行器把它作为紧接着的动作执行。 transfer 识别的算术后继可在同一次继续执行中直接调用。每个动作仍按顺序提交参数和端口状态。延迟队列属于当前状态实例，随状态重置清空。多路分支按资产中的通道顺序投递，延迟信号在所属状态收尾时递减。Core 只接收资产标出的事件，原始流观察器可订阅全部信号。 [执行器](../ballance-runtime/src/machines.rs) · [活动入口](../virtools-runtime/src/session/mechanisms.rs)

消息机关有输入启停条件。已绑定消息的子机关可以在两次投递之间休眠。投递阶段按接收对象唤醒对应的机关，在原定的机关执行阶段匹配消息类型。按键机关在输入变化时发出动作。原生后端把可绑定的键码缓存为直接输入检查，按键重新绑定时刷新缓存，按键值由延迟运算产生时沿用参数读取。距离机关在倒计时到期时读取对象位置。计时器累加实际帧间隔。音乐淡入使用 `music_fade` 批量给组内音乐对象更新增益。transfer 只合并具有同一增益来源、即时组内循环和下一帧反馈的分支。淡入时钟沿用原来的进度动作和帧间隔。奖励机关按待触发、释放、收集和已结算推进。一次结算将同一奖励点的剩余奖励作为一次计分提交。 [消息投递](../virtools-runtime/src/session.rs) · [机关宿主](../virtools-runtime/src/host/mechanisms.rs) · [奖励状态](../virtools-runtime/src/session/extra.rs)

`Physicalize`、冲量和约束等动作由 Core 的物理宿主执行。命中关卡事件绑定时，宿主即时应用关卡规则，并把事件加入当前帧观测。 [事件绑定](../ballance-core/src/tas_support/events.rs)

### 掉落与重生

- `DepthTest` 在机关阶段每次读取组中的一个对象和当前 `maxDepth`。对象低于限制时，按顺序移除刚体、隐藏对象、复位位置。普通检查和组末尾都在下一帧继续，组末尾的那一帧用于切换回首项。
- `BallManager` 在新球就绪后每帧用一个检测体与当前球做包围盒相交测试。命中当帧进入停球流程。停球完成时当帧发布 Ball Off，并在下一帧进入重生。重生完成当帧恢复检测。生命用尽时进入 Game Over，沿用原有通知时点。

检测组、阈值、检测体和重生位置来自场景数据。两套原生扫描直接处理命中、继续和重启，停球和重生仍调用已打包的动作来管理计时、导航、相机、刚体和音效。消息由仍使用消息接口的接收方通过现有桥接收。启用完整端口追踪时保留原始路径，以提供逐端口观测。 [原生扫描规则](../ballance-runtime/src/scan.rs) · [转移与延迟](../ballance-runtime/src/machines.rs) · [场景查询](../virtools-runtime/src/session/scan.rs)

## 更新资产与验证

改事件响应、生命周期或帧配置时查看 `Level_01.rules.json`。改地图摆放、机关端口绑定、效果或兼容拓扑时，用 `transfer --pack` 重新生成 v2 资产。回放报告记录规则和关卡包的 SHA-256，关卡包的内容再标识共享包。 [生成命令](../assets/runtime/README.md) · [独立转换入口](../tools/transfer/src/main.rs)

从仓库根目录执行完整 SR01 对照：

```sh
cargo run --offline --release -p ballance-tas --example reference_replay -- \
  assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz \
  --ballance-runtime
```

整关报告的验收状态为 `matched_to_level_finish`，并记录原版采样、检查点、通关事件和首个分歧帧。主 SR01 的完整回归还对比原生与 Virtools 两个后端采样的物理世界摘要。 [参考回放](../ballance-tas/examples/reference_replay.rs) · [整关回归](../ballance-tas/tests/original_game.rs)
