//! The arithmetic of a 48-bit GPU address space (gpu_vm.rs), kept free of anything
//! kernel-only so it can be tested on the build machine:
//! `rustc --edition 2021 --test` on a wrapper with `#[path = "src/gpu_vm_math.rs"] mod m;`.
//!
//! Gen8+ 4-level tables (i915's "48-bit PPGTT"): PML4 -> PDP -> PD -> PT, 512 entries of
//! 8 bytes each, 4 KiB pages. Address bits: 47..39 PML4, 38..30 PDP, 29..21 PD,
//! 20..12 PT, 11..0 inside the page.

/// Cache type of a mapping, by the GPU's PPAT index (gpu.rs programs the table the way
/// i915 does on Gen9):
/// - WriteBack: index 4 (0x0B: write-back, LLC + eLLC). What gpu.rs calls PTE_CACHED;
///   coherent with the processor's caches (snooped through the LLC).
/// - WriteCombined: index 1 (0x09: write-combining, LLC + eLLC). For buffers the
///   processor maps write-combined (display, uploads); i915's I915_CACHE_WT/WC choice.
/// - Uncached: index 3 (0x00: uncached). What gpu.rs calls PTE_UNCACHED (the screen).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cache {
    WriteBack,
    WriteCombined,
    Uncached,
}

pub const PAGE: u64 = 4096;
/// The top of the address space (exclusive).
pub const VA_END: u64 = 1 << 48;
/// Entry bits: present, writable.
pub const PRESENT: u64 = 1;
pub const RW: u64 = 1 << 1;
/// Physical address bits of an entry (Gen9: up to 39 bits; we keep 12..46).
pub const ADDR: u64 = 0x7FFF_FFFF_F000;

impl Cache {
    /// The PPAT index: entry bit 3 (PWT) = index bit 0, bit 4 (PCD) = bit 1, bit 7 (PAT) = bit 2.
    pub const fn ppat(self) -> u64 {
        match self {
            Cache::WriteBack => 4,
            Cache::WriteCombined => 1,
            Cache::Uncached => 3,
        }
    }

    /// Those index bits where they go in an entry.
    pub const fn bits(self) -> u64 {
        let i = self.ppat();
        (i & 1) << 3 | (i >> 1 & 1) << 4 | (i >> 2 & 1) << 7
    }
}

/// The entry of a page (`phys` 4K-aligned) in a page table.
pub const fn pte(phys: u64, cache: Cache) -> u64 {
    (phys & ADDR) | PRESENT | RW | cache.bits()
}

/// The entry of a table in the table above it: PPAT index 0 (write-back, LLC), as
/// i915's gen8_pde_encode and gpu.rs's own tables.
pub const fn pde(table: u64) -> u64 {
    (table & ADDR) | PRESENT | RW
}

/// Index of `va` in the table of `level` (3 = PML4, 2 = PDP, 1 = PD, 0 = PT).
pub const fn index(va: u64, level: u32) -> usize {
    ((va >> (12 + 9 * level)) & 511) as usize
}

/// All four indexes: [PML4, PDP, PD, PT].
pub const fn indexes(va: u64) -> [usize; 4] {
    [index(va, 3), index(va, 2), index(va, 1), index(va, 0)]
}

/// Is `n` pages from `va` a valid range: page aligned, inside 48 bits, no wrap?
pub fn range_ok(va: u64, n: usize) -> Result<(), &'static str> {
    if va % PAGE != 0 {
        return Err("GPU address not page aligned");
    }
    let end = (n as u64).checked_mul(PAGE).and_then(|b| va.checked_add(b)).ok_or("GPU range wraps")?;
    if end > VA_END {
        return Err("GPU range above 48 bits");
    }
    Ok(())
}

/// The largest buffer object we make.
pub const BO_MAX: u64 = 1 << 30;

/// Pages for a buffer of `size` bytes (rounded up), or why not.
pub fn bo_pages(size: u64) -> Result<usize, &'static str> {
    if size == 0 {
        return Err("empty buffer");
    }
    if size > BO_MAX {
        return Err("buffer over 1 GiB");
    }
    Ok(size.div_ceil(PAGE) as usize)
}

/// The first address after `va` where the table of `level` changes (the next table's
/// span), capped at `end`: map/unmap work one page table at a time.
pub fn next_table(va: u64, level: u32, end: u64) -> u64 {
    let span = 1u64 << (12 + 9 * (level + 1));
    ((va | (span - 1)) + 1).min(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ppat_bits_match_gpu_rs() {
        // gpu.rs: PTE_CACHED = 1 << 7 (index 4), PTE_UNCACHED = bits 3+4 (index 3),
        // write-combining = 1 << 3 (index 1).
        assert_eq!(Cache::WriteBack.bits(), 1 << 7);
        assert_eq!(Cache::Uncached.bits(), 1 << 3 | 1 << 4);
        assert_eq!(Cache::WriteCombined.bits(), 1 << 3);
    }

    #[test]
    fn entries() {
        assert_eq!(pte(0x1234_5000, Cache::WriteBack), 0x1234_5000 | 0b11 | 1 << 7);
        assert_eq!(pde(0x8000_0000), 0x8000_0003);
        // Stray low bits of a physical address don't leak into flags.
        assert_eq!(pte(0x1234_5FFF, Cache::Uncached) & !0x18, 0x1234_5003);
    }

    #[test]
    fn indexes_of_addresses() {
        assert_eq!(indexes(0), [0, 0, 0, 0]);
        assert_eq!(indexes(0x1000), [0, 0, 0, 1]);
        assert_eq!(indexes(0x20_0000), [0, 0, 1, 0]);
        assert_eq!(indexes(0x4000_0000), [0, 1, 0, 0]);
        assert_eq!(indexes(0x80_0000_0000), [1, 0, 0, 0]);
        assert_eq!(indexes(VA_END - PAGE), [511, 511, 511, 511]);
        let va = 3u64 << 39 | 5 << 30 | 7 << 21 | 9 << 12 | 0x123;
        assert_eq!(indexes(va), [3, 5, 7, 9]);
    }

    #[test]
    fn ranges() {
        assert!(range_ok(0, 1).is_ok());
        assert!(range_ok(VA_END - PAGE, 1).is_ok());
        assert!(range_ok(VA_END - PAGE, 2).is_err());
        assert!(range_ok(0x1001, 1).is_err());
        assert!(range_ok(u64::MAX & !0xFFF, 2).is_err());
        assert!(range_ok(0, usize::MAX).is_err());
    }

    #[test]
    fn bo_sizes() {
        assert_eq!(bo_pages(1), Ok(1));
        assert_eq!(bo_pages(4096), Ok(1));
        assert_eq!(bo_pages(4097), Ok(2));
        assert_eq!(bo_pages(1 << 30), Ok(262144));
        assert!(bo_pages(0).is_err());
        assert!(bo_pages((1 << 30) + 1).is_err());
    }

    #[test]
    fn table_steps() {
        // Page tables cover 2 MiB.
        assert_eq!(next_table(0x1000, 0, u64::MAX), 0x20_0000);
        assert_eq!(next_table(0x20_0000, 0, u64::MAX), 0x40_0000);
        assert_eq!(next_table(0x1000, 0, 0x5000), 0x5000);
        // Page directories cover 1 GiB.
        assert_eq!(next_table(0x1000, 1, u64::MAX), 0x4000_0000);
        assert_eq!(next_table(VA_END - PAGE, 0, VA_END), VA_END);
    }
}
