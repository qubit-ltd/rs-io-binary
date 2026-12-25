// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::io::Cursor;
use std::io::Error;
use std::io::ErrorKind;
use std::io::SeekFrom;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;

use qubit_io::BufferedOutputRecovery;
use qubit_io::Output;
use qubit_io_binary::BufferedZigZagWriter;
use qubit_io_binary::ZigZagWriteExt;

use super::internal::string_write_test_support_tests::CountedWriteErrorOutput;

#[test]
fn test_seek_current_zero_preserves_pending_bytes() {
    let mut writer = BufferedZigZagWriter::new(Cursor::new(Vec::new()));
    writer.write_i8(-1).unwrap();
    assert_eq!(1, writer.seek_to(SeekFrom::Current(0)).unwrap());
    assert_eq!(0, writer.inner().position());
    assert!(writer.inner().get_ref().is_empty());
    let (_, recovery) = writer.into_parts();
    match recovery {
        BufferedOutputRecovery::Pending(bytes) => assert_eq!(&[1], bytes.readable()),
        BufferedOutputRecovery::Indeterminate(_) => {
            panic!("position query must preserve determinate pending bytes")
        }
    }
}

struct FailingWriter;

impl qubit_io::Output for FailingWriter {
    type Item = u8;

    unsafe fn write_unchecked(
        &mut self,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> qubit_io::TransferResult<usize> {
        Err(qubit_io::TransferError::from_io(
            Error::other("write failed"),
            qubit_io::TransferProgress::AtLeast(0),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

#[derive(Default)]
struct PanicOutput {
    bytes: Vec<u8>,
}

impl Output for PanicOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        let committed = count.min(1);
        self.bytes.extend_from_slice(&input[index..index + committed]);
        panic!("scripted output panic after committing a prefix");
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_buffered_zig_zag_writer_writes_values_across_buffer_boundaries() {
    let mut expected = Vec::new();
    expected.write_zig_zag_i8(i8::MIN).expect("i8 should be encoded");
    expected.write_zig_zag_i16(-300).expect("i16 should be encoded");
    expected.write_zig_zag_i32(-0x1f600).expect("i32 should be encoded");
    expected
        .write_zig_zag_i64(-0x0102_0304_0506_0708)
        .expect("i64 should be encoded");
    expected
        .write_zig_zag_i128(-0x0102_0304_0506_0708_1112_1314_1516_1718)
        .expect("i128 should be encoded");
    expected
        .write_zig_zag_isize(isize::MIN)
        .expect("isize should be encoded");

    let mut writer = BufferedZigZagWriter::with_capacity(Vec::new(), 3);
    writer.write_i8(i8::MIN).expect("i8 should be written");
    writer.write_i16(-300).expect("i16 should be written");
    writer.write_i32(-0x1f600).expect("i32 should be written");
    writer.write_i64(-0x0102_0304_0506_0708).expect("i64 should be written");
    writer
        .write_i128(-0x0102_0304_0506_0708_1112_1314_1516_1718)
        .expect("i128 should be written");
    writer.write_isize(isize::MIN).expect("isize should be written");

    writer.flush().expect("writer should flush");
    assert_eq!(expected, writer.inner().clone());
}

#[test]
fn test_buffered_zig_zag_writer_accessors_write_all_and_seek() {
    let mut writer = BufferedZigZagWriter::new(Cursor::new(Vec::new()));

    assert_eq!(0, writer.inner().position());
    writer.write_i8(-1).expect("ZigZag value should be buffered");
    assert_eq!(1, writer.write(&[9]).expect("raw byte should be buffered"));
    writer.write_fully(&[10]).expect("raw byte should be buffered");
    assert_eq!(
        3,
        writer
            .seek_to(SeekFrom::Current(0))
            .expect("logical position query should succeed")
    );

    writer.flush().expect("flush should write all bytes");

    assert_eq!(vec![1, 9, 10], writer.inner().clone().into_inner());
}

#[test]
fn test_buffered_zig_zag_writer_into_parts_returns_pending_bytes_without_flushing() {
    let mut writer = BufferedZigZagWriter::new(Cursor::new(Vec::new()));

    writer.write_i64(-300).expect("i64 should be buffered");
    assert_eq!(0, writer.inner().position());

    let (inner, pending) = writer.into_parts();
    let pending = match pending {
        BufferedOutputRecovery::Pending(buffer) => buffer,
        BufferedOutputRecovery::Indeterminate(_) => panic!("unexpected indeterminate recovery"),
    };
    assert_eq!(b"\xD7\x04", pending.readable());
    assert!(inner.into_inner().is_empty());
}

#[test]
fn test_buffered_zig_zag_writer_refuses_retry_after_indeterminate_write_error() {
    let mut writer = BufferedZigZagWriter::with_capacity(CountedWriteErrorOutput::new(), 8);
    writer.write_i64(-300).expect("value should be buffered");

    let error = writer.flush().expect_err("flush should report write failure");
    assert_eq!(ErrorKind::Other, error.kind());
    let retry_error = writer
        .flush()
        .expect_err("indeterminate output must refuse another flush");
    assert_eq!(ErrorKind::Other, retry_error.kind());

    let (inner, recovery) = writer.into_parts();
    assert_eq!(1, inner.write_count);
    match recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => assert_eq!([0xD7, 0x04], buffer.readable()),
        BufferedOutputRecovery::Pending(_) => panic!("direct write error must be indeterminate"),
    }
}

#[test]
fn test_buffered_zig_zag_writer_returns_writer_error() {
    let mut writer = BufferedZigZagWriter::with_capacity(FailingWriter, 8);

    writer.write_i64(-300).expect("value should be buffered");
    let error = writer.flush().expect_err("flush should fail");

    assert_eq!(ErrorKind::Other, error.kind());
}

#[test]
fn test_buffered_zig_zag_writer_flushes_before_encoded_value_when_full() {
    let mut writer = BufferedZigZagWriter::with_capacity(Vec::new(), 19);

    writer.write_fully(&[1; 18]).expect("initial bytes should be buffered");
    writer.write_i8(-1).expect("encoded value should flush then buffer");

    let mut expected = vec![1; 18];
    expected.push(1);
    writer.flush().expect("writer should flush");
    assert_eq!(expected, writer.inner().clone());
}

#[test]
fn test_into_parts_preserves_indeterminate_after_inner_write_panics() {
    let mut writer = BufferedZigZagWriter::new(PanicOutput::default());
    writer.write_i64(-300).expect("the encoded value should be buffered");
    let result = catch_unwind(AssertUnwindSafe(|| Output::flush(&mut writer)));
    assert!(result.is_err());

    let (inner, recovery) = writer.into_parts();
    assert_eq!([0xD7], inner.bytes.as_slice());
    assert!(matches!(recovery, BufferedOutputRecovery::Indeterminate(_)));
}
