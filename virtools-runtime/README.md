# virtools-runtime

本 crate 解码原版 NMO/CMO。`Session` 保存原版场景实例、参数、消息和执行队列，按保存的节点优先级、端口和延迟连线推进各个行为图。Core 默认通过 `virtools` feature 选择这个后端。 [图执行器](src/behavior/mod.rs) · [跨场景调度](src/session.rs)

`ballance-host` 提供对象、变换、参数和物理宿主回调的公共类型。Virtools 自己创建并持有场景和参数上下文。需要生成原生关卡包时，`tools/transfer` 读取这里解码出的图，编译为原生程序并写出关卡包。 [原版导入器](src/assets/scene.rs) · [宿主接口](../ballance-core/host/src/host.rs) · [离线编译器](../tools/transfer/src/compiler/mod.rs)

模块划分：

- `assets`：NMO/CMO 容器、几何、参数、数据表、对象属性和行为图读取。
- `context`：资源命名空间、运行时对象 ID、复制实例的引用隔离、实体层级与初值恢复。
- `behavior`：参数传播、惰性运算、节点与连线调度、优先级、按帧延迟、脚本重置、基础逻辑、Mini Calculator、Threshold、Counter、Key Event 和 Delayer。
- `session`：跨资源参数池、对象优先级、次帧脚本激活/停用、Execute Script 等待、帧末单播/组播/广播消息、Wait Message 与 Switch On Message。
- `value` / `operation`：类型 GUID、转换、数值/字符串运算和读取实时上下文的对象查询。
- `parameters`：跨资源共享参数身份、惰性求值和传播。
- `database`：TT 数据库属性、数组注册、TDB 编解码及内存文件读写；每个上下文独立保存状态。
- `timing`：Time Settings 的帧率/行为频率限制、时长上下限和缩放配置；外层准备交互输入时可计算 dt，已提交的逐帧 dt 保持原值。
- `system`：显式虚拟系统、注册表、显示设备和客体文件；不访问宿主操作系统。
- `query`：按图层级、名称、GUID、参数来源与端口关系解析并校验句柄。
- `FrameInput` / `host::Host`：宿主提供帧时长、键盘状态、额外节点和管理器回调；`BlockRunner` 用于单图执行。Ballance 的 `InputFrame` 直接实现该输入接口。

Ballance 的关卡数据解释和物理节点宿主位于 `ballance-core`；TAS 编解码、播放调度与 BML/SR 兼容位于 `ballance-tas`。调用方直接引用 `virtools_runtime::{assets, behavior, context, session}`；core 中不保留旧模块导出。关卡数据解释位于 `ballance_core::level::definition`。

目标是执行原始 Ballance 资源的完整生命周期，当前尚未达到。`ballance_core::Simulation` 使用 `session::Session` 执行原始生命周期。图驱动资源加载、加载/重置回调和共享参数已接入；动态对象复制、完整初值恢复、完整节点注册和全部物理管理器回调仍需完成。未知节点与未注册的运算明确报错。

`session::Session` 是行为管理器；外层 `ballance_tas::replay::Session` 是自由运动等诊断后端的输入驱动，二者职责不同。`session::Session::step` 执行行为阶段并分发消息；它尚不等同于完整 `CKContext::Process`，也不自行推进物理。`copy_resource` 创建保存状态的独立资源实例，不代表已经实现 CKContext 的运行时对象复制。

新增的通用节点按类型 GUID 和版本分派，不绑定文件内编号。数据库节点包括 `Set Database Properties`、`Register Array`（含 Clear）、`Load Database`、`Save Database`；缺失客体文件会走原脚本的失败输出。调用端通过 `scene.system.files` 或 Core 的 `SimulationConfig.system.files` 显式挂载初始字节，保存仅修改当前实例的内存文件。TDB 支持原始字节字符串及整数/浮点列；不伪造对象/参数列的序列化结果。

数据库测试将本地安装快照中的 14 个数组重新编码，与原始加密字节逐字节比较；另覆盖失败分支、重复注册、清空、删除已注册数组和多实例写入隔离。这些证据不等于完整游戏或全部 Virtools 节点已验证。

完整接入时，入口来自场景、对象脚本及其消息/激活链。资源局部编号只在加载后的命名空间内有效；不能把指定编号的玩家、相机、出生延迟子图当作游戏生命周期入口。按名称或 GUID 查找后，还必须校验层级、端口、参数类型和引用关系。

```bash
cargo test -p virtools-runtime --offline
cargo test --workspace --offline
```

CK2 / CKBuildingBlocks 改写代码的来源与版本见各文件注释，项目链接及贡献致谢见 workspace 的 [Acknowledgements](../README.md#acknowledgements)。
