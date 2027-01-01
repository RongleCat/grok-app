//! Temporary buffers for reading a complete store snapshot.

#[cfg(not(target_os = "macos"))]
pub(super) use std::fs::read;

// A growing journal gets a different length on almost every write. On macOS
// exact-sized reads can leave dozens of different large, empty allocations
// resident. Use a small set of capacities so the allocator can reuse them.
// No buffer or conversation data is cached by the app.
#[cfg(any(target_os = "macos", test))]
fn capacity(len: usize) -> usize {
    const MIB: usize = 1024 * 1024;
    if len < MIB {
        len
    } else if len <= 32 * MIB {
        len.next_power_of_two()
    } else {
        len.checked_next_multiple_of(16 * MIB).unwrap_or(len)
    }
}

#[cfg(target_os = "macos")]
pub(super) fn read(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let len = file.metadata().map_or(0, |m| m.len() as usize);
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(capacity(len)).is_err() {
        bytes.try_reserve_exact(len)?;
    }
    // Only consult metadata on this handle, and only for a size hint.
    // Short reads, growth, and malformed bytes must reach the usual checks.
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growing_journal_uses_a_bounded_set_of_large_capacities() {
        const MIB: usize = 1024 * 1024;
        assert_eq!(capacity(300), 300);
        let mut sizes = std::collections::BTreeSet::new();
        for n in (MIB..=64 * MIB).step_by(101800) {
            let cap = capacity(n);
            assert!((n..=n + 16 * MIB).contains(&cap));
            sizes.insert(cap);
        }
        assert!(sizes.len() <= 8);
        assert_eq!(capacity(usize::MAX), usize::MAX);
    }

    #[test]
    fn returns_only_file_bytes_on_both_sides_of_capacity_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("messages.json");
        for len in [0, 43, (2 << 20) - 1, 2 << 20, (2 << 20) + 1] {
            let mut data = vec![0xa5; len];
            if let Some(last) = data.last_mut() {
                *last = 0xff;
            }
            std::fs::write(&path, &data).unwrap();
            assert_eq!(read(&path).unwrap(), data);
        }
    }
}
