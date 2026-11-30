# Ballance TAS 优化的 Workspace

用于研究原版 Ballance 的 TAS 工具、验证回放可重复性，以及逐步开展输入序列和路线优化。

当前已建立 Rust API、TAS 输入编解码、回放驱动、SR 计时算术和轨迹验证工具。功能性多物体世界支持旋转、碰撞、持续接触/摩擦、球铰、固定/铰链/滑轨及弹簧。31 份 Env_A TAS 已通过原版全场物理和玩家球回放对照。

本机安装内容与第 13 关 SuDu 补丁已合入 [assets](assets/README.md)，共 426 份文件、152,479,076 字节，包含 Level 1～13 的 52 份 NMO/CMO，以及纹理、音效、音乐、教程和帮助素材。`Simulation` 按所选后端执行原版行为图或加载关卡包并调用 Rust 实现的玩法。物理实现见[物理模拟](docs/physics.md)，与原版的对照范围及验收要求见[一致性说明](docs/consistency.md)。

## Rust workspace

- `ballance-core/`：共享资源加载和模拟内核，提供 `Simulation::new`、`step` 与等价的 `step_batch`；每次消费一个原始 dt 的输入帧。
- `ballance-host` 定义两个后端交给 Core 和客户端的场景、参数、帧输入及宿主回调。每个运行实例单独持有这些数据。 [宿主接口](ballance-core/host/src/host.rs)
- `ballance-physics/`：独立的刚体世界与求解器，提供碰撞、约束、物理时钟和外部 `PhysicsDriver` 接口。Core 将关卡操作转换为物理调用。 [物理模拟](docs/physics.md)
- `ballance-runtime/` 实现原生游戏逻辑。`Runtime` 推进每一帧，`game` 管理从启动到结算的流程，`level` 组装并运行当前地图。 [运行时结构](docs/ballance-runtime.md) · [13 关的原生资源](assets/runtime/README.md)
- `ballance-client/`：播放器和 TAS Studio 共用的桌面客户端。由 `gui` feature 启用 Bevy 渲染、桌面窗口、设备输入、音频和场景快照交接。
- [`ballance-player/`](ballance-player/README.md)：独立游戏播放器，管理游戏循环、菜单、设置和语言资源。编译时可选择原始 Virtools 行为图或 `ballance-runtime`。
- [`ballance-tas/`](ballance-tas/README.md)：TAS 回放驱动、时钟、录制编解码及轨迹对照工具。启用 `gui` 时通过 `ballance-client` 提供回放和编辑界面。
- [`virtools-runtime/`](virtools-runtime/README.md)：读取 NMO/CMO，按原版节点优先级、端口和延迟连线执行行为图。
- `tools/transfer/` 从原版场景提取对象、资源引用和玩法参数，生成 `ballance-runtime` 的关卡包。 [转换器](tools/transfer/src/compiler/mod.rs)

## 使用

```bash
cargo test --workspace --offline
cargo run -p ballance-tas -- inspect fixtures/tas/SR01_e51759cef1e6.tas
cargo run -p ballance-tas --offline -- inspect-level assets Level_01.NMO
cargo run -p ballance-tas --release --offline -- replay-level assets fixtures/tas/SR04_315944aed766.tas --level Level_04
# 纯 Rust，保留录制 dt，显式选择归档 Player 的启动策略，回放至真实检查点
cargo run -p ballance-tas --example rust_replay --release --offline -- assets fixtures/tas/SR04_315944aed766.tas 4 sr04-rust.jsonl 10218 skip-opening
# 回放全部原始输入，只接受终点
cargo run -p ballance-tas --example rust_replay --release --offline -- assets fixtures/tas/SR04_315944aed766.tas 4 - 33918 skip-opening until-finish
```

公开验证集包含 35 份原版关卡 TAS、1,193,200 输入帧，已检查原文件哈希、编解码保真度及清单中的帧数、输入时长和帧率。原版轨迹和物理采样见[原版参考](fixtures/reference/README.md)。示例默认接受真实检查点或通关，`until-finish` 仅接受终点；达到帧数上限不算成功。

31 份 Env_A 参考回放共用 Core 的 TASSupport 起播交接。起播前使用实际帧间隔，进入录制时恢复原版菜单预热留下的运动检查计数和随机状态，再按 TAS 文件的逐帧时长回放。检测范围及逐份进度见[与原版的一致性](docs/consistency.md#当前完成度)。

```bash
# 回放至首检查点
cargo run -p ballance-tas --example rust_replay --release --offline -- assets fixtures/tas/HS01_37c3b04d633b.tas 1 - 8838 skip-opening
# 与原版逐帧比较输入 0～11329
cargo run -p ballance-tas --example reference_replay --release --offline -- assets fixtures/reference/HS01_37c3b04d633b-env-A.reference.tar.gz 11330
# 使用 ballance-runtime 的关卡规则，对照 Level_01 至通关
cargo run -p ballance-tas --example reference_replay --release --offline -- assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz --ballance-runtime
```

## 原版完整物理世界比较

`compare-world` 从参考包流式读取原始 `BTASWRL2` 世界流，逐帧比较所有物理物体的成员、固定标志，以及活动和休眠物体的 15 项 core 字段与休眠状态。对象按原始名称字节匹配；重名会明确报错，进程内 ID 和指针仅作诊断。浮点比较保留 f32/f64 位模式和正负零。

```bash
cargo run -p ballance-tas --release --offline --bin ballance-tas -- \
  compare-world assets fixtures/reference/HS01_37c3b04d633b-env-A.reference.tar.gz \
  --out world-first.json

# 批量执行前 300 帧，并继续收集每个物体、每个字段的首次分歧
cargo run -p ballance-tas --release --offline --bin ballance-tas -- \
  compare-world assets fixtures/reference --frames 300 --keep-going \
  --out world-corpus.json
```

默认在世界首差停止；`--matrices` 另比较全部物理实体的世界矩阵。报告列出缺失/新增物体、字段原值与位模式、原版帧号及输入索引，并区分前缀一致、参考段一致、分歧与运行错误。达到帧数上限表示该前缀一致；报告不据此认定整关通过。原生私有接触缓存、未暴露的运动分类参考与非物理场景状态不在该比较范围内。

原版 DLL 的汇编分析涵盖管理器、PSI、休眠、碰撞入队与冲击提交，并逐项说明 109 个离线指令用例的验证范围。 [Physics_RT 汇编分析](docs/physics-rt-analysis.md)

## 原生 GUI

| Crate | 职责 |
| --- | --- |
| `ballance-client` | 共享桌面库，负责窗口、场景渲染、设备输入、音频和快照交接。Player 默认启用客户端的 `gui`，TAS Studio 通过 TAS 的 `gui` feature 启用它。 [客户端文档](ballance-client/README.md) |
| `ballance-player` | 自由游玩的桌面入口，管理游戏循环、主菜单、选关、设置和语言。 [播放器文档](ballance-player/README.md) |
| `ballance-tas` | 管理录制、回放时钟和逐帧执行。启用 `gui` 后可从 `ballance-tas-gui` 打开 TAS Studio，回放、观察和编辑录制。 [Studio 使用指南](ballance-tas/README.md) |

Player 把实时设备输入交给 Core。TAS Studio 在工作线程按录制推进 Core，客户端读取场景快照并接收有序事件。默认 TAS 命令行仅启用无界面功能，依赖树中没有 `ballance-client` 或图形库。

### 启动 Player

从仓库根目录运行。Player 会查找 `assets`，打开主菜单后即可选关。

```bash
# 默认使用原版 Virtools 行为图
cargo run -p ballance-player --release

# 使用 ballance-runtime 的关卡规则和场景包
cargo run -p ballance-player --release --no-default-features --features ballance-runtime
```

Core 的 `virtools` 和 `ballance-runtime` feature 分别引入对应的执行器。两种 Player 构建共用场景宿主接口和 Rust 物理。仓库已提供 Level 1～13 全部 13 关的原生规则与场景包。 [原生关卡资产](assets/runtime/README.md)

### 高吞吐无头搜索与 PGO 构建

工作区提供 `--profile perf`（Fat LTO + `codegen-units = 1` + `panic = "abort"`）和自动化 PGO 脚本，用于构建无头回放与多线程并行搜索工具（`search_replay`、`branch_probe`）。在 `x86_64` 平台上还可附加 `--features x87-native` 启用硬件 x87 PC64 路径。 [性能基准](docs/benchmark.md#无头并行搜索与-pgo-构建2026-11-30) · [PGO 脚本](tools/build_pgo.sh)

```bash
# 构建 PGO + Fat LTO + native CPU 搜索二进制
tools/build_pgo.sh

# 使用 8 线程并行评估 HS01 分支
target/perf/examples/branch_probe fixtures/tas/HS01_6f53e941c213.tas 4390 --threads 8
```

### 启动 TAS Studio

```bash
# 打开 Studio，默认使用 Vulkan
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui

# 在 macOS 上使用 Metal
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui -- --renderer metal
```

可以在窗口中选取录制，也可以用 `--tas FILE` 打开文件并加 `--play` 立即播放。已收录的文件按内容匹配关卡，外部文件可在界面中选关或通过 `--level N` 指定初始关卡（1～13）。用 `--assets DIR` 可指定资源目录。Studio 默认执行 Virtools 行为图，用程序参数 `--ballance-runtime` 可切换到原生关卡规则。

```bash
# 在 macOS 上用 Metal 和原生规则回放 Level_01
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui -- \
  --renderer metal --ballance-runtime --tas fixtures/tas/SR01_e51759cef1e6.tas --play
```

快捷键、跳帧和逐帧编辑见 [TAS Studio 使用指南](ballance-tas/README.md)。

### 渲染框架和图形后端

客户端使用 Bevy 管理窗口和 3D 渲染，以 egui 绘制界面并合成游戏视口。两款应用共用这条渲染路径。场景先绘制到离屏纹理，尺寸随视口的物理像素调整，Player 同时保持游戏画面的宽高比。客户端用自定义 WGSL 材质还原原版的顶点光照和纹理混合，天空单独绘制。

| 应用 | 图形后端 |
| --- | --- |
| Player | macOS 使用 Metal，其他平台使用 Vulkan。 |
| TAS Studio | 默认使用 Vulkan，可用 `--renderer vulkan` 显式指定，在 macOS 上可用 `--renderer metal`。 |

Bevy 通过 wgpu 使用选定的图形后端。日常在 macOS 上可直接使用 Metal，需要走 Vulkan 时可通过 Vulkan Loader 和 MoltenVK 运行。图形后端选项和关卡运行时选项可独立使用。 [MoltenVK](https://github.com/KhronosGroup/MoltenVK) · [Vulkan Loader 配置](https://github.com/KhronosGroup/Vulkan-Loader/blob/main/docs/LoaderDriverInterface.md)

在 macOS 上使用 Homebrew 配置 Vulkan。 [Vulkan Loader 软件包](https://formulae.brew.sh/formula/vulkan-loader) · [MoltenVK 安装路径](https://github.com/Homebrew/homebrew-core/blob/HEAD/Formula/m/molten-vk.rb)

```bash
brew install vulkan-loader molten-vk
DYLD_LIBRARY_PATH="$(brew --prefix vulkan-loader)/lib" \
VK_DRIVER_FILES="$(brew --prefix molten-vk)/etc/vulkan/icd.d/MoltenVK_icd.json" \
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui -- --renderer vulkan
```

## 文档

- [Core API 设计目标](docs/core-api.md)
- [物理模拟](docs/physics.md)
- [Physics_RT 汇编分析](docs/physics-rt-analysis.md)
- [性能基准与组件耗时](docs/benchmark.md)
- [与原版的一致性](docs/consistency.md)
- [公开 TAS 输入集与来源](fixtures/tas/README.md)
- [真实状态参考采集要求](fixtures/reference/README.md)
- [模型、关卡资源与解码验证](fixtures/assets/README.md)

## Acknowledgements

感谢以下开源项目及其贡献者。部分 Rust 实现参考或改写了这些项目，具体来源与版本记录在代码注释中。

- [doyaGu/CK2](https://github.com/doyaGu/CK2/tree/122a5c896fb2d56d239063ba17d595b73de470de)：Virtools 资源序列化、参数、行为调度和消息机制。
- [doyaGu/CKBuildingBlocks](https://github.com/doyaGu/CKBuildingBlocks/tree/6876da735ece8e7953b1c57df8002fcc7d9dce85)：基础行为节点和脚本控制语义。
- [doyaGu/physics_RT](https://github.com/doyaGu/physics_RT/tree/81fe77d86609e7436424642c838e81ec6b58e5f4)：物理行为节点和施力控制器。
- [doyaGu/ivp](https://github.com/doyaGu/ivp/tree/c13d9697c7d7b7800c3c1e9bcb7057d2e53c8bd2)：刚体数值运算、软件浮点实现及独立物理对照。
- [BallanceModLoaderPlus](https://github.com/doyaGu/BallanceModLoaderPlus/tree/a63000843f07b3812971b1b1e6c4150d770f0fc8)：BML 回调拓扑与 SR 计时。
- [Guillem（agrofubris）/ballance-3d](https://github.com/agrofubris/ballance-3d/tree/426fbbc4259b1f27dfc75cfab1ab1950229f3e31)：行为排序算法、参数转换与对象查询研究，以及本地诊断工具使用的图解释器。
