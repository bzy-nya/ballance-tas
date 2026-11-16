# Ballance 资源

包含 Level 1～13、配套 PH 模型和共享脚本，以及本机 Wine 安装中的全部纹理、音效、音乐和其他内容素材，共 426 份文件、152,479,076 字节（约 145.4 MiB）。

| 路径 | 内容 | 文件数 |
| --- | --- | ---: |
| `3D Entities/`、`base.cmo` | 关卡、模型、脚本 | 52 |
| `Textures/` | 184 BMP、16 TGA、1 AVI；含 `sky/` 和 `sky_low/` | 201 |
| `Sounds/` | 原音质音效和音乐 WAV | 62 |
| `Sounds_low/` | 低音质音效和音乐 WAV | 62 |
| `Text/` | 教程文字 | 5 |
| `help/` | 多语言帮助与配图 | 42 |
| `Bin/splash.bmp`、`Database.tdb` | 启动画面、安装中的数据库快照 | 2 |

从 `~/.wine/drive_c/Program Files (x86)/Ballance` 保留原始路径、文件名和字节，不转码。收录范围为该安装的内容文件；引擎程序/DLL、引擎配置、运行日志和 `_marker_` 安装标记未纳入。

资源以本机安装为基础，已合入 [Cyparade 第 13 关 SuDu 扩展包](https://www.old-games.ru/game/download/5785.html)：新增 `Level_13.NMO`，并覆盖 `Gameplay.nmo`、`Levelinit.nmo`、`Menu.nmo`、`MenuLevel.nmo`、`PH/PE_Balloon.nmo`、`Sound.nmo`。`source.json` 的 `records` 保存全部文件的大小、SHA-256、来源和 `kind` 分类；`scene` 表示 NMO/CMO。清单还保留被补丁覆盖文件的原始校验记录。
