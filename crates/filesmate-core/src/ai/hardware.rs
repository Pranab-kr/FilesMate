use serde::Serialize;
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareProfile {
    cpu_cores: usize,
    pub total_ram_mb: u64,
    gpu_backend: &'static str,
    recommended_tier: u8,
}
pub fn profile() -> HardwareProfile {
    #[cfg(windows)]
    let bytes = unsafe {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut info: MEMORYSTATUSEX = std::mem::zeroed();
        info.dwLength = std::mem::size_of_val(&info) as u32;
        GlobalMemoryStatusEx(&mut info);
        info.ullTotalPhys
    };
    #[cfg(not(windows))]
    let bytes = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("MemTotal:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
        })
        .unwrap_or(0)
        * 1024;
    let total_ram_mb = bytes / 1024 / 1024;
    HardwareProfile {
        cpu_cores: num_cpus::get_physical(),
        total_ram_mb,
        gpu_backend: "None",
        recommended_tier: if total_ram_mb >= 12000 { 2 } else { 1 },
    }
}
