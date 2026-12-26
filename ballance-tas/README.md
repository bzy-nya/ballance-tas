# ballance-tas

`ballance-tas` 提供 Ballance `.tas` 录制的编解码、命令行回放与原版世界对照工具（`ballance-tas`），以及基于 `ballance-client` 的桌面回放与逐帧编辑器 TAS Studio（`ballance-tas-studio`）。

## Cargo Features

| Feature | 默认启用 | 说明 |
| --- | :---: | --- |
| `virtools` | 否 | 可选编入 `virtools-runtime`，支持运行原版 Virtools 行为图、`inspect-level` 与双后端对照测试 |
| `gui` | 否 | 启用 `ballance-client` 与 `ballance-tas-studio` 桌面客户端（无界面 CLI 默认不引入任何图形库） |
| `physics-profile` / `runtime-profile` | 否 | 分别启用物理组件或运行时阶段分项计时 |
| `physics-trace` | 否 | 启用底层物理诊断日志 |
| `x87-native` | 否 | 转发 `ballance-physics/x87-native` 硬件 x87 PC64 路径 |

默认构建仅使用原生 `ballance-runtime`（依赖树不含 `virtools-runtime`）：

```sh
# 纯原生无头构建
cargo build --release --offline -p ballance-tas

# 纯原生 TAS Studio（macOS 使用 Metal，其他平台使用 Vulkan）
cargo run --release --offline --features gui \
  -p ballance-tas --bin ballance-tas-studio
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

# 与原版参考包逐帧比对玩家球与通关条件（默认原生 ballance-runtime；加 --features virtools 默认测 Virtools）
cargo run --release --offline -p ballance-tas -- \
  reference-replay assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz --ballance-runtime

# 与原版参考包逐帧比对全场物理世界（加 --matrices 比对实体矩阵，--keep-going 收集全部首差）
cargo run --release --offline -p ballance-tas -- \
  compare-world assets fixtures/reference/HS04_994dbbab450e-env-A.reference.tar.gz --matrices

# 比较两份 JSON 轨迹 / 导入原版文本转储
cargo run --offline -p ballance-tas -- compare REFERENCE.json ACTUAL.json
cargo run --offline -p ballance-tas -- import-dump DUMP.txt METADATA.json OUTPUT.json
```

`replay-level` 额外支持 `--skip-opening`（跳过开场动画）、`--until-finish`（回放至通关或 GameOver，而非首检查点）、`--instant-extra-rewards`（即时发放奖励得分）以及 Virtools 兼容选项 `--suppress-sound-instances` / `--rewrite-play-minion`，开启 `--features runtime-profile` 时自动附加运行时各阶段剖析报告；位置参数与可选 flag 顺序无关。

配套基准与搜索工具：
- 基准套件（位于 `ballance-tas/benchmark/`，通过 `cargo bench -p ballance-tas --bench <名称> -- ...` 运行）：`checkpoint_benchmark`、`world_benchmark`、`physics_benchmark`、`level_benchmark`（后两者需 `--features virtools`），用法见 [性能基准](../docs/benchmark.md)。
- 路线搜索工作进程（位于 [tools/search/](../tools/search/)，`ballance-search` crate）：`search_replay` 与 `branch_probe`。

---

## TAS Studio（`ballance-tas-studio`）

### 启动与命令行参数

```sh
# 默认使用原生 ballance-runtime（macOS 使用 Metal，其他平台使用 Vulkan）
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-studio

# 直接加载并播放指定录制
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-studio -- \
  --tas fixtures/tas/SR01_e51759cef1e6.tas --play
```

可用参数：
- `--assets DIR`：指定游戏资源目录（默认当前目录下的 `assets`）。
- `--tas FILE`、`--ref FILE`、`--ref-offset OFFSET`、`--level 1..13`、`--play`：打开指定 `.tas` 文件、可选加载另一份 `.tas` 作为半透明参考幽灵球（Reference Ghost）并设置参考时间偏移（秒或 `ms`，如 `1.25`、`-0.5s`、`250ms`）、指定关卡（外部文件无法自动匹配时使用）并立即播放。
- `--ballance-runtime`：切换到原生规则与关卡包（无 `virtools` 构建下默认即为此模式）。
- `--screenshot FILE.png [--screenshot-frame N] [--exit-after-screenshot]`：跳至指定帧截屏并在完成后退出。
- `--profile OUTPUT.jsonl`：记录模拟启动后 90 秒内的逐帧耗时剖析日志，指标口径见 [GUI 与渲染基准](../docs/benchmark.md#gui-与渲染)。

### 回放与定位

| 快捷键 | 操作 |
| --- | --- |
| `Space` / `K` / `F5` | 播放或暂停（开启键盘捕获时 `Space` 用于编辑按键，`K` / `F5` 仍可切换播放/暂停） |
| `F6` | 暂停回放 |
| `→` / `.` / `F7` | 单帧前进（`+1`；`Shift` 为 `+10`，`Alt` 为 `+60`，长按连发；开启键盘捕获时 `→` 用于编辑按键） |
| `←` / `,` | 单帧后退（`−1`；`Shift` 为 `−10`，`Alt` 为 `−60`，长按连发；开启键盘捕获时 `←` 用于编辑按键） |
| `[` / `]` | 跳转到上一个 / 下一个检查点 |
| `R` / `Shift + R` | 跳回第 `0` 帧 / 完全重启模拟 |
| `-` / `=` / `0` | 降低倍速 / 提高倍速 / 重置为 `1.0x`（关闭键盘捕获时 `Backspace` 也可重置） |
| `1` / `2` / `3` | 切换 `Game` / `Ball` / `Free` 相机 |
| `Home` | 切换到自由相机并回到关卡起点 |
| `M` | 静音 / 取消静音 |
| `Cmd/Ctrl + S` | 保存当前 `.tas`（加 `Shift` 另存为） |

- 底部播控栏提供矢量播控图标（重播、单帧后退/前进、播放/暂停、检查点前后跳转 `<<` / `>>`）、对数刻度倍速滑条（`0.1x–16x`，双击重置为 `1x`）、当前帧/总帧数及时间码；载入或编辑录制后后台会自动扫描全片事件标记（检查点、终点、掉球、变球、水晶、加命、重置、暂停与帧率切换）及速度曲线；原生运行时内置分层内存关键帧缓存，可流畅回退与编辑；在 `Frame` 输入编号按回车（`Esc` 取消），或悬停预览/拖动时间轴松开，即可跳转至目标帧（`0` 为第一帧执行前，`1` 为第一帧执行后；重建期间音频静音）。
- 右侧 `Observation` 面板以高密度遥测表格集中呈现球种、关卡状态、Sector/Score/Lives、世界坐标/速度/角速度矩阵、水平与垂直分速、加速度、航向/俯仰角、滚滑比、双 3D 向量表盘与 `±120` 帧速度对比曲线。标题栏提供 `3D Contacts` 开关，可在 3D 视口中直接叠加球体接触点、接触面法向与摩擦矢量、面/棱/顶点特征与倾角以及离散碰撞冲击标注。
- 点击左侧 `LIBRARY` 条目旁的 `Ref` 或顶栏 `+ Ref…`，可加载另一份 `.tas` 作为半透明参考球。参考球、`VS REF` 差值和速度曲线按两条录像各自扣除游戏内暂停后的累计时长对齐（可通过顶栏的 `Offset` 拖拽/输入秒或 `ms` 手动平移参考时间，或点击 `Sync` 按当前球体位置一键对齐、点 `Reset` 归零）。主录像暂停时参考球也停在原处，参考录像自身的暂停会跳过。底部帧号和时间码仍包含全部输入。
- 左侧提供原版 13 关与 `+` 自定义用户关卡入口、可导入目录/文件（支持拖放 `.tas`、`.pack`、`.nmo` 与文件夹，按住 `Shift` 拖放可直接作为参考球）及按当前关卡筛选的录制库，底部固定相机模式（`Game` / `Ball` / `Free` + `Reset`）与音量控制；在 3D 视口中左键旋转、右键平移、滚轮缩放会自动切入自由视角，视口右上角实时显示当前相机与捕获状态。

### 逐帧编辑与保存

1. 从左侧 `LIBRARY` 选择录制（支持按名称筛选或仅看当前关卡），或点击顶栏 `New` / `Open…` 载入录制。
2. 暂停时右侧 `INPUT` 面板直接处于可编辑状态：上方相邻帧输入带展示上下文并支持点击跳转，下方虚拟键盘可直接点击切换按键；需要用实体键盘改键时点击面板右上角的 `Capture` 开关。
3. 修改按键或帧时长（支持 `60` / `120 Hz` 快捷预设）后，未应用的草稿会以琥珀色高亮标出；点击 `INPUT` 标题栏右侧的 `✓`（Apply）图标生效并重建模拟，或点击 `↺`（Revert）图标放弃未应用更改（执行单步、播放、保存等操作时也会自动应用草稿）。
4. 使用 `+ Blank`、`Duplicate`、`Delete` 增删帧；修改已执行的历史输入后，Studio 会重放至当前游标并更新 `Observation`。
5. 通过顶栏 `Save` / `Save As…` 或 `Cmd/Ctrl + S` 写出标准 `.tas` 文件。

### 架构与自定义回放后端

- 回放工作线程在后台按录制逐帧推进 `ballance_core::Simulation`，GUI 线程读取最新完成的场景快照并按序消费事件；重播或向后跳帧会复用已采集的启动帧时长以保证一致性。
