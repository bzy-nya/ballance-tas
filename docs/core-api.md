# ballance-core API：如何输入、推进和读取结果

这个 crate 要提供的基本操作是：**选择一个关卡，逐帧给出按键和时间，让游戏向前运行，再读取状态或画面数据。** TAS 回放、人工操作和后续优化器都使用这套接口。

library 已经实现输入格式、回放驱动、SR 计时算术，以及纯 Rust 的 `NativeBackend` 自由运动子集；轨迹导入与比较由同一 package 中的 CLI 提供。**原版关卡、碰撞和行为图尚未实现**，因此目前还不能模拟 TAS 通关。

## 1. 先分清三个角色

| 角色 | 负责什么 | 当前状态 |
| --- | --- | --- |
| `Recording` / `InputFrame` | 保存或生成每帧输入：这一帧经过多久、哪些键按住或释放 | 已实现 |
| `Session` | 管理一次模拟的调用顺序、帧号，以及按原速或不限速回放 | 已实现 |
| `Backend` | 保存执行状态，推进受支持场景并提供观测 | `NativeBackend` 已支持自由运动子集，原版关卡待实现 |

```mermaid
flowchart LR
    A[TAS 文件] --> B[逐帧输入 InputFrame]
    C[人工输入或优化器] --> B
    B --> D[Session 调用驱动]
    D --> E[Backend 执行：已支持自由运动子集]
    E --> F[Observation 状态：用于验证]
```

使用内核的应用通常调用 `Session`。实现模拟器的人负责实现 `Backend`，再把它交给 `Session`。`Session` 本身不计算碰撞，也不加载关卡资源。

`observation` 定义 `Observation` 及其组成数据，包括球、物体、关卡、计时、相机和事件；`runtime` 定义目标运行环境标识。GUI 和渲染适配层由上层 crate 实现。

`validation` 是 `src/bin/ballance-core/` 下的 CLI 私有模块，负责轨迹文件、文本导入和差异比较。library 不导出这些工具类型。

## 2. 一帧输入是什么

`InputFrame` 只有两部分：

| 字段 | 含义 | 例子 |
| --- | --- | --- |
| `delta` | 本次游戏更新经过的时间，单位毫秒 | 264 FPS 对应 `1000.0_f32 / 264.0` 毫秒 |
| `state` | 这一帧的键盘、鼠标和摇杆状态 | 上、右键按住，其余键未按住 |

`delta` 的类型是 `utility::DeltaTime`，保留输入中的 f32 毫秒值，并在构造或反序列化时拒绝负数和非有限值。

264 FPS 在这里仅用于举例，Ballance 并没有默认固定为 264 Hz 的逻辑时钟。需要区分调用频率与每帧传入的时间：普通游玩的 `delta` 来自引擎计时，受时间上下限和倍速等设置影响；帧率限制主要控制何时调用更新和绘制，不保证每帧 `delta` 严格相等。[时间管理器接口说明](https://github.com/doyaGu/CK2/blob/122a5c896fb2d56d239063ba17d595b73de470de/include/CKTimeManager.h)

历史 TASSupport 录制时保存 `GetLastDeltaTime()`，回放时用文件中的逐帧值调用 `SetLastDeltaTime()`。因此回放使用录像的时间序列，而非当前电脑实际执行每帧所花的时间；原格式允许不同帧具有不同的时长。[录制与回放代码](https://github.com/Gamepiaynmo/BML-Mods/blob/0a15845416ce4faab0b3777a1f4baa209033328d/TASSupport/TASSupport.cpp#L160)

现有 35 份验证输入恰好各自采用固定帧时长，其中 13 份为 240 FPS、19 份为 264 FPS、3 份为 132 FPS。`InputFrame` 仍逐帧携带原始 f32 `delta`，不按清单中的 `frame_rate` 重新生成时间序列。

社区 TAS 榜的现行条款明确要求整段记录的帧时间间隔固定。因此，以该榜单为目标的优化应固定 `delta`、搜索按键；逐帧修改 `delta` 虽然可由 API 表达，却不符合该收录要求。见[时间约束与规则来源](behavior-contract.md#tas-成绩收录的时间约束)。

这里的“一帧”指一次引擎逻辑更新，文中也称为 tick。它与 GUI 显示一张画面、物理求解器做一次积分分别是不同的操作；内部需要几次物理计算由 `Backend` 决定。

旧 `.tas` 文件解码为 `Recording`，里面保存每帧的 `delta` 和按键位。文件本身没有关卡名称、球位置或通关状态；关卡由调用者另外指定。可以通过下面两个方法使用它：

- `recording.frames()`：读取文件中的原始帧。
- `recording.inputs(bindings, semantics)`：按指定键位和按键语义，将原始帧转换为 `InputFrame`，交给模拟器。

`bindings` 指游戏中的实际键位，使用 CK/DirectInput 扫描码。旧 TAS 只提供上下左右、Shift、Space、Q、Esc 八个通道；鼠标和摇杆可以通过手动构造 `InputFrame` 接入。文件中的其他按键位会保留，但目前不会注入游戏。

`semantics` 指播放器如何报告按键释放：`LegacyHeldOnly` 只写入按住状态；`LookAheadRelease` 还会在最后一帧按住时标记释放。调用者应按目标播放器选择，当前没有自动识别功能。

输入相关代码统一放在 `ballance-core/src/input/`：

```text
input/
├── mod.rs     # 定义 InputFrame、InputState；导出设备状态和 tas 子模块
├── device.rs  # 键盘、鼠标和摇杆状态
└── tas.rs     # 旧 TAS 编解码、原始按键位、键位映射和释放语义
```

模拟器统一接收 `input::InputFrame`。TAS 类型通过 `input::tas` 访问，转换关系是：`Recording` → `recording.inputs(...)` → `InputFrame`。人工操作和优化器可以直接生成 `InputFrame`；批量回放只要求输入能迭代产生这种帧，不需要实现额外的输入源 trait。

`TasFrame` 与 `InputFrame` 保留为两个类型：前者忠实保存文件中的按键位，包括保留位；后者是经过键位映射和释放语义处理后，交给游戏执行的完整设备状态。

## 3. 一次完整回放怎么调用

基本顺序是：创建 `Session` → 初始化场景 → 提供输入 → 逐帧读取结果。现有具体实现是 `NativeBackend`，可以运行[自由运动示例](../ballance-core/examples/free_flight.rs)，范围见 [NativeBackend 说明](native-backend.md)。

下面的泛型函数展示调用关系，并收集每帧球状态。调用者需要提供支持该场景和输入的 `Backend`。`NativeBackend` 当前仅支持显式配置的自由运动场景、中性输入和球运动学观测，不能传入原版关卡名称执行 TAS。

```rust
use ballance_core::{
    Result,
    backend::{Backend, Capture, ObservationDetail, ResetMode, ResetRequest},
    input::tas::{KeyBindings, KeyboardSemantics, Recording},
    replay::{Pacing, ReplayReport, Session},
    observation::{Observation, SamplePhase},
};
use std::ops::ControlFlow;

fn replay_tas<B: Backend>(
    backend: B,
    tas_bytes: &[u8],
    level: &str,
    bindings: KeyBindings,
    semantics: KeyboardSemantics,
) -> Result<(ReplayReport, Vec<Observation>)> {
    let recording = Recording::decode(tas_bytes)?;
    let mut session = Session::new(backend);

    session.reset(&ResetRequest {
        level: level.into(), // 例如 "Level_01"，由调用者指定
        mode: ResetMode::FreshRuntime,
    })?;

    let capture = Capture {
        phase: SamplePhase::PostLogic,
        detail: ObservationDetail::BallKinematics,
    };
    let mut samples = Vec::new();
    let report = session.replay(
        recording.inputs(bindings, semantics),
        Pacing::Unlimited,
        Some(capture),
        |output| {
            if let Some(sample) = &output.observation {
                samples.push(sample.clone());
            }
            ControlFlow::Continue(())
        },
    )?;

    Ok((report, samples))
}
```

这个例子回放全部输入，并在每次逻辑更新完成后采集球状态。返回值中，`report` 是帧数和耗时统计，`samples` 是逐帧状态。要保存成可比较的 `Trace`，还需要补充第 7 节的环境元数据。

`reset` 的三种模式需要明确区分：

| 模式 | 要求后端做什么 |
| --- | --- |
| `FreshRuntime` | 恢复到全新运行时的状态，包括引擎和物理模块的全局状态 |
| `ReloadLevel` | 按目标游戏的关卡重新加载流程处理 |
| `RestartLevel` | 按目标游戏的关卡重开流程处理 |

后两者保留哪些历史状态，要由真实游戏行为决定。后端如果无法做到 `FreshRuntime`，必须报错。每次成功 `reset` 后，`Session` 的帧号从 0 开始；再次调用 `replay` 会继续当前状态，重新回放必须先调用 `reset`。

## 4. 原速、高速和单步有什么区别

以 264 FPS 的输入为例：无论使用哪种驱动，每次传给游戏的 `delta` 都约为 3.788 毫秒。

| 方式 | 调用方式 | 执行节奏 |
| --- | --- | --- |
| 原速回放 | `session.replay(..., Pacing::RealTime, ...)` | 按输入累计时间等待，让模拟进度尽量与现实时间一致；计算太慢时会落后，但不丢帧 |
| 高速回放 | `session.replay(..., Pacing::Unlimited, ...)` | 处理相同输入和帧时长，省去等待，速度取决于后端性能 |
| 手动单步 | `session.step(&input, capture, external_clock_ns)` | 调用一次就推进一次，由调用者决定何时调用下一次 |

例如，同一段输入累计有 10 秒，后端可能用 0.2 秒执行完。原速模式会补足等待，高速模式会直接返回；两种模式传给后端的输入序列不变。原速驱动目前是阻塞调用，交互应用应将它放在工作线程中。

GUI 的“暂停模拟”可以通过停止调用 `step` 实现。游戏内按 Esc 暂停则是一帧输入，后端仍要继续执行暂停期间应运行的逻辑。

每次 `step` 返回一个 `StepOutput`：

| 字段 | 含义 |
| --- | --- |
| `status` | `Running`、`Dead` 或 `Finished`，由后端报告 |
| `observation` | 按 `capture` 要求采集的状态；传入 `None` 就不要求采集 |
| `events` | 这一帧产生的有序游戏事件，例如变球、检查点等 |

`replay` 内部逐帧调用 `step`，每帧都把结果交给回调。默认不会在死亡或通关时停止；调用者可以检查 `status`，返回 `ControlFlow::Break(())` 停止，并在报告中得到 `interrupted = true`。后端执行或采集失败后，需要重新 `reset` 才能继续。

`external_clock_ns` 用于单独提供外部参考时钟，例如日后对接依赖系统时钟的插件。`None` 表示没有指定；`replay` 当前始终传入 `None`，需要控制这个时钟时应逐次调用 `step`。RealTimeMeter 和系统时钟虚拟化尚未实现。

## 5. 读取游戏状态

`step` 按 `capture` 请求在 `StepOutput.observation` 中返回 `observation::Observation`，用于查看和验证这一帧的游戏状态。

`Capture` 有两个独立选择：

| 选择 | 取值 | 含义 |
| --- | --- | --- |
| 何时采集 `phase` | `PostInput` / `PostLogic` | 分别在输入处理后、整次逻辑更新完成后采集 |
| 采集范围 `detail` | `BallKinematics` / `ObservableWorld` | 分别要求球的位置与速度，或世界状态，包括关卡、计时和动态物体等 |

前面的示例选用 `PostLogic`。对接现代 BallanceTAS 文本轨迹时应选 `PostInput`，才能与其采样点一致。不同采样点的状态可能不同，比较器会拒绝直接比较。

上层 GUI 可以读取 `Observation`，结合关卡资源构建可视化。模型、材质、资源加载和渲染数据协议由 GUI 或适配层定义。观测中的相机和物体矩阵属于游戏状态，也可用于轨迹验证。

线程由上层应用管理。例如，在模拟线程中逐帧推进并采集状态，再把需要展示的观测数据交给 GUI；GUI 可以降低显示频率，而验证继续逐帧采集。

## 6. 三种“时间”分别是什么

| 时间 | 从哪里读取 | 表示什么 |
| --- | --- | --- |
| 输入累计时间 | `ReplayReport.simulation_ms` | 本次 `replay` 消费的所有帧 `delta` 之和 |
| 运行耗时 | `ReplayReport.host_elapsed` | 本次回放在主机上实际花费的时间，包含驱动等待与回调耗时 |
| 游戏 SR 成绩 | 世界状态中的 `TimerState` | 按目标计时器的启停事件和累加规则得到的成绩 |

`SrTimer` 已实现两版 BML+ 的计时算术。后端需要在对应游戏回调处调用 `event`，并在 HUD 更新位置调用 `on_hud_process`；`Session` 不会自动调用它。因此，上面的 10 秒输入并不一定对应 10 秒 SR 成绩。

## 7. 如何验证模拟结果

验证需要两条状态轨迹：一条来自目标游戏环境，另一条来自待测后端。`.tas` 只提供输入，不能直接提供预期球位置。

CLI 使用的 `Trace` 文件结构由两部分组成：

- `metadata`：目标环境、组件及资源哈希、运行设置、输入文件哈希、采样点和采集范围。
- `samples`：从输入帧 0 开始、连续编号的 `Observation`。

目标环境由 `runtime::RuntimeIdentity` 描述：

- `ComponentIdentity` 标记一个组件，例如 Player、物理模块、BML 或 TAS 插件，记录名称、版本和文件 SHA-256。
- `RuntimeIdentity` 汇总组件、资源哈希、运行设置和浮点环境。两份轨迹的元数据必须一致才可比较，以免把不同环境造成的差异归因于模拟实现。

这些类型用于描述和校验目标环境，不会自动加载插件、应用设置或计算文件哈希。元数据随每条轨迹保存，填写格式见[参考元数据模板](../fixtures/reference/reference-metadata.template.json)。其中 `runtime.profile` 只是环境名称字符串，不会加载独立配置文件。模板中的空值需要用实际采集信息补齐。

通过 `cargo run -p ballance-core -- compare reference.json actual.json` 比较两条轨迹。CLI 的比较器首先检查元数据相同，再逐帧检查状态；环境、输入文件或采样范围不同会报错。结果会给出是否匹配、不同帧数，以及首个差异的帧号、输入累计时间和字段，例如 `ball.position[0]`。

CLI 当前使用 `ExactBits`，要求浮点位模式一致。私有比较器也支持 `Tolerance`，允许指定浮点绝对/相对误差，帧时长与整数仍精确比较；目前没有对应的命令行选项。轨迹元数据中的输入采集范围为无输入、仅旧 TAS 八键或全部设备；仅采集八键时，其他设备不参与比较。

球位置和速度一致，只能说明所采集的球状态一致。若要验证 SR 计时和机关，需要采集 `ObservableWorld`；当前还没有真实游戏参考轨迹，`NativeBackend` 的自由运动子集也不支持这些游戏状态。`Observation` 不能用于恢复模拟存档。

## 8. 现在可以直接运行的命令

```bash
# 读取 TAS，输出帧数和输入累计时间
cargo run -p ballance-core -- inspect fixtures/tas/SR01_e51759cef1e6.tas

# 执行纯 Rust 自由运动子集，不加载原版关卡
cargo run -p ballance-core --example free_flight --release --offline

# 将目标游戏导出的 BallanceTAS 文本轨迹转成 Trace
# metadata.json 需按上述模板填写实际环境信息
cargo run -p ballance-core -- import-dump reference.txt metadata.json reference.json

# 比较两份已采集的 Trace，使用 ExactBits
cargo run -p ballance-core -- compare reference.json actual.json

# 生成 Rust 类型和方法文档
cargo doc -p ballance-core --no-deps
```

`import-dump` 当前要求输入为含球运动学的 `PostInput` 文本，元数据使用 `BallKinematics`、`LegacyKeys` 和 `includes_events = true`。它不能从文本补出机关或计时状态。CLI 的退出码为：0 成功或匹配，1 状态有差异，2 输入格式或元数据错误。

现在没有 `simulate` 或 `play` 命令；`inspect` 只检查输入文件。Lua TAS 执行、关卡与物理实现、存档恢复都还需要后续实现；GUI 属于上层应用。
