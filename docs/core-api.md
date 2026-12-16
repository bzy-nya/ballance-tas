# Core API 接入指南

`ballance-core` 是不依赖窗口、渲染或文件格式的确定性 Ballance 模拟内核。每次调用 `step` 消费一份 `InputFrame`，推进一帧游戏逻辑与刚体物理，并返回或按需采样帧末状态。

| 你的接入场景 | 推荐 Feature 组合 | 核心入口 |
| --- | --- | --- |
| RL 环境 / MCTS / Beam Search / 路线优化 | 默认（`ballance-runtime`） | `SimulationConfig::headless_search()`、`into_search()`、`SimulationCheckpoint`、`step_headless()` |
| 无头 TAS 回放 / 轨迹导出 | 默认（`ballance-runtime`） | `resources::load_for_runtime`、`Simulation::with_hooks`、`step_batch()` |
| TAS 播放器/ 编辑器 / 自定义渲染客户端 | 默认（`ballance-runtime`）或 `--features virtools` | `Simulation::new`、`step()`、`runtime_state().scene()` |
| 原版行为图语义对照 | `features = ["virtools"]`（与默认 `ballance-runtime` 并存） | `GameplayRuntime::Virtools` vs `GameplayRuntime::Rules` |

---

## 1. 添加依赖与选择 Feature

在工作区或外部项目的 `Cargo.toml` 中引入 `ballance-core`（内置常开 `ballance-runtime`，按需开启 `virtools`）：

```toml
# 默认即内置纯原生运行时（适合 RL / 搜索 / 高吞吐回放，不编译 virtools-runtime）
ballance-core = { path = "path/to/ballance-core" }

# 若需要同时运行原版 Virtools .nmo/.cmo 行为图
# ballance-core = { path = "path/to/ballance-core", features = ["virtools"] }
```

| Feature | 默认启用 | 作用 |
| --- | :---: | --- |
| `virtools` | 否 | 编入 `virtools-runtime`，支持加载 NMO/CMO 并解释执行原版行为图 |
| `physics-profile` / `runtime-profile` | 否 | 启用物理组件 / 运行时阶段分项计时 |
| `physics-trace` | 否 | 启用底层物理诊断日志 |
| `x87-native` | 否 | 转发 `ballance-physics/x87-native`（`x86_64` 硬件 PC64 算术） |

---

## 2. 快速上手：三种典型接入模板

### 场景 A：无头高吞吐模拟与多线程分支搜索（推荐）

使用 `ballance-runtime` + `SimulationConfig::headless_search()` 关闭纯表现开销，完成 TAS 起播后切入零分配的 `SearchTracker`，再通过 `Send + Sync` 的 `SimulationCheckpoint<SearchTracker>` 在 Rayon 线程池中并发推演：

```rust
use ballance_core::{
    Result, Simulation,
    input::InputFrame,
    physics::DeltaTime,
    resources::{self, player_hotfix},
    runtime::GameplayRuntime,
    tas_support::{
        BmlCompatibility, FrameEventFlags, SearchTracker, advance_to_tas_start,
        sr_timer::SrTimerVersion, startup_input,
    },
};
use rayon::prelude::*;
use std::{path::Path, time::Duration};

fn run_parallel_rollouts(level: u8, candidates: &[Vec<InputFrame>]) -> Result<Vec<bool>> {
    // 1. 加载指定关卡的原生资源包与虚拟客体文件
    let (mut resources, config) =
        resources::load_for_runtime(Path::new("assets"), b"..", level, GameplayRuntime::Rules)?;
    player_hotfix::skip_opening(&mut resources)?;

    // 2. 开启无头搜索配置（关闭粒子、HUD、音乐与音效，保持物理与玩法逐位一致）
    let config = config.with_headless_search();

    // 3. 构造兼容起播钩子并推进到关卡起播锚点
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)?
        .with_gameplay_runtime(GameplayRuntime::Rules)?;
    let mut sim = Simulation::with_hooks(resources, config, hooks)?;
    let startup_frames = (0..6000).map(|_| startup_input(Duration::from_secs_f64(1.0 / 264.0)));
    advance_to_tas_start(&mut sim, startup_frames, |_| {})?;

    // 4. 切换为 Copy + Send + Sync、零分配的 SearchTracker，并捕获起点检查点
    let sim: Simulation<SearchTracker> = sim.into_search()?;
    let root_cp = sim.checkpoint()?;

    // 5. 多线程共享只读 &SimulationCheckpoint：每个线程复用自己的 Simulation 原地恢复
    let results: Result<Vec<bool>> = candidates
        .par_iter()
        .map_init(
            || root_cp.clone_simulation(),
            |worker, branch| {
                let worker = worker.as_mut().map_err(|e| e.clone())?;
                worker.restore_checkpoint(&root_cp)?;
                for input in branch {
                    worker.step_headless(input)?;
                    if worker.hooks().frame_events().contains(FrameEventFlags::FINISH_REACHED) {
                        return Ok(true);
                    }
                }
                Ok(false)
            },
        )
        .collect();
    results
}
```

### 场景 B：逐帧带观测回放与条件早停

适合回放器、轨迹导出或需要每帧检查 `Observation`（球坐标、刚体列表、事件流）的场景：

```rust
use ballance_core::{
    Simulation,
    input::InputFrame,
    simulation::{BatchError, BatchReport},
    tas_support::BmlCompatibility,
};
use std::ops::ControlFlow;

fn play_until_finish(
    simulation: &mut Simulation<BmlCompatibility>,
    inputs: &[InputFrame],
) -> Result<BatchReport, BatchError> {
    simulation.step_batch(inputs, |obs| {
        if let Some(ball) = &obs.ball {
            let _pos = ball.position;
        }
        if obs.events.iter().any(|e| e.name == "OnLevelFinish") {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
}
```

若只需直接加载默认入口并手动推进（如 GUI 或最小测试）：

```rust
use ballance_core::{Simulation, input::InputFrame, physics::DeltaTime, resources};
use std::path::Path;

fn minimal_step() -> Result<(), Box<dyn std::error::Error>> {
    let (resources, config) = resources::load(Path::new("assets"), b"..")?;
    let mut sim = Simulation::new(resources, config)?;
    let input = InputFrame {
        delta: DeltaTime::from_hz(120.0)?,
        state: Default::default(),
    };
    let obs = sim.step(&input)?;
    println!("frame={} phase={:?}", obs.frame, obs.phase);
    Ok(())
}
```

### 场景 C：显式搭建自定义场景与直接操作物理世界

需要脱离默认 `base` 启动流程、手动控制资源实例化与刚体/约束时：

1. 用 `SimulationConfig { auto_start: false, ..Default::default() }` 构造仅注册资源的空实例。
2. 调用 `instantiate_resource("Level_04", "level", None)` 创建具名场景实例，用 `instance_entity("level", local_id)` 查询实例内实体 ID。
3. 通过 `set_script_active(script, active, reset)` 启停脚本；通过 `activate_body` / `deactivate_body` / `add_constraint` / `add_spring` / `remove_constraint` 直接管理物理对象。

---

## 3. 核心 API 速查

### 3.1 资源加载与配置

| API | 说明 |
| --- | --- |
| `resources::load_for_runtime(root, b"..", level, runtime)` | 按选定运行时（`Rules` / `Virtools`）加载资源包并挂载客体文件，返回 `(ResourcePack, SimulationConfig)` |
| `ResourcePack::load_native_level(root, level)` | 仅加载原生 `Level_XX.pack` 与共享包 |
| `resources::load(root, b"..")` / `ResourcePack::load(root)` | 从目录加载原版 NMO/CMO 资产（需 `virtools` feature） |
| `ResourcePack::decode(files)` | 从内存 `(path, bytes)` 迭代器构造资源包，适合嵌入式夹具（需 `virtools` feature） |
| `SimulationConfig::with_headless_search()` | 关闭粒子、HUD 绑定、表现脚本、音乐与音效，保留完整玩法与物理确定性 |
| `simulation.identity()` | 返回资源哈希、客体文件指纹与配置摘要（`RuntimeIdentity`），用于校验复现条件 |
| `simulation.runtime_state().level_progress()` | 返回原生关卡进度。结算前 `result` 为 `None`，结算后 `result.total()` 给出总分 |
| `simulation.runtime_state().score_timer()` | 获取计分时钟的运行标志和已累计的毫秒数 |

> 多实例并发：`ResourcePack` 内部通过 `Arc` 共享只读资源与初始文件字节，可直接 `clone()` 跨线程构造多个相互隔离的 `Simulation`。所有场景状态、物理世界、时钟与客体文件写入均严格隔离在各实例内部。

### 3.2 输入构造与步进模式

`InputFrame` 由 `delta: DeltaTime` 与 `state: InputState`（键盘扫描码、鼠标、摇杆）组成：
- `DeltaTime` 保存非负有限 `f32` 毫秒值（允许 `0.0`，拒绝负数、NaN 与无穷）；支持 `DeltaTime::from_millis(ms)` 与 `DeltaTime::from_hz(hz)`。
- 键盘通过 `input.state.keyboard.set(scan_code, held, released)` 设置扫描码状态（DirectInput 扫描码，如上/下/左/右分别为 `0xC8` / `0xD0` / `0xCB` / `0xCD`）。
- 每次 `step*` 推进 1 个输入帧；内部根据物理时钟平滑规则推进 0 次或多次固定 `1/66` 秒 PSI。

| 步进接口 | 构造观测 | 适用场景 |
| --- | --- | --- |
| `step(&input)` | 完整 `Observation`（含全部动态刚体列表与输入副本） | 桌面 GUI、完整轨迹导出、全量对照 |
| `step_with_observation(&input, ObservationMode::Gameplay)` | 轻量 `Observation`（仅玩家球、关卡状态与事件，省去刚体表和输入副本） | 关注球与关卡进度的回放器 |
| `step_headless(&input)` | 不构造观测 | RL 环境、MCTS / Beam Search、高吞吐扫描 |
| `sample_gameplay()` | 按需从当前状态采样一次 `Observation` | 搭配 `step_headless`，仅在需要提取特征的帧调用 |
| `step_batch(inputs, sink)` | 逐帧复用同一 `Observation` 借用，返回 `ControlFlow::Break(())` 早停 | 批量回放，返回 `BatchReport` 或 `BatchError` |

错误与失效语义：输入校验在执行前完成，校验失败不会污染实例；若脚本或物理执行中途报错，实例进入失效状态，后续步进需重新构造或 `restore_checkpoint()`。

### 3.3 读取状态与观测

`step` 和 `step_headless` 都会提交本帧事件和时长。`sim.events()` 借用最近一次成功步进的事件，`SearchTracker` 另用 `frame_events()` 提供位掩码。`sim.sample_gameplay()?` 返回独立的轻量观测，使用模拟器保存的帧时长。重复采样不会运行钩子、取走事件或替换 `sim.observation()`。首次步进前采样会返回错误。无界面步进后 `observation()` 为 `None`。

`runtime_state().scene().borrow()` 和 `runtime_state().parameters()` 只提供读取。启停脚本使用 `sim.set_script_active`。确实需要在帧间修改场景时，使用 `let mut edit = sim.runtime_state_mut().edit_world()`，并在下次步进前释放这个借用。`edit.scene.detach_script(owner, script)?` 会立即刷新脚本归属，`edit.scene.set_name(id, name)?` 会维护名称索引。写入守卫释放时会让旧的布局缓存失效。`object.scripts()` 只返回脚本切片。

- 低开销直接读取（推荐在 `step_headless` 后使用）：
  - `sim.physics_world()`：直接查询刚体位置/四元数/线速度/角速度/休眠态、持续接触与碰撞事件。
  - `sim.runtime_state().level_progress()`：读取当前关卡、扇区、分数、生命数等原生进度。
  - `sim.hooks()`：配合 `SearchTracker` 可通过 `frame_events()`（`FrameEventFlags` 位掩码）、`checkpoints()`、`phase()`、`timer_state()` 零分配获取关卡事件与 SR 计时。
- 通过 `Observation` 读取：
  - `frame` / `delta` / `phase`：从 0 开始的实例内帧号、原始毫秒时长与采样阶段（主接口在 `PostLogic` 采样）。
  - `ball`：`Option<BallState>`（位置、线速度、角速度；球未出生或已销毁时为 `None`）。
  - `world`：`bodies`（按实体 ID 排序的动态刚体）、`level`（关卡/扇区/分数/生命/活跃球实体 ID）、`camera`（可选相机矩阵）。
  - `events`：本帧按顺序产生的事件名列表（如 `OnCounterActive`、`OnPostCheckpointReached`、`OnLevelFinish`、`OnGameOver`）。

### 3.4 检查点与并行搜索（`ballance-runtime`）

原生 `Simulation<H>` 支持内存态写时复制（CoW）检查点：

| 接口 | 用途与开销特点 |
| --- | --- |
| `sim.checkpoint()` | 保存当前帧末完整状态为 `SimulationCheckpoint<H>`；只读场景、碰撞表面与未改动页通过 `Arc` 共享 |
| `sim.restore_checkpoint(&cp)` | 将已有实例原地回滚至检查点，未触及的 `Arc` 槽位按指针判等跳过，布局和调度依赖相同时复用执行计划 |
| `cp.clone_simulation()` | 从共享只读检查点实例化一个独立 `Simulation<H>`（适合工作线程初始化） |
| `cp.into_simulation()` | 消费检查点直接转为 `Simulation<H>`，省去一次复制 |
| `cp.try_clone()` | 复制检查点句柄 |

`restore_checkpoint` 先比较实例共享的身份对象。同源分支可以直接用指针判等。独立创建的模拟器还要核对资源、配置和规则。原生 `ResourcePack::prepare` 在修改成功时计算一次被编辑场景的 SHA-256，避免同名修改把不同的初始分数、机关参数或其他数据当成相同配置。逐帧推进和读档都不会重新扫描场景计算该摘要。[场景摘要](../ballance-core/src/resources/native.rs) · [恢复检查](../ballance-core/src/simulation.rs)

- 线程安全：当钩子类型 `H: Send + Sync`（例如 `()` 或 `SearchTracker`）时，`SimulationCheckpoint<H>` 实现 `Send + Sync`，可在线程池间直接共享 `&SimulationCheckpoint<H>`。
- 保留型内存：同时驻留大量检查点（MCTS 树 / Beam 池）的实测堆占用与吞吐见 [检查点基准](benchmark.md#检查点存储恢复与保留型内存)。
- 当前边界：检查点仅用于内存恢复；JSON `dump()` / `load()` 尚未实现，且挂载外部 `PhysicsDriver` 时不支持检查点。

---

## 4. 扩展钩子与高级接口

### 无界面回放与场景观察

`SimulationConfig::with_headless_search()` 保留改变球控方向的相机目标矩阵、风力和奖励时机。需要读取完整镜头和叶片变换时，可在创建原生模拟前把 `visual_scripts` 设回 `true`。需要读取生命图标和分数文本时，把 `hud_render_bindings` 设回 `true`。需要渲染完整场景时使用默认配置。配置差异会进入模拟身份，回滚时应使用相同配置。

### 原生地图规则

自定义地图可以用 `load_custom_level_for_runtime` 载入原生 `.pack`，再向返回的 `ResourcePack` 注册规则。规则也可以在 mod 的 `prepare_resources` 回调里添加。下面的例子只给指定关卡的第一扇区加一条规则，触碰检查点后由内置计分逻辑处理一次生命奖励。

```rust
use ballance_core::resources::{GameplayAction, MapRule, MechanismTrigger, ResourcePack};

fn add_checkpoint_reward(pack: &mut ResourcePack, level: u8) -> ballance_core::Result<()> {
    pack.extend_map_rules([MapRule {
        level: i32::from(level),
        sector: Some(1),
        source: None,
        on: MechanismTrigger::CheckpointTouched,
        action: GameplayAction::GrantLife,
    }])
}
```

- `sector: None` 匹配该关的全部扇区。`source: None` 匹配全部摆放，`source: Some(FixtureId(n))` 只匹配编号 `n`。旧 JSON 可以省略 `source`。`FixtureId` 按当前地图编译后的摆放顺序从零编号，包括普通机关、实际存在的起点与终点、按经过顺序排列的检查点。调整地图后应重新核对编号。触发条件覆盖检查点、登上终点、拾取生命球、水晶首次得分和碎片得分。碎片按每次到账记录，同一批碎片只触发一次。
- 动作可以请求增加生命、启停球控或启停相机控制。内置控制器保留原有的接收条件和同帧合并行为。例如同帧多次请求增加生命，计分控制器只处理一次。
- `sim.runtime_state().mechanism_events()` 返回上一帧的有序事件切片，包含触发瞬间的关卡、扇区和摆放编号。`step_headless` 也会更新它。检查点会保存事件和待处理状态，恢复时不会再次触发已经处理的规则。
- `MapRule` 支持 Serde。宿主负责从选定的数据源读取并显式注册规则，默认规则列表为空。非空列表按声明顺序写入身份摘要 `map_rules_sha256`。不同规则的模拟无法互相恢复 `SimulationCheckpoint`。旧版 Virtools 资源包不接受此接口。

### 注册有状态的 Rust 机关

这个例子让指定水晶在首次命中后的第 3 帧发出一次生命请求。`source` 可从一次正常回放的 `mechanism_events()` 获取。要在两个摆放点使用同一个实现，分别注册两个不同的 `key` 即可。

```rust
use ballance_core::resources::{
    FixtureId, GameplayAction, Mechanism, MechanismContext, MechanismSpec,
    MechanismTrigger, ResourcePack,
};

struct DelayedLife;

impl Mechanism for DelayedLife {
    fn tick(ctx: &mut MechanismContext<'_>) {
        if ctx.events().any(|e| e.trigger == MechanismTrigger::CrystalHit) {
            ctx.state[0] = 3;
        } else if ctx.state[0] > 0 {
            ctx.state[0] -= 1;
            if ctx.state[0] == 0 {
                ctx.emit(GameplayAction::GrantLife);
            }
        }
    }
}

fn install(pack: &mut ResourcePack, source: FixtureId) -> ballance_core::Result<()> {
    pack.register_mechanism::<DelayedLife>(MechanismSpec {
        key: "level01.delayed-life".into(),
        version: 1,
        level: 1,
        sector: Some(1),
        source: Some(source),
        initial_state: vec![0],
    })
}
```

- 内置玩法完成后、消息投递前，扩展按注册顺序运行。关卡就绪、玩家球存在、机关已启用、尚未结算且关卡和扇区匹配时才进入作用范围。指定的摆放编号必须存在。`source` 过滤事件，`sector` 控制启用范围。
- 进入范围时复制 `initial_state`，调用 `activate`，随后每帧调用 `tick`。离开范围时调用一次 `deactivate`。重新进入会重新初始化。`mechanism_state(key)` 可读取最近的状态。快照会保留激活标记和状态，恢复时不会重复调用 `activate`。
- 这里执行受信任的 Rust 代码。所有影响玩法的可变状态都应写入 `ctx.state`。使用 `ctx.frame` 和 `ctx.delta_ms` 计时，避免系统时钟、文件读写和全局可变数据。接口目前允许发出生命、球控和相机控制请求。新碰撞体或约束需要物理宿主接口。
- 实现类型、注册顺序和配置进入 `mechanisms_sha256`。行为或状态含义变化时应增加 `version`，同一资源包内的 `key` 必须唯一。摘要只在构造模拟身份时计算。[扩展接口](../ballance-runtime/src/game/extensions.rs) · [分叉测试](../ballance-tas/tests/native_checkpoint.rs)

### `SimulationHooks` 生命周期

通过 `Simulation::with_hooks(resources, config, hooks)` 注入自定义逻辑。各方法均有默认实现。

| 回调 | 触发时机与用途 |
| --- | --- |
| `prepare_resources` | 注册资源与计算指纹前改写资源包 |
| `loaded` / `after_load` | 资源实例化完成、首个脚本运行前 |
| `before_scripts` / `before_physics` / `after_physics` | 每帧脚本前、脚本后/物理前、物理步进后读写场景与物理状态 |
| `level_event` / `flow` | 接收关卡生命周期事件（`LevelEvent`）或原版图信号流 |
| `has_commands` / `commands` | 帧末有命令时提交给运行时。只实现 `commands` 的旧钩子仍会被轮询。可确认队列为空的钩子可返回 `false` 跳过轮询 |
| `finish_frame(frame, output)` | 每帧执行一次，写入 `FrameOutput.phase` 和 `FrameOutput.events`，无界面步进也会执行 |
| `override_block` | （Virtools 后端）按 GUID、版本与实例拦截并替换单个 Building Block |

### 外部物理驱动与兼容选项

- 外部求解器：`Simulation::with_physics_driver(resources, config, hooks, driver)` 允许传入 `Box<dyn PhysicsDriver>`，在同一套游戏逻辑下替换或对照底层物理引擎。
- BML 与 TAS 兼容层：`ballance_core::tas_support::BmlCompatibility` 提供原版 `TASSupport` 起播交接（`with_tas_startup`）、SR 计时器版本（`SrTimerVersion`）、奖励结算模式（`ExtraRewardMode::Simulate` / `Instant`）以及 Virtools 音效抑制选项（`PlayMinionMode::Intercept` / `Rewrite`）。

---

## 延伸阅读

- [ballance-runtime 架构与模块导航](ballance-runtime.md)
- [物理模拟原理与实现](physics.md)
- [性能基准与检查点内存基线](benchmark.md)
- [原版一致性验证](consistency.md)
- 实战示例：[branch_probe.rs](../tools/search/src/bin/branch_probe.rs)（Rayon 并行检查点搜索）、[search_replay.rs](../tools/search/src/bin/search_replay.rs)（常驻无头回放器）
