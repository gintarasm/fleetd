//! One call's memory budget (ADR 0183 §6): the cap is on all of the
//! instance's linear memories together (a component may hold several core
//! instances, each with memories), not on each one, and on the number of
//! instances, memories and tables.

use wasmtime::{ResourceLimiter, Result, format_err};

/// The most core instances, memories and tables one call may create. A
/// wit-bindgen guest needs a few of each.
const MAX_INSTANCES: usize = 32;
const MAX_MEMORIES: usize = 8;
const MAX_TABLES: usize = 32;
/// Table elements, all tables together (each a pointer's worth).
const MAX_TABLE_ELEMENTS: usize = 100_000;

pub struct Budget {
    memory_max: usize,
    memory_used: usize,
    table_used: usize,
}

impl Budget {
    pub fn new(memory_max: usize) -> Budget {
        Budget {
            memory_max,
            memory_used: 0,
            table_used: 0,
        }
    }
}

/// The start of the error a growth past the budget traps with (the host
/// names the cap in the call's error by it).
pub const OVER_MEMORY: &str = "over the module's memory cap";

impl ResourceLimiter for Budget {
    /// A refused growth traps rather than returning -1, so a guest cannot
    /// spin on retries and the call's error says why.
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> Result<bool> {
        let total = self
            .memory_used
            .saturating_add(desired.saturating_sub(current));
        if total > self.memory_max {
            return Err(format_err!(
                "{OVER_MEMORY} ({} MiB): growing to {total} bytes in all",
                self.memory_max >> 20
            ));
        }
        self.memory_used = total;
        Ok(true)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> Result<bool> {
        let total = self
            .table_used
            .saturating_add(desired.saturating_sub(current));
        if total > MAX_TABLE_ELEMENTS {
            return Err(format_err!(
                "over the module's table cap ({MAX_TABLE_ELEMENTS} elements)"
            ));
        }
        self.table_used = total;
        Ok(true)
    }

    fn instances(&self) -> usize {
        MAX_INSTANCES
    }

    fn tables(&self) -> usize {
        MAX_TABLES
    }

    fn memories(&self) -> usize {
        MAX_MEMORIES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    #[test]
    fn the_cap_is_on_all_memories_together() {
        let mut b = Budget::new(64 * MIB);
        // Two memories of 30 MiB fit; a third does not.
        assert!(b.memory_growing(0, 30 * MIB, None).unwrap());
        assert!(b.memory_growing(0, 30 * MIB, None).unwrap());
        let e = b.memory_growing(0, 30 * MIB, None).unwrap_err();
        assert!(e.to_string().starts_with(OVER_MEMORY), "{e}");
        // Growing the first by 4 MiB still fits.
        assert!(b.memory_growing(30 * MIB, 34 * MIB, None).unwrap());
        assert!(b.memory_growing(34 * MIB, 35 * MIB, None).is_err());
    }

    #[test]
    fn tables_share_one_element_cap() {
        let mut b = Budget::new(64 * MIB);
        assert!(b.table_growing(0, 60_000, None).unwrap());
        assert!(b.table_growing(0, 60_000, None).is_err());
    }
}
