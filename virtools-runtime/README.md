# virtools-runtime

`virtools-runtime` 实现原版 Virtools NMO/CMO 资源解码与行为图解释执行。`ballance-core`、`ballance-player` 与 `ballance-tas` 在显式启用可选 `virtools` feature 时通过该 crate 运行原版关卡脚本；离线转换器 [tools/transfer](../tools/transfer/src/compiler/mod.rs) 也复用这里的场景解码与图分析能力，将原版资源编译为 `ballance-runtime` 的原生关卡包。

## 在工作区中的位置

- 与 `ballance-host` 的边界：场景对象、变换、参数表、帧输入及物理宿主回调定义在 [ballance-host](../ballance-core/host/src/host.rs)。`virtools-runtime` 自行持有行为图执行状态，并通过宿主接口把物理、关卡事件与音频请求交给上层。
- 与 `ballance-core` 的边界：Ballance 特有的关卡语义、物理节点宿主与 BML 兼容层位于 `ballance-core`；本 crate 只提供通用的 Virtools 容器解析、图调度与基础 Building Blocks。
- 与 `ballance-runtime` 的关系：二者共享同一套宿主接口与 Rust 物理引擎。原版行为图作为语义基线与全 13 关对照参考，高吞吐回放、检查点恢复与多线程搜索由 [ballance-runtime](../docs/ballance-runtime.md) 承担。

## 模块划分

| 模块 | 职责 |
| --- | --- |
| `assets` | NMO/CMO 容器解码，读取对象树、网格、材质、动画、参数、数据表与行为图 |
| `context` | 资源命名空间、运行时对象 ID 分配、动态对象复制与初值恢复 |
| `behavior` | 节点与连线调度、优先级排序、延迟连线、参数传播、惰性求值与基础 Building Blocks（逻辑、Mini Calculator、Threshold、Counter、Key Event、Delayer 等） |
| `session` | 跨资源行为管理器（`Session`）：脚本次帧激活/停用、`Execute Script` 等待、帧末单播/组播/广播消息、`Wait Message` 与 `Switch On Message` |
| `value` / `operation` | 参数类型 GUID、类型转换、数值/字符串运算与实时对象查询 |
| `parameters` | 跨资源共享参数身份、惰性求值与数据传播 |
| `database` | TT 数据库属性、数组注册与 `Database.tdb` 编解码（完全隔离在实例内存文件中） |
| `timing` | 帧率/行为频率限制与缩放配置（交互模式下可由外层转换宿主 `dt`，已提交的逐帧 `dt` 保持原值） |
| `system` | 显式内存态虚拟系统（客体文件、注册表与显示配置），不访问宿主操作系统 |
| `query` | 按图层级、对象名、GUID、参数来源与端口拓扑解析并校验句柄 |
| `host` | `FrameInput`、`Host` 与 `BlockRunner` 宿主接入接口 |

## 设计约束

- 按类型 GUID 与版本分派：通用 Building Blocks 通过 prototype GUID 与版本号注册，不依赖具体文件内的局部节点编号；未知节点或未注册运算明确返回错误，不做静默跳过。
- 实例完全隔离：每个 `Session` 独立维护场景对象、参数池、消息队列与虚拟文件系统。数据库保存或客体文件写入仅作用于当前实例的内存副本。
- 职责单一：`virtools_runtime::session::Session` 只推进单帧行为图与消息分发，不自行步进物理世界；完整的「脚本 + 物理 + 观测」帧循环由 `ballance_core::Simulation` 编排。

## 测试

```sh
cargo test --offline -p virtools-runtime
```

CK2 / CKBuildingBlocks 等参考实现的来源与版本见代码注释及工作区 [Acknowledgements](../README.md#acknowledgements)。
