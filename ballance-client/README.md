# Ballance Client

`ballance-client` 是 Ballance Player 和 TAS Studio 共用的桌面客户端库，负责窗口、设备输入、音频、3D 渲染与播放/回放状态交接；关卡脚本与物理由 `ballance-core`（支持 `ballance-runtime` 与 `virtools` 后端）推进。[Core API](../docs/core-api.md)

## 功能

- 基于 Bevy 与 egui 管理主窗口、键盘/鼠标输入与 HUD 叠加，通过独立 `GamePass` 支持 4:3 / 16:9 / 铺满（`AspectRatio`）视口比例、自动截图与逐帧耗时采样（`Options::profile`）。
- 以自定义 WGSL 材质还原原版顶点光照、纹理混合、天空与粒子效果，并在支持硬件光追（`wgpu` `EXPERIMENTAL_RAY_QUERY`）的设备上提供 Metal / Vulkan 双后端光线追踪（`render::rt`，含统一静态 BLAS 与动态物体 BLAS 缓存）。
- 按帧增量同步网格、材质、灯光、天空、粒子、Sprite、图标、幽灵球（`GhostBall`）与音频输出，内置原版开场 AVI（Microsoft Video 1）解码。
- 通过 `player::Player` 与 `gui::replay` 后台线程提供播放、暂停、单步、跳转及帧率同步，合并发布最新场景快照并按顺序派发检查点、结算等回放事件。

图形后端由平台自动选择：**macOS 使用 Metal，Windows / Linux 使用 Vulkan**（不再暴露后端切换选项）。

## 接入与公开接口

桌面应用引入 `ballance-client` 后，通过以下四层接口接入客户端宿主。参考实现：[Ballance Player](../ballance-player/README.md) · [TAS Studio 入口](../ballance-tas/src/bin/ballance-tas-studio/main.rs)

### 1. 启动入口与配置

- `gui::run_app::<R>(options, window, frontend)`：创建 Bevy 应用，挂载渲染、音频、输入、egui 与硬件光追插件并运行事件循环；需要嵌入已有 Bevy `App`（如离屏或测试宿主）时可直接调用 `gui::attach_frontend(&mut app, gui, frontend)`。
- `gui::Options`：
  - `assets`：资产根目录。
  - `renderer`：`Renderer::Metal` / `Renderer::Vulkan`，`Options::default()` 按平台自动选择。
  - `screenshot` / `exit_after_screenshot`：首帧渲染后自动截图并可选立即退出。
  - `profile`：开启 90 秒逐帧耗时采样并写入指定 JSONL 文件。
- `gui::WindowOptions`：`title`、`icon_png`、`fit_guest_viewport`（整窗自适应显示游戏视口，或由前端在 egui 布局内通过 `Gui::set_viewport` 指定区域）、`confirm_close`（关窗前交由 `Frontend::confirm_close` 确认）。

### 2. 实现 `gui::Frontend<R>`

前端通过实现 `gui::Frontend<R: ReplaySource>` 接管生命周期回调（均有默认空实现，按需覆写）：

| 回调 | 时机与用途 |
| --- | --- |
| `start(&mut Gui<R>)` | 窗口创建前初始化渲染选项（帧率上限、垂直同步、全屏、宽高比、光追、音量等），并可调用 `Gui::load_assets_with` 启动后台资源加载 |
| `assets_loaded(&mut Gui<R>, LoadedAssets)` | 后台资源加载完成后回调，默认调用 `desktop.install_assets(assets, 1)` |
| `tick(&mut Gui<R>, DeviceInput<'_>)` | 每帧逻辑更新；`DeviceInput` 提供 `delta`、`keys`、已映射到客体视口坐标的 `ballance_core::input::InputState` 以及窗口/视口焦点与鼠标状态 |
| `draw(&mut egui::Ui, &mut Gui<R>, Option<&RenderAdapterInfo>)` | 绘制窗口级 egui 界面（菜单、工具栏、时间轴、编辑面板等） |
| `draw_viewport(&mut egui::Ui, &mut Gui<R>)` | 绘制游戏视口内的叠加 UI，可配合 `Gui::project_world_point` 将 3D 世界坐标投影到视口 |
| `overlays(&mut Gui<R>, &mut Assets<Image>) -> Vec<render::overlay::Overlay>` | 返回 2D Sprite / 文本叠加层，通常调用 `render::overlay::collect` / `collect_filtered` / `collect_with_material_override` 从场景提取 |
| `replay_events(cursor, &[GameEvent])` | 除合并后的最新场景快照外，按顺序接收检查点、加分、暂停、结算等逐帧事件 |
| `confirm_close(&mut Gui<R>) -> Result<bool>` | 仅在 `WindowOptions::confirm_close = true` 时生效，返回 `false` 阻止关闭窗口 |

### 3. 通过 `gui::Gui<R>` 控制宿主

`Gui<R>` 是宿主状态与渲染控制面，常见字段与方法分为三类：

- **显示、相机与音频状态**：公开字段 `frame_limit`、`sync_to_screen`、`aspect_ratio`（`AspectRatio::Classic4x3` / `Wide16x9` / `Fill`）、`fullscreen`、`anisotropic_filtering`、`per_pixel_raytrace`（也可由环境变量 `BALLANCE_RT=1` 初始化）、`msaa`、`volume`、`cursor_visible`、`exit_requested`、`follow`、`game_camera`、`ghost_ball`（`Option<GhostBall>`），以及查询方法 `render_fps()`、`is_loading()`、`is_live_view()`、`visible_entities()`、`asset_warnings()`。
- **资源与视口**：`load_assets_with`（自定义后台加载逻辑）、`install_assets`、`update_guest_size`、`set_viewport` / `viewport` / `overlay_viewport` / `guest_size`、`project_world_point`、`home`（重置自由相机）。
- **回放传输**：`start_replay_worker(replay::Task<R>)` 启动自定义后台回放线程；`open_recording(movie, level)` 打开录像；`change_recording(first_change, target)` 增量编辑并重算定位；`replay_speed(speed)` 调速；`playback(PlaybackAction)` 派发 `Level(u8)` / `Start` / `Pause` / `Step` / `Restart` / `Seek(usize)` / `Home`；`poll_replay` 拉取后台最新状态与事件。

### 4. 录像类型与实时/后台驱动（`player` & `gui::replay`）

- **`player::ReplaySource`**：前端为录像文档实现该 trait（要求 `Clone + Send + 'static`，提供 `frame_count()`）。独立播放器无需录像，直接使用内置空类型 `player::NoReplay`。
- **实时驱动（Player 模式）**：直接持有模拟循环的前端每帧把状态写入 `Gui::player`（`Player::present_live`、`present_audio`、`present_timings`、`stop`）。
- **后台回放（TAS Studio 模式）**：通过 `Gui::start_replay_worker` 提供 `replay::Task<R>`；工作线程从 `replay::Channel<R>` 接收 `replay::Action<R>` 命令，在推进模拟后调用 `Channel::publish` 与 `Snapshot::capture` 发布合并后的最新画面和有序 `ReplayEvents`，前端在 `Frontend::replay_events` 中消费事件。

## 检查与测试

从仓库根目录运行：

```sh
# 编译检查
cargo check --offline -p ballance-client

# 单元测试（含 GUI 与回放测试）
cargo test --offline -p ballance-client --lib
```

GUI 的 CPU 阶段计时、离屏 GPU 与实际窗口采样见 [GUI 与渲染基准](../docs/benchmark.md#gui-与渲染)（其中的 `--ignored` 性能剖析用例需加 `--release` 运行）。
