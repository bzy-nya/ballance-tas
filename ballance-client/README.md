# Ballance Client

`ballance-client` 是 Ballance Player 和 TAS Studio 共用的桌面客户端库。它负责窗口、设备输入、音频、3D 渲染和回放状态交接；关卡脚本与物理由 Core 推进。 [Core API](../docs/core-api.md)

## 功能

- 使用 Bevy 与 egui 管理窗口、视口和输入，以自定义 WGSL 材质还原原版顶点光照、纹理混合与天空绘制。
- 根据场景数据增量同步网格、材质、灯光、天空、粒子、图标和 HUD，并驱动音频输出。
- 为 TAS Studio 提供播放、暂停、单步和跳转接口；后台回放线程发布最新场景快照并按顺序发送检查点等回放事件。

## 图形后端与 macOS Vulkan 配置

| 应用 | 默认图形后端 |
| --- | --- |
| `ballance-player` | macOS 使用 Metal，其他平台使用 Vulkan |
| `ballance-tas-gui` | 默认使用 Vulkan，可用 `--renderer vulkan` 或（macOS）`--renderer metal` 切换 |

在 macOS 上日常可直接使用 Metal；若需测试 Vulkan 路径，可通过 Homebrew 安装 Vulkan Loader 与 MoltenVK：

```sh
brew install vulkan-loader molten-vk
DYLD_LIBRARY_PATH="$(brew --prefix vulkan-loader)/lib" \
VK_DRIVER_FILES="$(brew --prefix molten-vk)/etc/vulkan/icd.d/MoltenVK_icd.json" \
cargo run --release --offline -p ballance-tas --features gui --bin ballance-tas-gui -- --renderer vulkan
```

## 接入

桌面应用启用 `gui` feature 并实现 `gui::Frontend`，通过 `gui::run_app` 启动窗口。独立播放器使用 `player::NoReplay`，TAS 前端用自己的录制类型实现 `player::ReplaySource`。 [Ballance Player](../ballance-player/README.md) · [TAS Studio 入口](../ballance-tas/src/gui/mod.rs)

## 检查与测速

从仓库根目录运行：

```sh
cargo check --offline -p ballance-client
cargo test --release --offline -p ballance-client --features gui
```

GUI 的 CPU 阶段计时、离屏 GPU 与实际窗口采样见 [GUI 与渲染基准](../docs/benchmark.md#gui-与渲染)。
