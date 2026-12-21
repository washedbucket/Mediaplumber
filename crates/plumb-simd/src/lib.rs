//! Picks the widest instruction set this processor has and runs a kernel compiled for it.
//!
//! The kernel is written once as ordinary loops marked `#[inline(always)]`; [`run`] compiles a copy of it for AVX2
//! and AVX-512 and chooses at run time. On AArch64 the ordinary copy already uses NEON.
//! `MEDIAPLUMBER_SIMD=base|avx2|avx512` caps the choice, for measuring and for reporting a faulty kernel.

/// The instruction sets [`run`] chooses between, narrowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Base,
    Avx2,
    Avx512,
}

/// The level kernels run at here: the processor's best, or less when `MEDIAPLUMBER_SIMD` says so.
pub fn level() -> Level {
    #[cfg(target_arch = "x86_64")]
    {
        static LEVEL: std::sync::OnceLock<Level> = std::sync::OnceLock::new();
        *LEVEL.get_or_init(|| {
            let found = if std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512bw")
                && std::arch::is_x86_feature_detected!("avx512vl")
            {
                Level::Avx512
            } else if std::arch::is_x86_feature_detected!("avx2") {
                Level::Avx2
            } else {
                Level::Base
            };
            match std::env::var("MEDIAPLUMBER_SIMD").as_deref() {
                Ok("base") => Level::Base,
                Ok("avx2") => found.min(Level::Avx2),
                _ => found,
            }
        })
    }
    #[cfg(not(target_arch = "x86_64"))]
    Level::Base
}

/// Runs `kernel` compiled for [`level`].
#[inline]
pub fn run<R>(kernel: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    match level() {
        // SAFETY: `level` found these features.
        Level::Avx512 => return unsafe { avx512(kernel) },
        // SAFETY: `level` found AVX2.
        Level::Avx2 => return unsafe { avx2(kernel) },
        Level::Base => {}
    }
    kernel()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512bw,avx512vl")]
fn avx512<R>(kernel: impl FnOnce() -> R) -> R {
    kernel()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn avx2<R>(kernel: impl FnOnce() -> R) -> R {
    kernel()
}

#[cfg(test)]
mod tests {
    #[test]
    fn runs_the_kernel() {
        let data: Vec<i32> = (0..100).collect();
        assert_eq!(super::run(|| data.iter().sum::<i32>()), 4950);
    }
}
