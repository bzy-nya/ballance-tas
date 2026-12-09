# 原生关卡包

仓库提供全部 13 关的 v7 地图包。它们从同一目录读取 `shared.pack`，用地图中记录的 SHA-256 校验内容。Player 的主菜单使用独立的场景包。

| 文件 | 内容 |
| --- | --- |
| `Level_01.pack` 至 `Level_13.pack` | 地图对象、网格、扇区与机关摆放、重生点、碰撞表面、惯量和共享包的 SHA-256。 |
| [`shared.pack`](shared.pack) | 球、机关、菜单等共享场景及其玩法定义。同一进程中的关卡实例复用已加载的共享场景。 |
| [`resource.pack`](resource.pack) | 打包后的媒体资源包（无损 PNG 贴图 + 高画质 JPG 天空盒 + Ogg Vorbis 音乐/音效 + Deflate 教程与开场视频），原生 Player 优先直接从中按需读取。 |
| [Menu.scene.json.gz](../player/Menu.scene.json.gz) | Player 在选择关卡前使用的独立菜单场景，采用版本 6 的 JSON 归档。 |

关卡和共享包的文件头为 `BLNCPK7`。四段压缩数据依次保存场景元数据、对象槽位与名称、渲染网格、碰撞表面。地图、相机和球模型直接加载对象数据。检查点、起点火焰、摆锤、滑轨、可断开的吊桥、风扇、积分水晶、额外生命、变球台和终点气球由 Rust 推进。第 12、13 关的终点资源包含飞碟航点、音源和机械臂的动画轨道。球体包保存三种球的碎片模型、冲量、风力、音效和重生时的光照曲线。片头的媒体资源、颜色曲线和云层轨迹也由 Rust 直接播放。菜单背景的相机、灯光、天空、滚动石球和环境音由 Rust 更新。它们的场景只保存对象关系、材质、刚体参数、距离阈值和复制模板所需的资源顺序。音乐场景保存曲目、播放间隔、淡入淡出时长和碰撞音效参数。菜单由 Rust 处理选关、设置、结算和排行榜。启动与结算、地图组装、球控制、计分和教程都由 Rust 执行，包中保存这些流程所需的资源引用和参数。

重新导出时，以原版安装资源为输入。在仓库根目录执行以下命令。共享资源有变化时，整套发布新生成的地图和共享包，每张地图都会校验同一份文件。

```sh
cargo build --offline --locked --release -p ballance-transfer
for level in {1..13}; do
  target/release/transfer assets "$level" --pack assets/runtime
done
target/release/transfer assets --menu > assets/player/Menu.scene.json.gz
target/release/transfer assets --resources assets/runtime
```

转换器用原版启动流程预计算碰撞几何。Rust 在加载关卡时按地图目录实例化资源，创建 `All_Level` 对象组，之后由扇区控制器按帧切换机关。各关卡共用 Core 的加载、检查点、暂停和计时回调。GUI 使用完整粒子、HUD 和音效。无界面 TAS 默认省去显示更新，继续推进计分、拾取、音效时序和物理。可选的 `--instant-extra-rewards` 会改变奖励入账的时机，应单独标明。 [关卡运行流程](../../docs/ballance-runtime.md)

用归档的第一关参考回放检查通关帧、检查点、计时和物理采样。

```sh
cargo run --offline --release -p ballance-tas --features virtools --example reference_replay -- \
  assets fixtures/reference/SR01_e51759cef1e6-env-A.reference.tar.gz --ballance-runtime
```
