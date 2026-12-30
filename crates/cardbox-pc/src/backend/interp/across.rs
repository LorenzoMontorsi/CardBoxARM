//! Atomic instructions on operands across 16 bytes, which ARM cannot do in
//! one go. Windows of 32 bits has the heads of some lists there.
//!
//! The two parts change one after the other, each only if it is still what
//! it was. Who changes the whole operand waits for its turn; who changes a
//! piece of it that is not across does not, and is noticed.

use super::twobyte::exchange_16;
use std::sync::atomic::{AtomicU32, Ordering};

/// Those who want the operands of a drawer, in the order they came.
#[repr(align(128))]
struct Drawer {
    next: AtomicU32,
    serving: AtomicU32,
}

static DRAWERS: [Drawer; 64] = [const {
    Drawer {
        next: AtomicU32::new(0),
        serving: AtomicU32::new(0),
    }
}; 64];

struct Turn(&'static Drawer, u32);

impl Turn {
    /// Waits for the turn on the operand that goes on at `high`. Operands of
    /// up to 8 bytes that share some byte go on at the same address.
    fn wait(high: *mut u8) -> Self {
        let i = high as usize >> 4;
        let drawer = &DRAWERS[(i ^ i >> 6) % DRAWERS.len()];
        let number = drawer.next.fetch_add(1, Ordering::AcqRel);
        let mut spins = 0u32;
        while drawer.serving.load(Ordering::Acquire) != number {
            spins += 1;
            if spins.is_multiple_of(256) {
                // Who has the turn may not be running.
                std::thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
        Turn(drawer, number)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.0
            .serving
            .store(self.1.wrapping_add(1), Ordering::Release);
    }
}

/// Atomic compare and exchange of `n` bytes, up to 8, across 16: returns
/// what was there.
///
/// # Safety
/// `p` points to `n` writable bytes that go on in the next 16.
#[cold]
pub(super) unsafe fn compare_exchange_across(p: *mut u8, n: u32, old: u64, new: u64) -> u64 {
    let offset = p as usize & 15;
    // SAFETY: the operand is in both blocks, so in the same page or in
    // memory of the guest that follows it.
    let (low, high) = unsafe { (p.sub(offset), p.sub(offset).add(16)) };
    let up = 8 * offset as u32;
    let in_low = 8 * (16 - offset as u32);
    let low_mask = u128::MAX << up;
    let high_mask = (1u128 << (8 * n - in_low)) - 1;
    let whole = u64::MAX >> (64 - 8 * n);
    let split = |v: u64| {
        let v = (v & whole) as u128;
        (v << up, v >> in_low)
    };
    let (old_parts, new_parts) = (split(old), split(new));
    // It may be torn: the exchange that follows tells.
    let read = |p: *mut u8| unsafe { (p as *const u128).read_volatile() };
    let _turn = Turn::wait(high);
    'again: loop {
        let (h, l) = (read(high), read(low));
        let now = (l >> up | (h & high_mask) << in_low) as u64;
        if now != old & whole {
            std::sync::atomic::fence(Ordering::SeqCst);
            return now;
        }
        // SAFETY: aligned blocks of memory of the guest.
        if unsafe { exchange_16(high, h, h & !high_mask | new_parts.1) } != h {
            continue;
        }
        loop {
            let l = read(low);
            if l & low_mask != old_parts.0 {
                // Somebody wrote the other part: this one goes back, unless
                // it was written too.
                loop {
                    let h = read(high);
                    if h & high_mask != new_parts.1
                        // SAFETY: as above.
                        || unsafe { exchange_16(high, h, h & !high_mask | old_parts.1) } == h
                    {
                        continue 'again;
                    }
                }
            }
            // SAFETY: as above.
            if unsafe { exchange_16(low, l, l & !low_mask | new_parts.0) } == l {
                return old & whole;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(align(16))]
    struct Memory([u8; 48]);

    /// Each size at each place, alone: only its bytes change.
    #[test]
    fn every_size_and_place() {
        for n in [2u32, 4, 8] {
            for at in 17 - n as usize..16 {
                let mut m = Memory(std::array::from_fn(|i| i as u8));
                let mut want = m.0;
                let mut b = [0; 8];
                b[..n as usize].copy_from_slice(&m.0[at..at + n as usize]);
                let old = u64::from_le_bytes(b);
                let new = 0xF1E2_D3C4_B5A6_9788;
                let p = unsafe { m.0.as_mut_ptr().add(at) };
                let whole = u64::MAX >> (64 - 8 * n);
                let wrong = unsafe { compare_exchange_across(p, n, old ^ 1, new) };
                assert_eq!((wrong, m.0), (old, want), "{n} at {at}");
                let was = unsafe { compare_exchange_across(p, n, old | !whole, new) };
                want[at..at + n as usize].copy_from_slice(&new.to_le_bytes()[..n as usize]);
                assert_eq!((was, m.0), (old, want), "{n} at {at}");
            }
        }
    }
}
