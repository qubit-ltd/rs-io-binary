// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::Cursor;

use qubit_codec::ByteOrder;
use qubit_io_binary::BinaryReadExt;
use qubit_io_binary::BinaryWriteExt;
use qubit_io_binary::Leb128ReadExt;
use qubit_io_binary::Leb128WriteExt;
use qubit_io_binary::StringReadExt;
use qubit_io_binary::StringWriteExt;

fn main() -> std::io::Result<()> {
    let mut bytes = Vec::new();
    bytes.write_u32(0x5142_4954, ByteOrder::BigEndian)?;
    bytes.write_uleb_u64(300)?;
    bytes.write_utf8_string_uleb_u64("inventory")?;

    let mut input = Cursor::new(bytes);
    assert_eq!(0x5142_4954, input.read_u32(ByteOrder::BigEndian)?);
    assert_eq!(300, input.read_uleb_u64_non_strict()?);
    assert_eq!("inventory", input.read_utf8_string_uleb_u64(64)?);
    Ok(())
}
