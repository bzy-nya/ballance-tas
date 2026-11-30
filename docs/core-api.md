# Core API

`ballance_core::Simulation` 是游戏模拟的入口。一次 `step` 消费一份 `InputFrame`，执行一帧脚本与物理，返回帧末的 `Observation`。窗口、TAS 文件编解码、播放限速和轨迹输出由调用端处理。

`level` 保存关卡定义，以及把场景脚本命令转换为物理操作的宿主。`observation` 定义并采集帧末状态。`resources::native` 负责原生资源包，其中包括预构建碰撞表面缓存及其编解码。单步物理解算由 `ballance-physics` 提供。

## 最小示例

以下程序从仓库根目录加载 `assets`，提交一帧空输入，并打印该帧的编号和采样阶段。

```rust
use ballance_core::{
    Simulation, input::InputFrame, physics::DeltaTime, resources,
};
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (resources, config) = resources::load(Path::new("assets"), b"..")?;
    let mut simulation = Simulation::new(resources, config)?;
    let input = InputFrame {
        delta: DeltaTime::from_hz(120.0)?,
        state: Default::default(),
    };

    let observation = simulation.step(&input)?;
    println!("frame {} ({:?})", observation.frame, observation.phase);
    Ok(())
}
```

默认配置加载入口资源 `base`，下一帧编号从 0 开始。首次 `step` 完成入口场景所需的生命周期初始化，然后执行提交的那一帧。选关可由菜单输入或 BML 兼容层触发。要从初始状态完整重放，使用相同的资源和配置重新创建 `Simulation`。

## 输入、步进和错误处理

`InputFrame` 包含时长 `delta` 和设备状态 `state`。Core 定义并校验键盘扫描码、鼠标和摇杆的帧状态。交互模式由 `ballance-client` 采集键鼠并换算扫描码和视口坐标。TAS 回放则从录制中还原输入状态，因此命令行回放也能使用同一套帧输入。

`DeltaTime` 保存输入的 `f32` 毫秒值，允许零，拒绝负数、NaN 和无穷。TAS 回放逐帧传入录制的时长。交互调用端若要应用游戏的限幅与缩放，可以先用 `scene.timing.delta_from_elapsed(...)` 转换宿主时间，再构造输入。`step` 直接使用提交的时长，内部的物理 PSI 数由物理管理器决定。

| 接口 | 调用契约 |
| --- | --- |
| `step(&input)` | 执行一帧，成功后 `next_frame()` 加一。 |
| `step_with_observation(&input, ObservationMode::Gameplay)` | 执行同样的帧推进，采集球状态、关卡状态和事件，省去输入副本和刚体列表。 |
| `step_headless(&input)` | 仅推进脚本与物理而不构造帧末 `Observation`，适合高吞吐无头搜索；按需再调用 `sample_gameplay(&input)` 采集当前帧摘要。 |
| `step_batch(inputs, sink)` | 接受 `InputFrame` 或其引用的迭代器，逐帧执行同一个 `step`，每帧成功后调用一次 `sink`。 |
| `observation()` | 借用最近成功完成的观测。首帧完成前、`step_headless` 后未采样或实例失效后返回 `None`。 |

批量回调返回 `ControlFlow::Break(())` 时，已经交给回调的这一帧计入结果，下一份输入留在迭代器中。检查点、死亡和通关由调用端用回调判断。`BatchReport` 给出完成帧数 `processed_frames`、输入时长总和 `simulation_ms` 和是否提前停止 `interrupted`。Core 逐帧推进，调用端可以独立控制播放速度和绘制频率。

```rust
use ballance_core::{
    Simulation, input::InputFrame, simulation::{BatchError, BatchReport},
    tas_support::BmlCompatibility,
};
use std::ops::ControlFlow;

fn play_until_finish(
    simulation: &mut Simulation<BmlCompatibility>,
    inputs: &[InputFrame],
) -> Result<BatchReport, BatchError> {
    simulation.step_batch(inputs, |frame| {
        if frame.events.iter().any(|event| event.name == "OnLevelFinish") {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
}
```

输入校验发生在步进之前，可以修正无效输入并重试。脚本、物理或观测在执行中途发生错误时，实例保留已发生的变更并进入失效状态，后续步进需要重新构造实例。批量错误 `BatchError` 给出完成前缀 `completed`、失败帧的绝对编号 `failed_frame` 和原始错误 `source`。

## 读取观测

`step` 和批量回调借用同一份可复用的帧末观测。需要在下一帧之后继续使用数据时，可复制需要的字段，或对整份 `Observation` 调用 `clone()`。观测用于展示、导出和对照，恢复回放需要重建实例并重新提交输入。

| 字段 | 含义 |
| --- | --- |
| `frame`、`delta`、`phase` | 实例内从 0 开始的输入编号、原始毫秒时长和采样阶段。主接口总是在 `PostLogic` 采样。 |
| `input` | 该帧提交的设备状态。 |
| `ball` | `CurrentLevel.ActiveBall` 指向的已物理化玩家球，包含位置、线速度和可用的角速度。球尚未物理化时为 `None`。 |
| `world.bodies` | 按实体 ID 排序的动态刚体，包含世界矩阵、速度和休眠状态。 |
| `world.level` | 关卡、段落、分数与生命数来自 `CurrentLevel`、`Energy` 和 `IngameParameter` 的实时数据。数据表齐备后才出现。生命周期 `phase` 由兼容扩展提供。 |
| `world.camera` | 可选的相机世界矩阵与投影矩阵，可由提供相机信息的观测方填充。 |
| `events` | 按发生顺序记录本帧事件。BML 兼容扩展从实际执行的图回调中采集事件。 |

Core 的实时观测会提供 `input` 和 `world`。导入只采集玩家球的参考轨迹时，这两个字段可以缺失。矩阵使用 CK 的原生顺序，渲染端负责坐标转换。进程帧号包含菜单和起播前的所有输入，TAS 游标由外层单独计数。

## 加载资源并选择运行时

- `resources::load(root, guest_directory)` 同时准备场景资源和游戏可见文件，并返回填好虚拟系统的 `SimulationConfig`。仓库里的游戏资源以 `b".."` 作为游戏内的资产路径。
- `ResourcePack::load(root)` 在启用 `virtools` 时从目录读取 NMO/CMO。自带资源字节的调用端可用 `ResourcePack::decode`，传入相对路径和原始字节。场景命名冲突或路径无效会报错。
- `ResourcePack::load_native_level(root, level)` 加载原生关卡和共享包。`Simulation::runtime_state()` 提供当前后端的场景、参数和帧号。启用 `virtools` 时，旧调用方仍可通过 `session()` 访问这套只读接口。
- `SimulationConfig` 可指定入口、物理环境和虚拟系统，也可按调用场景设置显示脚本、粒子和音效。其他游戏可见文件可挂载到 `config.system.files`。游戏写入作用于实例的内存副本。

多个实例可以共享以 `Arc` 保存的场景定义和初始文件字节。每个实例独立持有场景对象、参数、脚本执行状态、虚拟系统、物理世界和时钟。并行调用端可以在各工作线程上用共享资源包分别构造实例。`simulation.identity()` 提供资源哈希、游戏文件指纹与配置，方便记录和核对复现条件。

### TAS 起播

`BmlCompatibility::with_tas_startup` 接收关卡编号和 SR 计时器版本。启动时由兼容层自动选关，在 `OnPreLoadLevel` 建立起播锚点，恢复 Env_A 菜单预热对应的运动检查状态，并在随后一帧的物理阶段结束后重置计时。调用端提交启动用的空输入，直到 `ready()` 为真，然后从录制的第 0 帧开始提交输入。已有的宿主帧间隔可通过 `tas_support::startup_input` 转成空输入。

默认的 `GameplayRuntime::Virtools` 执行原版行为图。`GameplayRuntime::Rules` 加载原生规则与关卡包，仓库已提供 Level_01 至 Level_13 全部 13 关的原生包。调用方需要用同一个 `runtime` 加载资产和配置兼容扩展；无头搜索场景可使用 `SimulationConfig::headless_search()`（或 `with_headless_search()`）关闭纯表现脚本、粒子、HUD 绑定与音频开销，同时保持玩法和物理的比特级确定性。 [原生运行时与资产](ballance-runtime.md)

下面以启用了 Player `SkipOpening` 的录制为例，在构造实例前应用对应的资源补丁。

```rust
use ballance_core::{
    Result, Simulation, input::InputFrame, resources::{self, player_hotfix},
    runtime::GameplayRuntime,
    tas_support::{BmlCompatibility, advance_to_tas_start, sr_timer::SrTimerVersion},
};
use std::path::Path;

fn start_tas(
    level: u8,
    runtime: GameplayRuntime,
    startup_inputs: impl IntoIterator<Item = InputFrame>,
) -> Result<Simulation<BmlCompatibility>> {
    let (mut resources, config) =
        resources::load_for_runtime(Path::new("assets"), b"..", level, runtime)?;
    player_hotfix::skip_opening(&mut resources)?;
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)?
        .with_gameplay_runtime(runtime)?;
    let mut simulation = Simulation::with_hooks(resources, config, hooks)?;
    advance_to_tas_start(&mut simulation, startup_inputs, |_| {})?;
    Ok(simulation)
}
```

在命令行回放或 TAS Studio 中，`--ballance-runtime` 启用原生运行时。报告记录 `control_flow = native`、`scheduler = state_machines` 和关卡包的 SHA-256。与原版逐帧比较时，使用参考包对应的资产、启动环境和录制输入。 [一致性检测](consistency.md#一致性检测)

## 显式场景与扩展

自定义场景由调用端控制资源实例化和脚本激活。

1. 用 `SimulationConfig { auto_start: false, ..Default::default() }` 构造仅注册资源的空实例。
2. 调用 `instantiate_resource("Level_04", "level", None)` 创建名为 `level` 的场景实例。加载回调在下一帧执行。`instance_entity` 将资源局部 ID 映射成实例中的实体 ID。
3. 用 `set_script_active` 请求在下一次脚本阶段激活或停用脚本。用 `activate_body` 和 `deactivate_body` 管理物理实体，用 `add_constraint`、`add_spring` 和 `remove_constraint` 管理约束。

`Simulation::with_hooks` 接收 `SimulationHooks`。常用接入点如下。

| 接入点 | 用途 |
| --- | --- |
| `prepare_resources` | 在注册资源和计算运行标识之前改写资源。 |
| `after_load`、`flow` | 在首个脚本运行前读取加载结果，或监听实际执行的图信号。 |
| `before_scripts`、`before_physics`、`after_physics` | 在脚本前或物理推进两侧读取场景与参数、更新刚体。 |
| `commands`、`observe` | 返回消息或端口命令，并补充帧末观测。 |
| `override_block` | 在节点默认分派前按 GUID、版本、资源实例或局部节点 ID 匹配。返回 `None` 继续分派，返回 `Some(BlockResult)` 时由替代实现负责参数、输出端口和调度。 |

Core 通过 `ballance-physics` 推进物理。调用端可通过 `Simulation::physics_world()` 查询刚体、接触和碰撞事件，用 `progress()` 读取物理时钟。`ballance_core::physics` 重导出物理 crate。 [物理模拟](physics.md)

`Simulation::with_physics_driver` 接收显式的 `Box<dyn PhysicsDriver>`，用于在同一脚本流程中比较外部求解器。驱动实现返回 `ballance_physics::Result<DriverOutput>`，Core 将驱动错误转换为模拟错误并传给调用端。

### PlayMinion 兼容选项

BML 兼容层默认执行原版 `PlayMinion`。使用 `with_play_minion_mode` 可以选择以下模式。

| 模式 | 行为 | 命令行参数 |
| --- | --- | --- |
| `Intercept` | 保留参数读取和端口执行，省去瞬态音效实例。 | `--suppress-sound-instances` |
| `Rewrite` | 在注册前删减符合条件的节点、端口和连边，必要时重连到父图输出。 | `--rewrite-play-minion` |

改写要求一条即时入边，输出为空或直达父图输出。含惰性参数运算、外部引用、延迟连边或额外分支的节点沿用原执行。改写保留其余节点的调度顺序与对象 ID。原版 `Balls` 和 `Sound` 中有 20 个节点符合条件。`replay-level`、`reference_replay`、`rust_replay` 的报告记录所选模式、拦截次数和改写节点数。

## 原生帧末检查点与并行搜索

启用 Core 的 `ballance-runtime` feature 后，原生 `Simulation` 可以用 `checkpoint()` 保存帧末状态，并用 `restore_checkpoint()` 原地回到该帧。检查点（`SimulationCheckpoint<H>`）在 `H: Send + Sync` 时本身满足 `Send + Sync`，不持有 `Rc`/`RefCell` 或求解器互斥锁：只读场景定义、静态表、碰撞表面与未修改的页/脚本槽位通过 `Arc` 写时复制共享，未改动数据在恢复时按 `Arc::ptr_eq` 直接跳过。

多线程搜索（例如 Rayon 工作池）可共享同一份 `&SimulationCheckpoint<H>`：每个工作线程首次用 `clone_simulation()` 实例化独立 `Simulation`，后续分支直接复用该实例并调用 `restore_checkpoint()`（约 34 μs/次）。只需恢复一次时，可以消费检查点并调用 `into_simulation()` 省去第二次复制。搭配轻量的 `Copy + Send + Sync` 钩子 `tas_support::SearchTracker`（通过 `FrameEventFlags` 位掩码无分配跟踪检查点、通关与 SR 计时）与 `step_headless()`，可在不牺牲逐帧一致性的前提下进行高吞吐分支推演。

这套接口目前用于内存恢复。JSON `dump()` / `load()` 仍待实现，外部物理驱动暂不支持检查点。 [Simulation 检查点](../ballance-core/src/simulation.rs) · [搜索跟踪器](../ballance-core/src/tas_support/search.rs) · [并行分支示例](../ballance-tas/examples/branch_probe.rs) · [HS01 恢复一致性测试](../ballance-tas/tests/native_checkpoint.rs)

## 工作区分工

| crate | 负责内容 |
| --- | --- |
| `ballance-core` | 游戏资源准备、单帧模拟、物理、观测及 BML/TASSupport 兼容。 |
| `virtools-runtime` | 读取 NMO/CMO，按原始图语义执行脚本，提供离线转换器使用的原图分析。 |
| `ballance-runtime` | 执行预编译关卡，管理活跃机关、参数、游戏时钟和场景数据。 |
| `ballance-tas` | 录制编解码、播放节奏、轨迹比较与 TAS Studio。 |
| `ballance-client` | 共用的桌面窗口、输入采集、渲染与音频。 |
| `ballance-player` | 独立游戏播放器、菜单与设置。 |
