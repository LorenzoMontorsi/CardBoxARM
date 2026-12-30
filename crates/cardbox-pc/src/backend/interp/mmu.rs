//! Linear memory: segment checks, page walks and the software TLB.

use super::*;

const ENTRIES: usize = 1024;

/// One translated page. `tag` is the linear page with the epoch of the TLB
/// in its low 12 bits; the host address is the linear one plus `add`.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct Entry {
    tag: u64,
    add: u64,
}

/// Translations for reading, writing and executing, each for the kernel
/// and for programs. Only pages of real memory are here: device memory
/// always takes the slow way.
pub(super) struct Tlb {
    read: [Box<[Entry; ENTRIES]>; 2],
    write: [Box<[Entry; ENTRIES]>; 2],
    exec: [Box<[Entry; ENTRIES]>; 2],
    /// For the kernel and for programs.
    epoch: [u64; 2],
    /// Which entries are of pages that are not global, by table (as in
    /// `table`).
    private: [[u64; ENTRIES / 64]; 6],
    /// Regions of 4 MiB (all those with the same low bits of the number)
    /// with some large page, and whether there is one of 1 GiB.
    large: [u64; 16],
    huge: bool,
    /// The last page walked was global.
    walked_global: bool,
}

fn has(bits: &[u64], i: usize) -> bool {
    bits[i / 64] >> (i % 64) & 1 != 0
}

impl Tlb {
    fn table(&mut self, t: usize) -> &mut [Entry; ENTRIES] {
        match t {
            0 | 1 => &mut self.read[t],
            2 | 3 => &mut self.write[t - 2],
            _ => &mut self.exec[t - 4],
        }
    }

    fn put(&mut self, t: usize, i: usize, e: Entry) {
        self.table(t)[i] = e;
        let word = &mut self.private[t][i / 64];
        *word = *word & !(1 << (i % 64)) | (!self.walked_global as u64) << (i % 64);
    }

    /// The same, unless it takes the place of another page: an instruction
    /// may need both.
    fn put_if_free(&mut self, t: usize, i: usize, e: Entry) {
        let old = self.table(t)[i].tag;
        if old & 0xFFF != self.epoch[t & 1] || old == e.tag {
            self.put(t, i, e);
        }
    }

    pub(super) fn epoch(&self) -> [u64; 2] {
        self.epoch
    }

    /// Whether the page of `la` is global, just after it was looked up for
    /// executing.
    pub(super) fn executes_global(&self, la: u64, user: usize) -> bool {
        !has(&self.private[4 + user], index(la))
    }

    /// Forgets all but the global pages of the kernel; false if it had to
    /// forget all.
    fn flush_private(&mut self) -> bool {
        self.epoch[1] += 1;
        if self.epoch[1] == 4096 {
            self.flush();
            return false;
        }
        for t in [0, 2, 4] {
            for w in 0..ENTRIES / 64 {
                let mut bits = std::mem::take(&mut self.private[t][w]);
                while bits != 0 {
                    self.table(t)[w * 64 + bits.trailing_zeros() as usize].tag = 0;
                    bits &= bits - 1;
                }
            }
        }
        true
    }

    /// Forgets one page; false if it may be part of a large one.
    fn forget(&mut self, la: u64) -> bool {
        if self.huge || has(&self.large, (la >> 22) as usize & 1023) {
            return false;
        }
        for t in 0..6 {
            let e = &mut self.table(t)[index(la)];
            if e.tag & !0xFFF == la & !0xFFF {
                e.tag = 0;
            }
        }
        true
    }

    pub(super) fn new() -> Self {
        let t = || {
            [
                Box::new([Entry::default(); ENTRIES]),
                Box::new([Entry::default(); ENTRIES]),
            ]
        };
        Tlb {
            read: t(),
            write: t(),
            exec: t(),
            epoch: [1; 2],
            private: [[0; ENTRIES / 64]; 6],
            large: [0; 16],
            huge: false,
            walked_global: false,
        }
    }

    /// The table for executing.
    pub(super) fn exec_table(&self, user: usize) -> *const Entry {
        self.exec[user].as_ptr()
    }

    /// The tables for reading and writing, and the epoch, for translated
    /// code.
    pub(super) fn tables(&self, user: usize) -> (*const Entry, *const Entry, u64) {
        (
            self.read[user].as_ptr(),
            self.write[user].as_ptr(),
            self.epoch[user],
        )
    }

    /// Writes to the page at host address `page` take the slow way again.
    /// Whether they did not.
    pub(super) fn forbid_writes(&mut self, page: u64) -> bool {
        let mut found = false;
        for e in self.write.iter_mut().flat_map(|t| t.iter_mut()) {
            if (e.tag & !0xFFF).wrapping_add(e.add) == page {
                found |= e.tag & 0xFFF != 0;
                e.tag = 0;
            }
        }
        found
    }

    fn flush(&mut self) {
        self.private = [[0; ENTRIES / 64]; 6];
        self.large = [0; 16];
        self.huge = false;
        self.epoch = self.epoch.map(|e| e + 1);
        if self.epoch.iter().any(|&e| e >= 4096) {
            *self = Tlb::new();
        }
    }
}

fn index(la: u64) -> usize {
    (la >> 12) as usize & (ENTRIES - 1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Read,
    Write,
    Exec,
}

const PRESENT: u64 = 1;
const WRITABLE: u64 = 2;
const USER: u64 = 4;
const ACCESSED: u64 = 0x20;
const DIRTY: u64 = 0x40;
const LARGE: u64 = 0x80;
const NX: u64 = 1 << 63;
const ADDR: u64 = 0x000F_FFFF_FFFF_F000;

/// # Safety
/// `p` points to `n` readable bytes.
#[inline(always)]
unsafe fn load(p: *const u8, n: u32) -> u64 {
    let v = unsafe {
        match n {
            1 => *p as u64,
            2 => (p as *const u16).read_unaligned() as u64,
            4 => (p as *const u32).read_unaligned() as u64,
            _ => (p as *const u64).read_unaligned(),
        }
    };
    if several() {
        std::sync::atomic::fence(Ordering::Acquire);
    }
    v
}

/// # Safety
/// `p` points to `n` writable bytes.
#[inline(always)]
unsafe fn store(p: *mut u8, n: u32, v: u64) {
    if several() {
        std::sync::atomic::fence(Ordering::Release);
    }
    unsafe {
        match n {
            1 => *p = v as u8,
            2 => (p as *mut u16).write_unaligned(v as u16),
            4 => (p as *mut u32).write_unaligned(v as u32),
            _ => (p as *mut u64).write_unaligned(v),
        }
    }
}

impl Interpreter {
    pub(super) fn flush_tlb(&mut self) {
        self.tlb.flush();
        self.jit.forget_jumps();
        self.code_page = NO_PAGE;
    }

    /// A new CR3: global pages stay.
    pub(super) fn flush_private(&mut self) {
        if self.cr4 & CR4_PGE == 0 || !self.tlb.flush_private() {
            return self.flush_tlb();
        }
        self.jit.forget_private_jumps();
        self.code_page = NO_PAGE;
    }

    /// INVLPG.
    pub(super) fn flush_page(&mut self, la: u64) {
        if !self.tlb.forget(la) {
            return self.flush_tlb();
        }
        self.jit.forget_page_jumps(la);
        self.code_page = NO_PAGE;
    }

    /// Device memory (the video card, flash) may have moved.
    pub(super) fn sync_memory(&mut self) {
        let g = self.mem.generation();
        if g != self.mem_generation {
            self.mem_generation = g;
            self.flush_tlb();
            self.forget_code();
        }
    }

    // ---- segments ------------------------------------------------------

    /// The linear address of `n` bytes at `seg:off`, after the checks of
    /// the segment.
    #[inline(always)]
    pub(super) fn linear(&self, seg: usize, off: u64, n: u32, write: bool) -> R<u64> {
        if self.code64 {
            let a = if seg >= FS {
                self.segs[seg].base.wrapping_add(off)
            } else {
                off
            };
            if canonical(a) {
                return Ok(a);
            }
            return Err(fault(if seg == SS { 12 } else { 13 }, 0));
        }
        let s = &self.segs[seg];
        if !(if write { s.flat_w } else { s.flat_r }) {
            self.check_segment(seg, off, n, write)?;
        }
        Ok(s.base.wrapping_add(off) as u32 as u64)
    }

    #[cold]
    fn check_segment(&self, seg: usize, off: u64, n: u32, write: bool) -> R<()> {
        let s = &self.segs[seg];
        let bad = Err(fault(if seg == SS { 12 } else { 13 }, 0));
        if self.protected() && !self.v86() {
            // Present; writable data for a write, not execute-only code.
            if s.attr & 0x80 == 0 {
                return bad;
            }
            let code = s.attr & 8 != 0;
            if (write && (code || s.attr & 2 == 0)) || (!write && code && s.attr & 2 == 0) {
                return bad;
            }
        }
        let last = off + (n - 1) as u64;
        if s.attr & 0xC == 4 {
            // Expands down: valid above the limit.
            let top = if s.attr & 0x4000 != 0 {
                0xFFFF_FFFF
            } else {
                0xFFFF
            };
            if off <= s.limit as u64 || last > top {
                return bad;
            }
        } else if last > s.limit as u64 {
            return bad;
        }
        Ok(())
    }

    // ---- paging --------------------------------------------------------

    /// The physical address of `la` and whether later writes need no more
    /// checks. Sets the accessed and dirty bits.
    fn walk(&mut self, la: u64, access: Access, user: bool) -> R<(u64, bool)> {
        loop {
            if let Some(found) = self.try_walk(la, access, user)? {
                return Ok(found);
            }
        }
    }

    /// None if another processor changed the tables meanwhile.
    fn try_walk(&mut self, la: u64, access: Access, user: bool) -> R<Option<(u64, bool)>> {
        self.tlb.walked_global = false;
        if self.cr0 & CR0_PG == 0 {
            return Ok(Some((la, true)));
        }
        let write = access == Access::Write;
        let exec = access == Access::Exec;
        let nxe = self.efer & EFER_NXE != 0;
        let code = (write as u32) << 1 | (user as u32) << 2 | ((exec && nxe) as u32) << 4;
        let (mut table, mut level, wide) = if self.long() {
            (self.cr3 & ADDR, 4, true)
        } else if self.cr4 & CR4_PAE != 0 {
            (self.cr3 & 0xFFFF_FFE0, 3, true)
        } else {
            (self.cr3 & 0xFFFF_F000, 2, false)
        };
        let legacy_pae = wide && level == 3;
        let mut rights = WRITABLE | USER;
        let mut no_exec = false;
        loop {
            let (at, entry) = if wide {
                let at = table + (la >> (12 + 9 * (level - 1)) & 0x1FF) * 8;
                (at, self.phys_read(at, 8))
            } else {
                let at = table + (la >> (12 + 10 * (level - 1)) & 0x3FF) * 4;
                (at, self.phys_read(at, 4))
            };
            if entry & PRESENT == 0 {
                return self.page_fault(la, code);
            }
            let pdpte = legacy_pae && level == 3;
            if !pdpte {
                rights &= entry;
                no_exec |= wide && nxe && entry & NX != 0;
            }
            let large = level > 1
                && level < 4
                && !pdpte
                && entry & LARGE != 0
                && (wide || self.cr4 & CR4_PSE != 0);
            if level > 1 && !large {
                if !pdpte && entry & ACCESSED == 0 && !self.mark_entry(at, entry, ACCESSED, wide) {
                    return Ok(None);
                }
                table = entry & if wide { ADDR } else { 0xFFFF_F000 };
                level -= 1;
                continue;
            }
            // The page itself.
            let wp = self.cr0 & CR0_WP != 0;
            let writable = rights & WRITABLE != 0 || (!user && !wp);
            if (user && rights & USER == 0) || (write && !writable) || (exec && no_exec) {
                return self.page_fault(la, code | 1);
            }
            let mut new = entry | ACCESSED;
            if write {
                new |= DIRTY;
            }
            if new != entry && !self.mark_entry(at, entry, new, wide) {
                return Ok(None);
            }
            self.tlb.walked_global = entry & 1 << 8 != 0;
            if large {
                let region = (la >> 22) as usize & 1023;
                self.tlb.large[region / 64] |= 1 << (region % 64);
                self.tlb.huge |= level == 3;
            }
            let bits = if wide {
                12 + 9 * (level - 1)
            } else {
                12 + 10 * (level - 1)
            };
            let mask = (1u64 << bits) - 1;
            let base = if wide {
                entry & ADDR & !mask
            } else if large {
                // PSE-36: bits 13-20 hold the high part of the address.
                (entry & 0xFFC0_0000) | (entry >> 13 & 0xFF) << 32
            } else {
                entry & 0xFFFF_F000
            };
            return Ok(Some((base | la & mask, writable && new & DIRTY != 0)));
        }
    }

    #[cold]
    fn page_fault<T>(&mut self, la: u64, code: u32) -> R<T> {
        self.cr2 = la;
        Err(fault(14, code))
    }

    // ---- physical memory -------------------------------------------------

    /// The host address of a page of memory and whether it is read-only.
    fn host_page(&self, pa: u64) -> Option<(*mut u8, bool)> {
        let page = pa & !0xFFF;
        self.mem.regions().iter().find_map(|r| {
            let g = r.gpa()?;
            (page >= g && page - g < r.size)
                // SAFETY: inside the region.
                .then(|| {
                    (
                        unsafe { r.host_ptr().add((page - g) as usize) },
                        r.read_only,
                    )
                })
        })
    }

    pub(super) fn phys_read(&mut self, pa: u64, n: u32) -> u64 {
        let off = (pa & 0xFFF) as usize;
        if off + n as usize <= 4096 {
            if let Some((p, _)) = self.host_page(pa) {
                // SAFETY: inside the page.
                return unsafe { load(p.add(off), n) };
            }
        }
        let mut b = [0u8; 8];
        self.device_read(pa, &mut b[..n as usize]);
        u64::from_le_bytes(b)
    }

    /// After a write that others may have to know about: `n` bytes at `p`,
    /// in one page.
    pub(super) fn wrote(&self, p: *mut u8, n: usize) {
        if self.count > 1 {
            std::sync::atomic::fence(Ordering::SeqCst);
            let (page, off) = (p as usize & !0xFFF, p as usize & 0xFFF);
            let id = self.lapic.id();
            if self.mem.others_code(id, page as *mut u8) != 0 {
                let (first, last) = (off / 64, (off + n.max(1) - 1).min(4095) / 64);
                let pieces = (u64::MAX >> (63 - (last - first))) << first;
                self.mem.write_lines(id, page as *mut u8, pieces);
            }
        }
    }

    /// Sets the accessed and dirty bits of `bits` in an entry of a page
    /// table; false if it is no longer `entry`. Another processor may have
    /// taken the page away: what the system keeps in an entry that is not
    /// present must stay as it is.
    pub(super) fn mark_entry(&mut self, pa: u64, entry: u64, bits: u64, wide: bool) -> bool {
        let new = entry | bits & (ACCESSED | DIRTY);
        let Some((p, false)) = self.host_page(pa) else {
            return true;
        };
        let off = (pa & 0xFFF) as usize;
        self.keeps_code(p, off, if wide { 8 } else { 4 });
        let order = (Ordering::SeqCst, Ordering::SeqCst);
        // SAFETY: aligned (as the tables are), inside the page.
        unsafe {
            if wide {
                (*(p.add(off & !7) as *const std::sync::atomic::AtomicU64))
                    .compare_exchange(entry, new, order.0, order.1)
                    .is_ok()
            } else {
                (*(p.add(off & !3) as *const std::sync::atomic::AtomicU32))
                    .compare_exchange(entry as u32, new as u32, order.0, order.1)
                    .is_ok()
            }
        }
    }

    pub(super) fn phys_write(&mut self, pa: u64, n: u32, v: u64) {
        let off = (pa & 0xFFF) as usize;
        if off + n as usize <= 4096 {
            if let Some((p, false)) = self.host_page(pa) {
                self.keeps_code(p, off, n as usize);
                // SAFETY: inside the page.
                unsafe { store(p.add(off), n, v) };
                // SAFETY: as above.
                return self.wrote(unsafe { p.add(off) }, n as usize);
            }
        }
        self.device_write(pa, &v.to_le_bytes()[..n as usize]);
    }

    #[cold]
    fn device_read(&mut self, pa: u64, data: &mut [u8]) {
        if self.lapic.page() == Some(pa & !0xFFF) {
            return self.lapic.mmio_read(pa & 0xFFF, data);
        }
        self.io().mmio_read(pa, data);
        self.sync_memory();
    }

    #[cold]
    fn device_write(&mut self, pa: u64, data: &[u8]) {
        if self.lapic.page() == Some(pa & !0xFFF) {
            if let Some(vector) = self.lapic.mmio_write(pa & 0xFFF, data) {
                self.io().apic_eoi(vector);
            }
        } else {
            self.io().mmio_write(pa, data);
            self.sync_memory();
        }
        self.poll = true;
    }

    // ---- linear memory ---------------------------------------------------

    /// Translates `la` and remembers the page if it is memory. `n` bytes
    /// of it are going to be used.
    fn fill(&mut self, la: u64, n: usize, access: Access, user: bool) -> R<(u64, Option<*mut u8>)> {
        let (pa, dirty) = self.walk(la, access, user)?;
        let Some((page, read_only)) = self.host_page(pa) else {
            return Ok((pa, None));
        };
        let i = index(la);
        let u = user as usize;
        let e = Entry {
            tag: la & !0xFFF | self.tlb.epoch[u],
            add: (page as u64).wrapping_sub(la & !0xFFF),
        };
        match access {
            Access::Exec => self.tlb.put(4 + u, i, e),
            Access::Write if read_only => return Ok((pa, None)),
            Access::Write => {
                // Only what is written next to code comes back here.
                if !self.keeps_code(page, (la & 0xFFF) as usize, n) {
                    self.tlb.put(2 + u, i, e);
                }
                self.tlb.put_if_free(u, i, e);
            }
            Access::Read => {
                self.tlb.put(u, i, e);
                let others = self.count > 1 && self.mem.others_code(self.lapic.id(), page) != 0;
                if dirty && !read_only && !others && !self.has_code(page) {
                    self.tlb.put_if_free(2 + u, i, e);
                }
            }
        }
        // SAFETY: inside the page.
        Ok((pa, Some(unsafe { page.add((la & 0xFFF) as usize) })))
    }

    /// For translated code that misses `n` bytes at `la` in the TLB:
    /// whether they are there now.
    pub(super) fn bring(&mut self, la: u64, n: u32, write: bool) -> bool {
        if (la & 0xFFF) + n as u64 > 4096 {
            return false;
        }
        let user = self.cpl == 3;
        let access = if write { Access::Write } else { Access::Read };
        if self.fill(la, n as usize, access, user).is_err() {
            return false;
        }
        let t = if write {
            &self.tlb.write
        } else {
            &self.tlb.read
        };
        t[user as usize][index(la)].tag == la & !0xFFF | self.tlb.epoch[user as usize]
    }

    /// The host address of `la` for a run of bytes up to the end of its
    /// page, or None for device memory.
    pub(super) fn host(&mut self, la: u64, access: Access) -> R<Option<*mut u8>> {
        self.host_part(la, access, 4096 - (la & 0xFFF) as usize)
    }

    /// The same when only `n` bytes will be used.
    pub(super) fn host_part(&mut self, la: u64, access: Access, n: usize) -> R<Option<*mut u8>> {
        let u = (self.cpl == 3) as usize;
        let t = match access {
            Access::Read => &self.tlb.read[u],
            Access::Write => &self.tlb.write[u],
            Access::Exec => &self.tlb.exec[u],
        };
        let e = &t[index(la)];
        if e.tag == la & !0xFFF | self.tlb.epoch[u] {
            return Ok(Some(la.wrapping_add(e.add) as *mut u8));
        }
        Ok(self.fill(la, n, access, u == 1)?.1)
    }

    #[inline(always)]
    pub(super) fn read_as(&mut self, la: u64, n: u32, user: bool) -> R<u64> {
        let e = &self.tlb.read[user as usize][index(la)];
        if e.tag == la & !0xFFF | self.tlb.epoch[user as usize] && (la & 0xFFF) + n as u64 <= 4096 {
            // SAFETY: the TLB only holds pages of guest memory.
            return Ok(unsafe { load(la.wrapping_add(e.add) as *const u8, n) });
        }
        self.read_slow(la, n, user)
    }

    #[cold]
    #[inline(never)]
    fn read_slow(&mut self, la: u64, n: u32, user: bool) -> R<u64> {
        let left = 4096 - (la & 0xFFF) as u32;
        if n > left {
            let lo = self.read_bytes(la, left, user)?;
            let hi = self.read_bytes(self.wrap(la.wrapping_add(left as u64)), n - left, user)?;
            return Ok(lo | hi << (8 * left));
        }
        match self.fill(la, n as usize, Access::Read, user)? {
            // SAFETY: inside the page.
            (_, Some(p)) => Ok(unsafe { load(p, n) }),
            (pa, None) => Ok(self.phys_read(pa, n)),
        }
    }

    /// Up to seven bytes that do not leave the page.
    fn read_bytes(&mut self, la: u64, n: u32, user: bool) -> R<u64> {
        let mut v = 0;
        for i in 0..n {
            v |= self.read_as(la.wrapping_add(i as u64), 1, user)? << (8 * i);
        }
        Ok(v)
    }

    #[inline(always)]
    pub(super) fn write_as(&mut self, la: u64, n: u32, v: u64, user: bool) -> R<()> {
        let e = &self.tlb.write[user as usize][index(la)];
        if e.tag == la & !0xFFF | self.tlb.epoch[user as usize] && (la & 0xFFF) + n as u64 <= 4096 {
            // SAFETY: the TLB only holds pages of guest memory.
            unsafe { store(la.wrapping_add(e.add) as *mut u8, n, v) };
            return Ok(());
        }
        self.write_slow(la, n, v, user)
    }

    #[cold]
    #[inline(never)]
    fn write_slow(&mut self, la: u64, n: u32, v: u64, user: bool) -> R<()> {
        let left = 4096 - (la & 0xFFF) as u32;
        if n > left {
            // Both pages must accept the write before either changes.
            let next = self.wrap(la.wrapping_add(left as u64));
            self.fill(la, left as usize, Access::Write, user)?;
            self.fill(next, (n - left) as usize, Access::Write, user)?;
            for i in 0..n {
                let a = if i < left {
                    la.wrapping_add(i as u64)
                } else {
                    next + (i - left) as u64
                };
                self.write_as(a, 1, v >> (8 * i) & 0xFF, user)?;
            }
            return Ok(());
        }
        match self.fill(la, n as usize, Access::Write, user)? {
            (_, Some(p)) => {
                // SAFETY: inside the page.
                unsafe { store(p, n, v) };
                self.wrote(p, n as usize);
            }
            (pa, None) => self.phys_write(pa, n, v),
        }
        Ok(())
    }

    pub(super) fn wrap(&self, la: u64) -> u64 {
        if self.long() { la } else { la as u32 as u64 }
    }

    /// Checks that `n` bytes at `la` can be written, before an instruction
    /// that writes them in pieces.
    pub(super) fn probe_write(&mut self, la: u64, n: u32) -> R<()> {
        let left = 4096 - (la & 0xFFF) as usize;
        self.host_part(la, Access::Write, left.min(n as usize))?;
        if n as usize > left {
            self.host_part(
                self.wrap(la.wrapping_add(left as u64)),
                Access::Write,
                n as usize - left,
            )?;
        }
        Ok(())
    }

    /// Reads tables of the processor (descriptors, TSS): as the kernel.
    pub(super) fn sys_read(&mut self, la: u64, n: u32) -> R<u64> {
        self.read_as(la, n, false)
    }

    pub(super) fn sys_write(&mut self, la: u64, n: u32, v: u64) -> R<()> {
        self.write_as(la, n, v, false)
    }

    /// Reads `n` bytes (1, 2, 4 or 8) at `seg:off`.
    #[inline(always)]
    pub(super) fn ld(&mut self, seg: usize, off: u64, n: u32) -> R<u64> {
        let la = self.linear(seg, off, n, false)?;
        if self.lock && self.count > 1 {
            return self.read_atomic(la, n);
        }
        self.read_as(la, n, self.cpl == 3)
    }

    /// Reads what an atomic instruction is going to write. Across two pages
    /// (nobody should) it is not atomic.
    #[cold]
    fn read_atomic(&mut self, la: u64, n: u32) -> R<u64> {
        if (la & 0xFFF) + n as u64 <= 4096 {
            if let Some(p) = self.host_part(la, Access::Write, n as usize)? {
                // SAFETY: in a page of guest memory.
                let v = unsafe { load(p, n) };
                self.atomic = Some((p, n, v));
                return Ok(v);
            }
        }
        self.read_as(la, n, self.cpl == 3)
    }

    #[inline(always)]
    pub(super) fn st(&mut self, seg: usize, off: u64, n: u32, v: u64) -> R<()> {
        let la = self.linear(seg, off, n, true)?;
        if let Some((p, n, old)) = self.atomic.take() {
            // SAFETY: found by `read_atomic`.
            let now = unsafe { compare_exchange(p, n, old, v) };
            self.wrote(p, n as usize);
            return if now == old { Ok(()) } else { Err(Trap::Again) };
        }
        self.write_as(la, n, v, self.cpl == 3)
    }

    pub(super) fn ld128(&mut self, seg: usize, off: u64) -> R<u128> {
        let la = self.linear(seg, off, 16, false)?;
        let user = self.cpl == 3;
        let lo = self.read_as(la, 8, user)? as u128;
        Ok(lo | (self.read_as(self.wrap(la.wrapping_add(8)), 8, user)? as u128) << 64)
    }

    pub(super) fn st128(&mut self, seg: usize, off: u64, v: u128) -> R<()> {
        let la = self.linear(seg, off, 16, true)?;
        let user = self.cpl == 3;
        if la & 0xFFF > 0xFF0 {
            self.probe_write(la, 16)?;
        }
        self.write_as(la, 8, v as u64, user)?;
        self.write_as(self.wrap(la.wrapping_add(8)), 8, (v >> 64) as u64, user)
    }

    // ---- instructions ----------------------------------------------------

    #[inline(always)]
    pub(super) fn fetch(&mut self, n: u32) -> R<u64> {
        let la = if self.code64 {
            self.rip
        } else {
            self.segs[CS].base.wrapping_add(self.rip) as u32 as u64
        };
        if la & !0xFFF == self.code_page && (la & 0xFFF) + n as u64 <= 4096 {
            self.rip = self.rip.wrapping_add(n as u64);
            // SAFETY: `code_page` is a page of guest memory at `code_add`.
            return Ok(unsafe { load(la.wrapping_add(self.code_add) as *const u8, n) });
        }
        self.fetch_slow(la, n)
    }

    #[cold]
    #[inline(never)]
    fn fetch_slow(&mut self, la: u64, n: u32) -> R<u64> {
        if n > 1 {
            let mut v = 0;
            for i in 0..n {
                v |= self.fetch(1)? << (8 * i);
            }
            return Ok(v);
        }
        if self.code64 {
            if !canonical(la) {
                return Err(fault(13, 0));
            }
        } else if self.rip > self.segs[CS].limit as u64 {
            return Err(fault(13, 0));
        }
        let b = match self.host(la, Access::Exec)? {
            Some(p) => {
                self.code_page = la & !0xFFF;
                self.code_add = (p as u64).wrapping_sub(la);
                // SAFETY: inside the page.
                unsafe { *p as u64 }
            }
            None => {
                let (pa, _) = self.walk(la, Access::Exec, self.cpl == 3)?;
                self.phys_read(pa, 1)
            }
        };
        self.rip = self.rip.wrapping_add(1);
        Ok(b)
    }
}
