// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Buffered writer for ZigZag-encoded integer values.

use std::collections::TryReserveError;
use std::io::Result;
use std::io::SeekFrom;

use qubit_codec_binary::NonStrict;
use qubit_codec_binary::ZigZagCodec;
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

/// Buffered writer for canonical ZigZag + unsigned LEB128 integers.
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
/// `isize` methods use the current Rust target's pointer width. Prefer
/// fixed-width integer methods such as `write_i64` for persistent files and
/// cross-platform protocols.
///
/// # Type Parameters
///
/// - `W`: Underlying byte output.
///
/// # Examples
///
/// ```
/// use qubit_io::ByteOutput;
/// use qubit_io_binary::BufferedZigZagWriter;
///
/// let mut writer = BufferedZigZagWriter::new(Vec::new());
/// writer.write_i32(-123)?;
/// writer.flush()?;
/// assert_eq!(writer.inner(), &[0xF5, 0x01]);
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct BufferedZigZagWriter<W>
where
    W: ByteOutput,
{
    /// Buffered codec output and wrapped writer.
    output: BufferedOutput<W>,
}

impl_output_methods!(BufferedZigZagWriter<W> where W: ByteOutput);
impl_seekable_methods!(BufferedZigZagWriter<W> where W: SeekableByteOutput);

impl<W> BufferedZigZagWriter<W>
where
    W: ByteOutput,
{
    /// Creates a buffered ZigZag writer with the default buffer capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Underlying byte output.
    ///
    /// # Returns
    ///
    /// Returns a buffered canonical ZigZag writer.
    #[must_use]
    #[inline]
    pub fn new(inner: W) -> Self {
        Self {
            output: BufferedOutput::new(inner),
        }
    }

    /// Creates a buffered ZigZag writer with at least `capacity` bytes.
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
    ///
    /// # Panics
    ///
    /// Panics if `capacity` exceeds the maximum capacity supported by `Vec`.
    #[must_use]
    #[inline]
    pub fn with_capacity(inner: W, capacity: usize) -> Self {
        Self {
            output: BufferedOutput::with_capacity(inner, capacity.max(MIN_CODEC_BUFFER_CAPACITY)),
        }
    }

    /// Tries to create a buffered ZigZag writer with at least `capacity` bytes.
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
    /// Pending bytes contain only data retained by this buffer; they do not
    /// include payload that a failed high-level write never accepted. Drain
    /// progress applies to old buffered raw bytes, not completion of a newly
    /// requested encoded field. An early drain can fail before that field is
    /// accepted, and a successful later flush does not complete it.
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
}

/// Defines an inherent writer method for one signed integer width.
macro_rules! impl_write_value {
    ($method:ident, $ty:ty, $doc:literal) => {
        #[doc = $doc]
        #[doc = ""]
        #[doc = "# Parameters"]
        #[doc = ""]
        #[doc = "- `value`: Signed integer to encode and buffer."]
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
            /// Codec that maps this integer width to canonical ZigZag bytes.
            type Codec = ZigZagCodec<$ty, NonStrict>;

            self.output.write_encoded::<Codec>(value)
        }
    };
}

impl<W> BufferedZigZagWriter<W>
where
    W: ByteOutput,
{
    impl_write_value!(write_i8, i8, "Writes a ZigZag `i8`.");
    impl_write_value!(write_i16, i16, "Writes a ZigZag `i16`.");
    impl_write_value!(write_i32, i32, "Writes a ZigZag `i32`.");
    impl_write_value!(write_i64, i64, "Writes a ZigZag `i64`.");
    impl_write_value!(write_i128, i128, "Writes a ZigZag `i128`.");
    impl_write_value!(write_isize, isize, "Writes a ZigZag `isize`.");
}

impl<W> Output for BufferedZigZagWriter<W>
where
    W: ByteOutput,
{
    /// Byte type accepted by this writer's output methods.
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

impl<W> Seekable for BufferedZigZagWriter<W>
where
    W: SeekableByteOutput,
{
    /// Position unit used by this byte-oriented writer.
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
