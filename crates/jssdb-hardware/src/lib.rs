//! Hardware detection. Anything that cannot be detected is reported as unknown
//! rather than guessed.
#![deny(unsafe_code)]

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cache {
    pub level: u8,
    pub kind: &'static str,
    pub bytes: usize,
}

#[derive(Clone, Debug)]
pub struct HardwareProfile {
    pub architecture: &'static str,
    pub os: &'static str,
    pub cpu_name: Option<String>,
    pub logical_cores: usize,
    pub simd_extensions: Vec<&'static str>,
    /// Caches seen by the core that ran detection. Hybrid CPUs differ per core.
    pub caches: Vec<Cache>,
    /// Devices listed by `vulkaninfo`; `None` if that tool is unavailable.
    pub gpu_devices: Option<Vec<String>>,
}

/// CPU detection only; cheap enough to run at startup.
pub fn detect_cpu() -> HardwareProfile {
    let (cpu_name, simd_extensions, caches) = cpu();
    HardwareProfile {
        architecture: std::env::consts::ARCH,
        os: std::env::consts::OS,
        cpu_name,
        logical_cores: std::thread::available_parallelism().map_or(1, usize::from),
        simd_extensions,
        caches,
        gpu_devices: None,
    }
}

/// Bytes of memory that this process can use at most: those of the machine, or of its container on Linux.
pub fn memory() -> Option<u64> {
    total_memory().filter(|b| *b > 0)
}

#[cfg(target_os = "linux")]
fn total_memory() -> Option<u64> {
    let read = |path: &str| std::fs::read_to_string(path).ok();
    let info = read("/proc/meminfo")?;
    let line = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let machine = line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024;
    // Every group that this process is in can have a limit, such as one of systemd in a container. Without one, the
    // first kind of file says "max" and the second a very large number.
    let groups = read("/proc/self/cgroup").unwrap_or_default();
    let mine = groups.lines().filter_map(|l| {
        let (kinds, path) = l.split_once(':')?.1.split_once(':')?;
        let (root, file) = match kinds {
            "" => ("/sys/fs/cgroup", "memory.max"),
            k if k.split(',').any(|k| k == "memory") => ("/sys/fs/cgroup/memory", "memory.limit_in_bytes"),
            _ => return None,
        };
        Some(std::path::Path::new(path).ancestors().map(move |a| format!("{root}{}/{file}", a.display())).collect::<Vec<_>>())
    });
    let roots = ["/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"].map(String::from);
    let limits = mine.flatten().chain(roots).filter_map(|p| read(&p)?.trim().parse::<u64>().ok());
    Some(limits.fold(machine, u64::min))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn total_memory() -> Option<u64> {
    /// `MEMORYSTATUSEX`
    #[repr(C)]
    #[derive(Default)]
    struct Status {
        length: u32,
        load: u32,
        /// Total and available bytes: physical, page file, virtual; then the extended available ones.
        bytes: [u64; 7],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut Status) -> i32;
    }
    let mut status = Status { length: size_of::<Status>() as u32, ..Status::default() };
    // SAFETY: the structure has the layout that the function expects, and says how long it is.
    let done = unsafe { GlobalMemoryStatusEx(&mut status) };
    (done != 0).then_some(status.bytes[0])
}

#[cfg(not(any(target_os = "linux", windows)))]
fn total_memory() -> Option<u64> {
    None
}

/// Let large pieces of memory go back to the system as soon as they are freed. By itself the allocator of Linux stops
/// doing that after the first ones, and keeps them in the middle of others, for each thread. For programs that run on
/// and on, at their start; see also `give_back_memory`. Other allocators do not need this.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn return_large_memory() {
    const M_MMAP_THRESHOLD: i32 = -3;
    unsafe extern "C" {
        fn mallopt(what: i32, value: i32) -> i32;
    }
    // SAFETY: the function is part of glibc and has this signature. It locks what it changes.
    unsafe { mallopt(M_MMAP_THRESHOLD, 1 << 20) };
}

/// Give all memory that this process has freed back to the system, also small pieces. A server that loads again and
/// again would use several times what it needs otherwise. Takes about 10 ms, in which other threads may wait.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn give_back_memory() {
    unsafe extern "C" {
        fn malloc_trim(keep: usize) -> i32;
    }
    // SAFETY: the function is part of glibc and has this signature. Any thread may call it at any time.
    unsafe { malloc_trim(0) };
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn return_large_memory() {}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn give_back_memory() {}

/// CPU plus GPU detection. Starts a subprocess, so it is not for hot paths.
pub fn detect() -> HardwareProfile {
    let out = std::process::Command::new("vulkaninfo").arg("--summary").output().ok();
    let gpu_devices = out.filter(|o| o.status.success()).map(|o| {
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| l.trim().strip_prefix("deviceName")?.split_once('='))
            .map(|(_, name)| name.trim().to_string())
            .collect()
    });
    HardwareProfile { gpu_devices, ..detect_cpu() }
}

#[cfg(not(target_arch = "x86_64"))]
fn cpu() -> (Option<String>, Vec<&'static str>, Vec<Cache>) {
    (None, vec![], vec![])
}

#[cfg(target_arch = "x86_64")]
fn cpu() -> (Option<String>, Vec<&'static str>, Vec<Cache>) {
    use std::arch::x86_64::{__cpuid, __cpuid_count};
    let mut simd = Vec::new();
    macro_rules! probe {
        ($($f:tt),*) => { $(if std::is_x86_feature_detected!($f) { simd.push($f) })* };
    }
    probe!("sse4.2", "popcnt", "avx", "avx2", "bmi1", "bmi2", "fma", "avx512f");

    let name = (__cpuid(0x8000_0000).eax >= 0x8000_0004).then(|| {
        let mut b = Vec::new();
        for leaf in 0x8000_0002..=0x8000_0004u32 {
            let r = __cpuid(leaf);
            [r.eax, r.ebx, r.ecx, r.edx].iter().for_each(|x| b.extend(x.to_le_bytes()));
        }
        String::from_utf8_lossy(&b).trim_matches(['\0', ' ']).to_string()
    });

    let mut caches = Vec::new();
    // Leaf 4 is Intel's deterministic cache leaf; AMD reports it differently.
    if __cpuid(0).ebx == u32::from_le_bytes(*b"Genu") {
        for i in 0..16 {
            let r = __cpuid_count(4, i);
            let kind = match r.eax & 31 {
                1 => "data",
                2 => "instruction",
                3 => "unified",
                _ => break,
            };
            let field = |shift: u32, bits: u32| (r.ebx >> shift & ((1 << bits) - 1)) as usize + 1;
            let bytes = field(22, 10) * field(12, 10) * field(0, 12) * (r.ecx as usize + 1);
            caches.push(Cache { level: (r.eax >> 5 & 7) as u8, kind, bytes });
        }
    }
    (name, simd, caches)
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(any(target_os = "linux", windows))]
    fn memory_is_plausible() {
        let bytes = super::memory().unwrap();
        assert!((1 << 26..1 << 50).contains(&bytes), "{bytes}");
    }

    #[test]
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn freed_memory_goes_back() {
        let held = || {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:")).unwrap();
            line.trim().strip_suffix("kB").unwrap().trim().parse::<usize>().unwrap() / 1024
        };
        // 200 MB in pieces of 100 kB, of which every hundredth stays, so that the others cannot simply be cut off.
        let mut all: Vec<_> = (0..2000).map(|_| Some(vec![1u8; 100_000])).collect();
        all.iter_mut().enumerate().filter(|(i, _)| i % 100 != 99).for_each(|(_, v)| *v = None);
        let before = held();
        super::give_back_memory();
        assert!(before > 150 && held() < before - 100, "{before} MB before, {} MB after", held());
        assert_eq!(all.iter().flatten().count(), 20);
    }
}
