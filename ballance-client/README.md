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

## 渲染与帧调度

[固定材质绘制](src/render/fixed_pass.rs) 使用一个 3D 相机和独立的 `FixedMaterial3d` 组件。Bevy 管理可见性、图片和网格分配。客户端按目标格式和 MSAA 预热常用材质，在加载地图时为隐藏物体提前排队编译。物体保留变换槽位，只有变换变化时才写入 GPU。材质颜色变化会更新原有缓冲区，贴图、采样器或光照缓冲区更换后才重新绑定。透明物体按相机空间深度从远到近绘制。

客户端启动时探测[硬件光追](src/render/rt/mod.rs)支持。开启光追且设备支持时才创建加速结构和光追材质管线。关闭后切回普通管线，释放光追场景并清除所有材质对旧加速结构的引用。两套已编译的管线可在下次切换时复用。

普通渲染和光追默认使用 4× MSAA。可通过 `BALLANCE_MSAA=off`、`2` 或 `4` 覆盖默认值。切换光追时保留当前采样数。

Player 的 **材质细节** 和 TAS Studio 相机下方的 **Material detail** 控制 `Gui::material_detail`。开关默认关闭。Studio 和离屏回放也可用 `BALLANCE_MATERIAL_DETAIL=1` 启用。首次开启时，[材质贴图生成器](src/render/scene/detail.rs)根据原始纹理的颜色、相邻像素和材质类型，估算各处的表面倾斜、粗糙度和金属覆盖率。四个通道存入一张线性贴图，复用原图的采样器。缩小时对金属覆盖率取平均，用表面倾斜的方差修正高光宽度。预照明模型、透明贴图、粒子和界面保留原来的着色方式。

开启光追时，[逐像素材质](src/render/surface.wgsl)在线性空间内用菲涅耳反射率分配漫反射和镜面反射，使用 GGX 高光。纹理、直接光、间接光和倒影合成后才压缩亮部，各颜色通道一起缩放。单独开启材质细节时，普通渲染在原版顶点光照上补充局部明暗和高光，无需硬件光追。两项都关闭时沿用原版顶点光照和纹理混合方式。

硬件光追通过[辐照度探针](src/render/irradiance.wgsl)计算一次漫反射反弹和天空遮挡。每个探针沿 32 个方向查询场景几何，按余弦加权汇总六个半球的反弹光和遮挡率。命中点使用材质的平均线性贴图颜色、直接光、主光源可见性和自发光。距离探针 24 到 36 个世界单位的命中逐渐过渡到天空。天空漫射光取自关卡环境光和四张侧面天空贴图的平均线性颜色。

[探针网格](src/render/fixed_rt.wgsl)对齐世界坐标，间距固定为 3.2 个世界单位。镜头移动时按整块平移采样范围，球的位置不会改变地面的采样精度。GPU 用 160 × 120 条视线定位可见表面，只计算这些表面及其邻域所需的探针。细薄遮挡、小块花纹和远处室内区域的明暗仍为近似。

玩家球和可推动的木箱可能在移动时包住探针，导致整片地面的间接光突然变暗。探针会跳过这两类物体的遮挡和反弹色，改在受光表面用球体和圆角盒近似计算局部环境遮挡。木箱静止、移动和翻转时都使用与画面一致的姿态，直射阴影和反射仍按实际网格追踪。

主方向光先沿三个方向判断遮挡。GPU 把[场景三角形](src/render/rt/sun.rs)投影到这三个方向，计算各处[遮挡物的高度上界](src/render/sun.wgsl)。仅当三条射线都能确定畅通时，才跳过光追查询。投影范围外、光线接近水平或几何数据不完整时，沿用完整查询。

阴影边缘仍沿光源圆盘采样 12 次，遮挡物离地越高，半影越宽。距镜头 120 到 140 个世界单位时，主光源阴影和探针光照一起淡出，保留无遮挡的天空漫射光。

镜头、光照和场景不变时复用计算结果，回放跳转无需积累历史帧。无硬件光追时保留逐像素着色、天空漫射光和球体解析阴影，跳过探针计算。

在支持光追的设备上，可运行 `cargo test --release -p ballance-client --lib gui::benchmark::indirect -- --ignored --test-threads=1 --nocapture` 验证画面外彩墙的反弹光、顶棚遮挡、远近过渡、半影、灯光更新与高亮色彩。

macOS 开启垂直同步时，[帧调度器](src/gui/frame_rates.rs) 根据显示器的输出时间选取刷新周期。[呈现线程](src/gui/metal_present.rs) 等待可用的 Metal drawable，显示同步仍由系统执行。显示时钟不可用时可回退到直接呈现。Player 保留固定 120 Hz 物理步长，TAS 回放仍按录像时间推进。

关闭垂直同步时，主循环使用单调时钟。设置帧率上限后，模拟与限帧使用同一时间表，短暂的唤醒延迟不会改变每帧的物理步数。macOS 保持 `displaySyncEnabled = NO`，不限帧时以零最短停留时间提交最新画面，系统合成器仍可合并多次提交。不限帧或帧率上限无法整除 120 时，Player 在相邻模拟状态间[插值](src/render/scene/motion.rs)显示动态物体、球的光照位置和相机。插值画面相对模拟时间线滞后一个物理步长（约 8.33 ms），不影响输入采样、物理结果和 TAS Studio 的逐帧画面。

两种模式下，Metal 异步呈现都使用两条 GPU 事件时间线。渲染队列写完窗口后，呈现队列才能复制。复制队列读完一张纹理后，渲染队列才能复用它。被新画面替换且没有提交复制的帧无需等待。连续运行时，若已有两帧在途，单窗口客户端保留渲染附件并继续处理输入和模拟，跳过本次绘制。截图和暂停后的最后一次更新仍会绘制。

将 `BALLANCE_PLAYER_FRAME_PROFILE` 设为 JSONL 文件路径可采集 Player 的完整帧记录。分析时按 `frame` 关联异步返回的结果，排除加载和遮挡区间。各阶段可以重叠，直接相加会重复计时。

| 事件 | 读数含义 |
| --- | --- |
| `surface_acquire` | 直接呈现时记录渲染线程获取交换链图像的耗时。Metal 异步呈现时只记录呈现线程实际调用 `nextDrawable` 的耗时，等待可以与渲染重叠 |
| `render_submit` | 渲染线程提交区段的 CPU 墙钟耗时 |
| `metal_gpu_world` | 支持时间戳查询时，GPU 执行天空与场景绘制的耗时，单位为毫秒。计数器在提交完成后异步读回，可能晚几帧到达 |
| `metal_render_fence` | `data.submit_to_gpu_ms` 是提交帧尾标记到 GPU 执行该标记的时间，包含前面尚未完成的工作 |
| `metal_present` | 从发布画面到提交复制的 CPU 墙钟耗时。呈现线程获取 drawable 的用时另记在 `data.drawable_wait_ms` |
| `metal_copy_wait`、`metal_gpu_copy` | 完整采样时将等待事件与复制拆成两条命令，后者的 `duration_ms` 单独记录 GPU 复制耗时 |
| `metal_backpressure` | 本次更新未提交新画面。HUD 的渲染帧率排除这些更新，回放速率仍计入对应的输入 |
| `metal_displayed` | 比较相邻非零 `data.presented_seconds` 得到实际显示间隔。零表示该帧未显示 |

## 检查与测试

从仓库根目录运行：

```sh
# 编译检查
cargo check --offline -p ballance-client

# 单元测试（含 GUI 与回放测试）
cargo test --offline -p ballance-client --lib
```

GUI 的 CPU 阶段计时、离屏 GPU 与实际窗口采样见 [GUI 与渲染基准](../docs/benchmark.md#gui-与渲染)（其中的 `--ignored` 性能剖析用例需加 `--release` 运行）。
