# Hardware

`nexus hardware` prints the detected profile. On the development machine:

| | |
|---|---|
| CPU | Intel Core i7-13700KF, 16 cores (8 performance, 8 efficiency), 24 threads |
| SIMD | up to AVX2 and FMA; no AVX-512 |
| Caches | 48 KiB L1d and 2 MiB L2 per performance core, 30 MiB shared L3 |
| Memory | 32 GB DDR5-5600 |
| GPU | AMD Radeon RX 7900 XTX, Vulkan 1.4, driver 26.12.1 |
| System | Windows 11, Rust 1.101.0, MSVC 14.52 linker |

Memory, core types and driver were read with Windows tools, not by NEXUS. Physical core
count, NUMA layout and memory bandwidth are not detected.

**CPU backends**: AVX2 or portable, chosen at runtime. Other architectures use the
portable code, but only x86-64 has been compiled and tested.

**GPU**: detected through `vulkaninfo`, never used. Vulkan Compute is the leading
candidate, because a working driver is present while no HIP or ROCm tools were found. No
shader compiler is installed.
