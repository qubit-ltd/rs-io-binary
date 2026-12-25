// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Internal helpers for encoding values into buffered outputs.

use core::convert::Infallible;
use std::io;
use std::io::Error;

use qubit_codec::Codec;
use qubit_io::BufferedOutput;
use qubit_io::ByteOutput;

use crate::util::encode_infallible_unchecked;

/// Writes a single scalar with a stateless binary codec.
pub(crate) trait TranscodeEncodeOutputExt {
    /// Encodes one scalar directly into the spare buffer.
    ///
    /// # Type Parameters
    ///
    /// - `C`: Stateless codec used for the scalar.
    ///
    /// # Parameters
    ///
    /// - `value`: Scalar to encode.
    ///
    /// # Errors
    ///
    /// Returns an error if pending output cannot be drained to make room.
    fn write_encoded<C>(&mut self, value: C::Value) -> io::Result<()>
    where
        C: Codec<Unit = u8, EncodeError = Infallible> + Default;
}

impl<O: ByteOutput> TranscodeEncodeOutputExt for BufferedOutput<O> {
    /// Encodes a scalar after reserving the codec's maximum output size.
    ///
    /// # Type Parameters
    ///
    /// - `C`: Stateless codec used for the scalar.
    ///
    /// # Parameters
    ///
    /// - `value`: Scalar to encode.
    ///
    /// # Errors
    ///
    /// Returns the error encountered while reserving space or draining output.
    #[inline(always)]
    fn write_encoded<C>(&mut self, value: C::Value) -> io::Result<()>
    where
        C: Codec<Unit = u8, EncodeError = Infallible> + Default,
    {
        self.ensure_spare_capacity(C::MAX_ENCODE_UNITS_PER_VALUE)
            .map_err(|error| Error::new(error.kind(), error))?;
        let (units, index, _) = self.spare_raw_parts_mut();
        // SAFETY: The spare range can hold the codec's maximum encoded value.
        let written = unsafe { encode_infallible_unchecked::<C>(value, units, index) };
        // SAFETY: The encoder initialized exactly this many spare bytes.
        unsafe { self.advance(written) };
        Ok(())
    }
}
