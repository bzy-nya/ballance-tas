# Ballance TAS 优化工作区

用于研究原版 Ballance 的 TAS 工具、验证回放可重复性，以及逐步开展输入序列和路线优化。

当前已建立 Rust API、TAS 输入编解码、回放驱动、SR 计时算术和轨迹验证工具。功能性多物体世界支持旋转、碰撞、持续接触/摩擦、球铰、固定/铰链/滑轨及弹簧。31 份 Env_A TAS 已通过原版全场物理和玩家球回放对照。

本机安装内容与第 13 关 SuDu 补丁已合入 [assets](assets/README.md)，共 426 份文件、152,479,076 字节，包含 Level 1～13 的 52 份 NMO/CMO，以及纹理、音效、音乐、教程和帮助素材。`Simulation` 使用原始场景 Session，节点和参数句柄从资源结构解析。物理实现见[物理模拟](docs/physics.md)，与原版的对照范围及验收要求见[一致性说明](docs/consistency.md)。

## Rust workspace

- `ballance-core/`：共享资源加载和模拟内核，提供 `Simulation::new`、`step` 与等价的 `step_batch`；每次消费一个原始 dt 的输入帧。
- `ballance-runtime/`：编译关卡流程、图调度与规则。Level_01 的运行清单和程序在 [assets/runtime](assets/runtime/README.md)，Core 提供场景与物理宿主。
- `ballance-client/`：播放器和 TAS Studio 共用的桌面客户端。由 `gui` feature 启用 Bevy 渲染、桌面窗口、设备输入、音频和场景快照交接。
- [`ballance-player/`](ballance-player/README.md)：独立游戏播放器，管理游戏循环、菜单、设置和语言资源。编译时可选择原始 Virtools 行为图或 `ballance-runtime`。
- `ballance-tas/`：TAS 回放驱动、时钟、录制编解码及轨迹对照工具。启用 `gui` 时通过 `ballance-client` 提供回放和编辑界面。
- [`virtools-runtime/`](virtools-runtime/README.md)：通用 NMO/CMO 解析、对象上下文和行为图执行。core 单向依赖它，输入和额外节点通过宿主接口接入；没有 TAS、GUI 或物理求解器依赖。目前仍是执行子集。
- GUI 使用 Bevy 和 egui，支持 Vulkan、Apple Silicon 原生 Metal；渲染、文件选择与实时设备采集留在应用层。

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

```bash
# Vulkan
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui
# Apple Silicon 直接使用 Metal
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui -- --renderer metal
# 打开指定录制与关卡
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui -- --renderer metal --tas fixtures/tas/SR01_e51759cef1e6.tas --level 1
# 播放指定 TAS
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui -- --renderer metal --tas fixtures/tas/HS01_37c3b04d633b.tas --play
# 用原生关卡规则播放 Level_01（当前仓库提供这一关的原生资产）
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui -- --renderer metal --ballance-runtime --tas fixtures/tas/SR01_e51759cef1e6.tas --play
```

界面提供 13 关原始资源预览、录制库、播放/暂停、逐帧推进、倍速和帧跳转，并显示输入、球状态及关卡事件。材质使用原始环境色、漫反射、高光与自发光的顶点光照，天空使用各关资源指定的五面纹理和独立投影。回退通过新建模拟并重新执行输入实现。库中的关卡信息来自清单；外部 `.tas` 没有内嵌关卡，需要自行选择。

TAS Studio 在独立线程运行 Core 的脚本和物理。关卡加载回调触发后，按录制的时长和按键状态逐帧执行。GUI 从工作线程接收最新场景快照，并按顺序读取检查点、暂停等一过性事件。模拟步较慢时，界面和自由相机继续使用最后一份快照。重播或回退会复用本次打开录制后采集的启动时长。

F5 播放，F6 暂停，F7 单步。回放可使用游戏相机，也可以在场景内左键拖动平移、右键拖动旋转、滚轮缩放。Home 取消跟随并回到关卡起点。观察面板显示球的位置、速度、角速度和运行事件。底部虚拟键盘显示回放输入，重建跳转时音频静音。

用 **New TAS** 新建录制，或打开已有文件后进入 **Edit TAS**。在 **Input** 输入编号或拖动时间轴即可跳帧，编号 0 表示第一帧执行前，编号 1 表示第一帧执行后。编辑时点击虚拟按键或按实体键可切换该输入帧的按键，也可修改帧时长、插入空白帧、复制或删除帧。应用已执行帧的修改会重新回放到当前帧并更新 **Observation**。时间轴用黄色标出已回放的检查点，用紫色标出游戏内暂停区间。**Save** 保存到当前文件，**Save as…** 另存为标准 `.tas` 文件。新录制默认以一帧 60 Hz 空白输入开始。`.tas` 格式不包含关卡，打开编辑后的文件时可在界面里选择对应关卡。

自由游玩使用独立的 `ballance-player`。

默认 CLI 的依赖图中没有 `ballance-client`、窗口或 GPU 库。GUI 的加载与运行错误显示在观察面板。原版运行时的实现及一致性边界仍以[一致性说明](docs/consistency.md)为准。

macOS 使用 Vulkan 时需安装 Vulkan Loader 与 MoltenVK；Homebrew 安装位置可这样传给程序：

```bash
brew install vulkan-loader molten-vk
DYLD_LIBRARY_PATH="$(brew --prefix)/lib" \
VK_DRIVER_FILES="$(brew --prefix)/etc/vulkan/icd.d/MoltenVK_icd.json" \
cargo run -p ballance-tas --release --features gui --bin ballance-tas-gui
```

`--screenshot FILE.png --exit-after-screenshot` 可保存渲染验证截图后自动退出；搭配 `--tas FILE --screenshot-frame 900` 可重建并暂停到指定输入帧后截图。

排查回放掉帧时，可在启动参数中加上 `--play --profile replay.jsonl`，并用 `--tas` 指定录制。程序从模拟启动后记录 90 秒的逐帧 CPU 墙钟耗时，包括模拟、场景同步、音频、渲染准备及提交等待。

## 文档

- [Core API 设计目标](docs/core-api.md)
- [物理模拟](docs/physics.md)
- [Physics_RT 汇编分析](docs/physics-rt-analysis.md)
- [性能基准与组件耗时](docs/benchmark.md)
- [与原版的一致性](docs/consistency.md)
- [公开 TAS 输入集与来源](fixtures/tas/README.md)
- [真实状态参考采集要求](fixtures/reference/README.md)
- [模型、关卡资源与解码验证](fixtures/assets/README.md)

- Git 仓库默认分支为 `main`；当前后端扩展尚未提交。

## Acknowledgements

感谢以下开源项目及其贡献者。部分 Rust 实现参考或改写了这些项目，具体来源与版本记录在代码注释中。

- [doyaGu/CK2](https://github.com/doyaGu/CK2/tree/122a5c896fb2d56d239063ba17d595b73de470de)：Virtools 资源序列化、参数、行为调度和消息机制。
- [doyaGu/CKBuildingBlocks](https://github.com/doyaGu/CKBuildingBlocks/tree/6876da735ece8e7953b1c57df8002fcc7d9dce85)：基础行为节点和脚本控制语义。
- [doyaGu/physics_RT](https://github.com/doyaGu/physics_RT/tree/81fe77d86609e7436424642c838e81ec6b58e5f4)：物理行为节点和施力控制器。
- [doyaGu/ivp](https://github.com/doyaGu/ivp/tree/c13d9697c7d7b7800c3c1e9bcb7057d2e53c8bd2)：刚体数值运算、软件浮点实现及独立物理对照。
- [BallanceModLoaderPlus](https://github.com/doyaGu/BallanceModLoaderPlus/tree/a63000843f07b3812971b1b1e6c4150d770f0fc8)：BML 回调拓扑与 SR 计时。
- [Guillem（agrofubris）/ballance-3d](https://github.com/agrofubris/ballance-3d/tree/426fbbc4259b1f27dfc75cfab1ab1950229f3e31)：行为排序算法、参数转换与对象查询研究，以及本地诊断工具使用的图解释器。
