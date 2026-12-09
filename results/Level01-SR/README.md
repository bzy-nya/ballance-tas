# Level_01 · SR01

固定 264 FPS 回放，终点按首次收到 `OnLevelFinish` 的输入记录（输入从 0 编号），计时取 BML+ 0.3.4 的 SR 计时器在 `OnCounterInactive` 停表后的读数。[种子录像](../../fixtures/tas/SR01_e51759cef1e6.tas) · [SR01 录像](SR01.tas)

| 项目 | 种子（`SR01_e51759cef1e6`） | 搜索结果（`SR01.tas`） | 提前 |
| --- | ---: | ---: | ---: |
| 终点输入 | 20586 | 20575 | 11 帧 |
| SR 停表计时（秒） | 74.457305 | 74.415625 | 0.041680 |

在仓库根目录复核：

```sh
cargo build --offline --release -p ballance-tas --example search_replay
target/release/examples/search_replay rules <<'MOVIES'
{"movie":"fixtures/tas/SR01_e51759cef1e6.tas"}
{"movie":"results/Level01-SR/SR01.tas"}
MOVIES
```
