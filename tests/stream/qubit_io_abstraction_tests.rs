// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use qubit_codec::BigEndian;
use qubit_codec_binary::NonStrict;
use qubit_io::Input;
use qubit_io::Output;
use qubit_io_binary::BinaryReader;
use qubit_io_binary::BinaryWriter;
use qubit_io_binary::BufferedBinaryReader;
use qubit_io_binary::BufferedBinaryWriter;
use qubit_io_binary::BufferedLeb128Reader;
use qubit_io_binary::BufferedLeb128Writer;
use qubit_io_binary::BufferedZigZagReader;
use qubit_io_binary::BufferedZigZagWriter;
use qubit_io_binary::Leb128Reader;
use qubit_io_binary::Leb128Writer;
use qubit_io_binary::ZigZagReader;
use qubit_io_binary::ZigZagWriter;

struct QubitInput {
    bytes: Vec<u8>,
    position: usize,
}

impl QubitInput {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, position: 0 }
    }
}

impl Input for QubitInput {
    type Item = u8;

    unsafe fn read_unchecked(
        &mut self,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> qubit_io::TransferResult<usize> {
        let read = count.min(self.bytes.len().saturating_sub(self.position));
        output[index..index + read].copy_from_slice(&self.bytes[self.position..self.position + read]);
        self.position += read;
        Ok(read)
    }
}

#[derive(Default)]
struct QubitOutput {
    bytes: Vec<u8>,
}

impl Output for QubitOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        self.bytes.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_binary_reader_accepts_input_without_std_read() {
    let mut reader = BinaryReader::<_, BigEndian>::new(QubitInput::new(vec![0x12, 0x34]));

    assert!(!reader.is_buffered(), "BinaryReader should remain unbuffered");
    assert_eq!(
        0x1234,
        reader.read_u16().unwrap(),
        "BinaryReader should decode the input bytes",
    );

    let mut reader = BinaryReader::<_, BigEndian>::new(QubitInput::new(vec![0, 1, b'a', 0, 0, 0, 1, b'b']));
    assert_eq!(
        "a",
        reader.read_string_with_u16_len(1).unwrap(),
        "u16-length strings should be decoded",
    );
    assert_eq!(
        "b",
        reader.read_string_with_u32_len(1).unwrap(),
        "u32-length strings should be decoded",
    );
}

#[test]
fn test_binary_writer_accepts_output_without_std_write() {
    let mut writer = BinaryWriter::<_, BigEndian>::new(QubitOutput::default());

    assert!(!writer.is_buffered(), "BinaryWriter should remain unbuffered");
    writer.write_u16(0x1234).unwrap();
    writer.write_string_with_u16_len("a").unwrap();
    writer.write_string_with_u32_len("b").unwrap();

    assert_eq!(
        vec![0x12, 0x34, 0, 1, b'a', 0, 0, 0, 1, b'b'],
        writer.into_inner().bytes,
        "BinaryWriter should encode integers and length-prefixed strings",
    );
}

#[test]
fn test_buffered_binary_reader_accepts_input_without_std_read() {
    let mut reader = BufferedBinaryReader::<_, BigEndian>::new(QubitInput::new(vec![0x12, 0x34]));

    assert!(
        reader.is_buffered(),
        "BufferedBinaryReader should retain its buffering mode"
    );
    assert_eq!(
        0x1234,
        reader.read_u16().unwrap(),
        "BufferedBinaryReader should decode the input bytes",
    );
}

#[test]
fn test_buffered_binary_writer_accepts_output_without_std_write() {
    let mut writer = BufferedBinaryWriter::<_, BigEndian>::new(QubitOutput::default());

    assert!(
        writer.is_buffered(),
        "BufferedBinaryWriter should retain its buffering mode"
    );
    writer.write_u16(0x1234).unwrap();
    writer.flush().unwrap();

    assert_eq!(
        vec![0x12, 0x34],
        writer.inner().bytes,
        "flush should write buffered bytes to the output",
    );
}

#[test]
fn test_buffered_wrappers_support_fallible_capacity_allocation() {
    BufferedBinaryReader::<_, BigEndian>::try_with_capacity(QubitInput::new(vec![]), 1)
        .expect("binary reader buffer should allocate");
    BufferedBinaryWriter::<_, BigEndian>::try_with_capacity(QubitOutput::default(), 1)
        .expect("binary writer buffer should allocate");
    BufferedLeb128Reader::<_, NonStrict>::try_with_capacity(QubitInput::new(vec![]), 1)
        .expect("LEB128 reader buffer should allocate");
    BufferedLeb128Writer::try_with_capacity(QubitOutput::default(), 1).expect("LEB128 writer buffer should allocate");
    BufferedZigZagReader::<_, NonStrict>::try_with_capacity(QubitInput::new(vec![]), 1)
        .expect("ZigZag reader buffer should allocate");
    BufferedZigZagWriter::try_with_capacity(QubitOutput::default(), 1).expect("ZigZag writer buffer should allocate");
}

#[test]
fn test_buffered_readers_reject_capacity_overflow() {
    assert!(
        BufferedBinaryReader::<_, BigEndian>::try_with_capacity(QubitInput::new(vec![]), usize::MAX).is_err(),
        "binary reader should reject an overflowing buffer capacity",
    );
    assert!(
        BufferedLeb128Reader::<_, NonStrict>::try_with_capacity(QubitInput::new(vec![]), usize::MAX).is_err(),
        "LEB128 reader should reject an overflowing buffer capacity",
    );
    assert!(
        BufferedZigZagReader::<_, NonStrict>::try_with_capacity(QubitInput::new(vec![]), usize::MAX).is_err(),
        "ZigZag reader should reject an overflowing buffer capacity",
    );
}

#[test]
fn test_leb128_readers_accept_input_without_std_read() {
    let mut reader = Leb128Reader::<_, NonStrict>::new(QubitInput::new(vec![0xac, 0x02]));
    assert!(!reader.is_buffered(), "Leb128Reader should remain unbuffered");
    assert_eq!(
        300,
        reader.read_u16_non_strict().unwrap(),
        "Leb128Reader should decode the input value",
    );

    let mut reader = BufferedLeb128Reader::<_, NonStrict>::new(QubitInput::new(vec![0xac, 0x02]));
    assert!(
        reader.is_buffered(),
        "BufferedLeb128Reader should retain its buffering mode",
    );
    assert_eq!(
        300,
        reader.read_u16_non_strict().unwrap(),
        "BufferedLeb128Reader should decode the input value",
    );
}

#[test]
fn test_leb128_writers_accept_output_without_std_write() {
    let mut writer = Leb128Writer::new(QubitOutput::default());
    assert!(!writer.is_buffered(), "Leb128Writer should remain unbuffered");
    writer.write_u16(300).unwrap();
    writer.write_utf8_string_usize("a").unwrap();
    writer.write_utf8_string_u64("b").unwrap();
    assert_eq!(
        vec![0xac, 0x02, 1, b'a', 1, b'b'],
        writer.into_inner().bytes,
        "Leb128Writer should encode integers and UTF-8 strings",
    );

    let mut writer = BufferedLeb128Writer::new(QubitOutput::default());
    assert!(
        writer.is_buffered(),
        "BufferedLeb128Writer should retain its buffering mode",
    );
    writer.write_u16(300).unwrap();
    writer.flush().unwrap();
    assert_eq!(
        vec![0xac, 0x02],
        writer.inner().bytes,
        "flush should write buffered LEB128 bytes",
    );
}

#[test]
fn test_zig_zag_readers_accept_input_without_std_read() {
    let mut reader = ZigZagReader::<_, NonStrict>::new(QubitInput::new(vec![0x01]));
    assert!(!reader.is_buffered(), "ZigZagReader should remain unbuffered");
    assert_eq!(
        -1,
        reader.read_i16_non_strict().unwrap(),
        "ZigZagReader should decode the signed input value",
    );

    let mut reader = BufferedZigZagReader::<_, NonStrict>::new(QubitInput::new(vec![0x01]));
    assert!(
        reader.is_buffered(),
        "BufferedZigZagReader should retain its buffering mode",
    );
    assert_eq!(
        -1,
        reader.read_i16_non_strict().unwrap(),
        "BufferedZigZagReader should decode the signed input value",
    );
}

#[test]
fn test_zig_zag_writers_accept_output_without_std_write() {
    let mut writer = ZigZagWriter::new(QubitOutput::default());
    assert!(!writer.is_buffered(), "ZigZagWriter should remain unbuffered");
    writer.write_i16(-1).unwrap();
    assert_eq!(
        vec![0x01],
        writer.into_inner().bytes,
        "ZigZagWriter should encode the signed value",
    );

    let mut writer = BufferedZigZagWriter::new(QubitOutput::default());
    assert!(
        writer.is_buffered(),
        "BufferedZigZagWriter should retain its buffering mode",
    );
    writer.write_i16(-1).unwrap();
    writer.flush().unwrap();
    assert_eq!(
        vec![0x01],
        writer.inner().bytes,
        "flush should write buffered ZigZag bytes",
    );
}
