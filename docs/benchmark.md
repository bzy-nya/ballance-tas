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
| 球与固定三角网格 | 96,000 | 3 | 2,015,193 | 0.50 |
| 普通凸体 | 96,000 | 3 | 727,168 | 1.38 |
| 密集凸体 | 96,000 | 3 | 572,864 | 1.75 |
| 密集凸体长跑 | 160,000 | 5 | 593,763 | 1.68 |

#### 实际关卡物理阶段（`physics_benchmark`）

使用 `ballance-runtime` 回放 Env_A 输入。每个窗口预热 1 次，再测 4 组，每组 3 次。吞吐和单帧 P95 分别取 12 次测量的中位数。计时包括物理管理器、碰撞回调与场景姿态同步，排除脚本、资源加载、起播和观测序列化。

| 关卡窗口 | 每次输入数 | 每次 PSI 步数 | 中位吞吐（帧/秒） | 单帧 P95（μs） | 最大活跃动态刚体数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| HS01（输入 900 起） | 1,600 | 880 | 285,342 | 11.56 | 1 |
| HS12（输入 33,000 起） | 3,500 | 1,925 | 6,872 | 391.23 | 37 |

每个窗口的 12 次观测 SHA-256 均一致，开启 `physics-profile` 后也相同。HS01 的前 16 位为 `d34e4ebe2ac31e1c`，HS12 为 `815edc94bc95f5c6`。

#### 物理组件分项耗时（`physics-profile`）

开启组件计时后，两个窗口各测 3 次，取组件累计耗时的中位数。组件间存在包含关系。

| 物理组件 | HS01 调用次数 | HS01 中位耗时（ms） | HS12 调用次数 | HS12 中位耗时（ms） |
| --- | ---: | ---: | ---: | ---: |
| 物理管理器合计 | 1,600 | 5.67 | 3,500 | 510.80 |
| 世界推进 | 1,600 | 5.24 | 3,500 | 504.38 |
| 碰撞与持续接触通知 | 1,600 | 0.03 | 3,500 | 0.06 |
| 场景姿态同步 | 1,600 | 0.26 | 3,500 | 6.12 |
| PSI 阶段 | 880 | 1.11 | 1,925 | 247.60 |
| 更新最近距离查询 | 962 | 2.23 | 4,889 | 21.35 |
| 筛选下一次碰撞事件 | 2,562 | 0.93 | 8,385 | 138.16 |
| 接触求解合计 | 948 | 1.09 | 4,123 | 274.02 |
| 接触检测 | 948 | 0.31 | 4,123 | 77.18 |
| 接触检测后处理（含响应） | 948 | 0.68 | 4,123 | 194.21 |

---

### 关卡回放与运行时

#### 无界面回放（`level-benchmark`）

用 `replay-level --skip-opening --until-finish` 回放至终点。每项预热 1 次，再测 8 次，各列取中位数。回放循环包含关卡组装、脚本、物理与观测，资源加载、构造与起播另计。

为对比两个引擎，另用 `--release --features virtools` 构建同一份可执行文件，交替运行 Virtools 与 `ballance-runtime`。

| 录像 | 运行时 | 资源加载（ms） | 构造与起播（ms） | 回放循环（ms） | 吞吐（帧/秒） |
| --- | --- | ---: | ---: | ---: | ---: |
| SR01 | Virtools | 99.34 | 255.66 | 1,874.35 | 10,984 |
| SR01 | `ballance-runtime` | 27.93 | 14.25 | 177.79 | 115,797 |

计时外单独开启 `--trace`。两个引擎导出的 SR01 和 HS01 逐帧轨迹 CSV 各自逐字节一致。

#### 运行时分阶段与入口明细（`runtime-profile`）

SR01 整关开启性能计时后，两个引擎各预热 1 次，再交替测量各 5 次。下表给出每次整关的调用次数与累计耗时均值。

| 帧阶段 | Virtools 次数 | Virtools（ms） | `ballance-runtime` 次数 | `ballance-runtime`（ms） |
| --- | ---: | ---: | ---: | ---: |
| 帧内资源初始化 | 20,587 | 0.341 | 0 | 0.000 |
| 设备和媒体采样 | 20,587 | 2.405 | 0 | 0.000 |
| 状态转移与激活 | 20,587 | 2.432 | 123 | 0.198 |
| 脚本与机关执行 | 20,587 | 1,680.396 | 20,587 | 32.174 |
| 消息投递 | 20,587 | 3.393 | 26 | 0.018 |
| 物理推进与宿主回调 | 20,587 | 170.541 | 20,587 | 147.651 |
| 应用宿主命令 | 20,587 | 0.618 | 0 | 0.000 |
| 清理销毁对象 | 20,587 | 8.027 | 0 | 0.000 |
| **八阶段合计** | — | **1,868.153** | — | **180.041** |

Virtools 每帧进入八个阶段，调用次数包含空队列检查。原生运行时只在有请求时处理激活、信号、宿主命令或对象销毁。SR01 计时窗口内有 26 帧执行消息投递，共发出 42 条信号、投递 42 次，按类广播 0 次。命令行输出的 `gameplay_runtime_stats` 还包含起播时的 8 次投递，累计为 50 次。

Virtools 将帧前回调 `preprocess` 计入设备和媒体采样。[`ballance-runtime` 的无头回放](../ballance-runtime/src/runtime/tick.rs) 跳过采样，仍然每帧执行回调。回调、过期信号清空、帧末结算和编号回收计入整关回放循环，八阶段合计不含这些耗时。

下表列出「脚本与机关执行」内各入口的累计耗时均值。同名入口跨实例累加。原生关卡系统共用参数绑定，计时仍按各自的原版入口名归类。

| 入口 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| `Gameplay_Ingame` | 342.47 | 5.27 |
| `Gameplay_Energy` | 117.37 | 0.69 |
| `Gameplay_Events` | 65.47 | 0.66 |
| `Event_handler` | 81.06 | 0.09 |
| `Levelinit_build` | 69.91 | 13.10 |
| `Loading_Manager` | 5.37 | 1.45 |
| `P_Extra_Point_MF Script` | 89.26 | 2.04 |
| 奖励小球粒子脚本（`Frame1`–`Frame6`） | 231.00 | 0.01 |
| `Sound_Manager` | 217.44 | 0.00 |
| `Music_Manager` | 74.10 | 0.00 |
| `Gameplay_Sky` / `Ball_Shadow` / `P_Extra_Life Anim Script` | 202.94 | 0.00 |
| `P_Extra_Life_MF Script` / `P_Extra_Life_Init` | 21.16 | 0.27 |
| 其他顶层入口 | 90.56 | 4.73 |
| 阶段内其余耗时（查询、派发与登记） | 72.27 | 3.87 |
| **脚本与机关执行合计** | **1,680.40** | **32.17** |

[`Gameplay_Ingame`](../ballance-runtime/src/level/ingame.rs) 包含玩家球的生成与重生、掉落检测、变球、相机跟随和方向输入。球与轨道的碰撞求解计入「物理推进与宿主回调」。衡量搜索收益时应另看关闭计时后的回放吞吐。

#### 无头并行搜索与 PGO 构建

两个构建都只用 `ballance-runtime`。每项在常驻进程中预热 1 批，HS01 测 8 批，HS12 测 6 批。计时从写入请求到读完最后一行结果，包含进程间通信。批耗时和吞吐分别取中位数。

- `search_replay rules` 每次重新创建模拟实例。HS01 `6f53e941c213` 共 23,260 个输入，测试用 `limit=23250` 截至终点，跳过最后 10 帧。
- `branch_probe` 在 `READY` 后开始测量，排除前缀回放和初始检查点创建。各候选从同一检查点出发，保留原始输入。HS01 从输入 4,390 起，短分支到 4,406，长分支到 23,250。HS12 `02b04d02b259` 从输入 33,000 到 36,500。截止位置均不含在内。

| 场景 | 线程 | 每批候选数 × 每条帧数 | Release（ms） | Release（帧/秒） | Perf + PGO（ms） | Perf + PGO（帧/秒） |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| HS01 `search_replay` | 1 | 1 × 23,250 | 200.26 | 116,102 | 179.26 | 129,699 |
| HS01 `branch_probe` | 1 | 768 × 16 | 30.87 | 398,102 | 25.39 | 483,971 |
| HS01 `branch_probe` | 1 | 2 × 18,860 | 268.24 | 140,619 | 235.40 | 160,235 |
| HS01 `branch_probe` | 1 | 16 × 18,860 | 2,129.59 | 141,699 | 1,869.05 | 161,451 |
| HS01 `branch_probe` | 4 | 16 × 18,860 | 562.04 | 536,897 | 494.54 | 610,186 |
| HS01 `branch_probe` | 8 | 16 × 18,860 | 290.64 | 1,038,264 | 255.52 | 1,180,947 |
| HS12 `branch_probe` | 1 | 1 × 3,500 | 512.43 | 6,830 | 496.42 | 7,051 |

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
| HS01 | 保存 `checkpoint()` | 6.52 | 7.54 | 150,383 |
| HS01 | 前进 1 帧后恢复 | 6.81 | 7.29 | 143,073 |
| HS01 | 前进 200 帧后恢复 | 8.27 | 10.75 | 114,095 |
| HS01 | 克隆 `clone_simulation()` | 8.02 | 8.69 | 123,014 |
| HS12 | 保存 `checkpoint()` | 10.25 | 11.19 | 94,266 |
| HS12 | 前进 1 帧后恢复 | 14.98 | 18.90 | 63,853 |
| HS12 | 前进 200 帧后恢复 | 102.14 | 125.10 | 9,745 |
| HS12 | 克隆 `clone_simulation()` | 12.38 | 14.31 | 79,214 |

#### 保留型检查点内存与保存延迟（同时驻留 200 份，模拟 MCTS / Beam Search 池）

用全局分配计数器测量 200 份检查点同时驻留时的净堆内存增量，再除以 200。同状态池重复保存同一状态，步进池每推进 2 帧保存一次。

| 场景 | 保留池类型（200 份驻留） | 堆内存（KiB / 份） | 保存 P50（μs） | 保存 P95（μs） | 保存吞吐（次/秒） |
| --- | --- | ---: | ---: | ---: | ---: |
| HS01 | 同状态池（`retained_same_state`） | 23.49 | 8.11 | 11.42 | 114,942 |
| HS01 | 步进池（`retained_stepped_pool`） | 127.71 | 7.88 | 11.23 | 121,004 |
| HS12 | 同状态池（`retained_same_state`） | 41.04 | 13.03 | 18.15 | 72,554 |
| HS12 | 步进池（`retained_stepped_pool`） | 558.13 | 17.30 | 23.54 | 55,423 |

#### 恢复后推进一帧

原生运行时在[恢复快照时使执行计划失效](../ballance-runtime/src/runtime/tick.rs)，下一帧会重新构建执行计划。短分支搜索需要把这部分成本算进去。

各线程先用 `clone_simulation()` 创建独立实例，共享只读检查点。同步后每组共执行 800 次 `restore_checkpoint() + step_headless()`。表中每次耗时为整组墙钟时间除以 800，反映多线程的聚合吞吐。

| 线程数 | HS01 墙钟耗时（μs/次） | HS01 聚合吞吐（次/秒） | HS12 墙钟耗时（μs/次） | HS12 聚合吞吐（次/秒） |
| --- | ---: | ---: | ---: | ---: |
| 1 线程 | 9.63 | 103,826 | 167.11 | 5,984 |
| 4 线程 | 3.20 | 312,258 | 44.50 | 22,472 |
| 8 线程 | 1.95 | 513,168 | 23.37 | 42,796 |

---

### GUI 与渲染

#### 画面准备 CPU 耗时与起播（`profile_presentation` / `profile_startup`）

HS01 输入 900 起以 60 Hz 驱动默认 `ballance-runtime` 回放（约 4 输入/显示帧），预热 30 帧后统计 300 帧稳态（静态合批后场景网格实体 218 个，平均每帧 2.0 次变换写回）：

| 组件 | P50（ms） | P95（ms） |
| --- | ---: | ---: |
| 场景与网格同步 | 0.013 | 0.014 |
| Sprite | 0.013 | 0.015 |
| 粒子 | 0.010 | 0.013 |
| UI（egui） | 0.002 | 0.003 |
| 天空 | <0.001 | 0.001 |
| 灯光 | <0.001 | 0.001 |
| 音频状态同步 | <0.001 | 0.002 |
| 相机 | <0.001 | <0.001 |
| **绘图准备合计（不含模拟）** | **0.042** | **0.049** |
| 回放模拟（`ballance-runtime`，约 4 输入/帧） | 0.091 | 0.112 |
| **含模拟总计** | **0.134** | **0.158** |

`profile_startup`（7 ms/帧预算）：HS01 重建实例 1.02 ms，起播阶段单次更新峰值 11.23 ms，起播后前 30 个输入单次更新峰值 12.33 ms。

#### 离屏 Metal GPU 绘制（`profile_gpu_lifecycle`）

无系统窗口，非流水线串行执行（禁用 `PipelinedRenderingPlugin`），单视图融合 `GamePass`，连续吞吐固定在输入 1,320 绘制 240 帧：

| 关卡与视口 | 运行时 | 同步到提交 P50（ms） | 同步到 GPU 完成 P50（ms） | 连续吞吐（帧/秒） | 单通道 GPU P50（ms） |
| --- | --- | ---: | ---: | ---: | ---: |
| HS01，1,280 × 960（4×MSAA） | `ballance-runtime` | 0.383 | 1.687 | 2,307.4 | 0.086 |
| HS01，2,560 × 1,920（4×MSAA） | `ballance-runtime` | 0.411 | 1.726 | 2,189.8 | 0.254 |

1,280 × 960 开启 `BALLANCE_GPU_BENCH_TRACE`：主线程 `frame`（含 `PostUpdate`）P50 0.139 ms；渲染线程合计 P50 0.514 ms（`render_assets` 0.061 ms + `render_prepare` 0.309 ms + `render_submit` 0.144 ms）；首帧与首次粒子/半透明帧峰值 ≤ 9.8 ms。

#### 实际桌面窗口采集（`ballance-player`）

聚焦窗口 2,400 × 1,800 物理视口，4×MSAA，关闭 VSync，`BALLANCE_NO_VSYNC_DRAWABLES=3`，`BALLANCE_PLAYER_PROFILE_LIMIT=0`，1,115 个稳态帧：

| 区段 | Mean（ms） | P50（ms） | P95（ms） |
| --- | ---: | ---: | ---: |
| 画面帧间隔（`frame_interval`） | 0.312 | 0.314 | 0.447 |
| 主线程帧耗时（`frame`，含 `PostUpdate`） | 0.162 | 0.153 | 0.235 |
| 渲染资产准备（`render_assets`） | 0.066 | 0.062 | 0.096 |
| 渲染队列与准备（`render_prepare`） | 0.042 | 0.040 | 0.057 |
| 渲染提交区段（`render_submit`） | 0.173 | 0.162 | 0.244 |
| **渲染线程 CPU 合计** | **0.281** | **0.269** | **0.369** |
| `Cleanup + ExtractSchedule` 串行屏障 | 0.052 | 0.050 | 0.081 |
| 获取交换链图像（`surface_acquire`） | 8.059 | 8.066 | 8.384 |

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
