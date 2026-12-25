// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::io::Error;

/// Counts write attempts and rejects every nonempty payload without accepting
/// bytes.
pub(crate) struct CountedWriteErrorOutput {
    pub(crate) write_count: usize,
}

impl CountedWriteErrorOutput {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self { write_count: 0 }
    }
}

impl qubit_io::Output for CountedWriteErrorOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        let bytes = &input[index..index + count];
        if bytes.is_empty() {
            return Ok(0);
        }
        self.write_count += 1;
        Err(qubit_io::TransferError::from_io(
            Error::other("scripted payload write failure"),
            qubit_io::TransferProgress::AtLeast(0),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Err(qubit_io::TransferError::from_io(
            Error::other("scripted flush failure"),
            qubit_io::TransferProgress::AtLeast(0),
        ))
    }
}

/// Accepts a fixed byte budget, then fails every subsequent nonempty write.
pub(crate) struct PrefixErrorOutput {
    bytes: Vec<u8>,
    limit: usize,
}

impl PrefixErrorOutput {
    #[must_use]
    #[inline]
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }

    #[must_use]
    #[inline]
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl qubit_io::Output for PrefixErrorOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        let bytes = &input[index..index + count];
        if bytes.is_empty() {
            return Ok(0);
        }
        let remaining = self.limit.saturating_sub(self.bytes.len());
        if remaining == 0 {
            return Err(qubit_io::TransferError::from_io(
                Error::other("scripted payload write failure"),
                qubit_io::TransferProgress::AtLeast(0),
            ));
        }
        let accepted = remaining.min(bytes.len());
        self.bytes.extend_from_slice(&bytes[..accepted]);
        Ok(accepted)
    }

    #[inline]
    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}
