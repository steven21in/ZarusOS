//! Memory management: physical frames, page tables, kernel heap and stacks.
//!
//! Layout of the virtual address space:
//!   0 .. top of physical memory   identity mapped with 2 MiB pages (kernel code, RAM, MMIO)
//!   1 TiB .. 128 TiB              apps (user mode); each app has its own tables here
//!   0xFFFF_9000_0000_0000         kernel heap (4 KiB pages)
//!   0xFFFF_A000_0000_0000         kernel stacks, each with an unmapped guard page below it

pub mod frames;
pub mod heap;
pub mod paging;

pub const PAGE_SIZE: u64 = 4096;
