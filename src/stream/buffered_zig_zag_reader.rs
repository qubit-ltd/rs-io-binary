// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Buffered reader for ZigZag-encoded integer values.

use core::marker::PhantomData;
use std::collections::TryReserveError;
use std::io::Result;
use std::io::SeekFrom;

use qubit_codec::TranscodeDecodeInput;
use qubit_codec_binary::Leb128DecodePolicy;
use qubit_codec_binary::NonStrict;
use qubit_codec_binary::Strict;
use qubit_codec_binary::ZigZagCodec;
use qubit_io::Buffer;
use qubit_io::ByteInput;
use qubit_io::Input;
use qubit_io::SeekError;
use qubit_io::Seekable;
use qubit_io::SeekableByteInput;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::internal::TranscodeDecodeInputExt;
use crate::util::MIN_CODEC_BUFFER_CAPACITY;
use crate::util::seek_error_from_io;
use crate::util::transfer_error_from_io;

/// Buffered reader for ZigZag + unsigned LEB128 integers.
///
/// Values are decoded directly from the internal input buffer while the codec
/// scans for the underlying LEB128 terminating byte.
///
/// # Buffered state
///
/// This reader may prefetch bytes from the wrapped reader. As a result,
/// [`Self::inner`] can observe an underlying stream position ahead of the
/// logical position exposed by this wrapper.
///
/// # Target-width integers
///
/// `isize` methods use the current Rust target's pointer width. Prefer
/// fixed-width integer methods such as `read_i64` for persistent files and
/// cross-platform protocols.
///
/// # Type Parameters
///
/// - `R`: Underlying byte input.
/// - `P`: Canonicality policy for the underlying unsigned LEB128 encoding.
///
/// # Examples
///
/// ```
/// use qubit_codec_binary::Strict;
/// use qubit_io_binary::BufferedZigZagReader;
///
/// let mut reader = BufferedZigZagReader::<_, Strict>::new(
///     std::io::Cursor::new([0xAC, 0x02]),
/// );
/// assert_eq!(reader.read_i32()?, 150);
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct BufferedZigZagReader<R, P>
where
    R: ByteInput,
{
    /// Buffered codec input and wrapped reader.
    input: TranscodeDecodeInput<R>,
    /// Associates the selected decoding policy without storing a value.
    marker: PhantomData<fn() -> P>,
}

impl<R, P> BufferedZigZagReader<R, P>
where
    R: ByteInput,
    P: Leb128DecodePolicy,
{
    /// Creates a buffered ZigZag reader with the default buffer capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Underlying byte input.
    ///
    /// # Returns
    ///
    /// Returns a buffered reader using policy `P`.
    #[must_use]
    #[inline]
    pub fn new(inner: R) -> Self {
        Self {
            input: TranscodeDecodeInput::new(inner),
            marker: PhantomData,
        }
    }

    /// Creates a buffered ZigZag reader with at least `capacity` bytes.
    ///
    /// # Parameters
    ///
    /// - `inner`: Underlying byte input.
    /// - `capacity`: Requested internal buffer capacity in bytes.
    ///
    /// # Returns
    ///
    /// Returns a buffered reader whose capacity also satisfies the largest
    /// supported codec payload.
    #[must_use]
    #[inline]
    pub fn with_capacity(inner: R, capacity: usize) -> Self {
        Self {
            input: TranscodeDecodeInput::with_capacity(inner, capacity.max(MIN_CODEC_BUFFER_CAPACITY)),
            marker: PhantomData,
        }
    }

    /// Tries to create a buffered ZigZag reader with at least `capacity` bytes.
    ///
    /// # Parameters
    ///
    /// - `inner`: Underlying byte input to wrap.
    /// - `capacity`: Requested internal buffer capacity in bytes. The request
    ///   is raised when necessary to fit the largest supported codec payload.
    ///
    /// # Returns
    ///
    /// Returns a buffered reader on successful allocation. Its capacity
    /// satisfies both the request and the minimum required by the supported
    /// codecs.
    ///
    /// # Errors
    ///
    /// Returns a [`TryReserveError`] if the buffer capacity overflows or its
    /// allocation fails.
    #[inline]
    pub fn try_with_capacity(inner: R, capacity: usize) -> std::result::Result<Self, TryReserveError> {
        Ok(Self {
            input: TranscodeDecodeInput::try_with_capacity(inner, capacity.max(MIN_CODEC_BUFFER_CAPACITY))?,
            marker: PhantomData,
        })
    }

    /// Returns whether this reader rejects non-canonical LEB128 encodings.
    ///
    /// # Returns
    ///
    /// Returns `true` when policy `P` requires canonical encodings.
    #[must_use]
    #[inline(always)]
    pub const fn is_strict(&self) -> bool {
        P::STRICT
    }

    /// Returns a shared reference to the underlying reader.
    ///
    /// The underlying reader may already be positioned past unread bytes held
    /// in this wrapper's internal buffer.
    ///
    /// # Returns
    ///
    /// Returns the wrapped reader.
    #[must_use = "the wrapped reader position may be ahead of the logical position"]
    #[inline(always)]
    pub const fn inner(&self) -> &R {
        self.input.inner()
    }

    /// Consumes this wrapper and preserves its unread buffered bytes.
    ///
    /// # Returns
    ///
    /// Returns the wrapped reader and the buffer whose [`Buffer::readable`]
    /// slice contains every prefetched byte not yet consumed logically. While
    /// the read window remains valid, concatenate that slice with subsequent
    /// input from the returned reader to continue the same logical stream.
    ///
    /// A failed seek or position lookup with unread prefetched bytes can
    /// discard the window. An empty returned buffer does not prove that those
    /// bytes were consumed. Before reading resumes, successfully seek this
    /// wrapper or the returned reader to a known absolute recovery point. If
    /// that is not possible, reestablish input from a trusted boundary.
    #[inline(always)]
    #[must_use = "the returned inner reader and unread buffer must be handled"]
    pub fn into_parts(self) -> (R, Buffer<u8>) {
        self.input.into_parts()
    }
}

impl_input_methods!(BufferedZigZagReader<R, P> where R: ByteInput);
impl_seekable_methods!(BufferedZigZagReader<R, P> where R: SeekableByteInput);

macro_rules! impl_read_value {
    ($policy:ty, $method:ident, $ty:ty, $doc:literal) => {
        #[doc = $doc]
        #[doc = ""]
        #[doc = "# Returns"]
        #[doc = ""]
        #[doc = concat!("Returns the decoded `", stringify!($ty), "`.")]
        #[doc = ""]
        #[doc = "# Errors"]
        #[doc = ""]
        #[doc = "Returns an input error or an invalid-data error when the \
                 payload is malformed or violates the selected policy."]
        #[inline(always)]
        pub fn $method(&mut self) -> Result<$ty> {
            type Codec = ZigZagCodec<$ty, $policy>;

            self.input.read_decoded::<Codec>()
        }
    };
}

macro_rules! impl_for_policy {
    (
        $policy:ty,
        {
            $(($method:ident, $ty:ty, $doc:literal)),* $(,)?
        }
        $(,)?
    ) => {
        impl<R> BufferedZigZagReader<R, $policy>
        where
            R: ByteInput,
        {
            $(
                impl_read_value!($policy, $method, $ty, $doc);
            )*
        }
    };
}

impl_for_policy!(
    NonStrict,
    {
        (read_i8_non_strict, i8, "Reads a ZigZag i8."),
        (read_i16_non_strict, i16, "Reads a ZigZag i16."),
        (read_i32_non_strict, i32, "Reads a ZigZag i32."),
        (read_i64_non_strict, i64, "Reads a ZigZag i64."),
        (read_i128_non_strict, i128, "Reads a ZigZag i128."),
        (read_isize_non_strict, isize, "Reads a ZigZag isize."),
    },
);
impl_for_policy!(
    Strict,
    {
        (read_i8, i8, "Reads a ZigZag i8."),
        (read_i16, i16, "Reads a ZigZag i16."),
        (read_i32, i32, "Reads a ZigZag i32."),
        (read_i64, i64, "Reads a ZigZag i64."),
        (read_i128, i128, "Reads a ZigZag i128."),
        (read_isize, isize, "Reads a ZigZag isize."),
    },
);
impl<R, P> Input for BufferedZigZagReader<R, P>
where
    R: ByteInput,
{
    /// Byte values produced when reading from the buffered input.
    type Item = u8;

    /// Reports that this adapter buffers input.
    ///
    /// # Returns
    ///
    /// Always returns `true`.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        true
    }

    /// Reads up to `count` bytes into an indexed output range.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination slice.
    /// - `index`: First destination index.
    /// - `count`: Maximum number of bytes to read.
    ///
    /// # Returns
    ///
    /// Returns the number of bytes read.
    ///
    /// # Errors
    ///
    /// Returns an error reported while reading the buffered input.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be a valid range within `output`.
    #[inline(always)]
    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        // SAFETY: The caller upholds the indexed destination range contract.
        unsafe { self.input.read_unchecked(output, index, count) }
            .map_err(|cause| transfer_error_from_io(cause, TransferProgress::AtLeast(0)))
    }
}

impl<R, P> Seekable for BufferedZigZagReader<R, P>
where
    R: SeekableByteInput,
{
    /// The unit used for positions in the underlying byte stream.
    type Unit = u8;

    /// Seeks relative to this reader's logical position. Relative seeks within
    /// the buffered window preserve unread bytes; successful seeks outside the
    /// window discard the old buffer. The returned position is logical.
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
    /// Returns the seek error reported by the wrapped reader. If a failed seek
    /// or in-window position query discards unread prefetched bytes, the
    /// logical position becomes invalid until a successful absolute seek.
    #[inline(always)]
    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        self.input.seek(position).map_err(seek_error_from_io)
    }
}
