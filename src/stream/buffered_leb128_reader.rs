// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Buffered reader for LEB128-encoded values.

use core::marker::PhantomData;
use std::collections::TryReserveError;
use std::io::Result;
use std::io::SeekFrom;

use qubit_codec::TranscodeDecodeInput;
use qubit_codec_binary::Leb128Codec;
use qubit_codec_binary::Leb128DecodePolicy;
use qubit_codec_binary::NonStrict;
use qubit_codec_binary::Strict;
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
use crate::util::read_utf8_payload;
use crate::util::seek_error_from_io;
use crate::util::transfer_error_from_io;
#[cfg(not(target_pointer_width = "64"))]
use crate::util::usize_from_u64_len;

/// Buffered reader for LEB128 integers.
///
/// Values are decoded directly from the internal input buffer while the codec
/// scans for the LEB128 terminating byte.
///
/// # Buffered state
///
/// This reader may prefetch bytes from the wrapped reader. As a result,
/// [`Self::inner`] can observe an underlying stream position ahead of the
/// logical position exposed by this wrapper.
///
/// # Target-width integers
///
/// `usize` and `isize` methods use the current Rust target's pointer width.
/// Prefer fixed-width integer methods such as `read_u64` or `read_i64` for
/// persistent files and cross-platform protocols.
///
/// # Type Parameters
///
/// - `R`: Underlying byte input.
/// - `P`: LEB128 canonicality policy.
///
/// # Examples
///
/// ```
/// use qubit_codec_binary::NonStrict;
/// use qubit_io_binary::BufferedLeb128Reader;
///
/// let mut reader = BufferedLeb128Reader::<_, NonStrict>::new(
///     std::io::Cursor::new([0xAC, 0x02]),
/// );
/// assert_eq!(reader.read_u32_non_strict()?, 300);
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct BufferedLeb128Reader<R, P>
where
    R: ByteInput,
{
    /// Buffered codec input and wrapped reader.
    input: TranscodeDecodeInput<R>,
    /// Associates the selected decoding policy without storing a value.
    marker: PhantomData<fn() -> P>,
}

impl_input_methods!(BufferedLeb128Reader<R, P> where R: ByteInput);
impl_seekable_methods!(BufferedLeb128Reader<R, P> where R: SeekableByteInput);

impl<R, P> BufferedLeb128Reader<R, P>
where
    R: ByteInput,
    P: Leb128DecodePolicy,
{
    /// Creates a buffered LEB128 reader with the default buffer capacity.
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

    /// Creates a buffered LEB128 reader with at least `capacity` bytes.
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

    /// Tries to create a buffered LEB128 reader with at least `capacity` bytes.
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

    /// Returns whether this reader rejects non-canonical encodings.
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
    #[must_use]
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
            type Codec = Leb128Codec<$ty, $policy>;

            self.input.read_decoded::<Codec>()
        }
    };
}

macro_rules! impl_for_policy {
    (
        $policy:ty,
        $read_usize:ident,
        $read_u64:ident,
        $read_utf8_string_usize:ident,
        $read_utf8_string_u64:ident,
        {
            $(($method:ident, $ty:ty, $doc:literal)),* $(,)?
        }
        $(,)?
    ) => {
        impl<R> BufferedLeb128Reader<R, $policy>
        where
            R: ByteInput,
        {
            $(
                impl_read_value!($policy, $method, $ty, $doc);
            )*

            /// Reads a UTF-8 string prefixed by an unsigned LEB128 byte length.
            ///
            /// The length prefix is decoded as usize, so this format is
            /// target-width dependent. Prefer a fixed-width length prefix for
            /// persistent files and cross-platform protocols.
            ///
            /// # Parameters
            ///
            /// - max_len: Maximum accepted UTF-8 payload length in bytes.
            ///
            /// # Returns
            ///
            /// Returns the decoded UTF-8 string.
            ///
            /// # Errors
            ///
            /// Returns an input or allocation error, or an invalid-data error
            /// for a malformed or excessive length or invalid UTF-8.
            ///
            /// # Stream position
            ///
            /// If the decoded length exceeds `max_len`, the length prefix has been
            /// consumed logically, but the payload has not. If UTF-8 validation
            /// fails, the prefix and complete payload have been consumed logically.
            /// The underlying input may already have prefetched payload bytes;
            /// its position is not the logical consumption position. These operations
            /// do not roll back; recover only at an outer framing boundary or a
            /// trusted seek checkpoint. See [`StringReadExt`](crate::StringReadExt)
            /// for the shared length-prefixed read contract.
            #[inline]
            pub fn $read_utf8_string_usize(
                &mut self,
                max_len: usize,
            ) -> Result<String> {
                let len = self.$read_usize()?;
                read_utf8_payload(&mut self.input, len, max_len)
            }

            /// Reads a UTF-8 string prefixed by an unsigned LEB128 u64 byte
            /// length.
            ///
            /// Prefer this method over the usize variant for persistent files
            /// and cross-platform protocols because the length field is
            /// independent of the current Rust target's pointer width.
            ///
            /// # Parameters
            ///
            /// - max_len: Maximum accepted UTF-8 payload length in bytes.
            ///
            /// # Returns
            ///
            /// Returns the decoded UTF-8 string.
            ///
            /// # Errors
            ///
            /// Returns an input, conversion, or allocation error, or an
            /// invalid-data error for a malformed or excessive length or
            /// invalid UTF-8.
            ///
            /// # Stream position
            ///
            /// If the decoded length exceeds `max_len`, the length prefix has been
            /// consumed logically, but the payload has not. If UTF-8 validation
            /// fails, the prefix and complete payload have been consumed logically.
            /// The underlying input may already have prefetched payload bytes;
            /// its position is not the logical consumption position. These operations
            /// do not roll back; recover only at an outer framing boundary or a
            /// trusted seek checkpoint. See [`StringReadExt`](crate::StringReadExt)
            /// for the shared length-prefixed read contract.
            #[inline]
            pub fn $read_utf8_string_u64(
                &mut self,
                max_len: usize,
            ) -> Result<String> {
                let len = self.$read_u64()?;
                #[cfg(target_pointer_width = "64")]
                let len = len as usize;
                #[cfg(not(target_pointer_width = "64"))]
                let len = usize_from_u64_len(len)?;
                read_utf8_payload(&mut self.input, len, max_len)
            }
        }
    };
}

impl_for_policy!(
    NonStrict,
    read_usize_non_strict,
    read_u64_non_strict,
    read_utf8_string_usize_non_strict,
    read_utf8_string_u64_non_strict,
    {
        (read_u8_non_strict, u8, "Reads an unsigned LEB128 u8."),
        (read_u16_non_strict, u16, "Reads an unsigned LEB128 u16."),
        (read_u32_non_strict, u32, "Reads an unsigned LEB128 u32."),
        (read_u64_non_strict, u64, "Reads an unsigned LEB128 u64."),
        (read_u128_non_strict, u128, "Reads an unsigned LEB128 u128."),
        (read_usize_non_strict, usize, "Reads an unsigned LEB128 usize."),
        (read_i8_non_strict, i8, "Reads a signed LEB128 i8."),
        (read_i16_non_strict, i16, "Reads a signed LEB128 i16."),
        (read_i32_non_strict, i32, "Reads a signed LEB128 i32."),
        (read_i64_non_strict, i64, "Reads a signed LEB128 i64."),
        (read_i128_non_strict, i128, "Reads a signed LEB128 i128."),
        (read_isize_non_strict, isize, "Reads a signed LEB128 isize."),
    },
);
impl_for_policy!(
    Strict,
    read_usize,
    read_u64,
    read_utf8_string_usize,
    read_utf8_string_u64,
    {
        (read_u8, u8, "Reads an unsigned LEB128 u8."),
        (read_u16, u16, "Reads an unsigned LEB128 u16."),
        (read_u32, u32, "Reads an unsigned LEB128 u32."),
        (read_u64, u64, "Reads an unsigned LEB128 u64."),
        (read_u128, u128, "Reads an unsigned LEB128 u128."),
        (read_usize, usize, "Reads an unsigned LEB128 usize."),
        (read_i8, i8, "Reads a signed LEB128 i8."),
        (read_i16, i16, "Reads a signed LEB128 i16."),
        (read_i32, i32, "Reads a signed LEB128 i32."),
        (read_i64, i64, "Reads a signed LEB128 i64."),
        (read_i128, i128, "Reads a signed LEB128 i128."),
        (read_isize, isize, "Reads a signed LEB128 isize."),
    },
);
impl<R, P> Input for BufferedLeb128Reader<R, P>
where
    R: ByteInput,
{
    /// Byte type yielded by the buffered input adapter.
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

impl<R, P> Seekable for BufferedLeb128Reader<R, P>
where
    R: SeekableByteInput,
{
    /// Unit type used for seeking in the byte stream.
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
