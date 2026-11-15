# Ballance TAS 工具调研

调研日期：2026-11-15。以下是公开仓库和项目说明核查，不代表已在本机编译或实测，也不保证覆盖全部社区私有工具。默认研究对象为原版 Ballance。

## 工具与用途

| 工具 | 已核实的定位 | 对本项目的价值与限制 |
| --- | --- | --- |
| [doyaGu/BallanceTAS](https://github.com/doyaGu/BallanceTAS) | 基于 BML+ 的 TAS 框架；132Hz 输入、Lua 脚本、录制转脚本、状态查询、调试、逐帧轨迹验证 | 优先评估的脚本执行后端。README 要求 Windows 10+、BML+ 0.3.13、C++20；没有强制保证 IVP 物理确定性 |
| [Gamepiaynmo/BML-Mods 的 TASSupport](https://github.com/Gamepiaynmo/BML-Mods/tree/master/TASSupport) | 旧版 BML 工具链中的 TAS 插件，源码目录可确认 | 用于理解旧录像和历史工作流；具体文件格式、回放语义及现代 BML+ 兼容性需要继续读源码验证 |
| [yyc12345/BallanceTasToolbox](https://github.com/yyc12345/BallanceTasToolbox) | 仓库索引描述为 C# 编写的 Ballance TAS 文件编辑器 | 可作为旧 TAS 编辑入口；本轮仓库正文抓取失败，尚未核实格式版本、操作功能及运行要求，不推定其兼容 Lua 项目 |
| [hzyhhzy/BallanceContactStabilizer](https://github.com/hzyhhzy/BallanceContactStabilizer) | BMLPlus 接触顺序稳定插件，将一处对象指针比较替换为 CK_ID 比较 | 值得用于跨进程回放实验；仅针对指定 physics_RT.dll，不能视为全局确定性保证，也尚未确认与本项目所选 BML+ ABI 兼容 |
| [doyaGu/Ballanced](https://github.com/doyaGu/Ballanced) | 从源码重建 Ballance 运行时，包含 Player、引擎和模块；支持 Windows/Linux/macOS | 后续研究物理、批量运行和原生 macOS 后端的候选基础；并非现成 TAS 编辑器，与原版及 TAS 插件的行为兼容性须单独验证 |

基础依赖：[BallanceModLoader](https://github.com/Gamepiaynmo/BallanceModLoader) 是旧版模组加载器；BML 与 BML+ 的版本及插件 ABI 不能直接混用。

## 其他原版 TAS 记录来源

本轮只查找原版关卡输入记录，自制地图和特殊玩法不收录。尚未取得可新增的 `.tas` 文件，验证集仍为 35 份。

| 来源 | 查到的内容 | 核查结果 |
| --- | --- | --- |
| [Gamepiaynmo 的 TAS 首发帖](https://tiebac.baidu.com/p/7288036786?fr=good) | 原帖说明 `TAS_Records.zip` 包含作者录制的原版 1–3 关 TAS 与影子球录像；[百度盘分享](https://pan.baidu.com/s/1NknemKAUmKElAj3vLDTjOQ)，提取码 `s7kf` | 已用公开提取码解锁并进入 `Ballance Mod Loader` 文件夹，当前仅列出 `BML-0.3.40.zip` 与 `BML-0.3.40-dev.zip`，没有 `TAS_Records.zip`。GitHub 的 BML 发布附件中也未找到该录像包 |
| [Ballance 吧英雄榜](https://ballance.jxpxxzj.cn/wiki/Ballance%E5%90%A7%E8%8B%B1%E9%9B%84%E6%A6%9C#TAS纪录) | 原作者、成绩、FPS 与 Bilibili 视频链接 | 本次读取的榜单列出 13 项 TAS-HS、12 项 TAS-SR；SR13 暂无成绩。现有清单的原始文件名已覆盖这 25 项成绩，仅说明成绩索引覆盖，不证明文件相同。后续逐项检查的视频简介与评论中，找到 SR03、SR05 的作者网盘入口，见下表 |
| [社区新版资源站的公开 TAS 搜索](https://dl.bcrc.site/packages?q=TAS&limit=100) | 返回 8 项：5 个 Mod、3 张地图 | 没有原版关卡 TAS 录像条目；旧资源中心的公开技术/竞速及工具/补丁目录也未找到 TAS 录像包 |
| [doyaGu/BallanceTAS 的 corpus.json](https://github.com/doyaGu/BallanceTAS/blob/4bc2b5e023827f3ae35ffa2162ac7820606f7c8c/tools/physics-verification/corpus.json) | 35 份原版 TAS 的来源清单 | 同样指向 `misiroqwq/ballance_misc` 的相同固定提交，不是独立来源 |
| [dn0pf902/Scripts-based-on-BallanceTAS](https://github.com/dn0pf902/Scripts-based-on-BallanceTAS) | 随机按键辅助函数及 `8_4tuiyi` 地图脚本 | 属于改图脚本，不收录 |
| [yyc12345/BallanceTasToolbox](https://github.com/yyc12345/BallanceTasToolbox) | TAS 编辑器源码 | 仓库文件树没有 `.tas` 记录，不能作为新增录像来源 |

### 历史榜首与旧输入文件

25 项仅是本次英雄榜快照中的榜首数量，不能据此判断历史记录是否齐全。现有 35 份输入含有 10 份非当前榜首版本，部分已被超越的成绩仍可从同一公开合集下载：

| 类别 | 旧成绩 | 原作者署名 | 输入文件直链 |
| --- | --- | --- | --- |
| HS01 | 4736 | onlyforyou | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/HS01_4736_1.32.258_240_onlyforyou.tas) |
| HS01 | 4738 | onlyforyou | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/HS01_4738_1.31.317_240_onlyforyou.tas) |
| HS02 | 5874 | onlyforyou | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/HS02_5874_2.02.751_240_onlyforyou.tas) |
| SR01 | 1:16.726 | Gamepiaynmo | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/SR01_1.16.726_240_Gamepiaynmo.tas) |
| SR01 | 1:15.797 | onlyforyou | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/SR01_1.15.797_240_onlyforyou.tas) |
| SR02 | 1:33.070 | Entity303 | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/SR02_1.33.070_240_Entity303%20.tas) |
| SR03 | 1:46.066 | Entity303 | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/SR03_1.46.066_240_Entity303.tas) |
| SR06 | 1:36.602 | fluoresce | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/SR06_1.36.602_132_fluoresce.tas) |
| SR06 | 1:36.163 | 口语大赛、fluoresce | [下载 .tas](https://raw.githubusercontent.com/misiroqwq/ballance_misc/8e36c8d73099c8eb34977c4b3f06bd068140db46/TAS_Resources/TAS_Files/Official_Levels/SR06_1.36.163_132_%E5%8F%A3%E8%AF%AD%E5%A4%A7%E8%B5%9B_fluoresce.tas) |

以上 9 条直链均已于 2026-11-15 重新下载成功，文件 SHA-256 与现有验证集对应项一致。链接固定到合集提交 `8e36c8d73099c8eb34977c4b3f06bd068140db46`，无需网盘提取码。它们是已有文件的可用下载入口，本轮没有因此增加重复副本。

文件及下载来源见[验证集表格](../fixtures/tas/README.md)。此外保留的 SR03 1:50.730 属于另一个输入版本，本轮抽样没有在历史榜首表中找到它，不将其算作已经证实的昔日榜首。

本轮通过公开修订 API 读取英雄榜的 500 条修订元数据，再核查带 TAS 更新说明的修订及其父版本，共 57 个快照。按类别、成绩和视频 ID 去重后得到 33 条成绩/视频记录，其成绩均能与现有清单的文件名对应；这些表格行未发现视频以外的外部下载链接。[2021 年历史榜单](https://ballance.jxpxxzj.cn/index.php?title=Ballance%E5%90%A7%E8%8B%B1%E9%9B%84%E6%A6%9C&oldid=7445#TAS纪录)虽有“源文件”列，但所检查的成绩没有填入下载地址。历史榜单可以用于追溯成绩和作者，输入文件仍需从合集、原帖或作者存档获取。成绩对应不证明不同来源的文件字节相同，这次抽样也不涵盖所有未上榜或未公开的输入版本。

同时核查了合集的首次收录快照（`600d23fa`）及后续格式修订快照（`d0ee369c`），其中各 33 份原版 `.tas` 的 Git blob 校验值均与本地已有文件一致，没有恢复出额外输入文件。

### 原作者下载链接的追查

继续检查了上述 33 个视频的公开简介及评论首页，并翻阅其中 8 个历史成绩视频余下的全部主评论分页，共检查 48 个评论分页；评论中仅展示预览的楼中楼回复未全部展开。另核查了[社区 TAS 资源整理帖](https://forum.bcrc.site/d/94)、TAS 教程及部分纪录讨论帖。资源整理帖指向现有 `ballance_misc` 合集；教程使用自制示例图，不纳入本项目。

| 记录或录像包 | 原作者出处 | 公开下载链接与提取码 | 2026-11-15 实测结果 |
| --- | --- | --- | --- |
| 原版 1–3 关早期演示录像 `TAS_Records.zip` | [Gamepiaynmo 的 TAS 首发帖](https://tiebac.baidu.com/p/7288036786?fr=good) | [百度网盘](https://pan.baidu.com/s/1NknemKAUmKElAj3vLDTjOQ)，`s7kf` | 分享及提取码有效，但当前共享文件夹只有两份 BML 安装包，未列出原帖提到的录像包 |
| SR03 1:36.884 | [口语的视频简介](https://www.bilibili.com/video/BV1KRjfzBEsJ) | [百度网盘](https://pan.baidu.com/s/11B_Ccm2XOhC66gzeMWx4iw?pwd=tas3)，`tas3` | 提取码有效，列出 `sr3.tas`（1,012 字节）；请求下载时要求验证码，尚未取得文件 |
| SR05 2:10.850 | [口语的视频作者置顶评论](https://www.bilibili.com/video/BV12X5dzsEsu/#reply261097114192)，评论 ID `261097114192` | [百度网盘](https://pan.baidu.com/s/1QXkeNG2dE938mkzTIcYEaQ?pwd=tas5)，`tas5` | 提取码有效，列出 `sr5.tas`（1,545 字节）；请求下载时要求验证码，尚未取得文件 |

后两项是从作者视频恢复出的下载入口，对应已收录的成绩，并非新发现的历史成绩。网盘显示的文件大小分别与本地对应文件相同，但未完成下载，不能据此认定字节相同。上述历史成绩视频评论检查没有发现额外旧录像的下载链接；早期 1–3 关演示录像包尚未找到仍提供该文件的镜像。

### 扩展检查：发布包与其他仓库

继续扩大检索后，原版常规 HS/SR 的独立输入文件仍为 35 份。此次补充检查的结果如下：

- 实际下载并拆开 [BML 0.3.35](https://github.com/Gamepiaynmo/BallanceModLoader/releases/tag/0.3.35)、[0.3.37](https://github.com/Gamepiaynmo/BallanceModLoader/releases/tag/0.3.37)、[0.3.40](https://github.com/Gamepiaynmo/BallanceModLoader/releases/tag/0.3.40) 的普通发布包。后两版均内含 `ModLoader/TASRecords/SR_01_1.16.726.tas`，与本地 `SR01_59dda22bfd52.tas` 的 SHA-256 完全一致，是可用的原作者来源，没有新增独立输入。可直接下载 [BML-0.3.37.zip](https://github.com/Gamepiaynmo/BallanceModLoader/releases/download/0.3.37/BML-0.3.37.zip) 后提取该文件。
- 三个发布包还带有 6 个 `.rec` 文件，按内容去重为 3 份。结合 [SpiritTrail 源码](https://github.com/Gamepiaynmo/BML-Mods/blob/master/SpiritTrail/SpiritTrail.cpp) 确认，它们保存影子球的位置、旋转和变球等状态，不是键盘输入录像，也未证实可与已有完整 TAS 配对，因此没有加入输入验证集。
- 下载并检查合集的 `Env_A.7z`、`Env_B.7z`、HS09 专用覆盖包，以及发布包和覆盖包中的嵌套 ZIP，没有发现额外 `.tas`。合集目前只有 `main` 分支，分支头仍为固定提交 `8e36c8d73099c8eb34977c4b3f06bd068140db46`，公开 fork 列表为空。
- 检查 [gzz2000/BallanceTAS](https://github.com/gzz2000/BallanceTAS)、[Gamepiaynmo/BML-Mods](https://github.com/Gamepiaynmo/BML-Mods)、[Swung0x48/BallanceRecord](https://github.com/Swung0x48/BallanceRecord)、[BallanceRecordModifier](https://github.com/Swung0x48/BallanceRecordModifier)、[ballance-record](https://github.com/Swung0x48/ballance-record) 的默认分支完整文件树，没有发现额外 TAS 输入录像；工具测试脚本未当作通关记录。

现有公开合集还包含 18 份自制地图或特殊玩法输入，继续按项目要求排除。公开搜索无新增不能证明所有作者和群文件中都没有其他版本；本次确认的是已取得且符合收录范围的文件数量。Bilibili 的扩大搜索接口请求失败，未将其当作“没有更多视频”的证据。

## 最关键的发现

[BallanceTAS README](https://github.com/doyaGu/BallanceTAS) 明确区分帧精确输入与物理确定性，提供 `tas.validation.*` 对比重复运行的球物理轨迹。主动固定时间步和随机数控制层曾因副作用被移除。因此，搜索到更短的输入序列后，仍须用重复回放验证结果。

[ContactStabilizer README](https://github.com/hzyhhzy/BallanceContactStabilizer) 指出，原物理库会用对象内存地址决定一处动态物体接触 A/B 顺序，进程间地址变化可影响求解结果。插件改用稳定的 CK_ID。作者报告四次完整 HS13 回放共 63,278 行轨迹逐行一致（排除墙钟字段）；这属于作者报告的特定实验，尚未在此复现。它支持指定 DLL 哈希，并明确禁止与修改同一位置的 PhysicsDeterminizer v0.2.0 同时使用。

## 建议的实施顺序（本项目方案，尚未实现）

1. 固定基线：记录游戏版本、关卡文件哈希、物理 DLL 哈希、插件版本、输入采样率及 TAS 文件。首次接入时固定依赖提交。
2. 做重复性实验：同一输入从全新进程多次启动，记录位置、速度、球类型、关卡事件和终点帧，报告首次分歧帧。重开关卡与重启进程分别测试。
3. 建立统一运行接口：输入候选序列，输出是否到达目标、帧数、失败原因及轨迹；保留原版 Windows 执行后端，macOS 原生后端单独验证。
4. 建立可复现的完整通关基线，再从短片段开始改变按键持续时间、切换帧及方向组合。优先做局部枚举或坐标搜索，评价实际游戏回放。
5. 保留候选记录与成功率，最终对整段输入从全新进程重放验证。是否能安全使用中间状态恢复，需要验证完整物理和关卡状态的恢复能力；只恢复球位置、速度不够。

优先建议：以 BallanceTAS 作为首个待验证执行后端，本仓库承载实验配置、轨迹分析和优化器。ContactStabilizer 作为独立实验变量评估。若目标为原版 TAS，Ballanced 或其他重制运行时产生的结果需要回到目标原版环境复核。

## 尚待明确的运行条件

- 目标为原版 Windows Ballance，还是 Ballanced 原生 macOS 运行时。
- 已有的游戏目录、TAS 文件、插件及版本。
- 优化目标为最短时间、最高分，还是工具本身的制作效率；前两者的评价函数不同。
- 先优化的关卡，以及是否已有可靠的完整回放。
