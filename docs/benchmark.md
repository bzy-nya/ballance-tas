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

`physics_benchmark` 对 Env_A 回放窗口计时，包含物理管理器、碰撞回调和场景姿态同步。脚本、资源加载、起播和观测序列化在计时窗外。每个窗口重复三次。

| 关卡窗口 | 每次输入数 | 每次 PSI 步数 | 中位吞吐（帧/秒） | 单帧 P95（ms） | 最大活跃动态刚体数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| HS01，从输入 900 起 | 1,600 | 880 | 55,561 | 0.052 | 1 |
| HS12，从输入 33,000 起 | 3,500 | 1,925 | 1,674 | 1.616 | 37 |

P95 按三次的全部输入统计。HS12 的窗口包含大量同时活动的机关，每帧成本和尾部耗时显著高于 HS01。

```sh
cargo run --release --offline -p ballance-tas --example physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
cargo run --release --offline -p ballance-tas --example physics_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 33000 3500 3 env-a
```

### 物理组件耗时

2026-11-20 用当前源码的分项计时构建，重复运行上面的 HS01 Env_A 1,600 输入窗口三次。下表为各计时点累计耗时的中位数。分项计时构建与常规构建的逐帧观测哈希、PSI 步数一致。各行有包含关系，接触检测与检测后的处理均计入接触求解。

| 物理组件 | 调用次数 | 累计耗时（ms） |
| --- | ---: | ---: |
| 物理管理器及场景同步 | 1,600 | 30.88 |
| 世界推进 | 1,600 | 29.28 |
| PSI 阶段 | 880 | 13.70 |
| 更新最近距离查询 | 2,562 | 8.67 |
| 筛选下一次碰撞事件 | 2,562 | 3.13 |
| 接触求解合计 | 948 | 9.17 |
| 接触检测 | 948 | 2.91 |
| 接触检测后处理（含响应） | 948 | 6.19 |

接触检测后的筛选、响应与维护合计约占接触求解耗时的 68%。[物理优化记录](physics.md)

启用 `physics-profile` 后，JSON 的 `component_summary` 给出每个组件的累计耗时中位数（`median_total_ms`）和各次调用数（`calls_per_run`）。每次测量的明细在 `runs[].component_timings` 中。

```sh
cargo run --release --offline -p ballance-tas --features physics-profile \
  --example physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
```

## 关卡回放和运行时

### 无界面整关回放

SR01 `e51759cef1e6` 用 `rust_replay` 交替运行 Virtools 和 `ballance-runtime`，各三次。两边均处理 20,587 个输入后通关，检查点和通关事件的输入游标及球状态一致。以下为中位数。回放循环包括规则或脚本、物理和观测，资源加载另在循环前完成。原生模式使用命令行的无界面配置，跳过粒子、部分音效和显示脚本。

| 运行方式 | 构造 Simulation（ms） | 起播（ms） | 回放循环（ms） | 回放吞吐（帧/秒） |
| --- | ---: | ---: | ---: | ---: |
| Virtools | 4.42 | 81.80 | 2,660.49 | 7,738 |
| `ballance-runtime` | 3.24 | 48.07 | 840.95 | 24,481 |

这个 SR01 工作负载的无界面回放吞吐提高到约 3.16 倍。整条命令行路径的配置随运行模式一起切换，单独的调度器收益需看分阶段测量。[运行时配置](new-runtime.md#入口资源和宿主)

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

2026-11-20 用当前构建交替测量 SR01 `e51759cef1e6` 的无界面回放，每种运行时三次，均在处理 20,587 个输入后通关。表中是各阶段整段累计墙钟耗时的中位数，计时从录制首个输入开始，资产加载、起播预热和观测收集均在八个帧阶段之外。

| 帧阶段 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| 帧内资源初始化 | 0.35 | 0.36 |
| 设备和媒体采样 | 2.13 | 2.10 |
| 状态转移与激活 | 2.54 | 1.75 |
| 脚本与机关执行 | 2,182.17 | 324.57 |
| 消息投递 | 4.83 | 4.08 |
| 物理推进与宿主回调 | 548.28 | 515.76 |
| 应用宿主命令 | 1.18 | 0.42 |
| 清理销毁对象 | 10.93 | 8.84 |

状态转移、脚本执行和消息投递的整段合计中位数从 2,189.17 ms 降到 330.40 ms，主要差异在脚本与机关执行。两列各使用对应的无界面回放配置，原生配置也跳过了粒子、部分音效和显示脚本。

下表列出部分顶层脚本的累计耗时中位数。同名脚本的多个实例合计，耗时已计入上表的「脚本与机关执行」。

| 顶层脚本 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| `Gameplay_Ingame` | 380.18 | 92.71 |
| `Levelinit_build` | 113.94 | 50.01 |
| `Gameplay_Energy` | 212.75 | 31.10 |
| `Sound_Manager` | 269.49 | 13.43 |
| `Music_Manager` | 101.48 | 未调度 |

从仓库根目录分别运行以下命令，每种运行时重复三次可取中位数。JSON 的 `runtime_profile.phases` 和 `runtime_profile.scripts` 分别记录帧阶段和顶层脚本的调用数及累计耗时。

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

## GUI 与渲染

### 画面准备的 CPU 耗时

用 `profile_presentation` 从 HS01 输入 900 开始回放，以 60 Hz 驱动更新，丢弃前 30 帧后统计 300 次显示更新。测试含模拟和渲染提交前的 CPU 准备，无窗口和音频设备。

| 组件 | P50（ms） | P95（ms） |
| --- | ---: | ---: |
| 回放模拟 | 0.405 | 0.505 |
| 场景与网格同步 | 0.379 | 0.406 |
| Sprite | 0.027 | 0.029 |
| 粒子 | 0.011 | 0.014 |
| 天空 | 0.003 | 0.004 |
| 灯光 | 0.002 | 0.002 |
| 相机 | 0.001 | 0.001 |
| 音频状态同步 | 0.001 | 0.002 |
| UI | 0.004 | 0.005 |
| 总计 | 0.835 | 0.944 |

稳定段的 CPU 时间主要花在模拟和场景同步。`profile_startup` 单独测得 HS01 重建约 4.38 ms，起播期间单次更新最长 26.91 ms，起播后的前 30 个输入中最长一次为 34.08 ms。

```sh
cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_presentation -- --ignored --nocapture
cargo test --release --offline -p ballance-client --features gui --lib \
  gui::benchmark::profile_startup -- --ignored --nocapture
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
