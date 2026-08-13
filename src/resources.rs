use std::num::NonZeroUsize;

const DEFAULT_RESERVED_CORES: usize = 2;

#[derive(Debug, Clone, Copy)]
pub struct CpuPlan {
    pub total_cores: usize,
    pub reserved_cores: usize,
    pub active_budget: usize,
    pub extractor_threads: usize,
    pub index_writer_threads: usize,
    /// extractous subprocess pool size: min(extractor_threads / 2, 4)
    /// Multiple independent subprocesses -> parallel PDF/doc/ppt extraction,
    /// breaking the single-pipe serial bottleneck.
    pub helper_pool_size: usize,
}

pub fn cpu_plan() -> CpuPlan {
    let total_cores = std::thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(4);
    let reserved_cores = env_usize("EVERYDOC_RESERVED_CORES")
        .unwrap_or(DEFAULT_RESERVED_CORES)
        .min(total_cores.saturating_sub(1));
    let active_budget = total_cores.saturating_sub(reserved_cores).max(1);

    let default_index_threads = if active_budget >= 8 { 2 } else { 1 };
    let index_writer_threads = env_usize("EVERYDOC_INDEX_THREADS")
        .unwrap_or(default_index_threads)
        .clamp(1, active_budget);

    // Leave one budget slot for Tantivy merge/background work. This keeps the
    // whole indexing pipeline close to the target budget, not just rayon.
    let extractor_threads = env_usize("EVERYDOC_EXTRACTOR_THREADS").unwrap_or_else(|| {
        active_budget
            .saturating_sub(index_writer_threads)
            .saturating_sub(1)
            .max(1)
    });

    let helper_pool_size = env_usize("EVERYDOC_HELPER_POOL_SIZE").unwrap_or_else(|| {
        // Each helper subprocess holds ~1.5–2 GB (Tika/GraalVM + tesseract data),
        // so the default pool size must be capped by physical RAM — a CPU-only
        // formula would spawn 4 helpers (≈7 GB) on big machines and balloon
        // memory the moment PDF/doc/ppt extraction kicks in.
        //   <8 GB  RAM → 1 helper
        //   8–16 GB    → 2 helpers
        //   ≥16 GB     → min(4, extractor_threads/2)
        let mem_cap = match physical_memory_gb() {
            m if m < 8 => 1,
            m if m < 16 => 2,
            _ => 4,
        };
        (extractor_threads / 2).clamp(1, mem_cap)
    });

    CpuPlan {
        total_cores,
        reserved_cores,
        active_budget,
        extractor_threads: extractor_threads.max(1),
        index_writer_threads,
        helper_pool_size,
    }
}

fn env_usize(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&value| value > 0)
}

/// Total physical RAM in GiB (for sizing the extractous subprocess pool).
#[cfg(windows)]
fn physical_memory_gb() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{
        GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        status.ullTotalPhys / (1024 * 1024 * 1024)
    } else {
        16
    }
}

#[cfg(not(windows))]
fn physical_memory_gb() -> u64 {
    16
}

#[cfg(windows)]
pub struct BackgroundPriorityGuard {
    previous_priority: u32,
}

#[cfg(windows)]
impl BackgroundPriorityGuard {
    pub fn enter() -> Self {
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetPriorityClass, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
        };

        unsafe {
            let process = GetCurrentProcess();
            let previous_priority = GetPriorityClass(process);
            let _ = SetPriorityClass(process, BELOW_NORMAL_PRIORITY_CLASS);

            Self { previous_priority }
        }
    }
}

#[cfg(windows)]
impl Drop for BackgroundPriorityGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetPriorityClass};

        unsafe {
            let process = GetCurrentProcess();
            if self.previous_priority != 0 {
                let _ = SetPriorityClass(process, self.previous_priority);
            }
        }
    }
}

#[cfg(windows)]
pub fn lower_current_thread_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };

    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(windows))]
pub struct BackgroundPriorityGuard;

#[cfg(not(windows))]
impl BackgroundPriorityGuard {
    pub fn enter() -> Self {
        Self
    }
}

#[cfg(not(windows))]
pub fn lower_current_thread_priority() {}
