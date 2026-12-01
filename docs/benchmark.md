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

`physics_benchmark` 对 Env_A 回放窗口计时，包含物理管理器、碰撞回调和场景姿态同步。脚本、资源加载、起播和观测序列化在计时窗外。每个窗口重复三次。

| 关卡窗口 | 每次输入数 | 每次 PSI 步数 | 中位吞吐（帧/秒） | 单帧 P95（ms） | 最大活跃动态刚体数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| HS01，从输入 900 起 | 1,600 | 880 | 155,138 | 0.021 | 1 |
| HS12，从输入 33,000 起 | 3,500 | 1,925 | 4,014 | 0.661 | 37 |

HS12 窗口启用 `physics-profile` 后，3,500 个输入的物理管理器耗时中位数为 **881.29 ms**（前次 948.55 ms，-7.1%）。其中接触检测为 **123.28 ms**（前次 135.57 ms，-9.1%），检测后的接触响应为 **330.53 ms**（前次 380.63 ms，-13.2%），最早碰撞事件查询为 **226.60 ms**（前次 232.58 ms，-2.6%）。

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
| 物理管理器合计 | 1,600 | 10.24 |
| 世界推进 | 1,600 | 9.54 |
| 碰撞与持续接触通知 | 1,600 | 0.31 |
| 场景姿态同步 | 1,600 | 0.30 |
| PSI 阶段 | 880 | 2.81 |
| 更新最近距离查询 | 962 | 2.94 |
| 筛选下一次碰撞事件 | 2,562 | 1.98 |
| 接触求解合计 | 948 | 2.37 |
| 接触检测 | 948 | 0.87 |
| 接触检测后处理（含响应） | 948 | 1.44 |

各计时点有包含关系。世界推进约占物理管理器耗时的 93.2%，包括 PSI、碰撞查询和接触求解。

启用 `physics-profile` 后，JSON 的 `component_summary` 给出每个组件的累计耗时中位数（`median_total_ms`）和各次调用数（`calls_per_run`）。每次测量的明细在 `runs[].component_timings` 中。

```sh
cargo run --release --offline -p ballance-tas --features physics-profile \
  --example physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
```

## 关卡回放和运行时

### 无界面整关回放

Virtools 和 `ballance-runtime` 各预热一次后交替测量五次。每次均处理 20,587 个输入后通关，回放事件、首个球状态、计时激活时的球状态与末帧球状态一致。回放循环计入脚本、物理和观测，资源加载、实例构造和起播在计时窗外。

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

运行 `level_benchmark`，用默认 Virtools 回放 SR02 `a0c50cf0d1b4` 的前 1,000 输入，共三次。资源与录制加载耗时 270.28 ms，重建实例的中位数为 3.57 ms，回放中位吞吐为 4,881 帧/秒。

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

### 无头并行搜索与 PGO 构建

在 Apple Silicon ARM64 上以 HS01 `6f53e941c213`（23,250 输入帧）测量原生无头搜索链路。标准 `--release` 默认启用 Thin LTO 与热 crate 单代码生成单元（`codegen-units = 1`）；最高吞吐使用工作区 `--profile perf`（Fat LTO + `panic = "abort"`）配合 [PGO 构建脚本](../tools/build_pgo.sh)（`-C target-cpu=native` + `llvm-profdata`）。

`search_replay rules` 在常驻进程内预热 1 轮后连续回放 5 轮完整 HS01（含冷加载与起播），取中位数；`branch_probe` 从输入 4,390 的 `SimulationCheckpoint<SearchTracker>` 跨线程并行评估 16 条完整后缀（16 × 18,860 帧）以及 200 次 `restore_checkpoint + 1 step` 的恢复延迟。全部优化经 13 关 35-TAS `native_checkpoint`（21/21，含第 12 关 UFO 结局）与 HS01 Env_A `physics_benchmark` 观测哈希 `7434867b3fc9207d2ecacafb88df9a4c06e87f3b2936972e552ac3762bd16c2c` 核对一致。

| 测量项 | `--release`（Thin LTO） | `--profile perf` + PGO（Native CPU） |
| --- | ---: | ---: |
| `search_replay rules`（5 次中位数，23,250 帧） | 389.9 ms（59,624 帧/秒） | 383.2 ms（60,669 帧/秒，最低 376.3 ms） |
| `branch_probe` 1 线程（16 × 18,860 帧） | 4.209 s（71,696 帧/秒） | 3.880 s（77,782 帧/秒） |
| `branch_probe` 4 线程（16 × 18,860 帧） | 1.087 s（277,595 帧/秒） | 1.008 s（299,442 帧/秒） |
| `branch_probe` 8 线程（16 × 18,860 帧） | 0.555 s（543,601 帧/秒） | 0.517 s（583,232 帧/秒） |
| `restore_checkpoint` 200× + 1 步（1 线程） | 6.79 ms（0.0339 ms/次） | 7.08 ms（0.0354 ms/次） |
| `restore_checkpoint` 200× + 1 步（8 线程） | 5.93 ms（0.0297 ms/次） | 6.68 ms（0.0334 ms/次） |

在 `x86_64` 主机上，物理 crate 默认已自动启用 `x87-native`（通过硬件 x87 PC64 指令覆盖全部 19 个高频标量/点积/变换算子，ARM64 等非 `x86_64` 目标自动回退到可移植软模拟；如需在 `x86_64` 上强制对照软模拟可对 `ballance-physics` 传入 `--no-default-features`）。 [构建配置](../Cargo.toml) · [并行搜索示例](../ballance-tas/examples/branch_probe.rs)

```sh
# 构建 PGO + Fat LTO + native CPU 二进制（x86_64 上自动启用硬件 x87-native）
tools/build_pgo.sh

# 运行 8 线程并行分支搜索示例
target/perf/examples/branch_probe fixtures/tas/HS01_6f53e941c213.tas 4390 --threads 8
```

## 存储与恢复回放状态

2026-12-01 使用 `checkpoint_benchmark`（常规 `--release` 构建，Rust 1.100.0，Apple M4 Pro）测量原生 `SimulationCheckpoint<SearchTracker>` 的存储、就地恢复、长距回滚、实例克隆与多线程并发恢复耗时，并在计时外校验：从检查点恢复后连续推进 200 帧的全场刚体位姿、速度、休眠状态与帧事件 SHA-256 与未中断运行完全一致（HS01 `d5febf651711500d...`，HS12 `8500cc919bfa8c44...`）。

测量选取两类代表性负载：
- **HS01（Level_01，输入 4,390）**：常规单球场景（46 个刚体、1 个活跃动态刚体、26 个持续接触）。
- **HS12（Level_12，输入 34,000）**：复杂多刚体场景（97 个刚体、28 个活跃动态刚体、84 个持续接触）。

### 单线程存储、恢复与克隆

单次测量先预热，再统计 500 次操作（长距回滚为推进 200 帧后执行 50 次恢复）的延迟分位数与平均吞吐。

| 场景 | 操作 | P50（μs） | P95（μs） | 吞吐（次/秒） |
| --- | --- | ---: | ---: | ---: |
| HS01（输入 4,390） | 存储检查点 `checkpoint()` | 30.0 | 30.5 | 33,215 |
| HS01（输入 4,390） | 前进 1 帧后就地恢复 `restore_checkpoint()` | 21.4 | 21.8 | 46,683 |
| HS01（输入 4,390） | 前进 200 帧后回滚 `restore_checkpoint()` | 20.7 | 23.7 | 45,739 |
| HS01（输入 4,390） | 克隆新实例 `clone_simulation()` | 27.0 | 27.6 | 36,891 |
| HS12（输入 34,000） | 存储检查点 `checkpoint()` | 59.9 | 67.3 | 16,237 |
| HS12（输入 34,000） | 前进 1 帧后就地恢复 `restore_checkpoint()` | 55.1 | 59.7 | 17,776 |
| HS12（输入 34,000） | 前进 200 帧后回滚 `restore_checkpoint()` | 119.3 | 159.8 | 8,206 |
| HS12（输入 34,000） | 克隆新实例 `clone_simulation()` | 54.8 | 57.5 | 18,155 |

得益于物理宽相碰撞包围盒、运行时脚本实例与场景页的 `Arc` 写时复制（CoW）共享以及就地复用容器缓冲，HS01 前进 200 帧后的回滚耗时与 1 帧恢复持平（约 20.7 μs，仅占 200 帧推进均值 0.86 ms 的 2.4%）。

### 多线程并发恢复

各工作线程预先通过 `clone_simulation()` 创建线程局部实例，在栅栏同步后共享同一份只读 `Send + Sync` 检查点，合计执行 800 次 `restore_checkpoint() + step_headless()`（1 步），最后校验全部线程末态哈希一致

| 线程数 | HS01 墙钟耗时（μs/次） | HS01 聚合吞吐（次/秒） | HS12 墙钟耗时（μs/次） | HS12 聚合吞吐（次/秒） |
| --- | ---: | ---: | ---: | ---: |
| 1 线程 | 26.6 | 37,602 | 331.4 | 3,017 |
| 4 线程 | 7.9 | 127,218 | 85.7 | 11,665 |
| 8 线程 | 4.3 | 233,157 | 47.5 | 21,037 |

```sh
cargo run --release --offline -p ballance-tas --example checkpoint_benchmark -- \
  Level_01 fixtures/tas/HS01_6f53e941c213.tas 4390 500 200

cargo run --release --offline -p ballance-tas --example checkpoint_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 34000 500 200
```

## GUI 与渲染

GUI 性能测量分为三层：无 GPU 依赖的 CPU 画面准备与起播剖析、无窗口干扰的离屏 Metal GPU 渲染基准，以及含交换链与垂直同步的实际窗口采集。客户端渲染链路采用以下优化：
- **增量同步与静态合批**：`SceneContext::sync_live_presentation_into` 消除每步 `present_live` 的整场深拷贝；`SceneView::sync` 仅消费视觉脏列表，并将静态关卡网格按材质合批（`NoFrustumCulling` 免视锥重测，成员变动时自动降级）。
- **单 3D 视图融合渲染与极简调度**：天空盒合入主 `ViewCamera`（`fixed.wgsl` 投影至 reverse-Z 远平面 `z = 0.0`），移除独立 `SkyCamera` 与 `ballance-player` 的中间 `Camera2d` 离屏纹理；关闭 `PbrPlugin` 预通道/延迟/glTF、`FixedMaterial` 阴影与预通道；`GamePass` 在 Metal 与 Vulkan 上统一用 8 系统单线程 `Core3d` 链替代默认管线，并将主线程与渲染侧调度切为单线程执行器（`RenderExecutor` 在 macOS/iOS 建窗或 resize 帧自动回退多核以派发 `create_surfaces` 到主线程）。
- **无卡顿加载与预热**：启动期预热全部常用 `FixedMaterial` 混合/深度/顶点布局 PSO，跨关复用已上传的 GPU 贴图与几何缓存，并在后台加载线程预解码贴图；按需写回渲染资产并缓存 HUD 排版与主题。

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

在 Apple M4 Pro 上运行 `profile_gpu_lifecycle`（不创建系统窗口，直接驱动 Metal 渲染管线）。融合后的 `GamePass` 在单一 `ViewCamera`、单一 `ballance_world` 渲染通道内按不透明（含远平面天空盒）、Alpha 测试与半透明顺序提交全部 3D 网格，无 Egui 覆盖时将 MSAA 直接 resolve 到输出纹理并跳过 `upscaling`（该通道同时对 Metal 与 Vulkan 后端启用）。

单帧延迟取预热后稳态帧（`display >= 100`）的 P50；连续吞吐固定在输入 1,320 绘制 240 帧（每 8 帧等待一次 GPU 完成；注意离屏基准为确定性禁用了 `PipelinedRenderingPlugin`，主线程与渲染线程串行执行）。

| 关卡与视口 | 运行时 | 绘制通道 | 同步到提交 P50（ms） | 同步到 GPU 完成 P50（ms） | 连续吞吐（帧/秒） | 融合单通道 GPU P50（ms） |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| HS01，1,280 × 960（4×MSAA） | `ballance-runtime` | 单视图融合 `GamePass` | 0.815 | 2.175 | **1,130.5** | 0.096（20/32 有效） |
| HS01，2,560 × 1,920（4×MSAA） | `ballance-runtime` | 单视图融合 `GamePass` | 0.819 | 2.172 | **1,135.9** | 0.080（7/32 有效） |

开启启动期 `FixedMaterial` PSO 预热后，关卡首帧（`display 30`）与首次触发粒子/半透明特效帧（`display 58`）的瞬时卡顿大幅收敛：`display 30` 从 **242.3 ms 降至 5.4 ms（-97.8%）**，`display 58` 从 **96.5 ms 降至 9.7 ms（-90.0%）**，后续全关稳态峰值不超过 9.8 ms。

启用 `BALLANCE_GPU_BENCH_TRACE` 对 HS01 1,280 × 960 剖析显示：主线程 `frame`（含 `PostUpdate`）P50 已从 0.288 ms 降至 **0.139 ms（-51.7%）**，渲染线程合计（`render_assets` 0.061 ms + `render_prepare` 0.309 ms + `render_submit` 0.144 ms）P50 为 **0.514 ms**；非流水线串行吞吐由优化前的 572.7 FPS 提升至 **1,130.5 FPS（+97.4%）**，2,560 × 1,920 由 582.2 FPS 提升至 **1,135.9 FPS（+95.1%）**。

`BALLANCE_GPU_BENCH_DIAGNOSTICS=1` 在支持 `TIMESTAMP_QUERY_INSIDE_ENCODERS` 的适配器上采用编码器级屏障采样（规避 Apple Silicon Metal TBDR 在 `Discard + Resolve` 通道末 `endOfFragmentSampleIndex` 返回无效值的问题），纯 GPU 单 pass 绘制耗时压低至 `~0.08 – 0.10 ms`。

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

真实桌面窗口受交换链排队（macOS 上主要体现为 `CAMetalLayer::nextDrawable` 等待）与垂直同步策略制约，帧间隔不能直接由离屏吞吐推算。以下为 2026-12-01 在 Apple M4 Pro（macOS 15.7.7，120 Hz 显示器）上运行 `ballance-player` 聚焦窗口（2,400 × 1,800 物理视口，4×MSAA，关闭 VSync，`BALLANCE_NO_VSYNC_DRAWABLES=3`，`BALLANCE_PLAYER_PROFILE_LIMIT=0`，1,115 个稳态帧）的分阶段剖析：

| 区段 | Mean（ms） | P50（ms） | P95（ms） |
| --- | ---: | ---: | ---: |
| 画面帧间隔（`frame_interval`） | 2.133 | 1.528 | 7.049 |
| 主线程帧耗时（`frame`，含 `PostUpdate`） | 0.165 | **0.146** | 0.302 |
| 渲染资产准备（`render_assets`） | 0.076 | 0.057 | 0.205 |
| 渲染队列与准备（`render_prepare`） | 0.227 | 0.217 | 0.323 |
| 渲染提交区段（`render_submit`） | 0.189 | 0.177 | 0.285 |
| **渲染线程 CPU 合计** | **0.492** | **0.470** | **0.713** |
| `Cleanup + ExtractSchedule` 串行屏障 | 0.083 | **0.054** | 0.245 |
| 获取交换链图像（`surface_acquire`） | 1.515 | 0.938 | 6.375 |

客户端自身在流水线渲染下的关键路径（`render_cpu_total + cleanup+extract`）P50 仅为 **0.524 ms（理论算力上限 ~1,908 FPS）**，主线程仅 **0.146 ms**；macOS 上实测窗口帧间隔的剩余开销（P50 0.938 ms、P95 6.375 ms）全部来自系统 `CAMetalLayer::nextDrawable` / WindowServer 120 Hz 合成回收等待。

针对交换链排队与控帧策略，客户端现已按平台与 VSync 状态区分配置：
- **跨平台动态交换链缓冲深度**：开启 VSync（`PresentMode::Fifo`）全平台统一使用 `desired_maximum_frame_latency = 2`（三缓冲），抗偶发抖动不掉档；关闭 VSync（`PresentMode::AutoNoVsync`）在 Windows / Linux Vulkan 上默认使用 `desired_maximum_frame_latency = 2`（3 张交换链图，让 CPU 与 GPU 充分重叠），在 macOS Metal 上默认使用 `desired_maximum_frame_latency = 1`（2 个 drawable，可通过 `BALLANCE_NO_VSYNC_DRAWABLES=2|3` 覆盖，并在 `ExtractSchedule` 同步 `CAMetalLayer.maximumDrawableCount`）。 [窗口与 Metal 缓冲同步](../ballance-client/src/gui/mod.rs)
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
