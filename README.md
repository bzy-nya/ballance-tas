<div align="center">

# Ballance TAS

<p align="center">
  <img src="docs/assets/tas-studio.jpg" width="92%" alt="Ballance TAS Studio — Level 01 实机回放、三维运动观测与时间轴界面" />
</p>

纯 Rust 打造的 Ballance 确定性物理与模拟内核、现代桌面端，以及高吞吐并行 TAS 搜索平台

![Rust](https://img.shields.io/badge/Rust-2024-DEA584?style=flat-square&logo=rust&logoColor=white)
![Platforms](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-2F363D?style=flat-square)
![Arch](https://img.shields.io/badge/Arch-x86__64%20%7C%20ARM64-3B82F6?style=flat-square)
![Graphics](https://img.shields.io/badge/Graphics-Metal%20%7C%20Vulkan-8B5CF6?style=flat-square)
![Parity](https://img.shields.io/badge/Env__A%20Parity-31%2F31%20Bit--Exact-10B981?style=flat-square)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue?style=flat-square)](LICENSE)

[快速开始](#快速开始) · [Core API](docs/core-api.md) · [性能基准](docs/benchmark.md) · [一致性说明](docs/consistency.md) · [HS01 4743（23481）路线](results/level01-HS4743-23481/README.md)

</div>

> 覆盖原版 Level 1–13 全部关卡，从刚体物理到关卡逻辑全栈 Rust 重写。

| 原版对齐 | 物理阶段 | 原生运行时 | 检查点与搜索 | 原生渲染 |
| :---: | :---: | :---: | :---: | :---: |
| 与 Env_A 逐位一致<br><sub>37/37 份 tas 100 万+ 帧</sub> | 深入指令集的极致优化 <br><sub>300+k 帧/秒</sub> | Virtools 不使用<br><sub>~50× 提速</sub> | 全方位的多线程搜索支持<br><sub>中间状态仅 20-40KiB</sub> | Win/Linux/MacOS 现代管线三端支持<br><sub>1,100+ FPS</sub> |

## 核心特性

- 原版逐位对齐 · [一致性说明](docs/consistency.md)<br>
  独立实现刚体物理求解器与完整行为运行时，覆盖 Level 1–13 全部关卡。31 份 Env_A 原版参考包全关通过玩家球与全场物理世界逐位对照，片头、菜单、机关、碎球与第 12 关飞碟结局均与原版一致。

- 对原版物理引擎的极致优化 · [物理模拟](docs/physics.md)<br>
  严格保留原版 x87 PC64 舍入语义，引入 4 路保守 QBVH 零分配遍历、`x86_64` 硬件 x87 指令、`ARM64` 误差界认证 `f64` / NEON 快路径与连续内存 `FlatMatrix` 接触求解。球与三角网格合成负载达 170 万+ 帧/秒（0.58 μs/帧），HS01 实际关卡物理阶段单线程达 20 万+ 帧/秒（单帧 P95 仅 0.017 ms），HS12 重度多刚体场景达 5,500+ 帧/秒。

- 兼容原版 Virtools 的高性能原生运行时与关卡包 · [ballance-runtime](docs/ballance-runtime.md) · [原生关卡包](assets/runtime/README.md)<br>
  提供覆盖全 13 关的纯 Rust 原生运行时与预编译关卡包，同时支持通过可选 `virtools` feature 直接解释执行原版 Virtools `.nmo`/`.cmo` 行为图。脚本与机关执行阶段相比 Virtools 实现约 40+ 倍提速，默认构建不依赖 `virtools-runtime`，以极简依赖树嵌入外部工具与训练环境。

- 高吞吐并行搜索与写时复制检查点 · [Core API 接入指南](docs/core-api.md) · [基准测试](docs/benchmark.md)
  面向 RL、MCTS 与 Beam Search 提供零表现开销的无头模式与 `Send + Sync` 写时复制（CoW）内存检查点——HS01 单次保存仅 8.5 μs、就地恢复 5.9 μs、保留型快照低至 57.4 KiB/份，8 线程并行推演达 100 万+ 帧/秒。

- 高性能现代图形管线原生客户端 · [客户端文档](ballance-client/README.md)<br>
  基于 Bevy 与 egui 提供独立游戏客户端 `ballance-player` 与 TAS 回放/逐帧编辑器 `ballance-tas-studio`，采用单视图融合渲染通道与自定义 WGSL 着色器还原原版画面与音频，并可选开启现代渲染增强：支持 `4:3` / `16:9` / 铺满多比例 Hor+ 宽屏与全屏切换、线性 Mipmap 与 `16x` 各向异性过滤，以及基于 Metal / Vulkan 原生硬件光线追踪（`Ray Query` + 统一静态 BLAS/TLAS）的逐像素光照、实时硬件阴影、金属表面反射与粒子动态发光效果。支持 Metal / Vulkan 图形后端，全面覆盖 Windows、Linux、macOS 三大操作系统及 x86-64 / ARM64 双架构，在 Windows 桌面端开启原生 x87 编译后可达 1,100+ FPS，Apple Silicon Metal 离屏绘制吞吐同样超过 1,130 FPS。

## 取得进展

基于本仓库的确定性无头模拟内核、CoW 检查点与并行搜索工具，已在 Level 01 HS 路线上取得可复现的实质性提速成果：

| 关卡与类别 | 参照基准 | 当前进展 | 相比基准提升 | 验证状态与报告 |
| --- | --- | --- | --- | --- |
| Level 01 · HS | [4740 分](fixtures/tas/HS01_fabfcbf78bb8.tas)（SR 90.345 s）by onlyforyou | 首次 [4741 分](results/level01-HS4741-25276/HS01-4741-25276.tas)（SR 89.985 s） | +1 分，提前 95 帧 | Windows 原版实测，[路线报告（25276）](results/level01-HS4741-25276/README.md) |
| Level 01 · HS | [4740 分](fixtures/tas/HS01_fabfcbf78bb8.tas)（SR 90.345 s）by onlyforyou | [4742 分](results/level01-HS4742-24996/HS01-4742-24996.tas)（SR 89.341 s） | +2 分，提前 375 帧 | Windows 原版实测，[路线报告（24996）](results/level01-HS4742-24996/README.md) |
| Level 01 · HS | [4742 分](results/level01-HS4742-24996/HS01-4742-24996.tas)（SR 89.341 s）by wertyuilife & CirnoNya | **[4743 分](results/level01-HS4743-23481/HS1-4743-23481.tas)**（SR 88.955 s） | +3 分，提前 351 帧（有效 363 帧） | CrossOver 原版实测，[路线报告（23481）](results/level01-HS4743-23481/README.md) |

三行都以原 4740 录像的终点输入 `25371` 为基准。帧差按 264 FPS 录像的终点输入编号计算，包含暂停；SR 计时扣除暂停（4743 一行按当前 BML+ 0.3.14 计时口径统一测算）。所有录像、路线图与验证记录均归档在 [`results/`](results/)，可使用 `ballance-search` 或 `ballance-tas` 从输入 0 完整复核。

---

## 快速开始

以下命令均从仓库根目录运行，默认使用仓库内置的 `assets/`（包含 Level 1–13 资产与原生关卡包）。

### 1. 启动原生游戏（Ballance Player）

```sh
# 默认使用纯 Rust ballance-runtime（不编译 virtools-runtime）
cargo run --release --offline -p ballance-player

# 如需运行原版 Virtools 行为图
cargo run --release --offline -p ballance-player --features virtools
```

完整说明与菜单包导出见 [Ballance Player](ballance-player/README.md)。

### 2. 启动 TAS Studio（回放与逐帧编辑）

```sh
# 默认使用原生 ballance-runtime（macOS 使用 Metal，Windows/Linux 使用 Vulkan）
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-studio

# 直接加载并播放指定录制
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-studio -- \
  --tas fixtures/tas/SR01_e51759cef1e6.tas --play
```

快捷键、逐帧编辑与截屏/剖析参数见 [TAS Studio 与 CLI](ballance-tas/README.md)，图形后端与桌面客户端架构见 [Ballance Client](ballance-client/README.md)。

### 3. 无 UI 回放、并行搜索与 SDK 接入

无 UI 回放和搜索默认使用 BML+ 0.3.14 的计时与回调顺序。回放旧录像时可按录制环境设置以下变量。

| 环境变量 | 默认值 | 用途 |
|---|---|---|
| `BALLANCE_BML_VERSION` | `0.3.14` | 设为 `0.3.4` 可使用旧版 BML+ 行为 |
| `BALLANCE_RELEASE_HELD_FORCES` | 0.3.14 的 Rules 模式为 `1`，其余为 `0` | 移除球体时清理残留施力，对应 TASSupport 的 `ResetPlayerForces` |
| `BALLANCE_LOSSLESS_TURN` | `0` | 仅当 264 Hz 录像按 `LosslessTurns264` 规则制作时设为 `1` |

环境变量在创建回放时读取。更改设置后需从原始输入重建检查点。与原版游戏对照时，请使用相同的 BML+ 版本和换向设置，并按 CK 对象 ID 排列接触顺序。表中的 `ResetPlayerForces` 和 `LosslessTurns264` 对应 [TASSupport 稳定回放分支](https://github.com/hzyhhzy/BallanceMods/tree/ff397dd9c016642012ceda61c558b3a77d3f4796/TASSupport)中的设置。依赖其他接触顺序的旧录像可能出现轨迹差异。

在 x86-64 上核对原版轨迹时，建议用 `cargo build -p ballance-search --features x87-native --bin search_replay` 构建回放工具。部分长路线对浮点舍入敏感，默认的软件实现可能产生不同的轨迹。

```sh
# 纯原生无 UI 回放（默认构建不含 virtools-runtime 与图形库）
cargo run --release --offline -p ballance-tas -- \
  replay-level assets fixtures/tas/SR04_315944aed766.tas --level Level_04

# 构建 PGO + Fat LTO + native CPU 搜索二进制，并以 8 线程评估 HS01 分支
cargo run --offline -p ballance-search --bin build_pgo
target/perf/branch_probe fixtures/tas/HS01_6f53e941c213.tas 4390 --threads 8
```

将 `ballance-core` 嵌入自研 RL 环境、MCTS 或优化器，见 [Core API 接入指南](docs/core-api.md)。

### 4. 测试与原版一致性验证

```sh
# 工作区默认测试（原生路径 + virtools-runtime 单元测试）
cargo test --workspace --offline

# 使用 ballance-runtime 对照原版参考包至通关
cargo run --release --offline -p ballance-tas -- \
  reference-replay assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz --ballance-runtime

# 流式比对原版 BTASWRL2 全场物理世界与实体矩阵
cargo run --release --offline -p ballance-tas -- \
  compare-world assets fixtures/reference/HS04_994dbbab450e-env-A.reference.tar.gz --matrices
```

---

## 工作区结构

```mermaid
flowchart LR
    Assets["assets/ · 原版资源与原生包"] --> Transfer["tools/transfer (离线编译)"]
    Assets --> Core["ballance-core + ballance-host"]
    Core --> Runtime["ballance-runtime (默认)"]
    Core -. "可选 virtools" .-> Virtools["virtools-runtime"]
    Core --> Physics["ballance-physics (x87 / QBVH / LCP)"]
    Core --> Client["ballance-client (Bevy + egui)"]
    Client --> Player["ballance-player"]
    Client --> Studio["ballance-tas-studio"]
    Core --> Search["ballance-tas CLI / 并行搜索 / RL"]
```

| 路径 | 职责 | 文档 |
| --- | --- | --- |
| `ballance-core/` | 共享模拟内核（`Simulation`、观测、资源加载、BML/TAS 兼容与检查点）；内含 `ballance-host` 公共宿主接口 | [Core API](docs/core-api.md) |
| `ballance-physics/` | 独立刚体物理世界与求解器（碰撞、持续接触/摩擦、约束、x87 PC64 数值语义与 `PhysicsDriver`） | [物理模拟](docs/physics.md) |
| `ballance-runtime/` | 原生 Rust 关卡与游戏流程运行时（覆盖 Level 1–13 玩法、机关、计分、菜单与结算） | [运行时架构](docs/ballance-runtime.md) |
| `virtools-runtime/` | NMO/CMO 解码器与原版 Virtools 行为图执行器（`virtools` feature 可选启用） | [crate 文档](virtools-runtime/README.md) |
| `ballance-client/` | Player 与 TAS Studio 共用的 Bevy/egui 桌面渲染、输入、音频与快照交接库 | [客户端文档](ballance-client/README.md) |
| `ballance-player/` | 独立桌面游戏播放器入口（主菜单、选关、设置与多语言） | [播放器文档](ballance-player/README.md) |
| `ballance-tas/` | `.tas` 编解码、命令行验证工具、`ballance-tas-studio`（TAS Studio）及性能基准（`benchmark/`） | [Studio 与 CLI](ballance-tas/README.md) |
| `tools/search/` | 高吞吐路线搜索工作进程（`search_replay`、`branch_probe`） | [性能基准](docs/benchmark.md) |
| `tools/transfer/` | 离线转换器：从原版 NMO/CMO 提取几何、碰撞表面与玩法参数，导出原生关卡包 | [原生关卡包](assets/runtime/README.md) |
| `assets/` · `fixtures/` · `results/` | 原版游戏资产与原生包、37 份公开 TAS 与 31 份原版参考包、路线搜索成果 | [资源](assets/README.md) · [测试数据](fixtures/README.md) |

---

## 文档导航

- 使用与客户端：[Ballance Player](ballance-player/README.md) · [TAS Studio 与 CLI](ballance-tas/README.md) · [共享桌面客户端](ballance-client/README.md)
- 架构与开发接入：[Core API 接入指南](docs/core-api.md) · [ballance-runtime 架构](docs/ballance-runtime.md) · [物理模拟](docs/physics.md) · [virtools-runtime](virtools-runtime/README.md)
- 验证、性能与成果：[与原版的一致性](docs/consistency.md) · [固定接触顺序的回放对照](docs/reproducibility.md) · [性能基准与检查点内存](docs/benchmark.md) · [HS01 首次 4741（25276）](results/level01-HS4741-25276/README.md) · [4742 路线报告（24996）](results/level01-HS4742-24996/README.md) · [4743 路线报告（23481）](results/level01-HS4743-23481/README.md)
- 资产、语料与逆向归档：[游戏资产](assets/README.md) · [原生关卡包](assets/runtime/README.md) · [公开 TAS 集](fixtures/tas/README.md) · [原版参考包](fixtures/reference/README.md) · [Physics_RT 汇编分析](docs/physics-rt-analysis.md)

---

## Acknowledgements

感谢以下开源项目及其贡献者。部分 Rust 实现参考或改写了这些项目，具体来源与版本记录在代码注释中。

- [doyaGu/CK2](https://github.com/doyaGu/CK2/tree/122a5c896fb2d56d239063ba17d595b73de470de)：Virtools 资源序列化、参数、行为调度和消息机制。
- [doyaGu/CKBuildingBlocks](https://github.com/doyaGu/CKBuildingBlocks/tree/6876da735ece8e7953b1c57df8002fcc7d9dce85)：基础行为节点和脚本控制语义。
- [doyaGu/physics_RT](https://github.com/doyaGu/physics_RT/tree/81fe77d86609e7436424642c838e81ec6b58e5f4)：物理行为节点和施力控制器。
- [doyaGu/ivp](https://github.com/doyaGu/ivp/tree/c13d9697c7d7b7800c3c1e9bcb7057d2e53c8bd2)：刚体数值运算、软件浮点实现及独立物理对照。
- [doyaGu/BallanceModLoaderPlus](https://github.com/doyaGu/BallanceModLoaderPlus/tree/a63000843f07b3812971b1b1e6c4150d770f0fc8)：BML 回调拓扑与 SR 计时。
- [Guillem（agrofubris）/ballance-3d](https://github.com/agrofubris/ballance-3d/tree/426fbbc4259b1f27dfc75cfab1ab1950229f3e31)：行为排序算法、参数转换与对象查询研究，以及本地诊断工具使用的图解释器。

## License

本项目源代码基于 [GNU General Public License v3.0](LICENSE)（`GPL-3.0-only`）发布。仓库中附带的原版 Ballance 游戏资产归其原版权方所有。
