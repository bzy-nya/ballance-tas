# 原版整段参考

本目录保存原版游戏采集的完整参考包。每份包记录实际环境、资源、输入、逐帧观测和原始世界流。

是已做独立重复采集对照的基准：Player 0.3.3.0、BML+ 0.3.4、TASSupport 0.3.0 触发四次检查点和一次 `LevelFinish`。其他 `<录制名>-env-A.reference.tar.gz` 来自分别启动的原版进程，其环境与结果以各自的 `manifest.json` 为准。`complete_world` 说明采样完整；`level_finished`、`outcome` 和审计回调另行说明是否通关。


以 SR04 为例，包含 33,866 个 Process 末观测、连续显示帧 #0～#33749，以及整段玩家物理内部状态；同时观察的物理对象最多 58 个，接触 synapse 最多 66 个。四个 GUI 球向量与前一轮完整原版运行逐位相同。资源、插件、输入、配置和采样器身份随包保存。

| 包内文件 | 内容 |
| --- | --- |
| `manifest.json` | 环境、资源及二进制身份、原始流摘要、采集审计和有序事件 |
| `trajectory.json` | 全部显示帧的球位置、欧拉角、线速度和 core 坐标角速度；缺失向量为 null |
| `cores.json` | 整段玩家原始速度及待提交增量、PSI 位置/四元数/矩阵锚点、质量、惯量和物理时间 |
| `layout.json` | 原生数据布局、记录类型、采样阶段及回调槽名称 |
| `raw/original-world.bin` | 全部物理对象与接触的逐帧成员及增量状态、接触几何、全部 3D 实体矩阵/标志、数据库、实际键鼠输入、时钟、TAS 游标、SR/HS、回调和 FPU 状态 |
| `raw/original-observation.bin` | 未格式化的 GUI 向量及播放帧号 |
| `raw/original-cores.bin`、`raw/original-contacts.bin` | 玩家 core 与接触原始流 |
| `recording.tas`、`configs/` | 本轮输入和插件配置 |

`display_frame = n` 对应输入索引 `n - 1`，0 是消费输入前的显示。world 在原 TASSupport `OnProcess` 返回后采样；脚本内回调另行记录时钟和阶段，不能仅凭前一个 GUI 帧号判断它消费了哪一帧输入。`angular_velocity_core` 采用物理 core 坐标。

原始 world 使用 `BTASWRL2`：按 `(kind, object_id, key)` 保留上一份未变化字节，每帧显式记录物体及接触成员。指针只用于同一进程内关联记录。采集保留所有原始诊断；其中球接触的非网格字段被早期采样器当作边解读，审计依据同帧原生类型 `IVP_BALL` 解析该类诊断，球半径、接触状态和另一侧网格几何均已保留，未解决采样错误为零。

这是帧末参考，不是逐条求解指令日志或完整可恢复存档。参考包覆盖整段原版运行；当前 [Rust 回归](../../ballance-tas/tests/original_game.rs) 对 SR04 执行至输入 12046，逐位比较玩家球运动学、质量/惯量及导出的内部 core 字段，首个检查点在输入 10217 触发；另对 `HS01_37c3b04d633b` 和 `HS01_fabfcbf78bb8` 各比较前 3000 帧，覆盖固定斜面边缘与相邻三角形的碰撞重查。整段轨迹逐位一致与终点验收仍待完成。

调用端的 [reference_replay](../../ballance-tas/examples/reference_replay.rs) 按包内关卡、录制 SHA-256 和场景资源哈希执行纯 Rust 回放，发现首差即停止，报告具体字段及当时接触状态。它会区分逐帧一致至终点、局部前缀、状态分歧与运行错误；玩家状态前缀不代表整个物理世界已经一致。

```sh
cargo run -p ballance-tas --example reference_replay --release --offline -- \
  assets fixtures/reference/SR04_315944aed766-env-A.reference.tar.gz
```

完整物理世界比较使用 `ballance-tas compare-world ASSETS REFERENCE.tar.gz`。该工具直接流式解码 `raw/original-world.bin`，比较所有物理对象的成员，以及全部动态物体（包括休眠物体）的 core 字段和休眠状态；`--matrices` 加入物理实体矩阵。默认遇到首差停止；`--keep-going --frames N` 可继续记录每个对象、每个字段的最早差异。
