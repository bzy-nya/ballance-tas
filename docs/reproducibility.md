# 在固定接触顺序下复现原版回放

这些工具移植自 [hzyhhzy 的 v38 验证工具](https://github.com/hzyhhzy/ballance-tas/commit/2f989c5566a54c3e396d93593187e6ec384e29ba)。对照时，Windows 原版 Player 使用 BallanceContactStabilizer 按 CK 对象 ID 排列接触顺序。旧录像若录制于其他接触顺序，可能在两端同帧掉球。仓库现有的 Env_A 样本和结果见[一致性报告](consistency.md)。

回放前请记录代码版本、关卡包、输入文件和模组配置。升级后从原始输入重新生成搜索快照。

例如，HS13 的一个木槽用例在第 41,279 帧附近有多个网格同时达到重检条件。原版一次最多处理 102 项，顺序会影响哪些网格延后。旧版提前 8 帧把一对三角面加入候选，最近点落在顶点上。原版稍后检测时最近点已经落在棱上。到第 42,610 帧才出现第一处速度差。v38 保留网格遍历顺序和同值时的历史回调次序，复现了原版第 45,606 帧的掉球。

## 在 Windows x64 上构建

使用 MSVC 工具链，在仓库根目录运行。下列选项与 v38 验证构建一致。Python 工具使用 Python 3.11 以上版本和 `psutil`。

```powershell
$env:CARGO_PROFILE_FAST_OPT_LEVEL = '2'
$env:CARGO_PROFILE_FAST_CODEGEN_UNITS = '8'
$env:RUSTFLAGS = '-Clink-arg=/cgthreads:1'
$env:RAYON_NUM_THREADS = '1'
cargo build --locked -j 1 --profile fast --features x87-native,physics-trace -p ballance-search --bin hs13_trace --bin search_replay --bin audit_trace --bin camera_trace --bin snapshot_trace --bin score_trace --bin render_camera
```

## 只运行模拟器

在 macOS、Linux 或 Windows 上，可用下面的命令检查第一关录像。需要 Python 3.11 或更高版本。Windows 使用 `psutil` 固定 CPU 核心。核对 x86-64 的浮点结果时，可在构建命令中加入 `--features x87-native`。

```sh
cargo build --locked --profile fast -p ballance-search --bin score_trace
python3 tools/repro/settle.py results/level01-HS4742-24996/HS01-4742-24996.tas --level 1 --recorded-only
```

完整导出可用 `cargo build --locked --profile fast -p ballance-search --features physics-trace --bins`。其中 `audit_trace` 需要 `physics-trace` 才能读取物理调度状态。相机导出器会开启镜头跟随。

把示例文件名换成自己的 TAS。导出器使用 `Rules`、`LegacyHeldOnly` 和 `PlayMinionMode::Original`。帧号从 0 开始。尽管名称中有 13，`hs13_trace` 的最后一个参数可以指定第 1 到第 13 关，前一个参数为最大帧数。

```powershell
.\target\fast\hs13_trace.exe .\run.tas .\rust.csv 100000 13
python tools/repro/settle.py run.tas --level 13 --recorded-only
```

`settle.py` 在 `OnPreEndLevel` 读取含关卡奖励的分数。省略 `--recorded-only` 时，若已进终点但结算未完成，脚本会在临时副本后追加空输入，核对原有帧并分开报告结果。

## 与原版 Player 对照

实机验证需要自行准备游戏、模组和能导出相同 CSV 格式的记录器。参考环境为 BMLPlus 0.3.4、TASSupport 0.3.0、BallanceContactStabilizer 1.0.0 和 TrajectoryLogger 0.1.8-hs01.1。关闭 PhysicsDeterminizer 和额外界面，启用回放并设置 `AutoLoadTAS Trial`、`ExitOnFinish 1`。文件哈希见 [environment.json](../tools/repro/environment.json)。

```powershell
python tools/repro/check_environment.py --source .\local\game --logger .\local\TrajectoryLogger.bmodp
python tools/repro/native_check.py run.tas runs/check01 --level 13 --source .\local\game --logger .\local\TrajectoryLogger.bmodp --matrices --clocks
python tools/repro/compare_trace.py runs/check01/native.csv runs/check01/rust.csv
```

指定尚不存在的输出目录。`native_check.py` 在临时副本中回放，检查日志中的 `stable CK object IDs`，并将对照结果写入 `result.json`。默认跳过绘制，传入 `--render-from 0` 可从头绘制。退出码 0 表示可比范围相符，1 表示差异或执行失败，2 表示录像覆盖不完整或参数有误。请同时查看最后的共同帧、未配对行及结局。

各工具的 `--assets` 指向包含 `assets/` 的目录。`check_environment.py` 使用当前仓库的 v10 关卡包摘要和 v38 的原版 Player 环境摘要。

如需复核旧档案，`retest.py --manifest <validation.json> --workspace <档案根目录> --assets <原始资源根目录>` 使用档案自身记录的摘要。`rebuild.py --release <补丁包目录> <上游仓库> <新目录>` 从 [25384f9](https://github.com/bzy-nya/ballance-tas/tree/25384f93de3c2b680fa62d6397e30717149b8acf) 和原始补丁重建历史版本。只应使用来源可信的补丁包，构建时会编译其中的代码。

## 原作者报告的 v38 验证范围

[原作者的 v38 报告](https://github.com/hzyhhzy/ballance-tas/blob/2f989c5566a54c3e396d93593187e6ec384e29ba/docs/reproducibility.md) 记录了 13 关的 497 次对照，涉及 483 个不同输入摘要。其中 483 次重用了此前经实机核验的轨迹，另有 14 次采集了新的实机记录。这些结果仅适用于当时的代码和资源。比较字段包括位置、速度、角速度、能量、命数和事件，按单精度精确比较，正负零等价。

样本含片段、掉球和同一路线的变体，第 9 关仍缺少通关输入的终点验证。统计不代表任意新路线、硬件或绘制效果都已验证。提交成绩前建议在相同配置的原版 Player 中完整复播。
