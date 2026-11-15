# 自由运动数值对照

`free-flight.json` 来自独立编译执行的 [doyaGu/ivp](https://github.com/doyaGu/ivp/tree/c13d9697c7d7b7800c3c1e9bcb7057d2e53c8bd2)，提交固定为 `c13d9697c7d7b7800c3c1e9bcb7057d2e53c8bd2`。启用 `IVP_ENABLE_X87_EMULATION=1`，PC64、最近偶数舍入。本次在 macOS arm64 上用 Apple Clang 17、`-O1 -fno-strict-aliasing -ffp-contract=off` 编译上游源文件与 `reference.cpp`，没有修改 IVP 源码。

参考程序调用 IVP 自身的球体创建、重力控制器、事件循环和状态读取接口。宿主平滑毫秒和换算秒数的计算依据 [CKIpionManager::SetDeltaTime](https://github.com/doyaGu/physics_RT/blob/81fe77d86609e7436424642c838e81ec6b58e5f4/CKIpionManager.cpp)。数据不是由待测 Rust 后端生成的。

| 场景 | 输入帧数 | 内容 |
| --- | ---: | --- |
| cold264 | 264 | 264 FPS，初始平滑缓存为零 |
| warm132 | 132 | 132 FPS，缓存预设为该帧时长 |
| variable | 160 | 可变 dt、三轴重力和非零初速度 |
| psi-boundary | 96 | 目标时刻恰好落在 PSI 事件上，检查严格比较 |
| tiny-delta | 16 | 零值和极小 dt，检查物理时间阈值 |

每帧保存推进前后的 f32 球位、速度位模式，以及物理时钟、PSI 时刻和次数、平滑缓存、物理秒数。Rust 测试在两个采样阶段核对全部 668 帧。

需要重新采集时，可使用本目录的 CMake 工程（需安装 CMake 和 C++ 编译器），将 `IVP_ROOT` 指向上述固定提交：

```bash
cmake -S fixtures/physics -B local/physics-reference \
  -DIVP_ROOT=/absolute/path/to/ivp -DCMAKE_BUILD_TYPE=Release
cmake --build local/physics-reference --parallel
local/physics-reference/free-flight-reference > local/free-flight.json
```

该生成程序使用 POSIX 标准输出重定向，将 IVP 的统计日志与 JSON 分开，适用于 macOS/Linux。普通 Rust 测试只读取保存的数据，不要求 CMake、C++、Wine 或游戏安装。

这些是重建 IVP 的物理子集对照，尚不是原游戏轨迹、原版关卡或 TAS 通关验证。
