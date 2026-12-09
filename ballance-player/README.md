# Ballance Player

Ballance Player 是独立的桌面播放器。它管理游戏循环、菜单、设置和语言资源，通过 `ballance-client` 提供窗口、设备输入、音频和场景渲染。两种构建都使用 Rust 物理后端。macOS 默认使用 Metal，其他平台默认使用 Vulkan。 [Ballance Client](../ballance-client/README.md)

## 启动

在工作区根目录运行以下命令。默认构建使用纯 Rust `ballance-runtime` 与预编译关卡包（不依赖 `virtools-runtime`）。

```sh
cargo run -p ballance-player --release --offline
```

打开菜单后，选择 **开始** 进入选关，默认用方向键控制球。播放器依次查找可执行文件旁、当前工作目录和工作区中的 `assets`。资源加载失败时，可以在窗口里重新选择资产目录。

开场、主菜单和选关界面由独立的 `assets/player/Menu.scene.json.gz` 加载。压缩 JSON 保存原版布局和显示数据，菜单清单将原版对象绑定到桌面状态机，中文菜单/教程与 CJK 字体存放在 `assets/player/player_locales/`。原生播放器的全部设置保存在用户配置目录的 `settings.json`，各关卡高分以纯文本保存在同目录的 `highscores.txt`，不再读写 `Database.tdb`。 [菜单清单](../assets/player/menu.json)

菜单可以在没有关卡包时启动。确认选关后，播放器在后台加载 `runtime/Level_XX.pack` 和同目录的 `shared.pack`；贴图、音乐、音效与教程优先直接从 `runtime/resource.pack`（PNG + Ogg Vorbis）按需读取，无需散落的原版目录。仓库附带全部 13 关，它们共用这一份资源。 [原生关卡资产](../assets/runtime/README.md)

## 使用原版 Virtools 行为图

如需直接解释执行原版 NMO/CMO 行为图，可通过 `virtools` feature 切换：

```sh
cargo run -p ballance-player --release --offline --features virtools
```

## 重新生成菜单包

可用离线转换工具从原版资产重新生成菜单包。

```sh
cargo run --offline --release -p ballance-transfer -- assets --menu > assets/player/Menu.scene.json.gz.tmp &&
  mv assets/player/Menu.scene.json.gz.tmp assets/player/Menu.scene.json.gz
```
