use beamhop::cli;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Huge pages make every small allocation cost up to 2 MiB of memory. This has to happen before the allocator's first
/// use, which is before `main`.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static NO_HUGE_PAGES: extern "C" fn() = {
    extern "C" fn off() {
        // SAFETY: only sets a flag of this process
        unsafe { libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0) };
    }
    off
};

fn main() -> std::process::ExitCode {
    cli::main()
}
