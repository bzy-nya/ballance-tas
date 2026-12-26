# 性能基准

本页记录工作区当前各子系统的性能与内存基线，以及对应的复现命令。

## 测试环境

- 硬件与系统：Apple M4 Pro（macOS 15.7.7，120 Hz 显示器，ARM64）
- 工具链：Rust 1.100.0
- 构建配置：
  - 常规测量使用 `--release`（Thin LTO，热点 crate `codegen-units = 1`）。
  - 最高吞吐无头搜索使用 `--profile perf`（Fat LTO + `codegen-units = 1` + `panic = "abort"`）配合 [PGO 构建工具](../tools/search/src/bin/build_pgo.rs)（`-C target-cpu=native` + `llvm-profdata`）。
  - `ballance-physics` 全平台默认使用可移植软模拟 PC64 + 认证 `f64`/SIMD 路径（`x86_64` 下运行时自动分发 AVX2+FMA 内核，无硬件 FMA 时使用纯 SSE2 Dekker 精确拆分）；`x87-native` 硬件 PC64 路径保留为 `x86_64` 可选 feature。
- 测量口径：
  - 「帧/秒」按所处理的模拟输入或合成测试帧计数；PSI 是物理世界内部的固定步进（默认 `1/66` 秒）；GUI 画面帧间隔单独统计。
  - 所有命令均从仓库根目录运行；对比构建时先校验输入数、观测/末态哈希、PSI 步数与接触计数一致，再比较吞吐与延迟。 [一致性检测](consistency.md#一致性检测)

---

## 当前基线

### 物理求解器

#### 合成负载（`world_benchmark`）

计时包含物理世界推进与动态刚体矩阵读取，哈希校验在计时外。普通凸体为 8 顶点立方体，密集凸体为 128 顶点凸包（均为 1 个活动凸体 + 1 个固定凸体）。

| 合成负载 | 每组帧数 | 组数 | 中位吞吐（帧/秒） | 每帧耗时（μs） |
| --- | ---: | ---: | ---: | ---: |
| 球与固定三角网格 | 96,000 | 3 | 2,143,760 | 0.47 |
| 普通凸体 | 96,000 | 3 | 777,682 | 1.29 |
| 密集凸体 | 96,000 | 3 | 625,550 | 1.60 |
| 密集凸体长跑 | 160,000 | 5 | 596,686 | 1.68 |

#### 实际关卡物理阶段（`physics_benchmark`）

使用 `ballance-runtime` 回放 Env_A 输入。每个窗口预热 1 次，再测 4 组，每组 3 次。吞吐和单帧 P95 分别取 12 次测量的中位数。计时包括物理管理器、碰撞回调与场景姿态同步，排除脚本、资源加载、起播和观测序列化。

| 关卡窗口 | 每次输入数 | 每次 PSI 步数 | 中位吞吐（帧/秒） | 单帧 P95（μs） | 最大活跃动态刚体数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| HS01（输入 900 起） | 1,600 | 880 | 322,406 | 10.25 | 1 |
| HS12（输入 33,000 起） | 3,500 | 1,925 | 7,191 | 371.48 | 37 |

每个窗口的 12 次观测 SHA-256 均一致，开启 `physics-profile` 后也相同。HS01 的前 16 位为 `d34e4ebe2ac31e1c`，HS12 为 `815edc94bc95f5c6`。

#### 物理组件分项耗时（`physics-profile`）

开启组件计时后，两个窗口各测 3 次，取组件累计耗时的中位数。组件间存在包含关系。

| 物理组件 | HS01 调用次数 | HS01 中位耗时（ms） | HS12 调用次数 | HS12 中位耗时（ms） |
| --- | ---: | ---: | ---: | ---: |
| 物理管理器合计 | 1,600 | 5.22 | 3,500 | 488.16 |
| 世界推进 | 1,600 | 4.78 | 3,500 | 482.00 |
| 碰撞与持续接触通知 | 1,600 | 0.03 | 3,500 | 0.06 |
| 场景姿态同步 | 1,600 | 0.28 | 3,500 | 5.81 |
| PSI 阶段 | 880 | 1.05 | 1,925 | 242.06 |
| 更新最近距离查询 | 962 | 1.96 | 4,888 | 19.07 |
| 筛选下一次碰撞事件 | 2,562 | 0.85 | 8,384 | 127.28 |
| 接触求解合计 | 948 | 1.02 | 4,123 | 266.34 |
| 接触检测 | 948 | 0.27 | 4,123 | 75.17 |
| 接触检测后处理（含响应） | 948 | 0.66 | 4,123 | 188.71 |

---

### 关卡回放与运行时

#### 无界面回放（`level-benchmark`）

用 `replay-level --skip-opening --until-finish` 回放至终点。每项预热 1 次，再测 8 次，各列取中位数。回放循环包含关卡组装、脚本、物理与观测，资源加载、构造与起播另计。

为对比两个引擎，另用 `--release --features virtools` 构建同一份可执行文件，交替运行 Virtools 与 `ballance-runtime`。

| 录像 | 运行时 | 资源加载（ms） | 构造与起播（ms） | 回放循环（ms） | 吞吐（帧/秒） |
| --- | --- | ---: | ---: | ---: | ---: |
| SR01 | Virtools | 216.80 | 56.04 | 1,854.28 | 11,102 |
| SR01 | `ballance-runtime` | 27.44 | 12.48 | 172.75 | 119,173 |

计时外单独开启 `--trace`。两个引擎导出的 SR01 和 HS01 逐帧轨迹 CSV 各自逐字节一致。

#### 运行时分阶段与入口明细（`runtime-profile`）

SR01 整关开启性能计时后，两个引擎各预热 1 次，再交替测量各 5 次。下表给出每次整关的调用次数与累计耗时均值。

| 帧阶段 | Virtools 次数 | Virtools（ms） | `ballance-runtime` 次数 | `ballance-runtime`（ms） |
| --- | ---: | ---: | ---: | ---: |
| 帧内资源初始化 | 20,587 | 0.348 | 0 | 0.000 |
| 设备和媒体采样 | 20,587 | 2.491 | 0 | 0.000 |
| 状态转移与激活 | 20,587 | 2.524 | 123 | 0.197 |
| 脚本与机关执行 | 20,587 | 1,750.766 | 20,587 | 31.305 |
| 消息投递 | 20,587 | 3.522 | 26 | 0.019 |
| 物理推进与宿主回调 | 20,587 | 170.869 | 20,587 | 147.119 |
| 应用宿主命令 | 20,587 | 0.593 | 0 | 0.000 |
| 清理销毁对象 | 20,587 | 8.453 | 0 | 0.000 |
| **八阶段合计** | — | **1,939.565** | — | **178.639** |

Virtools 每帧进入八个阶段，调用次数包含空队列检查。原生运行时只在有请求时处理激活、信号、宿主命令或对象销毁。SR01 计时窗口内有 26 帧执行消息投递，共发出 42 条信号、投递 42 次，按类广播 0 次。命令行输出的 `gameplay_runtime_stats` 还包含起播时的 8 次投递，累计为 50 次。

Virtools 将帧前回调 `preprocess` 计入设备和媒体采样。[`ballance-runtime` 的无头回放](../ballance-runtime/src/runtime/tick.rs) 跳过采样，仍然每帧执行回调。回调、过期信号清空、帧末结算和编号回收计入整关回放循环，八阶段合计不含这些耗时。

下表列出「脚本与机关执行」内各入口的累计耗时均值。同名入口跨实例累加。原生关卡系统共用参数绑定，计时仍按各自的原版入口名归类。

| 入口 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| `Gameplay_Ingame` | 354.66 | 4.84 |
| `Gameplay_Energy` | 122.41 | 0.64 |
| `Gameplay_Events` | 67.11 | 0.64 |
| `Event_handler` | 81.73 | 0.09 |
| `Levelinit_build` | 71.33 | 14.07 |
| `Loading_Manager` | 5.68 | 1.42 |
| `P_Extra_Point_MF Script` | 95.29 | 2.05 |
| 奖励小球粒子脚本（`Frame1`–`Frame6`） | 240.96 | 0.01 |
| `Sound_Manager` | 226.76 | 0.00 |
| `Music_Manager` | 76.19 | 0.00 |
| `Gameplay_Sky` / `Ball_Shadow` / `P_Extra_Life Anim Script` | 216.81 | 0.00 |
| `P_Extra_Life_MF Script` / `P_Extra_Life_Init` | 23.27 | 0.27 |
| 其他顶层入口 | 93.11 | 3.62 |
| 阶段内其余耗时（查询、派发与登记） | 75.47 | 3.65 |
| **脚本与机关执行合计** | **1,750.77** | **31.31** |

[`Gameplay_Ingame`](../ballance-runtime/src/level/ingame.rs) 包含玩家球的生成与重生、掉落检测、变球、相机跟随和方向输入。球与轨道的碰撞求解计入「物理推进与宿主回调」。衡量搜索收益时应另看关闭计时后的回放吞吐。

#### 无头并行搜索与 PGO 构建

两个构建都只用 `ballance-runtime`。每项在常驻进程中预热 1 批，HS01 测 8 批，HS12 测 6 批。计时从写入请求到读完最后一行结果，包含进程间通信。批耗时和吞吐分别取中位数。

- `search_replay rules` 每次重新创建模拟实例。HS01 `6f53e941c213` 共 23,260 个输入，测试用 `limit=23250` 截至终点，跳过最后 10 帧。
- `branch_probe` 在 `READY` 后开始测量，排除前缀回放和初始检查点创建。各候选从同一检查点出发，保留原始输入。HS01 从输入 4,390 起，短分支到 4,406，长分支到 23,250。HS12 `02b04d02b259` 从输入 33,000 到 36,500。截止位置均不含在内。

| 场景 | 线程 | 每批候选数 × 每条帧数 | Release（ms） | Release（帧/秒） | Perf + PGO（ms） | Perf + PGO（帧/秒） |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| HS01 `search_replay` | 1 | 1 × 23,250 | 200.04 | 116,227 | 176.97 | 131,383 |
| HS01 `branch_probe` | 1 | 768 × 16 | 28.76 | 427,227 | 24.65 | 498,427 |
| HS01 `branch_probe` | 1 | 2 × 18,860 | 257.48 | 146,497 | 230.52 | 163,627 |
| HS01 `branch_probe` | 1 | 16 × 18,860 | 2,078.74 | 145,165 | 1,858.33 | 162,382 |
| HS01 `branch_probe` | 4 | 16 × 18,860 | 534.92 | 564,122 | 481.03 | 627,315 |
| HS01 `branch_probe` | 8 | 16 × 18,860 | 279.26 | 1,080,572 | 252.62 | 1,194,549 |
| HS12 `branch_probe` | 1 | 1 × 3,500 | 491.57 | 7,120 | 479.14 | 7,305 |

两种构建在上述 7 项测试中返回的结果一致。比较并行扩展性时使用每批 16 条长分支的三行。16 帧短分支只经过起点附近的场景，吞吐受该处物理负载影响。

---

### 检查点存储、恢复与保留型内存

使用 `--release` 构建的 `checkpoint_benchmark` 测量 `SimulationCheckpoint<SearchTracker>`。每个场景独立运行 4 组，各列取 4 组对应指标的中位数。每组都校验从检查点克隆后推进 200 帧的轨迹，以及并行恢复后推进 1 帧的末态。

| 场景 | 已播放输入数 | 刚体数 | 活跃动态刚体数 | 持续接触数 |
| --- | ---: | ---: | ---: | ---: |
| HS01 | 4,390 | 46 | 1 | 26 |
| HS12 | 34,000 | 97 | 28 | 84 |

#### 单线程存储、恢复与克隆

每组每项测 200 次，前进 200 帧再恢复这一项测 50 次。恢复耗时只覆盖 `restore_checkpoint()` 调用，前后推进模拟的时间另计。每组吞吐按该组平均耗时计算。

| 场景 | 操作 | P50（μs） | P95（μs） | 吞吐（次/秒） |
| --- | --- | ---: | ---: | ---: |
| HS01 | 保存 `checkpoint()` | 7.54 | 7.88 | 132,618 |
| HS01 | 前进 1 帧后恢复 | 7.42 | 7.73 | 135,587 |
| HS01 | 前进 200 帧后恢复 | 8.29 | 9.12 | 119,437 |
| HS01 | 克隆 `clone_simulation()` | 10.08 | 10.44 | 98,067 |
| HS12 | 保存 `checkpoint()` | 11.19 | 11.58 | 88,744 |
| HS12 | 前进 1 帧后恢复 | 15.22 | 17.08 | 65,294 |
| HS12 | 前进 200 帧后恢复 | 76.41 | 113.62 | 12,779 |
| HS12 | 克隆 `clone_simulation()` | 16.69 | 17.13 | 59,276 |

#### 保留型检查点内存与保存延迟（同时驻留 200 份，模拟 MCTS / Beam Search 池）

用全局分配计数器测量 200 份检查点同时驻留时的净堆内存增量，再除以 200。同状态池重复保存同一状态，步进池每推进 2 帧保存一次。

| 场景 | 保留池类型（200 份驻留） | 堆内存（KiB / 份） | 保存 P50（μs） | 保存 P95（μs） | 保存吞吐（次/秒） |
| --- | --- | ---: | ---: | ---: | ---: |
| HS01 | 同状态池（`retained_same_state`） | 23.87 | 9.21 | 13.21 | 102,106 |
| HS01 | 步进池（`retained_stepped_pool`） | 125.05 | 8.70 | 12.60 | 108,319 |
| HS12 | 同状态池（`retained_same_state`） | 41.42 | 13.53 | 18.67 | 70,171 |
| HS12 | 步进池（`retained_stepped_pool`） | 547.19 | 18.57 | 25.29 | 52,649 |

#### 恢复后推进一帧

原生运行时在[恢复快照时使执行计划失效](../ballance-runtime/src/runtime/tick.rs)，下一帧会重新构建执行计划。短分支搜索需要把这部分成本算进去。

各线程先用 `clone_simulation()` 创建独立实例，共享只读检查点。同步后每组共执行 800 次 `restore_checkpoint() + step_headless()`。表中每次耗时为整组墙钟时间除以 800，反映多线程的聚合吞吐。

| 线程数 | HS01 墙钟耗时（μs/次） | HS01 聚合吞吐（次/秒） | HS12 墙钟耗时（μs/次） | HS12 聚合吞吐（次/秒） |
| --- | ---: | ---: | ---: | ---: |
| 1 线程 | 9.88 | 101,244 | 163.57 | 6,114 |
| 4 线程 | 3.35 | 301,136 | 44.39 | 22,529 |
| 8 线程 | 2.05 | 487,198 | 22.97 | 43,533 |

---

### GUI 与渲染

#### 画面准备 CPU 耗时与起播（`profile_presentation` / `profile_startup`）

HS01 输入 900 起以 60 Hz 驱动默认 `ballance-runtime` 回放（约 4 输入/显示帧），预热 30 帧后统计 300 帧稳态（静态合批后场景网格实体 218 个，平均每帧 2.0 次变换写回）：

| 组件 | P50（ms） | P95（ms） |
| --- | ---: | ---: |
| 场景与网格同步 | 0.013 | 0.016 |
| Sprite | 0.013 | 0.017 |
| 粒子 | 0.009 | 0.014 |
| UI（egui） | 0.002 | 0.004 |
| 天空 | <0.001 | 0.001 |
| 灯光 | <0.001 | 0.001 |
| 音频状态同步 | <0.001 | 0.002 |
| 相机 | <0.001 | <0.001 |
| **绘图准备合计（不含模拟）** | **0.041** | **0.052** |
| 回放模拟（`ballance-runtime`，约 4 输入/帧） | 0.090 | 0.120 |
| **含模拟总计** | **0.132** | **0.176** |

`profile_startup`（7 ms/帧预算）：HS01 重建实例 1.02 ms，起播阶段单次更新峰值 11.23 ms，起播后前 30 个输入单次更新峰值 12.33 ms。

#### 离屏 Metal GPU 绘制（`profile_gpu_lifecycle`）

无系统窗口，非流水线串行执行（禁用 `PipelinedRenderingPlugin`），单视图融合 `GamePass`，连续吞吐固定在输入 1,320 绘制 240 帧：

| 关卡与视口 | 运行时 | 同步到提交 P50（ms） | 同步到 GPU 完成 P50（ms） | 连续吞吐（帧/秒） | 单通道 GPU P50（ms） |
| --- | --- | ---: | ---: | ---: | ---: |
| HS01，1,280 × 960（4×MSAA） | `ballance-runtime` | 0.534 | 2.080 | 2,000.5 | 0.086 |
| HS01，2,560 × 1,920（4×MSAA） | `ballance-runtime` | 0.477 | 2.022 | 1,937.6 | 0.243 |

1,280 × 960 开启 `BALLANCE_GPU_BENCH_TRACE`：主线程 `frame`（含 `PostUpdate`）P50 0.139 ms；渲染线程合计 P50 0.514 ms（`render_assets` 0.061 ms + `render_prepare` 0.309 ms + `render_submit` 0.144 ms）；首帧与首次粒子/半透明帧峰值 ≤ 9.8 ms。

#### 实际桌面窗口采集（`ballance-player`）

聚焦窗口 2,400 × 1,800 物理视口，4×MSAA，关闭 VSync，`BALLANCE_NO_VSYNC_DRAWABLES=3`，`BALLANCE_PLAYER_PROFILE_LIMIT=0`，1,115 个稳态帧：

| 区段 | Mean（ms） | P50（ms） | P95（ms） |
| --- | ---: | ---: | ---: |
| 画面帧间隔（`frame_interval`） | 0.275 | 0.286 | 0.389 |
| 主线程帧耗时（`frame`，含 `PostUpdate`） | 0.155 | 0.148 | 0.196 |
| 渲染资产准备（`render_assets`） | 0.058 | 0.056 | 0.079 |
| 渲染队列与准备（`render_prepare`） | 0.038 | 0.038 | 0.050 |
| 渲染提交区段（`render_submit`） | 0.157 | 0.152 | 0.216 |
| **渲染线程 CPU 合计** | **0.254** | **0.247** | **0.320** |
| `Cleanup + ExtractSchedule` 串行屏障 | 0.047 | 0.046 | 0.067 |
| 获取交换链图像（`surface_acquire`） | 8.056 | 8.078 | 8.267 |

客户端流水线关键路径（渲染线程 CPU 合计 + 串行屏障）P50 为 0.524 ms；窗口帧间隔其余耗时主要来自系统交换链回收等待（`CAMetalLayer::nextDrawable`）。

---

## 复现命令

### 物理求解器

```sh
# 合成物理负载
cargo bench --offline -p ballance-tas --bench world_benchmark -- 96000
cargo bench --offline -p ballance-tas --bench world_benchmark -- 96000 sphere
cargo bench --offline -p ballance-tas --bench world_benchmark -- 160000 dense-convex

# 实际关卡物理窗口
cargo bench --offline -p ballance-tas --bench physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a --ballance-runtime
cargo bench --offline -p ballance-tas --bench physics_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 33000 3500 3 env-a --ballance-runtime

# 物理组件分项耗时（physics-profile）
cargo bench --offline -p ballance-tas --features physics-profile \
  --bench physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a --ballance-runtime
cargo bench --offline -p ballance-tas --features physics-profile \
  --bench physics_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 33000 3500 3 env-a --ballance-runtime
```

### 关卡回放与运行时剖析

```sh
# 启用 virtools 时，默认使用 Virtools，加 --ballance-runtime 切换到原生运行时
compare_ballance_runtimes() {
  "$@" && "$@" --ballance-runtime
}

# 默认原生构建与启用 virtools 的同构建对照
for movie in fixtures/tas/SR01_e51759cef1e6.tas fixtures/tas/HS01_6f53e941c213.tas; do
  cargo run --release --locked --offline -p ballance-tas -- \
    replay-level assets "$movie" --level 1 --skip-opening --until-finish --ballance-runtime
  compare_ballance_runtimes cargo run --release --locked --offline -p ballance-tas --features virtools -- \
    replay-level assets "$movie" --level 1 --skip-opening --until-finish
done

# SR01 分阶段与脚本入口耗时
compare_ballance_runtimes cargo run --release --locked --offline -p ballance-tas --features virtools,runtime-profile -- \
  replay-level assets fixtures/tas/SR01_e51759cef1e6.tas --level 1 --skip-opening --until-finish

# 高分回放的原生入口耗时
cargo run --release --locked --offline -p ballance-tas --features virtools,runtime-profile -- \
  replay-level assets results/level01-HS4741-25276/HS01-4741-25276.tas --level 1 --skip-opening --until-finish --ballance-runtime
cargo run --release --locked --offline -p ballance-tas --features virtools,runtime-profile -- \
  replay-level assets fixtures/tas/HS12_02b04d02b259.tas --level 12 --skip-opening --until-finish --ballance-runtime
```

### 无头搜索吞吐复现

```sh
# PGO + Fat LTO + native CPU 搜索二进制与 8 线程并行分支搜索
cargo run --offline -p ballance-search --bin build_pgo
target/perf/branch_probe fixtures/tas/HS01_6f53e941c213.tas 4390 --threads 8
```

### 检查点与保留型内存

```sh
# HS01（单球常规场景）
cargo bench --offline -p ballance-tas --bench checkpoint_benchmark -- \
  Level_01 fixtures/tas/HS01_6f53e941c213.tas 4390 200 200

# HS12（重度多刚体场景）
cargo bench --offline -p ballance-tas --bench checkpoint_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 34000 200 200
```

### GUI 与渲染

```sh
# CPU 画面准备与起播剖析（默认 ballance-runtime；设 BALLANCE_GUI_BENCH_VIRTOOLS=1 测 Virtools）
cargo test --release --offline -p ballance-client --lib \
  gui::benchmark::profile_presentation -- --ignored --nocapture
cargo test --release --offline -p ballance-client --lib \
  gui::benchmark::profile_startup -- --ignored --nocapture

# 离屏 Metal GPU 绘制（默认 ballance-runtime；支持 BALLANCE_GPU_BENCH_SCALE=2 / BALLANCE_GPU_BENCH_LEVEL / BALLANCE_GPU_BENCH_TAS）
BALLANCE_GPU_BENCH_DIAGNOSTICS=1 \
BALLANCE_GPU_BENCH_OUT=/tmp/ballance-gpu-native-1x.json \
  cargo test --release --offline -p ballance-client --lib \
  gui::benchmark::profile_gpu_lifecycle -- --ignored --nocapture

# 实际窗口逐帧 JSONL 剖析
BALLANCE_PLAYER_FRAME_PROFILE=/tmp/ballance-player.jsonl \
BALLANCE_PLAYER_PROFILE_LIMIT=0 \
  cargo run --release --offline -p ballance-player

cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-studio -- \
  --assets assets --ballance-runtime \
  --tas fixtures/tas/SR12_9354091d7b91.tas --play --profile /tmp/replay-profile.jsonl
```
