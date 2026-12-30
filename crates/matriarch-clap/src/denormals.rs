// SPDX-License-Identifier: AGPL-3.0-or-later
//! Denormals flushed to zero while a block runs (a decaying tail otherwise slows to a crawl on x86).

pub struct Ftz(#[allow(dead_code)] usize);

#[cfg(target_arch = "aarch64")]
impl Ftz {
    pub fn new() -> Ftz {
        let was: usize;
        // SAFETY: reads and writes the FPCR, setting FZ (bit 24); restored on drop.
        unsafe {
            core::arch::asm!("mrs {}, fpcr", out(reg) was);
            core::arch::asm!("msr fpcr, {}", in(reg) was | 1 << 24);
        }
        Ftz(was)
    }
}
#[cfg(target_arch = "aarch64")]
impl Drop for Ftz {
    fn drop(&mut self) {
        // SAFETY: as new.
        unsafe { core::arch::asm!("msr fpcr, {}", in(reg) self.0) };
    }
}

#[cfg(target_arch = "x86_64")]
impl Ftz {
    pub fn new() -> Ftz {
        let mut was: u32 = 0;
        // SAFETY: reads and writes the MXCSR, setting FTZ (bit 15) and DAZ (bit 6); restored on drop.
        unsafe {
            core::arch::asm!("stmxcsr [{}]", in(reg) &mut was);
            let set = was | 0x8040;
            core::arch::asm!("ldmxcsr [{}]", in(reg) &set);
        }
        Ftz(was as usize)
    }
}
#[cfg(target_arch = "x86_64")]
impl Drop for Ftz {
    fn drop(&mut self) {
        let was = self.0 as u32;
        // SAFETY: as new.
        unsafe { core::arch::asm!("ldmxcsr [{}]", in(reg) &was) };
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
impl Ftz {
    pub fn new() -> Ftz {
        Ftz(0)
    }
}
