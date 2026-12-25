// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Buffered writer for LEB128-encoded values.

use std::collections::TryReserveError;
use std::io::Result;
use std::io::SeekFrom;

use qubit_codec_binary::Leb128Codec;
use qubit_codec_binary::NonStrict;
use qubit_io::BufferedOutput;
use qubit_io::BufferedOutputRecovery;
use qubit_io::ByteOutput;
use qubit_io::Output;
use qubit_io::SeekError;
use qubit_io::Seekable;
use qubit_io::SeekableByteOutput;
use qubit_io::TransferResult;

use super::internal::TranscodeEncodeOutputExt;
use crate::util::MIN_CODEC_BUFFER_CAPACITY;
use crate::util::checked_u64_len;
use crate::util::write_all;

/// Buffered writer for canonical LEB128 integers.
///
/// Values are encoded directly into the internal output buffer and flushed to
/// the wrapped writer in larger chunks.
///
/// # Flush and recovery contract
///
/// When draining old buffered bytes, only the prefix confirmed written is
/// removed; the unaccepted suffix remains buffered, and the original write
/// error is returned. During draining, `Interrupted` is retried; `Ok(0)`
/// becomes a recoverable `WriteZero` with the unwritten suffix retained. A raw
/// request large enough to reach capacity is delegated directly to the wrapped
/// output. If that write fails with a valid exact progress report, the writer
/// preserves determinate state and returns the original error; the caller
/// retains responsibility for resubmitting the unaccepted raw input. An empty
/// `Pending` recovery state then means only that no bytes remain buffered, and
/// a later flush does not retry that direct request. A direct large write
/// returning `Ok(0)` is returned as `Ok(0)`. A direct inner write error without
/// a usable exact progress report, including `WriteZero`, or an invalid count
/// makes progress `Indeterminate` because the sink may have accepted
/// unreported bytes. Unknown or out-of-range progress makes recovery
/// `Indeterminate`. Progress on a raw write does not establish that a
/// high-level encoded field with multiple writes completed. Before accepting
/// another value, an early drain may return an error while leaving that new
/// value unaccepted. Ordinary returned errors from the wrapped output's flush
/// preserve determinate state and can be retried without rewriting confirmed
/// bytes. An unwind in an inner write, flush, position lookup, or seek can make
/// recovery `Indeterminate`.
///
/// In `Indeterminate`, another flush is rejected and `Drop` skips draining.
/// In a determinate state, Drop makes a best-effort drain and ignores errors;
/// it does not guarantee that the wrapped writer itself is flushed. Explicitly
/// call [`Output::flush`] for normal completion. `into_parts` performs no I/O
/// and reports pending or indeterminate bytes; reconcile indeterminate bytes
/// with external effects before deciding whether to retry.
///
/// # Target-width integers
///
/// `usize` and `isize` methods use the current Rust target's pointer width.
/// Prefer fixed-width integer methods such as `write_u64` or `write_i64` for
/// persistent files and cross-platform protocols.
///
/// # Type Parameters
///
/// - `W`: Underlying byte output.
///
/// # Examples
///
/// ```
/// use qubit_io::ByteOutput;
/// use qubit_io_binary::BufferedLeb128Writer;
///
/// let mut writer = BufferedLeb128Writer::new(Vec::new());
/// writer.write_u32(300)?;
/// writer.flush()?;
/// assert_eq!(writer.inner(), &[0xAC, 0x02]);
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct BufferedLeb128Writer<W>
where
    W: ByteOutput,
{
    /// Buffered codec output and wrapped writer.
    output: BufferedOutput<W>,
}

impl_output_methods!(BufferedLeb128Writer<W> where W: ByteOutput);
impl_seekable_methods!(BufferedLeb128Writer<W> where W: SeekableByteOutput);

impl<W> BufferedLeb128Writer<W>
where
    W: ByteOutput,
{
    /// Creates a buffered LEB128 writer with the default buffer capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Underlying byte output.
    ///
    /// # Returns
    ///
    /// Returns a buffered canonical LEB128 writer.
    #[must_use]
    #[inline]
    pub fn new(inner: W) -> Self {
        Self {
            output: BufferedOutput::new(inner),
        }
    }

    /// Creates a buffered LEB128 writer with at least `capacity` bytes.
    ///
    /// # Parameters
    ///
    /// - `inner`: Underlying byte output.
    /// - `capacity`: Requested internal buffer capacity in bytes.
    ///
    /// # Returns
    ///
    /// Returns a buffered writer whose capacity also satisfies the largest
    /// supported codec payload.
    #[must_use]
    #[inline]
    pub fn with_capacity(inner: W, capacity: usize) -> Self {
        Self {
            output: BufferedOutput::with_capacity(inner, capacity.max(MIN_CODEC_BUFFER_CAPACITY)),
        }
    }

    /// Tries to create a buffered LEB128 writer with at least `capacity` bytes.
    ///
    /// # Parameters
    ///
    /// - `inner`: Underlying byte output to wrap.
    /// - `capacity`: Requested internal buffer capacity in bytes. The request
    ///   is raised when necessary to fit the largest supported codec payload.
    ///
    /// # Returns
    ///
    /// Returns a buffered writer on successful allocation. Its capacity
    /// satisfies both the request and the minimum required by the supported
    /// codecs.
    ///
    /// # Errors
    ///
    /// Returns a [`TryReserveError`] if the buffer capacity overflows or its
    /// allocation fails.
    #[inline]
    pub fn try_with_capacity(inner: W, capacity: usize) -> std::result::Result<Self, TryReserveError> {
        Ok(Self {
            output: BufferedOutput::try_with_capacity(inner, capacity.max(MIN_CODEC_BUFFER_CAPACITY))?,
        })
    }

    /// Returns a shared reference to the underlying writer.
    ///
    /// Pending bytes may still be held in this wrapper's internal buffer.
    ///
    /// # Returns
    ///
    /// Returns the wrapped writer.
    #[must_use]
    #[inline(always)]
    pub const fn inner(&self) -> &W {
        self.output.inner()
    }
    /// Recovers the wrapped writer and the status of bytes retained by this
    /// writer.
    ///
    /// This method performs no I/O and does not call [`Self::flush`]. `Pending`
    /// contains bytes not confirmed as written. For a failed raw drain with a
    /// valid exact progress report, the original error is returned, its
    /// confirmed prefix is removed, and the pending suffix may be retried.
    /// Unknown or out-of-range progress makes the recovery `Indeterminate`.
    /// That state can also result when an inner write unwound, returned a
    /// non-`Interrupted` error without usable progress (including
    /// `WriteZero`), or reported an impossible count, or when a flush, position
    /// lookup, or seek unwound. External effects may exist, so do not replay
    /// retained bytes automatically. An ordinary returned flush error
    /// preserves determinate state and can be retried without rewriting
    /// confirmed bytes. Flush first for normal completion.
    ///
    /// Pending contains only bytes retained by this buffer. It does not include
    /// payload bytes that a failed high-level write never accepted. An empty
    /// pending buffer, or a successful later flush, does not mean that such a
    /// failed field was completed. Drain progress applies to old buffered raw
    /// bytes; it does not report completion of a newly requested encoded field.
    /// An early drain can fail before that field is accepted.
    ///
    /// # Returns
    ///
    /// Returns the wrapped writer and pending or indeterminate bytes in logical
    /// write order.
    #[must_use = "the wrapped writer and recovery status must be handled"]
    #[inline(always)]
    pub fn into_parts(self) -> (W, BufferedOutputRecovery<u8>) {
        self.output.into_parts()
    }

    /// Writes a UTF-8 string prefixed by an unsigned LEB128 byte length.
    ///
    /// The length prefix is encoded as `usize`, so this format is target-width
    /// dependent. Prefer a fixed-width length prefix for persistent files and
    /// cross-platform protocols.
    ///
    /// # Parameters
    ///
    /// - `value`: String to length-prefix and buffer.
    ///
    /// # Returns
    ///
    /// Returns after the length and payload have been accepted.
    ///
    /// # Errors
    ///
    /// Returns an output error encountered while making buffer space.
    ///
    /// # Partial writes
    ///
    /// This operation is not transactional. An I/O error may leave the length
    /// prefix and part of the payload retained by this writer or already
    /// accepted by the wrapped output. Retrying
    /// this whole method can write a second prefix; recover using the enclosing
    /// protocol's framing or transaction boundary instead.
    #[inline]
    pub fn write_utf8_string_usize(&mut self, value: &str) -> Result<()> {
        self.write_usize(value.len())?;
        write_all(&mut self.output, value.as_bytes())
    }

    /// Writes a UTF-8 string prefixed by an unsigned LEB128 `u64` byte length.
    ///
    /// Prefer this method over [`Self::write_utf8_string_usize`] for persistent
    /// files and cross-platform protocols because the length field is
    /// independent of the current Rust target's pointer width.
    ///
    /// # Parameters
    ///
    /// - `value`: String to length-prefix and buffer.
    ///
    /// # Returns
    ///
    /// Returns after the length and payload have been accepted.
    ///
    /// # Errors
    ///
    /// Returns an invalid-input error when the length cannot fit in `u64`, or
    /// an output error encountered while making buffer space.
    ///
    /// # Partial writes
    ///
    /// This operation is not transactional. An I/O error may leave the length
    /// prefix and part of the payload retained by this writer or already
    /// accepted by the wrapped output. Retrying
    /// this whole method can write a second prefix; recover using the enclosing
    /// protocol's framing or transaction boundary instead.
    #[inline]
    pub fn write_utf8_string_u64(&mut self, value: &str) -> Result<()> {
        self.write_u64(checked_u64_len(value.len())?)?;
        write_all(&mut self.output, value.as_bytes())
    }
}

macro_rules! impl_write_value {
    ($method:ident, $ty:ty, $doc:literal) => {
        #[doc = $doc]
        #[doc = ""]
        #[doc = "# Parameters"]
        #[doc = ""]
        #[doc = "- `value`: Integer to encode and buffer."]
        #[doc = ""]
        #[doc = "# Returns"]
        #[doc = ""]
        #[doc = "Returns after the canonical payload has been accepted."]
        #[doc = ""]
        #[doc = "# Errors"]
        #[doc = ""]
        #[doc = "Returns an output error encountered while making buffer \
                 space."]
        #[inline(always)]
        pub fn $method(&mut self, value: $ty) -> Result<()> {
            type Codec = Leb128Codec<$ty, NonStrict>;

            self.output.write_encoded::<Codec>(value)
        }
    };
}

impl<W> BufferedLeb128Writer<W>
where
    W: ByteOutput,
{
    impl_write_value!(write_u8, u8, "Writes an unsigned LEB128 `u8`.");
    impl_write_value!(write_u16, u16, "Writes an unsigned LEB128 `u16`.");
    impl_write_value!(write_u32, u32, "Writes an unsigned LEB128 `u32`.");
    impl_write_value!(write_u64, u64, "Writes an unsigned LEB128 `u64`.");
    impl_write_value!(write_u128, u128, "Writes an unsigned LEB128 `u128`.");
    impl_write_value!(write_usize, usize, "Writes an unsigned LEB128 `usize`.");
    impl_write_value!(write_i8, i8, "Writes a signed LEB128 `i8`.");
    impl_write_value!(write_i16, i16, "Writes a signed LEB128 `i16`.");
    impl_write_value!(write_i32, i32, "Writes a signed LEB128 `i32`.");
    impl_write_value!(write_i64, i64, "Writes a signed LEB128 `i64`.");
    impl_write_value!(write_i128, i128, "Writes a signed LEB128 `i128`.");
    impl_write_value!(write_isize, isize, "Writes a signed LEB128 `isize`.");
}

impl<W> Output for BufferedLeb128Writer<W>
where
    W: ByteOutput,
{
    /// Byte elements accepted by this writer.
    type Item = u8;

    /// Reports that this adapter buffers output.
    ///
    /// # Returns
    ///
    /// Always returns `true`.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        true
    }

    /// Writes up to `count` bytes from an indexed input range.
    ///
    /// # Parameters
    ///
    /// - `input`: Source slice.
    /// - `index`: First source index.
    /// - `count`: Maximum number of bytes to write.
    ///
    /// # Returns
    ///
    /// Returns the number of bytes accepted.
    ///
    /// # Errors
    ///
    /// Returns an output error encountered while draining pending bytes.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be a valid range within `input`.
    #[inline(always)]
    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        // SAFETY: The caller upholds the indexed source range contract.
        unsafe { self.output.write_unchecked(input, index, count) }
    }

    /// Flushes the internal buffer and then the wrapped writer.
    ///
    /// # Returns
    ///
    /// Drains buffered bytes and then flushes the wrapped output.
    ///
    /// # Errors
    ///
    /// Returns the original write error encountered while draining, or an
    /// error from flushing the wrapped output. Draining retries `Interrupted`;
    /// `Ok(0)` becomes recoverable `WriteZero` and keeps the unwritten suffix.
    /// A valid exact progress report on a failed raw drain removes only its
    /// confirmed prefix and leaves the suffix pending. Unknown or out-of-range
    /// progress, or a direct write error without usable progress (including
    /// `WriteZero`), makes recovery indeterminate. Ordinary returned inner
    /// flush errors preserve determinate state and can be retried without
    /// rewriting confirmed bytes; flush is rejected after recovery becomes
    /// indeterminate.
    #[inline(always)]
    fn flush(&mut self) -> TransferResult<()> {
        self.output.flush()
    }
}

impl<W> Seekable for BufferedLeb128Writer<W>
where
    W: SeekableByteOutput,
{
    /// Positioning unit used by the byte-oriented seek interface.
    type Unit = u8;

    /// Seeks relative to this writer's logical position.
    /// For `SeekFrom::Current(0)`, returns the logical position including
    /// pending bytes without draining them. Other requests drain pending bytes
    /// before repositioning the wrapped output, but do not flush that output.
    /// Call [`Self::flush`] explicitly when buffered data and the wrapped
    /// output must be flushed.
    ///
    /// # Parameters
    ///
    /// - `position`: Target seek position.
    ///
    /// # Returns
    ///
    /// Returns the new logical stream position in bytes.
    ///
    /// # Errors
    ///
    /// Returns an error encountered while draining pending bytes or seeking.
    #[inline(always)]
    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        self.output.seek_to(position)
    }
}
