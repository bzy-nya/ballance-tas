# Ballance Client

`ballance-client` 是 Ballance Player 和 TAS Studio 共用的桌面客户端库。它负责窗口、设备输入、音频、游戏画面和回放状态交接。关卡脚本和物理由 Core 推进。 [Core API](../docs/core-api.md)

## 功能

- 使用 Bevy 和 egui 管理窗口、视口和输入，支持 Vulkan 与 macOS Metal。
- 根据场景数据绘制网格、材质、灯光、天空、粒子、图标和 HUD，并同步音频状态。
- 为 TAS Studio 提供播放、暂停、单步和跳转接口。后台回放线程发布最新场景快照，并按顺序发送检查点等回放事件。

## 接入

桌面应用启用 `gui` feature，并实现 `gui::Frontend`。通过 `gui::run_app` 启动窗口。独立播放器使用 `player::NoReplay`，TAS 前端则用自己的录制类型实现 `player::ReplaySource`。 [Ballance Player](../ballance-player/README.md) · [TAS Studio 入口](../ballance-tas/src/gui/mod.rs)

## 检查与测速

从仓库根目录运行。

```sh
cargo check --offline -p ballance-client
cargo test --release --offline -p ballance-client --features gui
```

GUI 的 CPU 阶段计时、启动测量与实际窗口采样见性能文档。 [GUI 与渲染基准](../docs/benchmark.md#gui-与渲染)
