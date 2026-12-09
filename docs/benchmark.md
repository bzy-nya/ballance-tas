# 性能基准

本页记录工作区当前各子系统的性能与内存基线，以及对应的复现命令。

## 测试环境

- 硬件与系统：Apple M4 Pro（macOS 15.7.7，120 Hz 显示器，ARM64）
- 工具链：Rust 1.100.0
- 构建配置：
  - 常规测量使用 `--release`（Thin LTO，热点 crate `codegen-units = 1`）。
  - 最高吞吐无头搜索使用 `--profile perf`（Fat LTO + `codegen-units = 1` + `panic = "abort"`）配合 [PGO 构建工具](../tools/search/src/bin/build_pgo.rs)（`-C target-cpu=native` + `llvm-profdata`）。
  - 在 `x86_64` 主机上，`ballance-physics` 默认启用 `x87-native` 硬件 PC64 路径；ARM64 等非 `x86_64` 目标自动使用可移植软模拟。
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
| 球与固定三角网格 | 96,000 | 3 | 1,265,017 | 0.79 |
| 普通凸体 | 96,000 | 3 | 300,201 | 3.33 |
| 密集凸体 | 96,000 | 3 | 317,586 | 3.15 |
| 密集凸体长跑 | 160,000 | 5 | 319,317 | 3.13 |

#### 实际关卡物理阶段（`physics_benchmark`）

对 Env_A 回放窗口重复测量 3 次，计入物理管理器、碰撞回调与场景姿态同步；脚本、资源加载、起播与观测序列化在计时外。

| 关卡窗口 | 每次输入数 | 每次 PSI 步数 | 中位吞吐（帧/秒） | 单帧 P95（ms） | 最大活跃动态刚体数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| HS01（输入 900 起） | 1,600 | 880 | 155,138 | 0.021 | 1 |
| HS12（输入 33,000 起） | 3,500 | 1,925 | 4,014 | 0.661 | 37 |

#### 物理组件分项耗时（`physics-profile`）

HS01 窗口（1,600 输入）与 HS12 窗口（3,500 输入）各重复 3 次，下表为同构建下的调用次数与中位累计耗时（各计时点存在包含关系；世界推进分别占物理管理器总耗时的 92.8% 与 98.7%）：

| 物理组件 | HS01 调用次数 | HS01 中位耗时（ms） | HS12 调用次数 | HS12 中位耗时（ms） |
| --- | ---: | ---: | ---: | ---: |
| 物理管理器合计 | 1,600 | 11.53 | 3,500 | 922.13 |
| 世界推进 | 1,600 | 10.70 | 3,500 | 910.59 |
| 碰撞与持续接触通知 | 1,600 | 0.35 | 3,500 | 3.65 |
| 场景姿态同步 | 1,600 | 0.35 | 3,500 | 7.58 |
| PSI 阶段 | 880 | 3.15 | 1,925 | 451.56 |
| 更新最近距离查询 | 962 | 3.36 | 4,904 | 29.03 |
| 筛选下一次碰撞事件 | 2,562 | 2.12 | 8,400 | 252.24 |
| 接触求解合计 | 948 | 2.82 | 4,123 | 463.73 |
| 接触检测 | 948 | 1.02 | 4,123 | 125.67 |
| 接触检测后处理（含响应） | 948 | 1.73 | 4,123 | 335.13 |

---

### 关卡回放与运行时

#### 无界面整关回放（SR01 `e51759cef1e6`，20,587 输入）

各预热 1 次后交替测量 5 次；回放循环计入脚本、物理与观测，资源加载、构造与起播在计时外。

| 运行方式 | 资源加载（ms） | 回放循环中位数（ms） | 实测范围（ms） | 回放吞吐（帧/秒） |
| --- | ---: | ---: | ---: | ---: |
| Virtools | 256.36 | 1,876.27 | 1,871.53–1,980.89 | 10,972 |
| `ballance-runtime` | 254.79 | 309.09 | 306.51–312.60 | 66,606 |

`level_benchmark`（默认 Virtools，SR02 `a0c50cf0d1b4` 前 1,000 输入，3 次）：资源与录制加载 270.28 ms，重建实例中位数 3.57 ms，回放中位吞吐 4,881 帧/秒。

#### 运行时分阶段与入口明细（`runtime-profile`，SR01 整关 5 次均值）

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
| **八阶段合计** | **1,911.12** | **332.96** |

「脚本与机关执行」入口明细（`ballance-runtime` 中物理推进与宿主回调占总耗时 79.2%）：

| 「脚本与机关执行」明细 | Virtools（ms） | `ballance-runtime`（ms） |
| --- | ---: | ---: |
| `Gameplay_Ingame` | 317.11 | 5.94 |
| `Gameplay_Energy` | 103.13 | 2.77 |
| `Gameplay_Events` | 62.86 | 0.84 |
| `Event_handler` | 81.29 | 0.07 |
| `Levelinit_build` | 80.38 | 14.93 |
| `Loading_Manager` | 32.02 | 20.58 |
| `P_Extra_Point_MF Script` | 82.69 | 5.41 |
| 奖励小球粒子脚本（`Frame1`–`Frame6`） | 223.67 | 0.01 |
| `Sound_Manager` | 207.77 | 0.00 |
| `Music_Manager` | 70.86 | 0.00 |
| `Gameplay_Sky` / `Ball_Shadow` / `P_Extra_Life Anim Script` | 181.75 | 0.00 |
| 其他顶层入口（各 30 项） | 107.36 | 5.15 |
| 阶段内其余耗时（查询、派发与登记） | 52.68 | 3.71 |
| **脚本与机关执行合计** | **1,603.57** | **59.41** |

#### 无头并行搜索与 PGO 构建

以 HS01 `6f53e941c213`（23,250 输入帧）测量原生无头搜索链路：`search_replay rules` 预热 1 轮后连续回放 5 轮取中位数；`branch_probe` 从输入 4,390 的 `SimulationCheckpoint<SearchTracker>` 跨线程并行评估 16 条完整后缀（16 × 18,860 帧）。

| 测量项 | `--release`（Thin LTO） | `--profile perf` + PGO（Native CPU） |
| --- | ---: | ---: |
| `search_replay rules`（5 次中位数，23,250 帧） | 389.9 ms（59,624 帧/秒） | 383.2 ms（60,669 帧/秒） |
| `branch_probe` 1 线程（16 × 18,860 帧） | 4.209 s（71,696 帧/秒） | 3.880 s（77,782 帧/秒） |
| `branch_probe` 4 线程（16 × 18,860 帧） | 1.087 s（277,595 帧/秒） | 1.008 s（299,442 帧/秒） |
| `branch_probe` 8 线程（16 × 18,860 帧） | 0.555 s（543,601 帧/秒） | 0.517 s（583,232 帧/秒） |

---

### 检查点存储、恢复与保留型内存

使用 `checkpoint_benchmark`（常规 `--release` 构建，`SimulationCheckpoint<SearchTracker>`）在两类代表性关卡状态测量：
- HS01（Level_01，输入 4,390）：单球常规场景（46 个刚体、1 个活跃动态刚体、26 个持续接触）。
- HS12（Level_12，输入 34,000）：重度多刚体场景（97 个刚体、28 个活跃动态刚体、84 个持续接触）。

#### 单线程存储、恢复与克隆（200 次；长距回滚为推进 200 帧后 50 次恢复）

| 场景 | 操作 | P50（μs） | P95（μs） | 平均吞吐（次/秒） |
| --- | --- | ---: | ---: | ---: |
| HS01（输入 4,390） | 存储检查点 `checkpoint()` | 8.5 | 8.9 | 118,079 |
| HS01（输入 4,390） | 前进 1 帧后恢复 `restore_checkpoint()` | 6.1 | 7.2 | 159,910 |
| HS01（输入 4,390） | 前进 200 帧后回滚 `restore_checkpoint()` | 8.9 | 15.8 | 101,018 |
| HS01（输入 4,390） | 克隆新实例 `clone_simulation()` | 11.3 | 12.5 | 86,719 |
| HS12（输入 34,000） | 存储检查点 `checkpoint()` | 14.0 | 17.2 | 69,827 |
| HS12（输入 34,000） | 前进 1 帧后恢复 `restore_checkpoint()` | 13.8 | 15.6 | 70,703 |
| HS12（输入 34,000） | 前进 200 帧后回滚 `restore_checkpoint()` | 91.8 | 109.1 | 10,725 |
| HS12（输入 34,000） | 克隆新实例 `clone_simulation()` | 22.7 | 25.8 | 44,801 |

#### 保留型检查点内存与保存延迟（同时驻留 200 份，模拟 MCTS / Beam Search 池）

通过全局分配计数器测量同时在内存中保留 200 份 `SimulationCheckpoint<SearchTracker>` 的净堆内存增量（含同状态保留池与每推进 2 步保存 1 份的演化池）：

| 场景 | 保留池类型（200 份驻留） | 堆内存（KiB / 份） | 保存 P50（μs） | 保存 P95（μs） | 保存吞吐（次/秒） |
| --- | --- | ---: | ---: | ---: | ---: |
| HS01（输入 4,390） | 同状态保留池（`retained_same_state`） | 54.5 | 11.3 | 17.0 | 83,529 |
| HS01（输入 4,390） | 步进演化池（`retained_stepped_pool`，步距 2） | 123.1 | 11.1 | 15.2 | 87,344 |
| HS12（输入 34,000） | 同状态保留池（`retained_same_state`） | 131.2 | 20.6 | 31.2 | 45,673 |
| HS12（输入 34,000） | 步进演化池（`retained_stepped_pool`，步距 2） | 592.9 | 25.0 | 35.1 | 39,144 |

#### 多线程并发恢复（合计 800 次 `restore_checkpoint() + step_headless()`）

各工作线程预先 `clone_simulation()`，栅栏同步后共享同一只读 `Send + Sync` 检查点：

| 线程数 | HS01 墙钟耗时（μs/次） | HS01 聚合吞吐（次/秒） | HS12 墙钟耗时（μs/次） | HS12 聚合吞吐（次/秒） |
| --- | ---: | ---: | ---: | ---: |
| 1 线程 | 13.2 | 75,613 | 284.1 | 3,520 |
| 4 线程 | 4.3 | 233,066 | 84.4 | 11,852 |
| 8 线程 | 4.2 | 236,675 | 46.9 | 21,324 |

---

### GUI 与渲染

#### 画面准备 CPU 耗时与起播（`profile_presentation` / `profile_startup`）

HS01 输入 900 起以 60 Hz 驱动默认 `ballance-runtime` 回放（约 4 输入/显示帧），预热 30 帧后统计 300 帧稳态（静态合批后场景网格实体 218 个，平均每帧 2.0 次变换写回）：

| 组件 | P50（ms） | P95（ms） |
| --- | ---: | ---: |
| 场景与网格同步 | 0.012 | 0.014 |
| Sprite | 0.010 | 0.011 |
| 粒子 | 0.007 | 0.009 |
| UI（egui） | 0.002 | 0.002 |
| 天空 | 0.001 | 0.001 |
| 灯光 | 0.001 | 0.001 |
| 音频状态同步 | 0.001 | 0.001 |
| 相机 | <0.001 | <0.001 |
| **绘图准备合计（不含模拟）** | **0.034** | **0.039** |
| 回放模拟（`ballance-runtime`，约 4 输入/帧） | 0.072 | 0.115 |
| **含模拟总计** | **0.107** | **0.150** |

`profile_startup`（7 ms/帧预算）：HS01 重建实例 1.02 ms，起播阶段单次更新峰值 11.23 ms，起播后前 30 个输入单次更新峰值 12.33 ms。

#### 离屏 Metal GPU 绘制（`profile_gpu_lifecycle`）

无系统窗口，非流水线串行执行（禁用 `PipelinedRenderingPlugin`），单视图融合 `GamePass`，连续吞吐固定在输入 1,320 绘制 240 帧：

| 关卡与视口 | 运行时 | 同步到提交 P50（ms） | 同步到 GPU 完成 P50（ms） | 连续吞吐（帧/秒） | 单通道 GPU P50（ms） |
| --- | --- | ---: | ---: | ---: | ---: |
| HS01，1,280 × 960（4×MSAA） | `ballance-runtime` | 0.815 | 2.175 | 1,130.5 | 0.096 |
| HS01，2,560 × 1,920（4×MSAA） | `ballance-runtime` | 0.819 | 2.172 | 1,135.9 | 0.080 |

1,280 × 960 开启 `BALLANCE_GPU_BENCH_TRACE`：主线程 `frame`（含 `PostUpdate`）P50 0.139 ms；渲染线程合计 P50 0.514 ms（`render_assets` 0.061 ms + `render_prepare` 0.309 ms + `render_submit` 0.144 ms）；首帧与首次粒子/半透明帧峰值 ≤ 9.8 ms。

#### 实际桌面窗口采集（`ballance-player`）

聚焦窗口 2,400 × 1,800 物理视口，4×MSAA，关闭 VSync，`BALLANCE_NO_VSYNC_DRAWABLES=3`，`BALLANCE_PLAYER_PROFILE_LIMIT=0`，1,115 个稳态帧：

| 区段 | Mean（ms） | P50（ms） | P95（ms） |
| --- | ---: | ---: | ---: |
| 画面帧间隔（`frame_interval`） | 2.133 | 1.528 | 7.049 |
| 主线程帧耗时（`frame`，含 `PostUpdate`） | 0.165 | 0.146 | 0.302 |
| 渲染资产准备（`render_assets`） | 0.076 | 0.057 | 0.205 |
| 渲染队列与准备（`render_prepare`） | 0.227 | 0.217 | 0.323 |
| 渲染提交区段（`render_submit`） | 0.189 | 0.177 | 0.285 |
| **渲染线程 CPU 合计** | **0.492** | **0.470** | **0.713** |
| `Cleanup + ExtractSchedule` 串行屏障 | 0.083 | 0.054 | 0.245 |
| 获取交换链图像（`surface_acquire`） | 1.515 | 0.938 | 6.375 |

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
cargo bench --offline -p ballance-tas --features virtools --bench physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
cargo bench --offline -p ballance-tas --features virtools --bench physics_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 33000 3500 3 env-a

# 物理组件分项耗时（physics-profile）
cargo bench --offline -p ballance-tas --features "virtools,physics-profile" \
  --bench physics_benchmark -- \
  Level_01 fixtures/tas/HS01_37c3b04d633b.tas 900 1600 3 env-a
cargo bench --offline -p ballance-tas --features "virtools,physics-profile" \
  --bench physics_benchmark -- \
  Level_12 fixtures/tas/HS12_02b04d02b259.tas 33000 3500 3 env-a
```

### 关卡回放、运行时剖析与 PGO 并行搜索

```sh
# 整关无界面回放（默认 ballance-runtime；测 Virtools 加 --features virtools 并去掉 --ballance-runtime）
cargo run --release --offline -p ballance-tas -- \
  replay-level assets fixtures/tas/SR01_e51759cef1e6.tas --level 1 --skip-opening --until-finish \
  --ballance-runtime

# 关卡前缀与资源加载（Virtools）
cargo bench --offline -p ballance-tas --features virtools --bench level_benchmark -- \
  Level_02 fixtures/tas/SR02_a0c50cf0d1b4.tas 1000 3

# 运行时分阶段与入口耗时（runtime-profile）
cargo run --release --offline -p ballance-tas --features runtime-profile -- \
  replay-level assets fixtures/tas/SR01_e51759cef1e6.tas --level 1 --skip-opening --until-finish \
  --ballance-runtime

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
