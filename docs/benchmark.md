# 性能基准

本页记录 Apple M4 Pro、macOS 15.7.7 上的 Release 构建测量。2026-11-20 的复测使用 Rust 1.100.0。帧/秒按所处理的模拟输入或测试帧计数，PSI 是物理世界内部的固定步进。GUI 的画面帧间隔另行记录。

所有命令均从仓库根目录运行。比较构建时交替运行同一负载，先核对输入数、状态或观测哈希，以及能取得的 PSI 步数和接触计数，再比较吞吐。[一致性检测](consistency.md#一致性检测)

## 物理后端

### 合成物理负载

`world_benchmark` 在每个测试帧内计时世界推进和动态刚体矩阵读取。普通凸体使用 8 顶点立方体，密集凸体使用 128 顶点凸包。两种凸体负载都包含一个活动凸体和一个固定凸体。

| 合成负载 | 每组帧数 | 组数 | 中位吞吐（帧/秒） | 每帧耗时（μs） |
| --- | ---: | ---: | ---: | ---: |
| 球与固定三角网格 | 96,000 | 3 | 497,030 | 2.01 |
| 普通凸体 | 96,000 | 3 | 189,683 | 5.27 |
| 密集凸体 | 96,000 | 3 | 200,934 | 4.98 |
| 密集凸体长跑 | 160,000 | 5 | 201,018 | 4.97 |

```sh
cargo run --release --offline -p ballance-tas --example world_benchmark -- 96000
cargo run --release --offline -p ballance-tas --example world_benchmark -- 96000 sphere
cargo run --release --offline -p ballance-tas --example world_benchmark -- 160000 dense-convex
```

### 实际关卡物理阶段

`physics_benchmark` 对 Env_A 回放窗口计时，包含物理管理器、碰撞回调和场景姿态同步。脚本、资源加载、起播和观测序列化在计时窗外。每个窗口重复三次。下表为 2026-11-21 用 Rust 1.100.0 复测的结果。

| 关卡窗口 | 每次输入数 | 每次 PSI 步数 | 中位吞吐（帧/秒） | 单帧 P95（ms） | 最大活跃动态刚体数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| HS01，从输入 900 起 | 1,600 | 880 | 104,786 | 0.031 | 1 |
| HS12，从输入 33,000 起 | 3,500 | 1,925 | 2,418 | 1.121 | 37 |

P95 按三轮的全部输入统计。2026-11-21 优化前用相同命令测得的三轮中位数为 HS01 53,906 帧/秒、HS12 1,643 帧/秒。优化前后，每轮窗口的观测 SHA-256 均相同，最大接触数分别为 25 和 98。HS01 达到 100,000 帧/秒目标。HS12 的中位吞吐为目标 5,000 帧/秒的 48.4%，每输入平均约 414 μs，目标预算为 200 μs。

同一 HS12 窗口启用 `physics-profile` 后，3,500 个输入的物理管理器耗时中位数为 1,477 ms。其中接触检测为 181 ms，检测后的接触响应为 591 ms，最早碰撞事件查询为 418 ms。三轮的 PSI 步数、最大接触数及观测哈希均与常规 Release 构建一致。

```sh
cargo run --release --offline -p ballance-tas --example physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
cargo run --release --offline -p ballance-tas --example physics_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 33000 3500 3 env-a
```

### 物理组件耗时

2026-11-22 用分项计时构建，重复运行上面的 HS01 Env_A 1,600 输入窗口三次。下表为各计时点累计耗时的中位数。三次的逐帧观测哈希、PSI 步数都与本节常规构建的存档结果一致。

| 物理组件 | 调用次数 | 累计耗时（ms） |
| --- | ---: | ---: |
| 物理管理器合计 | 1,600 | 18.50 |
| 世界推进 | 1,600 | 16.54 |
| 碰撞与持续接触通知 | 1,600 | 0.51 |
| 场景姿态同步 | 1,600 | 1.31 |
| PSI 阶段 | 880 | 4.83 |
| 更新最近距离查询 | 962 | 5.32 |
| 筛选下一次碰撞事件 | 2,562 | 3.43 |
| 接触求解合计 | 948 | 4.11 |
| 接触检测 | 948 | 1.36 |
| 接触检测后处理（含响应） | 948 | 2.66 |

各计时点有包含关系。世界推进约占物理管理器耗时的 89%，包括 PSI、碰撞查询和接触求解。 [物理实现](physics.md)

启用 `physics-profile` 后，JSON 的 `component_summary` 给出每个组件的累计耗时中位数（`median_total_ms`）和各次调用数（`calls_per_run`）。每次测量的明细在 `runs[].component_timings` 中。

```sh
cargo run --release --offline -p ballance-tas --features physics-profile \
  --example physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
```

## 关卡回放和运行时

### 无界面整关回放

2026-11-21 在关卡原生组装改造前，用常规 Release 构建测量 SR01 `e51759cef1e6`。Virtools 和 `ballance-runtime` 各预热一次后交替测量五次。每次均处理 20,587 个输入后通关，回放事件、首个球状态、计时激活时的球状态与末帧球状态一致。回放循环计入脚本、物理和观测，资源加载、实例构造和起播在计时窗外。

| 运行方式 | 回放循环中位数（ms） | 实测范围（ms） | 回放吞吐（帧/秒） |
| --- | ---: | ---: | ---: |
| Virtools | 2,807.53 | 2,786.27–3,150.96 | 7,333 |
| `ballance-runtime` | 820.33 | 796.50–834.01 | 25,096 |

```sh
# 移去末尾的 --ballance-runtime 即可测默认 Virtools
cargo run --release --offline -p ballance-tas --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 30000 skip-opening until-finish \
  --ballance-runtime
```

### 关卡前缀与资源加载

另一次 `level_benchmark` 用默认 Virtools 回放 SR02 `a0c50cf0d1b4` 的前 1,000 输入，共三次。资源与录制加载耗时 266.29 ms，重建实例的中位数为 4.36 ms，回放中位吞吐为 3,127 帧/秒。

```sh
cargo run --release --offline -p ballance-tas --example level_benchmark -- \
  Level_02 fixtures/tas/SR02_a0c50cf0d1b4.tas 1000 3
```

### 运行时组件耗时

2026-11-21 用 Release 构建和 `runtime-profile` 对照 SR01 `e51759cef1e6`。两种运行时均使用无界面默认配置，`ballance-runtime` 启用了 Level_01 原生组装。各预热一次后交替测量五次，每次处理 20,587 个输入后通关，回放事件与所核对的球状态一致。表中为每次回放累计墙钟耗时的算术平均值。资源加载、起播和帧末观测收集在八个帧阶段之外。

| 帧阶段 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| 帧内资源初始化 | 0.34 | 0.35 |
| 设备和媒体采样 | 2.48 | 6.68 |
| 状态转移与激活 | 2.55 | 1.89 |
| 脚本与机关执行 | 2,121.70 | 259.03 |
| 消息投递 | 4.64 | 4.66 |
| 物理推进与宿主回调 | 356.00 | 337.57 |
| 应用宿主命令 | 1.16 | 0.43 |
| 清理销毁对象 | 10.65 | 10.17 |

`ballance-runtime` 的八个阶段合计 620.78 ms，其中物理推进与宿主回调占 54.4%。脚本与机关执行比同批测量的 Virtools 少 87.8%。

「脚本与机关执行」涵盖顶层入口耗时，以及入口计时区间之外的活动入口查询、派发和计时登记等工作。下面先在每次回放里合并同名实例并计算入口小计，再用阶段总耗时减去入口小计，得到阶段内其余耗时。各项按同一批样本取平均值，「其他顶层入口」包含显示时的舍入差额，使明细能直接加总。 [阶段与入口计时](../virtools-runtime/src/session.rs) · [原生机关派发](../virtools-runtime/src/session/mechanisms.rs)

| 「脚本与机关执行」明细 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| `Gameplay_Ingame` | 371.52 | 90.66 |
| `Gameplay_Energy` | 206.48 | 4.86 |
| `Gameplay_Events` | 66.90 | 8.95 |
| `Event_handler` | 144.85 | 4.00 |
| `Levelinit_build` | 110.57 | 61.96 |
| `Loading_Manager` | 16.47 | 17.13 |
| `P_Extra_Point_MF Script` | 127.64 | 30.55 |
| 奖励小球粒子脚本（`P_Extra_Point_Frame1 script` 至 `P_Extra_Point_Frame6 script`） | 251.47 | 0.03 |
| `Sound_Manager` | 263.47 | 0.00 |
| `Music_Manager` | 99.26 | 0.00 |
| `Gameplay_Sky`、`Ball_Shadow` 和 `P_Extra_Life Anim Script` | 252.01 | 0.00 |
| 其他顶层入口（两边各 30 个名称） | 126.59 | 32.23 |
| **顶层入口小计** | **2,037.23** | **250.37** |
| 阶段内其余耗时 | 84.47 | 8.66 |
| **脚本与机关执行合计** | **2,121.70** | **259.03** |

JSON 的 `runtime_profile.phases` 中，`run_mechanisms` 是阶段合计。`runtime_profile.scripts` 列出全部顶层入口，按 `name` 合并同名实例即可得到各组耗时。 [无界面配置](../ballance-tas/src/environment.rs)

```sh
# Virtools
cargo run --release --offline -p ballance-tas --features runtime-profile \
  --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 30000 skip-opening until-finish

# ballance-runtime
cargo run --release --offline -p ballance-tas --features runtime-profile \
  --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 30000 skip-opening until-finish \
  --ballance-runtime
```

### 原生运行时热点优化

2026-11-22 用同一份 v2 关卡包和 SR01 `e51759cef1e6` 对照优化前后的无界面 `ballance-runtime`。两边各预热一次后交替测量五对。表中是累计墙钟耗时的中位数。整关计时从第一个 TAS 输入开始，到通关后结束。另用逐帧观测对照两份构建，20,587 个输入的记录完全一致。

| 测量项 | 改动前（ms） | 改动后（ms） |
| --- | ---: | ---: |
| 设备和媒体采样 | 8.86 | 5.07 |
| `Gameplay_Ingame` | 126.95 | 122.51 |
| `Levelinit_build` | 80.02 | 80.48 |
| `Loading_Manager` | 26.56 | 23.04 |
| `P_Extra_Point_MF Script` | 41.97 | 40.34 |
| 脚本与机关执行合计 | 356.36 | 355.15 |
| 消息投递 | 6.70 | 6.60 |
| 物理推进与宿主回调 | 462.95 | 473.32 |
| 清理销毁对象 | 14.01 | 14.12 |
| **带插桩的整关回放** | **888.05** | **894.77** |

媒体采样五对均下降，中位数降低 42.8%。整关的两组实测范围分别是 871.32–967.43 ms 和 876.58–950.45 ms。测量时同机有其他进程运行，其余组件与整关的差异仍落在本批样本的波动内。

玩法扫描沿用 `Gameplay.nmo` 的每帧组迭代和即时检测，只缓存静态网格的局部包围盒，检测时仍取实时姿态。模板复制沿用 `CKDependenciesContext::Copy` 的依赖重映射，直接绑定复制好的活动参数。奖励球按 `Extra.cpp` 逐帧旋转并归一化，在无界面模式下通过同一次对象查询读取和写回平移。音频按 `WavePlay.cpp` 的播放状态推进完成信号，静音时仅推进活动时钟。物理宿主按 `CKIpionManager::UpdateObjectWorldMatrix` 写入活跃刚体姿态，无父子关联的实体直接写世界矩阵。

另开详细计时单测一次。JSON 的 `runtime_profile.components` 中，`depth_scan` 执行 20,476 次，累计 17.62 ms，`ball_scan` 执行 19,653 次，累计 8.69 ms。两项覆盖扫描节点，计入 `Gameplay_Ingame`。共享的 `object_copy` 路径在整关执行 18 次，累计 37.81 ms。物理世界推进、接触通知和场景同步的分项见本页「物理组件耗时」。

```sh
# 对改动前后的源码分别运行
cargo run --release --offline -p ballance-tas --features gui,runtime-profile \
  --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 30000 skip-opening until-finish \
  --ballance-runtime

# 单独打开详细计时
BALLANCE_RUNTIME_DETAIL_PROFILE=1 \
  cargo run --release --offline -p ballance-tas --features gui,runtime-profile \
  --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 30000 skip-opening until-finish \
  --ballance-runtime
```

### 奖励点小球状态机

另用 SR01 `e51759cef1e6` 配对比较改动前后的无界面 `ballance-runtime`。两组使用 `runtime-profile`，各预热一次后交替测量五对。每次处理 20,587 个输入后通关，回放事件和所核对的球状态一致。

| 测量项 | 改动前中位数（ms） | 改动后中位数（ms） |
| --- | ---: | ---: |
| `P_Extra_Point_MF Script`（四个实例累计） | 69.01 | 32.19 |
| 脚本与机关执行 | 298.57 | 264.71 |
| 带插桩的整关回放 | 878.69 | 839.82 |

四个奖励点累计执行 60,316 次，其中 54,519 次直接推进控制器或距离检查的倒计时，120,474 次小球更新只写入世界平移。主入口耗时下降 53.4%，五对样本均下降。这份录制主要覆盖绕转和距离检查。另一份 SR01 的定向测试覆盖散开、拾取和逐帧计分。 [奖励点实现](ballance-runtime.md#奖励分数与生命)

```sh
# 对改动前后的源码分别运行
cargo run --release --offline -p ballance-tas --features runtime-profile \
  --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 30000 skip-opening until-finish \
  --ballance-runtime

cargo test --release --offline -p ballance-tas --test original_game \
  rust_sr01_reward_satellite_pickup_matches_virtools -- --exact
```

### Level_01 场景组装

在无界面 `ballance-runtime` 中，用同一个 Release 插桩构建交替回放 SR01 的前 1,200 个输入。对照使用一份未部署 `Level_01.assembly.json` 的资产副本。各预热一次再测量五次，比较 `Levelinit_build` 入口 98 次调用的累计墙钟耗时。加载完成、开始计时的帧及核对的球状态一致。

| 关卡加载方式 | 累计耗时中位数（ms） | 实测范围（ms） |
| --- | ---: | ---: |
| 场景包机关表 | 61.68 | 56.06–81.75 |
| Rust 组装器 | 61.33 | 52.36–67.34 |

这组样本的波动超过了中位数差异。计时窗口仍包含实例复制、物理注册和媒体准备。下面的回放在第 1,200 个输入停止，并在 JSON 中输出入口计时。 [组装器实现](ballance-runtime.md#level_01-场景组装)

```sh
cargo run --release --offline -p ballance-tas --features runtime-profile \
  --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 1200 skip-opening --ballance-runtime
```

### v2 关卡包

2026-11-22 在同一个 Release 构建中对照 Level_01 的 v1 资产和 v2 关卡包。各预热一次，再交替测量五对。资源加载从读取场景包开始，到 Core 建立资源目录和物理缓存为止。首次加载时内存里没有已绑定的共享包，系统文件缓存已预热。尺寸含 v1 组装 JSON 或 v2 共享包。规则文件相同。

| 项目 | v1 | v2 |
| --- | ---: | ---: |
| 资产磁盘大小 | 3.94 MB | 2.49 MB |
| 解压后数据大小 | 28.61 MB | 14.56 MB |
| 首次加载中位数 | 201.49 ms | 79.22 ms |

保留共享目录后，再加载 Level_01 的中位数为 19.60 ms。另导出 Level_02，可复用同一个共享包及已绑定的 `Gameplay` 资源。

同一批构建还用 SR01 的前 1,200 个输入对照 `Levelinit_build`，两种格式的加载完成、关卡开始、计时启用帧及核对的球状态一致。入口累计耗时中位数从 125.15 ms 变为 91.32 ms，五对样本中有两对更快，装配耗时仍随样本波动。 [组装与包格式](ballance-runtime.md#原生场景包与机关状态机)

```sh
cargo run --release --offline -p ballance-core --example native_pack_benchmark -- \
  /path/to/v1-assets assets 1

cargo run --release --offline -p ballance-tas --features runtime-profile \
  --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 1200 skip-opening --ballance-runtime
```

## GUI 与渲染

### Player 窗口帧率

2026-11-23 在 Apple M4 Pro 上测量 Metal 窗口约 80 FPS 的现象。下表是接入垂直同步开关后的 Virtools 主菜单历史对照。两次都选取聚焦窗口的稳定片段，3D 视口为 2,400 × 1,800 像素，垂直同步和软件帧率上限均关闭。耗时是主线程和渲染线程的墙钟计时。

| 测量项 | 相机改动前 | 复用 3D 画面的实验版本 |
| --- | ---: | ---: |
| 窗口循环吞吐（帧/秒） | 82.7 | 80.5 |
| 渲染提交中位数（ms） | 0.98 | 0.72 |
| 主线程帧耗时中位数（ms） | 1.10 | 0.98 |
| 获取交换链图像中位数（ms） | 6.21 | 6.72 |

复用 3D 画面的实验缩短了提交耗时，整窗口吞吐仍受交换链等待限制。采样在 `CAMetalLayer::nextDrawable` 中看到等待，Metal 日志确认关闭垂直同步后启用了 `Immediate`。240 FPS 上限下的一段聚焦主菜单实测约 81 FPS。相机改动前约 364 FPS 的录档取自进入主菜单前的启动画面。缺少接入垂直同步开关前同一主菜单的采样，无法用这些数据定位当初跌幅的触发改动。

另一轮使用 `ballance-runtime` 的双缓冲实验在聚焦主菜单测得 214.9 FPS，获取交换链图像的中位数为 0.72 ms。独立 Metal 探针里开启垂直同步后，双缓冲一轮后半段约为 60 FPS，三缓冲一轮约为 120 FPS。当前恢复原相机渲染路径和默认缓冲数量。恢复后的主菜单吞吐与 240 FPS 上限尚未重测。

```sh
BALLANCE_PLAYER_FRAME_PROFILE=/tmp/ballance-player-unlimited.jsonl \
BALLANCE_PLAYER_PROFILE_LIMIT=0 \
  cargo run --release --offline -p ballance-player

BALLANCE_PLAYER_FRAME_PROFILE=/tmp/ballance-player-240.jsonl \
BALLANCE_PLAYER_PROFILE_LIMIT=240 \
  cargo run --release --offline -p ballance-player
```

### 画面准备的 CPU 耗时

在 Apple M4 Pro 上用 `profile_presentation` 从 HS01 输入 900 开始回放，以 60 Hz 驱动更新，丢弃前 30 帧后统计 300 次显示更新。测试含模拟和渲染提交前的 CPU 准备。下表保留了按组件拆分的一轮测量。

| 组件 | P50（ms） | P95（ms） |
| --- | ---: | ---: |
| 回放模拟 | 0.447 | 0.923 |
| 场景与网格同步 | 0.422 | 0.539 |
| Sprite | 0.030 | 0.040 |
| 粒子 | 0.013 | 0.023 |
| 天空 | 0.004 | 0.015 |
| 灯光 | 0.002 | 0.006 |
| 相机 | 0.001 | 0.005 |
| 音频状态同步 | 0.001 | 0.004 |
| UI | 0.005 | 0.022 |
| 绘图准备合计 | 0.480 | 0.641 |
| 含模拟总计 | 0.936 | 1.521 |

`profile_startup` 的一轮历史测量中，HS01 重建约 4.38 ms，起播期间单次更新最长 26.91 ms，起播后的前 30 个输入中最长一次为 34.08 ms。

```sh
cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_presentation -- --ignored --nocapture

cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_startup -- --ignored --nocapture
```

### 离屏 GPU 绘制

在同一台 Apple M4 Pro 上以 Metal 绘制 1,280 × 960 的 HS01 视口。按不透明、Alpha 测试和半透明的原有顺序在同一个 GPU 绘制通道中提交网格，避免通道之间重复读写颜色和深度缓冲区。天空可将多重采样颜色直接解析到视口纹理，省掉一次全屏拷贝。关卡相机独立清除深度，并按原有 Alpha 合成规则绘制到天空之上。Vulkan 使用 Bevy 通用通道。

每套运行时分别做两组交替测量，两种 Metal 路径使用同一版场景同步。单帧 P50 取预热后的 180 次绘制，再取两轮的中位数。吞吐固定在输入 1,320 的画面，实际绘制 240 帧，每 8 帧等待一次 GPU 完成。测试范围包括场景同步、渲染准备、提交和 GPU 绘制。窗口呈现、界面合成和垂直同步另有独立采样。

| 运行时 | 测量项 | Bevy 通用通道 | 优化后的 Metal 通道 |
| --- | --- | ---: | ---: |
| Virtools | 场景同步到提交 P50（ms） | 3.093 | 2.948 |
| Virtools | 场景同步到 GPU 完成 P50（ms） | 5.766 | 5.568 |
| Virtools | 吞吐（帧/秒） | 300.6 | 328.8 |
| `ballance-runtime` | 场景同步到提交 P50（ms） | 3.046 | 3.012 |
| `ballance-runtime` | 场景同步到 GPU 完成 P50（ms） | 5.726 | 5.612 |
| `ballance-runtime` | 吞吐（帧/秒） | 306.1 | 322.4 |

HS01 在两套运行时下的五个回放观测逐字节一致。截图仅出现通用通道两次采样之间也有的微小波动，单通道最大差值为 2/255。SR10 在 Virtools 下的五个截图与观测逐字节一致。本地 `ballance-runtime` 资源包涵盖 Level 01。

```sh
BALLANCE_GPU_BENCH_STOCK_PASSES=1 \
BALLANCE_GPU_BENCH_OUT=/tmp/ballance-gpu-stock.json \
BALLANCE_GPU_BENCH_CAPTURES=/tmp/ballance-gpu-stock \
  cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_gpu_lifecycle -- --ignored --nocapture

BALLANCE_GPU_BENCH_OUT=/tmp/ballance-gpu-fused.json \
BALLANCE_GPU_BENCH_CAPTURES=/tmp/ballance-gpu-fused \
  cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_gpu_lifecycle -- --ignored --nocapture
```

两条命令默认使用 Virtools。两次都加 `BALLANCE_GPU_BENCH_NATIVE=1` 可对照 `ballance-runtime`。输出目录包含输入 160、480、900、1,320 和 2,200 的 RGBA 像素和回放观测。使用 Virtools 时，指定 `BALLANCE_GPU_BENCH_LEVEL=10` 和 `BALLANCE_GPU_BENCH_TAS="$PWD/fixtures/tas/SR10_911644d21ff8.tas"` 可用同样的方式检查 SR10。

### 渲染分阶段诊断

在 Apple M4 Pro 的 HS01 离屏测量中，1,280 × 960 视口的渲染准备和提交区段中位数分别约为 0.66 和 0.53 ms。准备阶段包含渲染队列与 GPU 绑定等 CPU 工作。提交阶段是 CPU 墙钟计时。

GPU 阶段用 Metal 绘制通道首尾的时间戳测量。固定在 HS01 输入 1,320 时，1,280 × 960 下天空绘制的中位耗时约 0.28 ms。2,560 × 1,920 下的两轮诊断中，天空绘制的中位数为 0.76 至 1.00 ms，关卡绘制为 1.25 至 1.66 ms。两轮高分辨率关卡采样分别取得 29 和 26 个有效读数，每轮共 32 次。低分辨率的关卡样本有效读数较少。报告用 `null` 标记无效时间戳，GPU 通道计时单独跑在吞吐测量之后。

游戏相机和天空相机只在变换或投影实际变化时写回 Bevy。奖励精灵和粒子只在变换或可见性变化时更新实体组件，粒子网格内容相同时复用 GPU 上的资源。

HS01 的 Virtools 离屏对照保留了上节的 Metal 绘制通道。每个分辨率交替测量两组，吞吐取两轮的中位数。

| 视口 | 优化前（帧/秒） | 优化后（帧/秒） | 提升 |
| --- | ---: | ---: | ---: |
| 1,280 × 960 | 323.1 | 333.2 | 3.1% |
| 2,560 × 1,920 | 304.7 | 324.5 | 6.5% |

提升来自固定回放输入、连续提交的吞吐测量。逐帧等待 GPU 完成的测试尚未观察到稳定降幅。HS01 在两套运行时下以及 SR10 在 Virtools 下的回放观测均逐字节一致。截图中可见的少量色阶波动也出现在此前的渲染对照中。

```sh
BALLANCE_GPU_BENCH_SCALE=2 \
BALLANCE_GPU_BENCH_DIAGNOSTICS=1 \
BALLANCE_GPU_BENCH_TRACE=/tmp/ballance-gpu-stages.jsonl \
BALLANCE_GPU_BENCH_OUT=/tmp/ballance-gpu-stages.json \
  cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_gpu_lifecycle -- --ignored --nocapture
```

### 实际窗口采集

以下来自 SR12 的 GUI 掉帧诊断，窗口目标为 1,780 × 1,547，取窗口聚焦、起播完成后的 2 倍速回放样本。诊断保留掉帧或回放积压周围的片段，主线程有 759 个样本，各渲染区段有 756 至 758 个样本。主线程与渲染线程可并行，区段的分位数不能相加。

| 区段 | P50（ms） | P95（ms） |
| --- | ---: | ---: |
| 画面帧间隔 | 8.325 | 8.650 |
| 主线程帧耗时 | 2.239 | 2.516 |
| 场景同步 | 0.993 | 1.079 |
| UI | 0.227 | 0.265 |
| 变换传播等更新后处理 | 0.643 | 0.737 |
| 渲染资产准备 | 0.293 | 0.523 |
| 获取交换链图像阶段 | 5.971 | 6.305 |
| 渲染队列与准备 | 0.706 | 0.846 |
| 管线编译区段 | 0.031 | 0.039 |
| 渲染提交区段 | 0.984 | 1.177 |

获取交换链图像是该样本中最大的渲染线程等待区段。这些时间来自 CPU 墙钟，包含提交和呈现过程中的等待。GPU 执行时间需要单独采集。

```sh
# macOS GUI 实际窗口采集
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-gui -- \
  --assets assets --renderer metal --tas fixtures/tas/SR12_9354091d7b91.tas \
  --play --profile replay.jsonl
```
