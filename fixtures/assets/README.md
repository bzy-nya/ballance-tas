# two-nodes.nmo 测试样本

[`two-nodes.nmo`](two-nodes.nmo) 是人工构造的 193 字节 NMO 格式样本，供资源读取和运行时测试加载。文件包含四个对象：两个行为节点和两个端口。

| 对象索引 | 内容 | 测试检查的字段 |
| --- | --- | --- |
| 0 | 名为 `root` 的根行为图 | saved ID 为 1；子节点数组为 `[1]`，输入端口数组为 `[2]`，输出端口数组为 `[3]`；无 prototype |
| 1 | 一个 Building Block | 测试 GUID 为 `[0x12345678, 0x9abcdef0]`，版本为 `0x10000` |
| 2 | 输入端口 | flags 为 `0x101` |
| 3 | 输出端口 | flags 为 `0x2` |

文件的管理器列表与插件依赖列表均为空。资源包身份测试使用该固定摘要。

## 测试用途

- [格式与行为图解析](../../virtools-runtime/tests/assets.rs)：检查对象索引、名称、节点关系、数组顺序、GUID、版本和端口标志；逐字节截断文件、损坏校验数据、修改引用类型及 chunk 内容，确认读取器拒绝无效输入。
- [资源包](../../ballance-core/tests/resources.rs)：检查路径与名称歧义、资源查找、固定字节摘要、输入顺序无关的资源身份，以及资源准备操作的隔离与失败回滚。
- [模拟接口](../../ballance-core/tests/simulation.rs)：以该文件构造最小资源包，测试逐帧与批量输入、可变及零时长输入、回调顺序和批量提前停止。
- [运行时调度](../../virtools-runtime/tests/session.rs)与[行为执行](../../ballance-tas/tests/behavior.rs)：读取样本后，在内存中构造测试专用对象与行为图，检查调度及输入行为。
- [回放](../../ballance-tas/tests/playback.rs)与[播放器](../../ballance-tas/src/player.rs)：以最小资源包检查播放节奏、输入时间、暂停、单步、跳转和手动输入采样。
- GUI 单元测试：以样本作为场景基础，在内存中补充所需数据，检查渲染资源复用、粒子显示、音频队列、帧率统计和卡顿记录。

样本自身提供固定的容器与行为图输入；各测试所需的物体、几何、音频和额外脚本由测试代码构造。

## 运行相关测试

在仓库根目录执行：

```sh
cargo test -p virtools-runtime --test assets --offline
cargo test -p ballance-core --features virtools --test resources --test simulation --offline
cargo test -p ballance-tas --features virtools --test playback pacing_preserves_every_observation_and_original_variable_dt --offline
```
