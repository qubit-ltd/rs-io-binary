use std::io::Cursor;

use qubit_io_binary::{BinaryReadExt, BinaryWriteExt, Leb128ReadExt, Leb128WriteExt};

#[test]
fn quick_start_round_trips_fixed_width_and_leb128_values() -> std::io::Result<()> {
    let mut bytes = Vec::new();
    bytes.write_u32_le(0x0102_0304)?;
    bytes.write_uleb_u64(300)?;

    let mut input = Cursor::new(bytes);
    assert_eq!(0x0102_0304, input.read_u32_le()?);
    assert_eq!(300, input.read_uleb_u64_non_strict()?);
    Ok(())
}
