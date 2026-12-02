# 与原版的一致性

## 目标

在相同的关卡资源、启动环境和逐帧输入下，31 份 Env_A TAS 都须走到原版终点。当前优先逐帧核对全场物理对象，包括玩家球、活动机关、休眠刚体和固定碰撞体。物理对象的成员、姿态、速度和休眠状态须与原版一致，已导出的数值字段须逐位匹配，回放须在同一输入游标达到原版终止条件。

修复范围限于会影响 TAS 回放的行为。脚本、调度和启动逻辑在影响物理对象或回放终止条件时纳入排查。每项引擎改动须核对原版代码与 DLL 指令路径，关键状态和数值用原版采样复核。

## 一致性检测

检测覆盖 31 份 Env_A 原版参考包。原始采样和环境元数据随参考包保存。[原版参考包说明](../fixtures/reference/README.md)

`reference_replay` 核对关卡资源和录制文件的 SHA-256，逐帧比较参考采样中的 GUI 球位置、线速度、物理玩家是否存在，以及全部已导出的玩家球 core 字段。检测核对通关和 GameOver 回调的输入游标。原版结束于输入耗尽时，检测核对输入总数，并比较最后一个 GUI 标签之后可能出现的物理采样。

每份回放从新的 `Simulation` 实例启动。默认 Virtools 回放按包内环境标识选择原版显示模式，并应用 Player 0.3.3 的屏幕同步补丁。起播前使用实际帧间隔。原版 Env_A 的菜单会初始化并移除 51 个临时球碎片，31 份参考包在 TAS 起播时的物理运动检查计数均为 4。另用两次原版短采样直接读取了 HS01 和 SR04 的随机状态，均为 3,560,118,427。Core 在首次 `OnPreLoadLevel` 交接时恢复这对状态，复现菜单预热的结果。随后按原版时序重置物理时钟，并以 `LegacyHeldOnly` 键盘语义执行 TAS 记录的逐帧输入。

```sh
cargo run --release --offline -p ballance-tas --features virtools --example reference_replay -- \
  assets fixtures/reference/HS04_994dbbab450e-env-A.reference.tar.gz
```

给 `reference_replay` 加上 `--ballance-runtime`，可用原生关卡规则和场景包重放同一份 TAS，逐帧核对玩家球状态和通关条件。完整匹配至通关时，报告状态为 `matched_to_level_finish`，原版结束于输入耗尽时为 `matched_to_input_exhaustion`。

```sh
cargo run --release --offline -p ballance-tas --features virtools --example reference_replay -- \
  assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz \
  --ballance-runtime
```

除原版参考包外，`native_checkpoint` 测试套件（`native_and_virtools_match_archived_recordings`）还对全部 13 关的 35 份归档 TAS 逐帧对照 `ballance-runtime` 与 Virtools 的全场物理刚体（位置、姿态、速度、休眠状态与矩阵）、事件、相机、渲染呈现、检查点、TAS 计时器及帧末检查点恢复一致性：

```sh
cargo test --release --offline -p ballance-tas --features virtools --test native_checkpoint -- --include-ignored
```

`compare-world` 读取同一参考包里的原版世界流，核对物理对象成员、动态刚体 core 字段和休眠状态。`--matrices` 加入物理实体矩阵，按归档中场景实体的存活记录追踪矩阵增量。实体消失后，复用同一 CK ID 的对象须有自己的矩阵记录。`--keep-going` 记录各对象和字段的最早差异。影响后续运动的接触缓存、求解顺序和运动检查参考状态需要结合原版指令或局部采样核对。

```sh
cargo run --release --offline -p ballance-tas -- compare-world \
  assets fixtures/reference/HS04_994dbbab450e-env-A.reference.tar.gz --matrices
```

## 当前完成度

原生运行时 `ballance-runtime` 已覆盖 `Level_01` 至 `Level_13` 全部 13 关（[assets/runtime/](../assets/runtime/)），全部 31 份 Env_A 原版参考包（973,411 个输入）均通过 `reference_replay --ballance-runtime` 逐帧原版对照（30 份为 `matched_to_level_finish`，`SR03_b5a3100f60ef` 为 `matched_to_input_exhaustion`，均与原版终止条件一致）；同时全部 13 关 35 份归档 TAS、原生检查点恢复（含多线程 `SearchTracker` 并行搜索与 Level 12 多刚体 RL 回归）及第 12 关 UFO 结局均通过 `native_checkpoint`（23/23）。

「环境一致性」记录 Env_A 下全场物理对象的核验进度，覆盖玩家球、活动机关、休眠刚体和固定碰撞体。

「ballance-runtime 一致性」记录启用 `--ballance-runtime` 后，玩家球逐帧采样与终止条件的原版对照结果（已覆盖全部 31 份 Env_A 参考包）。

| TAS 回放 | 环境一致性 | 球路径一致性 | ballance-runtime 一致性 |
| --- | --- | --- | --- |
| `HS01_37c3b04d633b` | 已通过 | 已通过 | 已通过 |
| `HS01_6f53e941c213` | 已通过 | 已通过 | 已通过 |
| `HS01_fabfcbf78bb8` | 已通过 | 已通过 | 已通过 |
| `HS02_97be8c90eee2` | 已通过 | 已通过 | 已通过 |
| `HS02_ded7aefa4c80` | 已通过 | 已通过 | 已通过 |
| `HS03_1d44daa7e94e` | 已通过 | 已通过 | 已通过 |
| `HS04_994dbbab450e` | 已通过 | 已通过 | 已通过 |
| `HS05_7128eb53660a` | 已通过 | 已通过 | 已通过 |
| `HS06_b91636fd0040` | 已通过 | 已通过 | 已通过 |
| `HS07_15637fa00473` | 已通过 | 已通过 | 已通过 |
| `HS08_167cdbf6180b` | 已通过 | 已通过 | 已通过 |
| `HS10_965387af7a79` | 已通过 | 已通过 | 已通过 |
| `HS11_bb8a8b4452b4` | 已通过 | 已通过 | 已通过 |
| `HS12_02b04d02b259` | 已通过 | 已通过 | 已通过 |
| `SR01_59dda22bfd52` | 已通过 | 已通过 | 已通过 |
| `SR01_e51759cef1e6` | 已通过 | 已通过 | 已通过 |
| `SR01_e95c0bdd1044` | 已通过 | 已通过 | 已通过 |
| `SR02_51b3166b235d` | 已通过 | 已通过 | 已通过 |
| `SR02_a0c50cf0d1b4` | 已通过 | 已通过 | 已通过 |
| `SR03_09a63ca1cb8f` | 已通过 | 已通过 | 已通过 |
| `SR03_0eabe9b33a35` | 已通过 | 已通过 | 已通过 |
| `SR03_b5a3100f60ef` | 已通过 | 已通过 | 已通过 |
| `SR04_315944aed766` | 已通过 | 已通过 | 已通过 |
| `SR05_473e100090ea` | 已通过 | 已通过 | 已通过 |
| `SR06_39a90b80d6f0` | 已通过 | 已通过 | 已通过 |
| `SR06_4fea61c62138` | 已通过 | 已通过 | 已通过 |
| `SR06_64bd42d6f6c8` | 已通过 | 已通过 | 已通过 |
| `SR07_006bda068bb5` | 已通过 | 已通过 | 已通过 |
| `SR10_911644d21ff8` | 已通过 | 已通过 | 已通过 |
| `SR11_86cbf3984336` | 已通过 | 已通过 | 已通过 |
| `SR12_9354091d7b91` | 已通过 | 已通过 | 已通过 |

### 无原版参考包的通关测试

以下录制的原始环境可能与当前测试环境不同。使用仓库现有资产和默认 Virtools 回放运行 `rust_replay`，启用 `skip-opening until-finish`，以收到 `OnLevelFinish` 为通关。这 4 份录制亦已纳入 `native_and_virtools_match_archived_recordings`，`ballance-runtime` 与 Virtools 在全场物理刚体、事件和终止帧上逐帧一致。录制环境见 [TAS 清单](../fixtures/tas/README.md)。

| TAS 回放 | 录制环境 | 通关结果 |
| --- | --- | --- |
| `HS09_7d4eb9cc0084` | Env_B，原录制需要专用覆盖 | 未通关，通过 1 个检查点后触发 GameOver |
| `SR08_7a3505b96eba` | Env_B | 未通关，通过 2 个检查点后触发 GameOver |
| `SR09_77c1faa347b5` | 原环境已丢失 | 未通关，通过 3 个检查点后触发 GameOver |
| `HS13_8dc54095e32f` | 原环境已丢失 | 未通关，通过 2 个检查点后触发 GameOver |
