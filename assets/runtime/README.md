# Ballance 关卡规则

Level_01 的规则后端读取以下 v2 资产。

- [Level_01.rules.json](Level_01.rules.json) 声明关卡生命周期、帧阶段、计时和检查点规则。
- [Level_01.pack](Level_01.pack) 保存本关的地图、离线组装记录、碰撞表面和惯量因子。
- `Shared_<SHA-256>.pack` 保存菜单、球、机关模板和共用场景。关卡包指定共享包的摘要。同一套原版资源生成的关卡可以使用同一个共享包。

将规则和配套包放进资产根的 `runtime` 目录，并部署关卡需要的 WAV、纹理、文本和数据库。共享数据由 Core 读入一次，可以被同时加载的关卡复用。旧安装中的 `Level_XX.scene.json.gz` 和可选的组装 JSON 仍由 v1 读取路径加载。

两个包均包含分块压缩的数据。元数据记录场景和行为拓扑，编译后的机关执行表从共用拓扑建立，SkipOpening、TASSupport 和 PlayMinion 兼容变体在包中只保存变更。对象名称按字节去重，原版对象槽位保留。渲染网格与碰撞表面采用定长小端字段，原精度、三角形和碰撞特征顺序直接写入。原版灯光、目标相机引用和 3D 精灵的尺寸、偏移、UV 及材质引用随场景保存。旧包可以从摘要匹配的原始场景补载 3D 精灵数据。仅部署关卡包时，使用新版关卡包及其对应的共享包可恢复奖励核心。

导入器按原版初始化流程生成组装记录，离线确定摆放矩阵、模板引用、场景表和值。运行时在原来的批次和帧上分配实例、注册刚体并发布消息。刚体输入中依赖现场对象的引用会绑定到当前实例。Core 用形状和局部缩放摘要查找预计算的碰撞表面，缺失的形状在原触发帧构建。

```sh
cargo run --offline --release -p ballance-transfer --bin transfer -- \
  assets 1 --pack assets/runtime
```

用原版参考验证完整回放。

```sh
cargo run --offline --release -p ballance-tas --example reference_replay -- \
  assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz --ballance-runtime
```

`--ballance-runtime` 选择原生规则。无 GUI 的原生回放使用 `ParticleMode::Skip`，直接跳过粒子算子及其随机数调用。Core 同时跳过 `Ui2TextV1/V2` 的 HUD 文本渲染登记，并保留这些节点的控制流。Core 停用 `Music_Manager`，跳过 `Sound_Manager` 的脚本执行并保留它的活动排序位置，同时关闭原生 WAV 事件的音频输出。菜单与关卡流程所需的开始和结束信号由模拟时钟及原有端口连线驱动。还会暂停天空更新、球影和额外生命道具动画，继续执行碰撞、拾取和计分。需要保留发射、寿命和随机数序列的调用方可在 Core 中选择 `ParticleMode::Headless`。GUI 和 Core 默认使用 `ParticleMode::Full`。默认回放使用 Virtools。

无 GUI 回放可在命令末尾加 `--instant-extra-rewards`，或设置 `SimulationConfig.extra_rewards = ExtraRewardMode::Instant`。进入奖励点范围时发放触发奖励，下一帧通过场景原有的计分脚本结算所有小球。此模式省去绕转、散开、追踪及追踪期间的收集判定，同一份 TAS 的加分帧和最终分数可能改变。默认按原始机关流程计分。

元数据中的 `actions` 声明类型化机关，`events` 标出关卡规则所需的信号。
