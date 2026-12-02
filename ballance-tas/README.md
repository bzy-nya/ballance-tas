# ballance-tas

`ballance-tas` 提供 Ballance `.tas` 录制的编解码、命令行回放与原版世界对照工具（`ballance-tas`），以及基于 `ballance-client` 的桌面回放与逐帧编辑器 TAS Studio（`ballance-tas-gui`）。

## Cargo Features

| Feature | 默认启用 | 说明 |
| --- | :---: | --- |
| `virtools` | 否 | 可选编入 `virtools-runtime`，支持运行原版 Virtools 行为图、`inspect-level`、`reference_replay` 与双后端对照测试 |
| `gui` | 否 | 启用 `ballance-client` 与 `ballance-tas-gui` 桌面客户端（无界面 CLI 默认不引入任何图形库） |
| `physics-profile` / `runtime-profile` | 否 | 分别启用物理组件或运行时阶段分项计时 |
| `physics-trace` | 否 | 启用底层物理诊断日志 |
| `x87-native` | 否 | 转发 `ballance-physics/x87-native` 硬件 x87 PC64 路径 |

默认构建仅使用原生 `ballance-runtime`（依赖树不含 `virtools-runtime`）：

```sh
# 纯原生无头构建
cargo build --release --offline -p ballance-tas

# 纯原生 TAS Studio
cargo run --release --offline --features gui \
  -p ballance-tas --bin ballance-tas-gui -- --renderer metal
```

---

## 命令行工具（`ballance-tas`）

```sh
# 检查 .tas 录制帧数与输入时长
cargo run --offline -p ballance-tas -- inspect fixtures/tas/SR01_e51759cef1e6.tas

# 检查原版 NMO 关卡资产摘要（需 virtools feature）
cargo run --offline -p ballance-tas --features virtools -- inspect-level assets Level_01.NMO

# 回放关卡（默认原生 ballance-runtime；启用 --features virtools 时默认 Virtools，可加 --ballance-runtime 切换）
cargo run --release --offline -p ballance-tas -- \
  replay-level assets fixtures/tas/SR04_315944aed766.tas --level Level_04

# 与原版参考包逐帧比对全场物理世界（加 --matrices 比对实体矩阵，--keep-going 收集全部首差）
cargo run --release --offline -p ballance-tas -- \
  compare-world assets fixtures/reference/HS04_994dbbab450e-env-A.reference.tar.gz --matrices

# 比较两份 JSON 轨迹 / 导入原版文本转储
cargo run --offline -p ballance-tas -- compare REFERENCE.json ACTUAL.json
cargo run --offline -p ballance-tas -- import-dump DUMP.txt METADATA.json OUTPUT.json
```

`replay-level` 额外支持 `--instant-extra-rewards`（即时发放奖励得分）以及 Virtools 兼容选项 `--suppress-sound-instances` / `--rewrite-play-minion`。

常用示例程序（位于 `examples/`）：
- `rust_replay` / `reference_replay`：完整回放与原版参考包逐帧比对（`reference_replay` 需 `--features virtools`）。
- `search_replay` / `branch_probe`：面向路线搜索的常驻进程回放器与多线程并行分支评估器。
- `checkpoint_benchmark` / `world_benchmark` / `physics_benchmark` / `level_benchmark`：性能基准工具（`physics_benchmark`、`level_benchmark` 需 `--features virtools`），用法见 [性能基准](../docs/benchmark.md)。

---

## TAS Studio（`ballance-tas-gui`）

### 启动与命令行参数

```sh
# 默认使用原生 ballance-runtime 与 Vulkan
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-gui

# macOS 使用 Metal 直接播放录制
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-gui -- \
  --renderer metal --tas fixtures/tas/SR01_e51759cef1e6.tas --play
```

可用参数：
- `--assets DIR`：指定游戏资源目录（默认当前目录下的 `assets`）。
- `--tas FILE`、`--level 1..13`、`--play`：打开指定 `.tas` 文件、指定关卡（外部文件无法自动匹配时使用）并立即播放。
- `--ballance-runtime`：切换到原生规则与关卡包（无 `virtools` 构建下默认即为此模式）。
- `--renderer vulkan|metal`：选择图形后端（`metal` 仅 macOS 可用）。
- `--screenshot FILE.png [--screenshot-frame N] [--exit-after-screenshot]`：跳至指定帧截屏并在完成后退出。
- `--profile OUTPUT.jsonl`：记录模拟启动后 90 秒内的逐帧耗时剖析日志，指标口径见 [GUI 与渲染基准](../docs/benchmark.md#gui-与渲染)。

### 回放与定位

| 快捷键 | 操作 |
| --- | --- |
| `F5` | 播放或继续 |
| `F6` | 暂停回放 |
| `F7` | 执行下一帧输入 |
| `Home` | 切换到自由相机，关闭跟随并回到关卡起点 |

- 在底部 `Input` 输入编号并回车，或拖动时间轴松开，即可跳转到指定输入帧（`0` 为第一帧执行前，`1` 为第一帧执行后；重建期间音频静音）。
- `Observation` 面板展示球位置、速度、角速度与当帧事件；右侧虚拟键盘展示当前帧输入；时间轴黄色标记为检查点，紫色区间为游戏内暂停。
- 勾选 `Use game camera` 切换游戏原视角；自由视角下左键平移、右键旋转、滚轮缩放，可开启 `Follow ball in free view` 跟随玩家球。

### 逐帧编辑与保存

1. 点击 `New TAS`（创建含 1 帧 60 Hz 空白输入的新录制）或载入已有文件后点击 `Edit TAS` 进入编辑模式。
2. 暂停并定位到目标输入帧（编辑器选中刚执行的那一帧；位于 `Input 0` 时选中第 1 帧）。
3. 点击虚拟键盘或按下对应实体键切换按键状态，在 `Frame duration` 修改帧时长（ms），点击 `Apply` 生效或 `Reset` 撤销未应用更改。
4. 使用 `Insert blank after`、`Duplicate`、`Delete` 增删帧；修改已执行的历史输入后，Studio 会从头重放至当前游标并更新 `Observation`。
5. 通过 `Save` / `Save as…` 写出标准 `.tas` 文件。

### 架构与自定义回放后端

- 回放工作线程在后台按录制逐帧推进 `ballance_core::Simulation`，GUI 线程读取最新完成的场景快照并按序消费事件；重播或向后跳帧会复用已采集的启动帧时长以保证一致性。
- 若需让 `replay::Session` 驱动自定义模拟后端，可实现 [replay::Backend](src/replay.rs) 的 `identity`、`reset` 与 `step`。
