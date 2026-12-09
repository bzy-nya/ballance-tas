# 原版整段参考包

本目录用于存放从原版 Windows Ballance 进程（Env_A：Player 0.3.3.0、BML+ 0.3.4、TASSupport 0.3.0）采集的 31 份完整参考归档（`<录制名>-env-A.reference.tar.gz`）。**归档文件体积较大（合计约 7.6 GB），已由 `.gitignore` 忽略、不随 Git 仓库分发，仅保留在本地。** 每份参考包均包含实际运行环境指纹、资源哈希、输入录制、逐帧 GUI 球观测与原始全场物理世界流。

其中 `SR04_315944aed766-env-A.reference.tar.gz` 经过独立重复采集对照，四组 GUI 球向量与前一轮原版运行逐位一致；其余参考包均由独立启动的原版进程采集，完整度与终止条件以各包内 `manifest.json` 的 `complete_world`、`level_finished`、`outcome` 及审计回调为准。

## 生成与采集规则

如需在本地重新采集参考包（采集插件/脚本本身不入库，仅保留在本地环境），打包产物需满足 `ballance-tas` 的校验约束：

1. **独立进程采集**：每份 `.tas` 在全新启动的原版 Windows（或 Wine/CrossOver）Ballance 进程中回放，使用 Env_A 组件（原版零售 `Physics_RT.dll` + BML+ 0.3.4 + TASSupport 0.3.0），避免跨局状态残留。
2. **命名与存放**：按 `<录制名>-env-A.reference.tar.gz` 命名（与 `fixtures/tas/` 中的文件名主干一致），放入本地 `fixtures/reference/` 目录即可，Git 会自动忽略 `*.tar.gz`。
3. **元数据与校验头**：
   - `manifest.json`：`schema` 为 `ballance-original-reference-pack-v1`、`complete_world` 为 `true`，记录 `level`、资源与原版 DLL（含 `Physics_RT.dll`）的 SHA-256、帧对齐偏移 `alignment.input_index_offset` 及审计回调。
   - `layout.json`：`schema` 为 `original-native-layout-v2`、`world_magic` 为 `BTASWRL2`，声明 32 位小端布局（`pointer_bytes = 4`、`byte_order = "little"`）。
   - 数据流与快照：在每帧 TASSupport `OnProcess` 返回后写入 `raw/original-world.bin`（`BTASWRL2` 增量世界流）及 `trajectory.json`、`cores.json`、`recording.tas`、`configs/`。

## 归档结构

| 包内文件 | 内容说明 |
| --- | --- |
| `manifest.json` | 环境标识、资源与 DLL SHA-256、原始流摘要、采集审计与有序回调事件 |
| `trajectory.json` | 全部显示帧的 GUI 球位置、欧拉角、线速度与 core 坐标角速度（缺失时为 `null`） |
| `cores.json` | 玩家球物理 core 速度、待提交增量、PSI 位置/四元数/矩阵锚点、质量、惯量与物理时间 |
| `layout.json` | 原生结构体布局、记录类型、采样阶段与回调槽名称 |
| `raw/original-world.bin` | `BTASWRL2` 全场物理世界流：所有物理对象与接触的逐帧成员及增量状态、接触几何、全部 3D 实体矩阵/标志、数据库、键鼠输入、时钟、TAS 游标、SR/HS、回调与 FPU 状态 |
| `raw/original-observation.bin` | 未格式化的 GUI 向量与播放帧号原始流 |
| `raw/original-cores.bin`、`raw/original-contacts.bin` | 玩家 core 与接触原始流 |
| `recording.tas`、`configs/` | 本轮输入文件与插件配置快照 |

## 采样口径与 `BTASWRL2` 格式

- 帧号对应：`display_frame = n` 通常对应输入索引 `n - 1`；`display_frame = 0` 为消费首帧输入前的初始状态。
- 采样时机：全场世界流在 TASSupport `OnProcess` 返回后采集；脚本内回调单独记录时钟与阶段，不能仅凭前一个 GUI 帧号推断其消费的输入游标。`angular_velocity_core` 使用物理 core 局部坐标。
- 增量编码：`BTASWRL2` 按 `(kind, object_id, key)` 保留未变化的字节，并在每帧显式写出当前存活的物体与接触成员列表；进程内指针仅用于同进程内关联记录。
- 适用范围：参考包提供的是逐帧末位态与物理 core 采样，不包含求解器内部私有缓存，也不是可恢复的内存快照。

## 使用参考包进行校验

完整验收进度与逐份对照结果见 [与原版的一致性](../../docs/consistency.md#当前完成度)。

### 1. 玩家球与通关条件逐帧对照（`reference_replay`）

核对关卡资源与录制 SHA-256 后，逐帧比对 GUI 球位姿/速度、玩家球全部 core 字段以及通关/GameOver 回调游标，遇首差即停止：

```sh
# Virtools 后端
cargo run --release --offline -p ballance-tas --features virtools --example reference_replay -- \
  assets fixtures/reference/SR04_315944aed766-env-A.reference.tar.gz

# 原生 ballance-runtime 后端
cargo run --release --offline -p ballance-tas --features virtools --example reference_replay -- \
  assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz --ballance-runtime
```

### 2. 全场物理世界逐位对照（`compare-world`）

流式解码 `raw/original-world.bin`，逐帧校验所有物理对象成员、固定标志、活动/休眠刚体的 15 项 core 字段与休眠状态（`--matrices` 额外校验实体世界矩阵，`--keep-going` 收集各对象与字段的首次分歧）：

```sh
# 单份对照，遇首差停止
cargo run --release --offline -p ballance-tas -- \
  compare-world assets fixtures/reference/HS04_994dbbab450e-env-A.reference.tar.gz --matrices

# 批量对照全部参考包的前 300 帧并输出 JSON 报告
cargo run --release --offline -p ballance-tas -- \
  compare-world assets fixtures/reference --frames 300 --keep-going --out world-corpus.json
```
