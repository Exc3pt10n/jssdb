# Hardware

`jssdb hardware` prints the detected profile. On the development machine:

| | |
|---|---|
| CPU | Intel Core i7-13700KF, 16 cores (8 performance, 8 efficiency), 24 threads |
| SIMD | up to AVX2 and FMA; no AVX-512 |
| Caches | 48 KiB L1d and 2 MiB L2 per performance core, 30 MiB shared L3 |
| Memory | 32 GB DDR5-5600 |
| GPU | AMD Radeon RX 7900 XTX, Vulkan 1.4, driver 26.12.1 |
| System | Windows 11, Rust 1.101.0, MSVC 14.52 linker |

Memory, core types and driver were read with Windows tools, not by JSSDB. Physical core
count, NUMA layout and memory bandwidth are not detected.

**CPU backends**: AVX2 or portable, chosen at runtime. Other architectures use the
portable code, but only x86-64 has been compiled and tested.

**JIT**: [Cranelift](jit.md), run only on x86-64 so far, on Windows and Linux.

**GPU**: [optional](gpu.md), Vulkan compute through `wgpu`, which brings its own shader compiler.
Without a suitable device everything runs on the CPU.

**Thread placement**: threads are not pinned. Windows sometimes kept all of them on efficiency
cores, which made a run 2.3 times slower. The machine has one socket, so NUMA placement could
not be tested and is not implemented.
