# 性能基准

本页记录 Apple M4 Pro、macOS 15.7.7 上的 Release 构建测量。最近一次复测（2026-12-01）使用 Rust 1.100.0。帧/秒按所处理的模拟输入或测试帧计数，PSI 是物理世界内部的固定步进。GUI 的画面帧间隔另行记录。

所有命令均从仓库根目录运行。比较构建时交替运行同一负载，先核对输入数、状态或观测哈希，以及能取得的 PSI 步数和接触计数，再比较吞吐。[一致性检测](consistency.md#一致性检测)

## 物理后端

### 合成物理负载

2026-12-01 复测。`world_benchmark` 在每个测试帧内计时世界推进和动态刚体矩阵读取。普通凸体使用 8 顶点立方体，密集凸体使用 128 顶点凸包。两种凸体负载都包含一个活动凸体和一个固定凸体。

| 合成负载 | 每组帧数 | 组数 | 中位吞吐（帧/秒） | 每帧耗时（μs） |
| --- | ---: | ---: | ---: | ---: |
| 球与固定三角网格 | 96,000 | 3 | 1,265,017 | 0.79 |
| 普通凸体 | 96,000 | 3 | 300,201 | 3.33 |
| 密集凸体 | 96,000 | 3 | 317,586 | 3.15 |
| 密集凸体长跑 | 160,000 | 5 | 319,317 | 3.13 |

```sh
cargo run --release --offline -p ballance-tas --example world_benchmark -- 96000
cargo run --release --offline -p ballance-tas --example world_benchmark -- 96000 sphere
cargo run --release --offline -p ballance-tas --example world_benchmark -- 160000 dense-convex
```

### 实际关卡物理阶段

`physics_benchmark` 对 Env_A 回放窗口计时，包含物理管理器、碰撞回调和场景姿态同步。脚本、资源加载、起播和观测序列化在计时窗外。每个窗口重复三次。下表为 2026-12-01 用 Rust 1.100.0 复测的结果（含无锁查询缓存、`first_event` 最小堆与脏对增量更新）。

| 关卡窗口 | 每次输入数 | 每次 PSI 步数 | 中位吞吐（帧/秒） | 单帧 P95（ms） | 最大活跃动态刚体数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| HS01，从输入 900 起 | 1,600 | 880 | 159,160 | 0.020 | 1 |
| HS12，从输入 33,000 起 | 3,500 | 1,925 | 3,737 | 0.721 | 37 |

HS12 窗口启用 `physics-profile` 后，3,500 个输入的物理管理器耗时中位数为 981.77 ms。其中接触检测为 140.10 ms，检测后的接触响应为 394.99 ms，最早碰撞事件查询降至 242.36 ms（优化前 272.80 ms）。

```sh
cargo run --release --offline -p ballance-tas --example physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
cargo run --release --offline -p ballance-tas --example physics_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 33000 3500 3 env-a
```

### 物理组件耗时

2026-12-01 用分项计时构建，重复运行上面的 HS01 Env_A 1,600 输入窗口三次。下表为各计时点累计耗时的中位数。三次的逐帧观测哈希、PSI 步数与各组件调用次数都与本节常规构建一致。

| 物理组件 | 调用次数 | 累计耗时（ms） |
| --- | ---: | ---: |
| 物理管理器合计 | 1,600 | 11.07 |
| 世界推进 | 1,600 | 10.21 |
| 碰撞与持续接触通知 | 1,600 | 0.31 |
| 场景姿态同步 | 1,600 | 0.43 |
| PSI 阶段 | 880 | 2.99 |
| 更新最近距离查询 | 962 | 3.23 |
| 筛选下一次碰撞事件 | 2,562 | 2.05 |
| 接触求解合计 | 948 | 2.60 |
| 接触检测 | 948 | 0.91 |
| 接触检测后处理（含响应） | 948 | 1.63 |

各计时点有包含关系。世界推进约占物理管理器耗时的 92.2%，包括 PSI、碰撞查询和接触求解。

启用 `physics-profile` 后，JSON 的 `component_summary` 给出每个组件的累计耗时中位数（`median_total_ms`）和各次调用数（`calls_per_run`）。每次测量的明细在 `runs[].component_timings` 中。

```sh
cargo run --release --offline -p ballance-tas --features physics-profile \
  --example physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
```

## 关卡回放和运行时

### 无界面整关回放

2026-11-30 用常规 Release 构建复测 SR01 `e51759cef1e6`。Virtools 和 `ballance-runtime` 各预热一次后交替测量五次。每次均处理 20,587 个输入后通关，回放事件、首个球状态、计时激活时的球状态与末帧球状态一致。回放循环计入脚本、物理和观测，资源加载、实例构造和起播在计时窗外。

| 运行方式 | 资源加载（ms） | 回放循环中位数（ms） | 实测范围（ms） | 回放吞吐（帧/秒） |
| --- | ---: | ---: | ---: | ---: |
| Virtools | 256.36 | 1,876.27 | 1,871.53–1,980.89 | 10,972 |
| `ballance-runtime` | 254.79 | 309.09 | 306.51–312.60 | 66,606 |

`ballance-runtime` 的中位吞吐为同构建 Virtools 的 6.07 倍。

```sh
# 移去末尾的 --ballance-runtime 即可测默认 Virtools
cargo run --release --offline -p ballance-tas --example rust_replay -- \
  assets fixtures/tas/SR01_e51759cef1e6.tas 1 - 30000 skip-opening until-finish \
  --ballance-runtime
```

### 关卡前缀与资源加载

2026-11-30 复测 `level_benchmark`，用默认 Virtools 回放 SR02 `a0c50cf0d1b4` 的前 1,000 输入，共三次。资源与录制加载耗时 270.28 ms，重建实例的中位数为 3.57 ms，回放中位吞吐为 4,881 帧/秒。

```sh
cargo run --release --offline -p ballance-tas --example level_benchmark -- \
  Level_02 fixtures/tas/SR02_a0c50cf0d1b4.tas 1000 3
```

### 运行时组件耗时

2026-11-30 用 Release 构建和 `runtime-profile` 对照 SR01 `e51759cef1e6`。两种运行时均使用无界面默认配置，`ballance-runtime` 启用了 Level_01 原生组装。各预热一次后交替测量五次，每次处理 20,587 个输入后通关，回放事件与所核对的球状态一致。表中为每次回放累计墙钟耗时的算术平均值。资源加载、起播和帧末观测收集在八个帧阶段之外。

| 帧阶段 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| 帧内资源初始化 | 0.35 | 0.34 |
| 设备和媒体采样 | 2.14 | 0.43 |
| 状态转移与激活 | 2.33 | 0.60 |
| 脚本与机关执行 | 1,603.57 | 59.41 |
| 消息投递 | 3.21 | 2.01 |
| 物理推进与宿主回调 | 291.17 | 263.66 |
| 应用宿主命令 | 0.66 | 0.39 |
| 清理销毁对象 | 7.69 | 6.13 |

`ballance-runtime` 的八个阶段合计 332.96 ms，其中物理推进与宿主回调占 79.2%。

「脚本与机关执行」涵盖顶层入口耗时，以及入口计时区间之外的活动入口查询、派发和计时登记等工作。下面先在每次回放里合并同名实例并计算入口小计，再用阶段总耗时减去入口小计，得到阶段内其余耗时。各项按同一批样本取平均值，「其他顶层入口」包含显示时的舍入差额，使明细能直接加总。 [阶段与入口计时](../ballance-runtime/src/runtime/mod.rs) · [原生机关派发](../ballance-runtime/src/runtime/tick.rs)

| 「脚本与机关执行」明细 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| `Gameplay_Ingame` | 317.11 | 5.94 |
| `Gameplay_Energy` | 103.13 | 2.77 |
| `Gameplay_Events` | 62.86 | 0.84 |
| `Event_handler` | 81.29 | 0.07 |
| `Levelinit_build` | 80.38 | 14.93 |
| `Loading_Manager` | 32.02 | 20.58 |
| `P_Extra_Point_MF Script` | 82.69 | 5.41 |
| 奖励小球粒子脚本（`P_Extra_Point_Frame1 script` 至 `P_Extra_Point_Frame6 script`） | 223.67 | 0.01 |
| `Sound_Manager` | 207.77 | 0.00 |
| `Music_Manager` | 70.86 | 0.00 |
| `Gameplay_Sky`、`Ball_Shadow` 和 `P_Extra_Life Anim Script` | 181.75 | 0.00 |
| 其他顶层入口（两边各 30 个名称） | 107.36 | 5.15 |
| **顶层入口小计** | **1,550.89** | **55.70** |
| 阶段内其余耗时 | 52.68 | 3.71 |
| **脚本与机关执行合计** | **1,603.57** | **59.41** |

2026-11-30 同步开启 `BALLANCE_RUNTIME_DETAIL_PROFILE=1` 单测：`depth_scan`（20,476 次）已降至 0.45 ms，`ball_scan`（19,653 次）已降至 1.12 ms；SR01 前 1,200 帧的 `Levelinit_build`（98 次调用，5 次中位数）已从早期 61.33 ms 降至 14.12 ms（范围 13.83–15.55 ms）。

JSON 的 `runtime_profile.phases` 中，`run_gameplay` 是关卡逻辑的阶段合计。此处早期报告中该项名为 `run_mechanisms`。`runtime_profile.scripts` 列出全部顶层入口，按 `name` 合并同名实例即可得到各组耗时。 [无界面配置](../ballance-tas/src/environment.rs)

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

### 无头并行搜索与 PGO 构建（2026-11-30）

2026-11-30 在 Apple Silicon ARM64 上以 HS01 `6f53e941c213`（23,250 输入帧）测量原生无头搜索链路。标准 `--release` 默认启用 Thin LTO 与热 crate 单代码生成单元（`codegen-units = 1`）；最高吞吐使用工作区 `--profile perf`（Fat LTO + `panic = "abort"`）配合 [PGO 构建脚本](../tools/build_pgo.sh)（`-C target-cpu=native` + `llvm-profdata`）。

`search_replay rules` 在常驻进程内预热 1 轮后连续回放 5 轮完整 HS01（含冷加载与起播），取中位数；`branch_probe` 从输入 4,390 的 `SimulationCheckpoint<SearchTracker>` 跨线程并行评估 16 条完整后缀（16 × 18,860 帧）以及 200 次 `restore_checkpoint + 1 step` 的恢复延迟。全部优化经 13 关 35-TAS `native_checkpoint`（21/21，含第 12 关 UFO 结局）与 HS01 Env_A `physics_benchmark` 观测哈希 `7434867b3fc9207d2ecacafb88df9a4c06e87f3b2936972e552ac3762bd16c2c` 核对一致。

| 测量项 | `--release`（Thin LTO） | `--profile perf` + PGO（Native CPU） |
| --- | ---: | ---: |
| `search_replay rules`（5 次中位数，23,250 帧） | 389.9 ms（59,624 帧/秒） | 383.2 ms（60,669 帧/秒，最低 376.3 ms） |
| `branch_probe` 1 线程（16 × 18,860 帧） | 4.209 s（71,696 帧/秒） | 3.880 s（77,782 帧/秒） |
| `branch_probe` 4 线程（16 × 18,860 帧） | 1.087 s（277,595 帧/秒） | 1.008 s（299,442 帧/秒） |
| `branch_probe` 8 线程（16 × 18,860 帧） | 0.555 s（543,601 帧/秒） | 0.517 s（583,232 帧/秒） |
| `restore_checkpoint` 200× + 1 步（1 线程） | 6.79 ms（0.0339 ms/次） | 7.08 ms（0.0354 ms/次） |
| `restore_checkpoint` 200× + 1 步（8 线程） | 5.93 ms（0.0297 ms/次） | 6.68 ms（0.0334 ms/次） |

在 `x86_64` 主机上，还可向脚本传递 `--features x87-native` 以在关键 PC64 运算中使用硬件 x87 指令。 [构建配置](../Cargo.toml) · [并行搜索示例](../ballance-tas/examples/branch_probe.rs)

```sh
# 构建 PGO + Fat LTO + native CPU 二进制
tools/build_pgo.sh

# 在 x86_64 上额外启用硬件 x87 后端
tools/build_pgo.sh --features x87-native

# 运行 8 线程并行分支搜索示例
target/perf/examples/branch_probe fixtures/tas/HS01_6f53e941c213.tas 4390 --threads 8
```

## 存储与恢复回放状态

2026-11-30 使用 `checkpoint_benchmark`（常规 `--release` 构建，Rust 1.100.0，Apple M4 Pro）测量原生 `SimulationCheckpoint<SearchTracker>` 的存储、就地恢复、长距回滚、实例克隆与多线程并发恢复耗时。每组场景重复 3 轮取中位数，并在计时外校验：从检查点恢复后连续推进 200 帧的全场刚体位姿、速度、休眠状态与帧事件 SHA-256 与未中断运行完全一致（HS01 `d5febf651711500d...`，HS12 `8500cc919bfa8c44...`）。

测量选取两类代表性负载：
- **HS01（Level_01，输入 4,390）**：常规单球场景（46 个刚体、1 个活跃动态刚体、26 个持续接触）。
- **HS12（Level_12，输入 34,000）**：复杂多刚体场景（97 个刚体、28 个活跃动态刚体、84 个持续接触）。

### 单线程存储、恢复与克隆

单次测量先预热，再统计 500 次操作（长距回滚为推进 200 帧后执行 50 次恢复）的延迟分位数与平均吞吐。

| 场景 | 操作 | P50（μs） | P95（μs） | 吞吐（次/秒） |
| --- | --- | ---: | ---: | ---: |
| HS01（输入 4,390） | 存储检查点 `checkpoint()` | 28.0 | 32.4 | 35,009 |
| HS01（输入 4,390） | 前进 1 帧后就地恢复 `restore_checkpoint()` | 21.1 | 23.9 | 46,490 |
| HS01（输入 4,390） | 前进 200 帧后回滚 `restore_checkpoint()` | 20.9 | 25.6 | 46,594 |
| HS01（输入 4,390） | 克隆新实例 `clone_simulation()` | 27.4 | 30.9 | 35,249 |
| HS12（输入 34,000） | 存储检查点 `checkpoint()` | 55.0 | 61.1 | 17,840 |
| HS12（输入 34,000） | 前进 1 帧后就地恢复 `restore_checkpoint()` | 55.0 | 67.4 | 17,655 |
| HS12（输入 34,000） | 前进 200 帧后回滚 `restore_checkpoint()` | 146.0 | 240.8 | 6,164 |
| HS12（输入 34,000） | 克隆新实例 `clone_simulation()` | 55.0 | 60.4 | 17,838 |

得益于物理宽相碰撞包围盒、运行时脚本实例与场景页的 `Arc` 写时复制（CoW）共享以及就地复用容器缓冲，HS01 前进 200 帧后的回滚耗时与 1 帧恢复基本持平（约 20.9 μs，仅占 200 帧推进均值 0.85 ms 的 2.5%）。HS12 在推进 200 帧期间有大量活跃刚体、接触映射与场景页发生写时复制，回滚耗时升至 146.0 μs，仍仅占对应 200 帧推进均值 82.11 ms 的 0.18%。

### 多线程并发恢复

各工作线程预先通过 `clone_simulation()` 创建线程局部实例，在栅栏同步后共享同一份只读 `Send + Sync` 检查点，合计执行 800 次 `restore_checkpoint() + step_headless()`（1 步），最后校验全部线程末态哈希一致。

| 线程数 | HS01 墙钟耗时（μs/次） | HS01 聚合吞吐（次/秒） | HS12 墙钟耗时（μs/次） | HS12 聚合吞吐（次/秒） |
| --- | ---: | ---: | ---: | ---: |
| 1 线程 | 28.8 | 34,749 | 354.3 | 2,822 |
| 4 线程 | 10.9 | 91,493 | 106.4 | 9,402 |
| 8 线程 | 9.9 | 100,768 | 63.3 | 15,796 |

HS01 单步推进极短，8 线程紧密循环恢复同一检查点时受共享 `Arc` 原子引用计数争用限制，吞吐在 4–8 线程（约 10.1 万次/秒）附近趋于饱和；而在包含长后缀模拟的实际分支搜索中（见上节 `branch_probe`），8 线程仍呈接近线性的 7.5 倍扩展。HS12 单步计算更重，8 线程下 `restore + 1 步` 达到 5.60 倍扩展（15,796 次/秒）。 [检查点基准示例](../ballance-tas/examples/checkpoint_benchmark.rs) · [核心 API：原生帧末检查点](core-api.md#原生帧末检查点与并行搜索)

```sh
cargo run --release --offline -p ballance-tas --example checkpoint_benchmark -- \
  Level_01 fixtures/tas/HS01_6f53e941c213.tas 4390 500 200

cargo run --release --offline -p ballance-tas --example checkpoint_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 34000 500 200
```

## GUI 与渲染

GUI 性能测量分为三层：无 GPU 依赖的 CPU 画面准备与起播剖析、无窗口干扰的离屏 Metal GPU 渲染基准，以及含交换链与垂直同步的实际窗口采集。渲染端通过 `SceneContext` 视觉脏列表增量同步、静态关卡网格按材质合批（成员变动时自动降级）、按需写回 Bevy 渲染资产（避免未变更目标纹理/材质/网格触发每帧脏事件）以及 HUD 主题与排版缓存来压低每帧 CPU 开销。

### 画面准备的 CPU 耗时与起播

2026-12-01 在 Apple M4 Pro（Release 构建）上运行 `profile_presentation`，从 HS01 输入 900 起以 60 Hz 驱动默认回放（每显示帧约推进 4 个输入），预热 30 帧后统计 300 帧稳态数据。静态合批后场景网格实体由 345 降至 218 个，每帧平均仅发生 2.0 次变换写回。

| 组件 | P50（ms） | P95（ms） |
| --- | ---: | ---: |
| 场景与网格同步 | 0.016 | 0.023 |
| Sprite | 0.013 | 0.017 |
| 粒子 | 0.011 | 0.015 |
| UI（egui） | 0.008 | 0.016 |
| 天空 | 0.004 | 0.008 |
| 灯光 | 0.001 | 0.002 |
| 音频状态同步 | 0.001 | 0.004 |
| 相机 | 0.001 | 0.002 |
| **绘图准备合计（不含模拟）** | **0.056** | **0.085** |
| 回放模拟（默认 Virtools，约 4 输入/帧） | 2.582 | 3.035 |
| **含模拟总计** | **2.649** | **3.134** |

同日 `profile_startup`（7 ms/帧工作预算）测得：HS01 重建实例耗时 10.67 ms，起播阶段单次更新峰值 24.96 ms，起播后前 30 个输入单次更新峰值 25.53 ms。

```sh
cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_presentation -- --ignored --nocapture

cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_startup -- --ignored --nocapture
```

### 离屏 Metal GPU 绘制

2026-12-01 在 Apple M4 Pro 上运行 `profile_gpu_lifecycle`，不创建系统窗口，直接驱动 Metal 渲染管线。优化后的 Metal 融合通道按不透明、Alpha 测试与半透明原顺序在同一绘制通道内提交 3D 网格，并将天空多重采样颜色直接解析到视口纹理，避免通道间重复读写颜色/深度缓冲；关卡相机独立清除深度并按原 Alpha 合成规则绘制于天空之上（Vulkan 后端使用 Bevy 通用通道）。

每项配置交替测量两轮取中位数。单帧延迟取预热后 180 帧的 P50；连续吞吐固定在输入 1,320 的画面绘制 240 帧（每 8 帧等待一次 GPU 完成），覆盖场景同步、渲染准备、命令提交与 GPU 执行（注意该离屏基准为确定性而禁用了 `PipelinedRenderingPlugin`，主线程与渲染线程串行执行）。`ballance-runtime` 已支持全部 13 关，下表同时覆盖 HS01 与 SR10 原生关卡。

| 关卡与视口 | 运行时 | 绘制通道 | 同步到提交 P50（ms） | 同步到 GPU 完成 P50（ms） | 连续吞吐（帧/秒） |
| --- | --- | --- | ---: | ---: | ---: |
| HS01，1,280 × 960 | `ballance-runtime` | Bevy 通用通道 | 2.040 | 3.439 | 488.6 |
| HS01，1,280 × 960 | `ballance-runtime` | 优化 Metal 融合通道 | 2.001 | 3.387 | 572.7 |
| HS01，1,280 × 960 | Virtools | Bevy 通用通道 | 2.067 | 3.607 | 547.7 |
| HS01，1,280 × 960 | Virtools | 优化 Metal 融合通道 | 1.947 | 3.329 | 571.9 |
| HS01，2,560 × 1,920 | `ballance-runtime` | 优化 Metal 融合通道 | 1.926 | 4.500 | 582.2 |
| SR10，1,280 × 960 | `ballance-runtime` | 优化 Metal 融合通道 | 1.900 | 3.381 | 625.2 |

启用 `BALLANCE_GPU_BENCH_TRACE` 对 HS01 1,280 × 960 连续吞吐末 240 帧分阶段剖析显示：主线程 `frame`（含 `post_update`）P50 为 0.288 ms（P95 0.362 ms），渲染线程合计（`render_assets` 0.085 ms + `render_prepare` 0.466 ms + `render_submit` 0.382 ms + `pipeline_compile` / `surface_acquire`）P50 为 0.976 ms（均值 0.991 ms，P95 1.147 ms）。实际窗口启用 Bevy 流水线渲染（主线程与渲染线程并行）时，理论瓶颈在 ~1,000 FPS 线附近，远低于 360 Hz 显示器 2.78 ms 的单帧预算。

启用 `BALLANCE_GPU_BENCH_DIAGNOSTICS=1` 后，Metal 绘制通道首尾时间戳（输入 1,320，32 次采样）显示纯 GPU 绘制时间远低于 CPU 渲染提交与同步开销：

| 视口 | 天空通道 GPU 中位数（ms） | 世界通道 GPU 中位数（ms） | 有效读数（天空 / 世界） |
| --- | ---: | ---: | --- |
| 1,280 × 960 | 0.064 | 0.102 | 32 / 8–12（共 32 次） |
| 2,560 × 1,920 | 0.221 | 0.406 | 32 / 26（共 32 次） |

低分辨率下极短通道的 GPU 时间戳偶尔被驱动标记为无效（报告中记为 `null`）；2,560 × 1,920 下的完整 GPU 渲染合计约 0.63 ms。

```sh
# HS01 1,280×960：ballance-runtime + 优化 Metal 融合通道 + GPU 通道时间戳
BALLANCE_GPU_BENCH_NATIVE=1 \
BALLANCE_GPU_BENCH_DIAGNOSTICS=1 \
BALLANCE_GPU_BENCH_OUT=/tmp/ballance-gpu-native-1x.json \
  cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_gpu_lifecycle -- --ignored --nocapture

# 对照 Bevy 通用通道（加 BALLANCE_GPU_BENCH_STOCK_PASSES=1）或 2,560×1,920（加 BALLANCE_GPU_BENCH_SCALE=2）
# 测试其他关卡（如 SR10）：指定 BALLANCE_GPU_BENCH_LEVEL=10 与 BALLANCE_GPU_BENCH_TAS
BALLANCE_GPU_BENCH_NATIVE=1 \
BALLANCE_GPU_BENCH_LEVEL=10 \
BALLANCE_GPU_BENCH_TAS="$PWD/fixtures/tas/SR10_911644d21ff8.tas" \
BALLANCE_GPU_BENCH_OUT=/tmp/ballance-gpu-sr10.json \
  cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_gpu_lifecycle -- --ignored --nocapture
```

### 实际窗口采集

真实桌面窗口受交换链排队（macOS 上主要体现为 `CAMetalLayer::nextDrawable` 等待）与垂直同步策略制约，帧间隔不能直接由离屏吞吐推算。以下为 SR12 在 120 Hz 显示器聚焦窗口（1,780 × 1,547）以 2 倍速回放时的实测分阶段样本（主线程 759 帧，各渲染区段 756–758 帧；主线程与渲染线程并行，各区段分位数不可直接相加）：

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

在 120 Hz VSync 下，单帧周期为 8.33 ms，主线程与渲染提交合计仅约 2–3 ms，因此约 6 ms 的「获取交换链图像阶段」主要是 VSync 节拍空等，而非算力消耗。

针对交换链排队与控帧策略，客户端现已按 VSync 状态区分配置：
- **动态交换链缓冲深度**：开启 VSync（`PresentMode::Fifo`）使用 `desired_maximum_frame_latency = 2`（三缓冲，3 个 drawable），抗偶发抖动不掉档；关闭 VSync（`PresentMode::AutoNoVsync` → Metal `Immediate`）自动切换为 `desired_maximum_frame_latency = 1`（双缓冲，2 个 drawable），并在 macOS Metal 的 `ExtractSchedule`（主线程且渲染线程空闲时）同步更新 `CAMetalLayer.maximumDrawableCount`，避免 WindowServer 三缓冲回收阻塞并减少 1 帧输入到显示延迟。 [窗口与 Metal 缓冲同步](../ballance-client/src/gui/mod.rs)
- **VSync 感知软件控帧**：开启 VSync 且软件帧率上限不低于当前显示器刷新率时，自动跳过主线程 `thread::sleep`，消除软件限帧与 `nextDrawable()` 的双重等待和相位拍频；仅当软件上限低于刷新率或关闭 VSync 时才启用软件控帧。 [帧率控制](../ballance-client/src/gui/frame_rates.rs)

需要针对本机显示器刷新率、无 VSync 吞吐或掉帧现象诊断时，可通过 `--profile` 或 `BALLANCE_PLAYER_FRAME_PROFILE` 导出逐帧 JSONL 剖析日志：

```sh
# ballance-tas-gui 实际窗口采集（可加 --ballance-runtime）
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-gui -- \
  --assets assets --renderer metal --tas fixtures/tas/SR12_9354091d7b91.tas \
  --play --profile /tmp/replay-profile.jsonl

# ballance-player 实际窗口采集（PROFILE_LIMIT=0 表示关闭软件帧率上限）
BALLANCE_PLAYER_FRAME_PROFILE=/tmp/ballance-player.jsonl \
BALLANCE_PLAYER_PROFILE_LIMIT=0 \
  cargo run --release --offline -p ballance-player
```
