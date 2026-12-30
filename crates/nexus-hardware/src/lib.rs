//! Hardware detection. Anything that cannot be detected is reported as unknown
//! rather than guessed.
#![forbid(unsafe_code)]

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
