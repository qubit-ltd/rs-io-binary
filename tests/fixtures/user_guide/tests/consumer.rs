// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::Cursor;

use qubit_codec::ByteOrder;
use qubit_codec::LittleEndian;
use qubit_codec_binary::NonStrict;
use qubit_io::AsyncOutput;
use qubit_io::TokioInput;
use qubit_io::TokioOutput;
use qubit_io_binary::AsyncBinaryReadExt;
use qubit_io_binary::AsyncBinaryWriteExt;
use qubit_io_binary::BinaryReadExt;
use qubit_io_binary::BinaryReader;
use qubit_io_binary::BinaryWriteExt;
use qubit_io_binary::BinaryWriter;
use qubit_io_binary::Leb128ReadExt;
use qubit_io_binary::Leb128Reader;
use qubit_io_binary::Leb128WriteExt;
use qubit_io_binary::StringReadExt;
use qubit_io_binary::StringWriteExt;

#[test]
fn test_record_round_trip_preserves_order_encoding_and_string() -> std::io::Result<()> {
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

#[test]
fn test_reusable_payload_and_frame_boundary_examples_keep_their_assertions() -> std::io::Result<()> {
    let mut input = Cursor::new(b"hello world".to_vec());
    let mut payload = Vec::with_capacity(32);
    input.read_utf8_payload_into(&mut payload, 11, 64)?;
    assert_eq!(payload, b"hello world");

    let parse_frame = |frame: &[u8]| Cursor::new(frame).read_utf8_string_uleb_u64(2);
    assert!(parse_frame(&[3, b'a', b'b', b'c']).is_err());
    assert_eq!("z", parse_frame(&[1, b'z'])?);
    Ok(())
}

#[test]
fn test_typed_binary_and_leb128_readers_decode_their_selected_formats() -> std::io::Result<()> {
    let mut writer = BinaryWriter::<_, LittleEndian>::new(Vec::new());
    writer.write_u16(0x1234)?;
    let bytes = writer.into_inner();
    let mut reader = BinaryReader::<_, LittleEndian>::new(Cursor::new(bytes));
    assert_eq!(0x1234, reader.read_u16()?);

    let mut reader = Leb128Reader::<_, NonStrict>::new(Cursor::new(vec![0xac, 0x02]));
    assert_eq!(300, reader.read_u16_non_strict()?);
    Ok(())
}

#[test]
fn test_tokio_adapters_round_trip_an_async_value() -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    runtime.block_on(async {
        let (sender, receiver) = tokio::io::duplex(64);
        let mut output = TokioOutput::new(sender);
        let mut input = TokioInput::new(receiver);
        output.write_u32_be_async(0x1234_5678).await?;
        output
            .flush_async()
            .await
            .map_err(|error| std::io::Error::new(error.kind(), error))?;
        assert_eq!(input.read_u32_be_async().await?, 0x1234_5678);
        Ok(())
    })
}
